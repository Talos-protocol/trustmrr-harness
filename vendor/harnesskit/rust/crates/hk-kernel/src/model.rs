//! The model interface: one normalized request and result, behind [`ModelAdapter`].

use crate::message::Message;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A tool as the model sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments (an object).
    pub input_schema: Value,
}

/// How the model must use tools on this step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    None,
    /// The model must call some tool.
    Required,
    /// The model must call this tool.
    Tool(String),
}

/// A block of the system prompt. `cache` marks the end of a prefix that stays byte-identical
/// across the calls of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemBlock {
    pub text: String,
    #[serde(default)]
    pub cache: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRequest {
    /// `<provider>:<model>`.
    pub model: String,
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub tool_choice: ToolChoice,
    pub max_output_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Reasoning effort, where the endpoint takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Ask the provider to cache the conversation up to the last message (explicit-cache providers).
    #[serde(default)]
    pub cache_history: bool,
    /// Several tool calls in one step are allowed.
    #[serde(default)]
    pub parallel_tool_calls: bool,
    /// Constrain tool arguments to their schemas where the endpoint can.
    #[serde(default)]
    pub strict_tools: bool,
}

/// Token usage of one step. `input_tokens` counts uncached input only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_read_tokens += o.cache_read_tokens;
        self.cache_write_tokens += o.cache_write_tokens;
        if let Some(c) = o.cost_usd {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + c);
        }
    }
    /// Every prompt token the model read on this step, cached or not.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
    pub fn total(&self) -> u64 {
        self.prompt_tokens() + self.output_tokens
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepResult {
    pub message: Message,
    pub stop: Stop,
    #[serde(default)]
    pub usage: Usage,
    /// The model that answered (the request's ref unless the provider fell back). Empty: the request's.
    #[serde(default)]
    pub model: String,
}

/// Why a model call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelError {
    /// Worth retrying: rate limit, overload, a dropped connection.
    Transient(String),
    /// The prompt does not fit the model's window.
    ContextOverflow(String),
    /// The endpoint rejected a request feature (named in `feature`); the caller may retry without it.
    Unsupported {
        feature: String,
        message: String,
    },
    Fatal(String),
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::Transient(m) => write!(f, "transient model error: {m}"),
            ModelError::ContextOverflow(m) => write!(f, "context overflow: {m}"),
            ModelError::Unsupported { feature, message } => {
                write!(f, "unsupported ({feature}): {message}")
            }
            ModelError::Fatal(m) => write!(f, "model error: {m}"),
        }
    }
}
impl std::error::Error for ModelError {}

/// A model endpoint. One call, one step: no loop, no state.
pub trait ModelAdapter {
    fn provider(&self) -> &str;
    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError>;
}

/// A model with the profile the kernel plans by.
pub struct ModelHandle {
    pub model: String,
    pub adapter: Box<dyn ModelAdapter>,
    pub profile: crate::profile::ModelProfile,
}
