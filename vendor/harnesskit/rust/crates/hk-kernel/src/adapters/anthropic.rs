//! Anthropic Messages API over raw HTTP (there is no official Rust SDK).
//!
//! Caching: the stable system prefix and the end of the conversation each carry a cache
//! breakpoint, so every step reads the whole earlier conversation from cache. Reasoning
//! blocks come back as opaque parts and are replayed unchanged to the same model.

use crate::message::{Message, Part, Role};
use crate::model::{ModelAdapter, ModelError, StepRequest, StepResult, Stop, ToolChoice, Usage};
use serde_json::{json, Map, Value};
use std::time::Duration;

const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub struct Anthropic {
    model: String,
    base_url: String,
    /// (`header name`, `value`), plus an extra beta the credential needs.
    auth: (String, String),
    auth_beta: Option<String>,
    version: String,
    /// Ask the server to re-run a safety-declined request on its default fallback model.
    fallbacks: bool,
    agent: ureq::Agent,
}

impl Anthropic {
    pub fn from_env(model: &str) -> Result<Anthropic, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (auth, auth_beta) = match (env("ANTHROPIC_API_KEY"), env("ANTHROPIC_AUTH_TOKEN")) {
            (Some(k), _) => (("x-api-key".to_string(), k), None),
            (None, Some(t)) => (("authorization".to_string(), format!("Bearer {t}")), Some("oauth-2025-04-20".to_string())),
            (None, None) => return Err("anthropic models need ANTHROPIC_API_KEY (or ANTHROPIC_AUTH_TOKEN) in the environment".into()),
        };
        let base_url =
            env("ANTHROPIC_BASE_URL").unwrap_or_else(|| "https://api.anthropic.com".into());
        let wants_fallback = ["opus-5", "sonnet-5-5", "fable"]
            .iter()
            .any(|k| model.contains(k))
            && env("HK_ANTHROPIC_FALLBACKS").as_deref() != Some("0");
        Ok(Anthropic::new(
            model,
            &base_url,
            auth,
            auth_beta,
            wants_fallback,
        ))
    }

    pub fn new(
        model: &str,
        base_url: &str,
        auth: (String, String),
        auth_beta: Option<String>,
        fallbacks: bool,
    ) -> Anthropic {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(30))
            .timeout(Duration::from_secs(900))
            .build();
        let version = std::env::var("ANTHROPIC_VERSION")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "2023-06-01".into());
        Anthropic {
            model: model.into(),
            base_url: base_url.trim_end_matches('/').into(),
            auth,
            auth_beta,
            version,
            fallbacks,
            agent,
        }
    }

    /// The request body. Pure; public for tests.
    pub fn body(&self, req: &StepRequest, fallbacks: bool) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("max_tokens".into(), json!(req.max_output_tokens));
        let system: Vec<Value> = req
            .system
            .iter()
            .filter(|b| !b.text.is_empty())
            .map(|b| {
                let mut v = json!({ "type": "text", "text": b.text });
                if b.cache {
                    v["cache_control"] = json!({ "type": "ephemeral" });
                }
                v
            })
            .collect();
        if !system.is_empty() {
            body.insert("system".into(), Value::Array(system));
        }
        let mut messages = to_messages(&req.messages, &req.model);
        if req.cache_history {
            if let Some(last) = messages
                .last_mut()
                .and_then(|m| m["content"].as_array_mut())
                .and_then(|c| c.last_mut())
            {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
        }
        body.insert("messages".into(), Value::Array(messages));
        if !req.tools.is_empty() && req.tool_choice != ToolChoice::None {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    let mut v = json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema });
                    if req.strict_tools {
                        v["strict"] = json!(true);
                    }
                    v
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
            let mut choice = match &req.tool_choice {
                ToolChoice::Required => json!({ "type": "any" }),
                ToolChoice::Tool(n) => json!({ "type": "tool", "name": n }),
                _ => json!({ "type": "auto" }),
            };
            if !req.parallel_tool_calls {
                choice["disable_parallel_tool_use"] = json!(true);
            }
            if choice != json!({ "type": "auto" }) {
                body.insert("tool_choice".into(), choice);
            }
        }
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(e) = &req.effort {
            body.insert("output_config".into(), json!({ "effort": e }));
        }
        if fallbacks {
            body.insert("fallbacks".into(), json!("default"));
        }
        Value::Object(body)
    }

    fn post(&self, body: &Value, fallbacks: bool) -> Result<Value, (u16, String)> {
        let url = format!("{}/v1/messages", self.base_url);
        let mut betas: Vec<&str> = Vec::new();
        if let Some(b) = &self.auth_beta {
            betas.push(b);
        }
        if fallbacks {
            betas.push(FALLBACK_BETA);
        }
        let mut call = self
            .agent
            .post(&url)
            .set("content-type", "application/json")
            .set("anthropic-version", &self.version)
            .set(&self.auth.0, &self.auth.1);
        if !betas.is_empty() {
            call = call.set("anthropic-beta", &betas.join(","));
        }
        match call.send_string(&body.to_string()) {
            Ok(resp) => {
                let text = resp.into_string().map_err(|e| (0, e.to_string()))?;
                serde_json::from_str(&text)
                    .map_err(|e| (0, format!("the response was not JSON: {e}")))
            }
            Err(ureq::Error::Status(code, resp)) => {
                Err((code, resp.into_string().unwrap_or_default()))
            }
            Err(ureq::Error::Transport(t)) => Err((0, t.to_string())),
        }
    }
}

fn content_blocks(parts: &[Part]) -> Vec<Value> {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text } if !text.is_empty() => Some(json!({ "type": "text", "text": text })),
            Part::Image { media_type, data } => Some(json!({ "type": "image", "source": { "type": "base64", "media_type": media_type, "data": data } })),
            _ => None,
        })
        .collect()
}

fn to_messages(messages: &[Message], model_ref: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        let (role, content) = match m.role {
            Role::Assistant => {
                let blocks: Vec<Value> = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text { text } if !text.is_empty() => Some(json!({ "type": "text", "text": text })),
                        Part::ToolCall { id, name, input, .. } => Some(json!({ "type": "tool_use", "id": id, "name": name, "input": if input.is_object() { input.clone() } else { json!({ "_arguments": input }) } })),
                        // Reasoning goes back only to the model that wrote it.
                        Part::Opaque { provider, model, payload } if provider == "anthropic" && model == model_ref => Some(payload.clone()),
                        _ => None,
                    })
                    .collect();
                ("assistant", blocks)
            }
            Role::User | Role::Tool => {
                // All tool results first, in one message; then text and images.
                let mut blocks: Vec<Value> = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolResult { call_id, content, is_error } => {
                            let mut inner = content_blocks(content);
                            if inner.is_empty() {
                                inner.push(json!({ "type": "text", "text": "(no output)" }));
                            }
                            Some(json!({ "type": "tool_result", "tool_use_id": call_id, "content": inner, "is_error": is_error }))
                        }
                        _ => None,
                    })
                    .collect();
                blocks.extend(content_blocks(&m.parts));
                ("user", blocks)
            }
        };
        if content.is_empty() {
            continue;
        }
        // Consecutive turns of one role are merged, so roles alternate.
        match out.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(arr) = last["content"].as_array_mut() {
                    arr.extend(content);
                }
            }
            _ => out.push(json!({ "role": role, "content": content })),
        }
    }
    out
}

/// Messages response → StepResult. Pure; public for tests.
pub fn from_response(v: &Value, requested: &str) -> StepResult {
    let served = v["model"]
        .as_str()
        .map(|m| format!("anthropic:{m}"))
        .unwrap_or_else(|| requested.to_string());
    let mut parts = Vec::new();
    for b in v["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        match b["type"].as_str().unwrap_or("") {
            "text" => {
                if let Some(t) = b["text"].as_str().filter(|t| !t.is_empty()) {
                    parts.push(Part::text(t));
                }
            }
            "tool_use" => parts.push(Part::ToolCall {
                id: b["id"].as_str().unwrap_or_default().into(),
                name: b["name"].as_str().unwrap_or_default().into(),
                input: b["input"].clone(),
                raw: None,
            }),
            "thinking" | "redacted_thinking" => parts.push(Part::Opaque {
                provider: "anthropic".into(),
                model: requested.into(),
                payload: b.clone(),
            }),
            _ => {}
        }
    }
    let called = parts.iter().any(|p| matches!(p, Part::ToolCall { .. }));
    let stop = match v["stop_reason"].as_str().unwrap_or("") {
        "refusal" => Stop::Refusal,
        _ if called => Stop::ToolUse,
        "max_tokens" => Stop::MaxTokens,
        _ => Stop::EndTurn,
    };
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    StepResult {
        message: Message {
            role: Role::Assistant,
            parts,
        },
        stop,
        usage: Usage {
            input_tokens: n("input_tokens"),
            output_tokens: n("output_tokens"),
            cache_read_tokens: n("cache_read_input_tokens"),
            cache_write_tokens: n("cache_creation_input_tokens"),
            cost_usd: None,
        },
        model: served,
    }
}

pub fn classify_error(status: u16, body: &str) -> ModelError {
    let low = body.to_lowercase();
    let short: String = body.chars().take(400).collect();
    if status == 0 || matches!(status, 408 | 409 | 429) || status >= 500 {
        return ModelError::Transient(format!("HTTP {status}: {short}"));
    }
    if status == 413 || low.contains("prompt is too long") || low.contains("context window") {
        return ModelError::ContextOverflow(short);
    }
    if status == 400 {
        if low.contains("signature") && low.contains("thinking") {
            return ModelError::Unsupported {
                feature: "thinking_replay".into(),
                message: short,
            };
        }
        for (needle, feature) in [
            ("tool_choice", "tool_choice"),
            ("temperature", "temperature"),
            ("effort", "effort"),
            ("strict", "strict_tools"),
        ] {
            if low.contains(needle) {
                return ModelError::Unsupported {
                    feature: feature.into(),
                    message: short,
                };
            }
        }
    }
    ModelError::Fatal(format!("HTTP {status}: {short}"))
}

impl ModelAdapter for Anthropic {
    fn provider(&self) -> &str {
        "anthropic"
    }

    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError> {
        let mut fallbacks = self.fallbacks;
        loop {
            match self.post(&self.body(req, fallbacks), fallbacks) {
                Ok(v) => return Ok(from_response(&v, &req.model)),
                // An endpoint or account without server-side fallbacks: go on without them.
                Err((400, body)) if fallbacks && body.to_lowercase().contains("fallback") => {
                    fallbacks = false
                }
                Err((status, body)) => return Err(classify_error(status, &body)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SystemBlock, ToolSpec};

    fn adapter() -> Anthropic {
        Anthropic::new(
            "claude-haiku-5-5",
            "https://example.invalid",
            ("x-api-key".into(), "k".into()),
            None,
            false,
        )
    }

    #[test]
    fn body_caches_the_prefix_and_the_conversation() {
        let req = StepRequest {
            model: "anthropic:claude-haiku-5-5".into(),
            system: vec![SystemBlock {
                text: "rules".into(),
                cache: true,
            }],
            messages: vec![
                Message::user("task"),
                Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::Opaque {
                            provider: "anthropic".into(),
                            model: "anthropic:claude-haiku-5-5".into(),
                            payload: json!({"type": "thinking", "thinking": "", "signature": "s"}),
                        },
                        Part::Opaque {
                            provider: "anthropic".into(),
                            model: "anthropic:other".into(),
                            payload: json!({"type": "thinking"}),
                        },
                        Part::ToolCall {
                            id: "t1".into(),
                            name: "view".into(),
                            input: json!({"path": "a"}),
                            raw: None,
                        },
                    ],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![
                        Part::ToolResult {
                            call_id: "t1".into(),
                            content: vec![Part::text("x")],
                            is_error: false,
                        },
                        Part::text("note"),
                    ],
                },
                Message::user("go on"),
            ],
            tools: vec![ToolSpec {
                name: "view".into(),
                description: "d".into(),
                input_schema: json!({"type": "object"}),
            }],
            tool_choice: ToolChoice::Required,
            max_output_tokens: 100,
            temperature: None,
            seed: None,
            effort: Some("low".into()),
            cache_history: true,
            parallel_tool_calls: true,
            strict_tools: false,
        };
        let b = adapter().body(&req, true);
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["tool_choice"], json!({"type": "any"}));
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["fallbacks"], "default");
        assert!(b.get("temperature").is_none());
        let msgs = b["messages"].as_array().unwrap();
        // user, assistant, user (tool result + note + the next user turn merged)
        assert_eq!(msgs.len(), 3);
        assert_eq!(
            msgs[1]["content"].as_array().unwrap().len(),
            2,
            "only this model's reasoning is replayed"
        );
        let last = msgs[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["type"], "tool_result");
        assert_eq!(last.last().unwrap()["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn parses_blocks_usage_and_fallback_model() {
        let r = from_response(
            &json!({"model": "claude-opus-4-8", "stop_reason": "tool_use", "content": [
                {"type": "thinking", "thinking": "", "signature": "sig"}, {"type": "text", "text": "ok"},
                {"type": "tool_use", "id": "t", "name": "view", "input": {"path": "a"}}],
                "usage": {"input_tokens": 5, "output_tokens": 7, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 20}}),
            "anthropic:claude-opus-5-5",
        );
        assert_eq!(r.stop, Stop::ToolUse);
        assert_eq!(r.model, "anthropic:claude-opus-4-8");
        assert_eq!(r.usage.prompt_tokens(), 125);
        assert!(matches!(r.message.parts[0], Part::Opaque { .. }));
        assert_eq!(
            from_response(&json!({"stop_reason": "refusal", "content": []}), "m").stop,
            Stop::Refusal
        );
    }

    #[test]
    fn errors_are_classified() {
        assert!(matches!(
            classify_error(400, "prompt is too long: 250000 tokens"),
            ModelError::ContextOverflow(_)
        ));
        assert!(
            matches!(classify_error(400, "Invalid `signature` in `thinking` block. The block is bound to a different conversation."), ModelError::Unsupported { feature, .. } if feature == "thinking_replay")
        );
        assert!(
            matches!(classify_error(400, "tool_choice: type \"tool\" and \"any\" are not supported for this model."), ModelError::Unsupported { feature, .. } if feature == "tool_choice")
        );
        assert!(matches!(
            classify_error(529, "overloaded"),
            ModelError::Transient(_)
        ));
        assert!(matches!(classify_error(401, "x"), ModelError::Fatal(_)));
    }
}
