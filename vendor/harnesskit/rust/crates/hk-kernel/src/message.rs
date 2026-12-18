//! Messages and their parts. Text, images, tool calls and tool results; tool results may
//! carry images, so an environment can show the model a screenshot or a chart.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One piece of a message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// Plain text.
    Text { text: String },
    /// An image as base64 data with its media type (`image/png`).
    Image { media_type: String, data: String },
    /// A tool call made by the model.
    ToolCall {
        id: String,
        name: String,
        input: Value,
        /// The arguments exactly as the provider sent them, when they differ from `input`
        /// (after a repair). Echoed to the same provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
    },
    /// The result of a tool call.
    ToolResult {
        call_id: String,
        content: Vec<Part>,
        #[serde(default)]
        is_error: bool,
    },
    /// Provider-bound data (reasoning blocks). Echoed only to the provider and model that wrote it.
    Opaque {
        provider: String,
        model: String,
        payload: Value,
    },
}

impl Part {
    pub fn text(t: impl Into<String>) -> Part {
        Part::Text { text: t.into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::text(text)],
        }
    }

    /// The message's text parts joined.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for p in &self.parts {
            if let Part::Text { text } = p {
                out.push_str(text);
            }
        }
        out
    }

    /// The tool calls in this message, in order.
    pub fn tool_calls(&self) -> Vec<(&str, &str, &Value)> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolCall {
                    id, name, input, ..
                } => Some((id.as_str(), name.as_str(), input)),
                _ => None,
            })
            .collect()
    }
}

/// The text of a list of parts (images become a placeholder).
pub fn parts_text(parts: &[Part]) -> String {
    let mut out = String::new();
    for p in parts {
        match p {
            Part::Text { text } => out.push_str(text),
            Part::Image { media_type, .. } => out.push_str(&format!("[image {media_type}]")),
            Part::ToolResult { content, .. } => out.push_str(&parts_text(content)),
            Part::ToolCall { name, input, .. } => out.push_str(&format!("{name} {input}")),
            Part::Opaque { .. } => {}
        }
    }
    out
}

/// Characters a part costs in the context (images count a fixed amount).
pub fn part_chars(p: &Part) -> usize {
    match p {
        Part::Text { text } => text.len(),
        Part::Image { .. } => 4_000,
        Part::ToolCall { name, input, .. } => name.len() + input.to_string().len() + 16,
        Part::ToolResult { content, .. } => content.iter().map(part_chars).sum::<usize>() + 16,
        Part::Opaque { payload, .. } => payload.to_string().len(),
    }
}

pub fn message_chars(m: &Message) -> usize {
    m.parts.iter().map(part_chars).sum::<usize>() + 8
}
