//! OpenAI-compatible Chat Completions: vLLM, Ollama, LM Studio, OpenRouter, Groq, Together,
//! DeepSeek, a vLLM server on Modal, the Kaggle model proxy, or any base URL from the environment.
//!
//! What this adapter sends that decides how a small model behaves: the sampling temperature
//! and seed, `tool_choice` (so a finish can be forced), `parallel_tool_calls`, and `strict`
//! tool schemas where the endpoint constrains decoding. A 400 that names one of those is
//! reported as [`ModelError::Unsupported`], and the kernel retries without the feature.

use crate::message::{Message, Part, Role};
use crate::model::{ModelAdapter, ModelError, StepRequest, StepResult, Stop, ToolChoice, Usage};
use crate::tool::repair_json;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub struct Endpoint {
    pub name: &'static str,
    /// Base URL including the version path, or empty when it comes from `url_env`.
    pub base_url: &'static str,
    pub url_env: Option<&'static str>,
    /// Appended to the `url_env` value when it is not already there.
    pub url_suffix: &'static str,
    pub key_env: Option<&'static str>,
    /// Send captured `reasoning_content` back on later turns (DeepSeek requires it inside a tool loop).
    pub echo_reasoning: bool,
}

pub const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        name: "vllm",
        base_url: "http://localhost:8000/v1",
        url_env: Some("VLLM_BASE_URL"),
        url_suffix: "",
        key_env: Some("VLLM_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "ollama",
        base_url: "http://localhost:11434/v1",
        url_env: Some("OLLAMA_BASE_URL"),
        url_suffix: "",
        key_env: None,
        echo_reasoning: false,
    },
    Endpoint {
        name: "lmstudio",
        base_url: "http://localhost:1234/v1",
        url_env: None,
        url_suffix: "",
        key_env: None,
        echo_reasoning: false,
    },
    Endpoint {
        name: "openrouter",
        base_url: "https://openrouter.ai/api/v1",
        url_env: None,
        url_suffix: "",
        key_env: Some("OPENROUTER_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "groq",
        base_url: "https://api.groq.com/openai/v1",
        url_env: None,
        url_suffix: "",
        key_env: Some("GROQ_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "together",
        base_url: "https://api.together.xyz/v1",
        url_env: None,
        url_suffix: "",
        key_env: Some("TOGETHER_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "deepseek",
        base_url: "https://api.deepseek.com",
        url_env: None,
        url_suffix: "",
        key_env: Some("DEEPSEEK_API_KEY"),
        echo_reasoning: true,
    },
    Endpoint {
        name: "modal",
        base_url: "",
        url_env: Some("MODAL_LLM_URL"),
        url_suffix: "/v1",
        key_env: Some("MODAL_LLM_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "kaggle",
        base_url: "",
        url_env: Some("MODEL_PROXY_URL"),
        url_suffix: "/openapi",
        key_env: Some("MODEL_PROXY_API_KEY"),
        echo_reasoning: false,
    },
    Endpoint {
        name: "env",
        base_url: "",
        url_env: Some("HK_OPENAI_BASE_URL"),
        url_suffix: "",
        key_env: Some("HK_OPENAI_API_KEY"),
        echo_reasoning: false,
    },
];

pub struct OpenAiCompat {
    endpoint: String,
    model: String,
    base_url: String,
    api_key: Option<String>,
    echo_reasoning: bool,
    agent: ureq::Agent,
}

impl OpenAiCompat {
    /// `<endpoint>/<model>`; the model id may itself contain `/` and `:`.
    pub fn from_ref(rest: &str) -> Result<OpenAiCompat, String> {
        let (name, model) = rest
            .split_once('/')
            .filter(|(a, b)| !a.is_empty() && !b.is_empty())
            .ok_or_else(|| {
                format!("expected openai-compatible:<endpoint>/<model>, got \"{rest}\"")
            })?;
        let ep = ENDPOINTS.iter().find(|e| e.name == name).ok_or_else(|| {
            format!(
                "unknown endpoint \"{name}\" (known: {})",
                ENDPOINTS
                    .iter()
                    .map(|e| e.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let from_env = ep
            .url_env
            .and_then(|v| std::env::var(v).ok())
            .filter(|v| !v.trim().is_empty());
        let base_url = match from_env {
            Some(u) => {
                let u = u.trim().trim_end_matches('/').to_string();
                if ep.url_suffix.is_empty() || u.ends_with(ep.url_suffix) {
                    u
                } else {
                    format!("{u}{}", ep.url_suffix)
                }
            }
            None if !ep.base_url.is_empty() => ep.base_url.to_string(),
            None => {
                return Err(format!(
                    "endpoint \"{name}\" needs {} to be set",
                    ep.url_env.unwrap_or("its URL")
                ))
            }
        };
        let api_key = ep
            .key_env
            .and_then(|v| std::env::var(v).ok())
            .filter(|v| !v.is_empty());
        // A hosted endpoint without its key would fail on the first call: fail now, with the name of the variable.
        let local = base_url.contains("localhost") || base_url.contains("127.0.0.1");
        if api_key.is_none() && !local {
            if let Some(var) = ep.key_env {
                return Err(format!("endpoint \"{name}\" needs {var} to be set"));
            }
        }
        Ok(OpenAiCompat::new(
            name,
            model,
            &base_url,
            api_key,
            ep.echo_reasoning,
        ))
    }

    pub fn new(
        endpoint: &str,
        model: &str,
        base_url: &str,
        api_key: Option<String>,
        echo_reasoning: bool,
    ) -> OpenAiCompat {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(30))
            .timeout(Duration::from_secs(900))
            .build();
        OpenAiCompat {
            endpoint: endpoint.into(),
            model: model.into(),
            base_url: base_url.trim_end_matches('/').into(),
            api_key,
            echo_reasoning,
            agent,
        }
    }

    /// The request body. Pure; public for tests.
    pub fn body(&self, req: &StepRequest) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert(
            "messages".into(),
            Value::Array(to_chat_messages(req, self.echo_reasoning)),
        );
        body.insert("max_tokens".into(), json!(req.max_output_tokens));
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(s) = req.seed {
            body.insert("seed".into(), json!(s));
        }
        if let Some(e) = &req.effort {
            body.insert("reasoning_effort".into(), json!(e));
        }
        if !req.tools.is_empty() && req.tool_choice != ToolChoice::None {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    let mut f = json!({ "name": t.name, "description": t.description, "parameters": t.input_schema });
                    if req.strict_tools {
                        f["strict"] = json!(true);
                    }
                    json!({ "type": "function", "function": f })
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
            match &req.tool_choice {
                ToolChoice::Required => {
                    body.insert("tool_choice".into(), json!("required"));
                }
                ToolChoice::Tool(name) => {
                    body.insert(
                        "tool_choice".into(),
                        json!({ "type": "function", "function": { "name": name } }),
                    );
                }
                _ => {}
            }
            if !req.parallel_tool_calls {
                body.insert("parallel_tool_calls".into(), json!(false));
            }
        }
        Value::Object(body)
    }
}

fn to_chat_messages(req: &StepRequest, echo_reasoning: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let system: String = req
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system.is_empty() {
        out.push(json!({ "role": "system", "content": system }));
    }
    for m in &req.messages {
        match m.role {
            Role::Assistant => {
                let text = m.text();
                let calls: Vec<Value> = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolCall { id, name, input, raw } => {
                            let args = raw.clone().unwrap_or_else(|| if input.is_string() { input.as_str().unwrap_or_default().to_string() } else { input.to_string() });
                            Some(json!({ "id": id, "type": "function", "function": { "name": name, "arguments": args } }))
                        }
                        _ => None,
                    })
                    .collect();
                if text.is_empty() && calls.is_empty() {
                    continue;
                }
                let mut msg = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) } });
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                if echo_reasoning {
                    for p in &m.parts {
                        if let Part::Opaque {
                            provider, payload, ..
                        } = p
                        {
                            if provider == "openai-compatible" {
                                if let Some(r) = payload.get("reasoning_content") {
                                    msg["reasoning_content"] = r.clone();
                                }
                            }
                        }
                    }
                }
                out.push(msg);
            }
            Role::User | Role::Tool => {
                // Tool results first, in call order; then any text or image as a user message.
                let mut rest: Vec<Value> = Vec::new();
                let mut has_image = false;
                for p in &m.parts {
                    match p {
                        Part::ToolResult {
                            call_id, content, ..
                        } => {
                            let mut text = String::new();
                            for c in content {
                                match c {
                                    Part::Text { text: t } => text.push_str(t),
                                    Part::Image { media_type, data } => {
                                        text.push_str("[image attached below]");
                                        rest.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{media_type};base64,{data}") } }));
                                        has_image = true;
                                    }
                                    _ => {}
                                }
                            }
                            out.push(
                                json!({ "role": "tool", "tool_call_id": call_id, "content": text }),
                            );
                        }
                        Part::Text { text } => rest.push(json!({ "type": "text", "text": text })),
                        Part::Image { media_type, data } => {
                            rest.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{media_type};base64,{data}") } }));
                            has_image = true;
                        }
                        _ => {}
                    }
                }
                if rest.is_empty() {
                    continue;
                }
                if has_image {
                    out.push(json!({ "role": "user", "content": rest }));
                } else {
                    let text: String = rest.iter().filter_map(|r| r["text"].as_str()).collect();
                    if !text.trim().is_empty() {
                        out.push(
                            json!({ "role": "user", "content": text.trim_start_matches('\n') }),
                        );
                    }
                }
            }
        }
    }
    out
}

/// Chat completion → StepResult. Pure; public for tests.
pub fn from_chat_response(c: &Value, model_ref: &str) -> Result<StepResult, ModelError> {
    let choice = c["choices"]
        .get(0)
        .ok_or_else(|| ModelError::Transient("the response has no choices".into()))?;
    let msg = &choice["message"];
    let usage = usage_of(&c["usage"]);
    let finish = choice["finish_reason"].as_str().unwrap_or("");
    let assistant = |parts: Vec<Part>| Message {
        role: Role::Assistant,
        parts,
    };
    if finish == "content_filter" || msg["refusal"].as_str().is_some_and(|r| !r.is_empty()) {
        return Ok(StepResult {
            message: assistant(Vec::new()),
            stop: Stop::Refusal,
            usage,
            model: model_ref.into(),
        });
    }
    let mut parts = Vec::new();
    if let Some(r) = msg
        .get("reasoning_content")
        .filter(|r| r.as_str().is_some_and(|s| !s.is_empty()))
    {
        parts.push(Part::Opaque {
            provider: "openai-compatible".into(),
            model: model_ref.into(),
            payload: json!({ "reasoning_content": r }),
        });
    }
    if let Some(t) = msg["content"].as_str().filter(|t| !t.is_empty()) {
        parts.push(Part::text(t));
    }
    let mut called = false;
    for (i, tc) in msg["tool_calls"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let raw = tc["function"]["arguments"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| tc["function"]["arguments"].to_string());
        let (input, keep_raw) = match serde_json::from_str::<Value>(&raw) {
            Ok(v) => (v, None),
            Err(_) if raw.trim().is_empty() => (json!({}), None),
            // Arguments the endpoint could not make valid JSON: repair them when the intent is clear,
            // else pass the text on (the kernel tells the model what was wrong).
            Err(_) => match repair_json(&raw) {
                Some(v) => (v, None),
                None => (Value::String(raw.clone()), Some(raw.clone())),
            },
        };
        let id = tc["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("call_{i}"));
        parts.push(Part::ToolCall {
            id,
            name: tc["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            input,
            raw: keep_raw,
        });
        called = true;
    }
    let stop = if called {
        Stop::ToolUse
    } else if finish == "length" {
        Stop::MaxTokens
    } else {
        Stop::EndTurn
    };
    Ok(StepResult {
        message: assistant(parts),
        stop,
        usage,
        model: model_ref.into(),
    })
}

fn usage_of(u: &Value) -> Usage {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let cached =
        n(&u["prompt_tokens_details"]["cached_tokens"]).max(n(&u["prompt_cache_hit_tokens"]));
    // Gateways that bill per call report it (the Kaggle model proxy: nanodollars per direction).
    let nanos: f64 = u["cost"]
        .as_object()
        .map(|c| {
            c.iter()
                .filter(|(k, _)| k.ends_with("nanodollars"))
                .filter_map(|(_, v)| v.as_f64())
                .sum()
        })
        .unwrap_or(0.0);
    Usage {
        input_tokens: n(&u["prompt_tokens"]).saturating_sub(cached),
        output_tokens: n(&u["completion_tokens"]),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        cost_usd: if nanos > 0.0 { Some(nanos / 1e9) } else { None },
    }
}

/// Classify an HTTP error from a Chat Completions endpoint.
pub fn classify_error(status: u16, body: &str) -> ModelError {
    let low = body.to_lowercase();
    let short: String = body.chars().take(400).collect();
    if matches!(status, 408 | 409 | 425 | 429) || status >= 500 {
        return ModelError::Transient(format!("HTTP {status}: {short}"));
    }
    if status == 400 || status == 413 || status == 422 {
        let overflow = [
            "context length",
            "context_length",
            "maximum context",
            "context window",
            "too many tokens",
            "prompt is too long",
            "reduce the length",
            "input is too long",
        ];
        if overflow.iter().any(|k| low.contains(k)) {
            return ModelError::ContextOverflow(short);
        }
        for (needle, feature) in [
            ("tool_choice", "tool_choice"),
            ("parallel_tool_calls", "parallel_tool_calls"),
            ("\"strict\"", "strict_tools"),
            ("strict", "strict_tools"),
            ("reasoning_effort", "effort"),
            ("temperature", "temperature"),
            ("seed", "seed"),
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

impl ModelAdapter for OpenAiCompat {
    fn provider(&self) -> &str {
        "openai-compatible"
    }

    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut call = self
            .agent
            .post(&url)
            .set("content-type", "application/json");
        if let Some(k) = &self.api_key {
            call = call.set("authorization", &format!("Bearer {k}"));
        }
        let body = self.body(req).to_string();
        match call.send_string(&body) {
            Ok(resp) => {
                let text = resp.into_string().map_err(|e| {
                    ModelError::Transient(format!("reading the response failed: {e}"))
                })?;
                let v: Value = serde_json::from_str(&text).map_err(|e| {
                    ModelError::Transient(format!(
                        "the response was not JSON ({e}): {}",
                        text.chars().take(200).collect::<String>()
                    ))
                })?;
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    return Err(classify_error(
                        err["code"].as_u64().unwrap_or(400) as u16,
                        &err.to_string(),
                    ));
                }
                from_chat_response(&v, &req.model)
            }
            Err(ureq::Error::Status(code, resp)) => Err(classify_error(
                code,
                &resp.into_string().unwrap_or_default(),
            )),
            Err(ureq::Error::Transport(t)) => Err(ModelError::Transient(format!(
                "{} ({}): {t}",
                self.endpoint, url
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SystemBlock, ToolSpec};

    fn request() -> StepRequest {
        StepRequest {
            model: "openai-compatible:vllm/qwen".into(),
            system: vec![SystemBlock {
                text: "sys".into(),
                cache: true,
            }],
            messages: vec![
                Message::user("task"),
                Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::text("looking"),
                        Part::ToolCall {
                            id: "c1".into(),
                            name: "view".into(),
                            input: json!({"path": "a.py"}),
                            raw: None,
                        },
                    ],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![
                        Part::ToolResult {
                            call_id: "c1".into(),
                            content: vec![Part::text("x = 1")],
                            is_error: false,
                        },
                        Part::text("\n[harness] 3 steps left."),
                    ],
                },
            ],
            tools: vec![ToolSpec {
                name: "view".into(),
                description: "d".into(),
                input_schema: json!({"type": "object"}),
            }],
            tool_choice: ToolChoice::Tool("view".into()),
            max_output_tokens: 1000,
            temperature: Some(0.2),
            seed: Some(7),
            effort: None,
            cache_history: false,
            parallel_tool_calls: false,
            strict_tools: true,
        }
    }

    #[test]
    fn body_carries_sampling_and_tool_choice() {
        let a = OpenAiCompat::new("vllm", "qwen", "http://x/v1/", None, false);
        let b = a.body(&request());
        assert_eq!(b["temperature"], json!(0.2));
        assert_eq!(b["seed"], json!(7));
        assert_eq!(b["tool_choice"]["function"]["name"], "view");
        assert_eq!(b["parallel_tool_calls"], json!(false));
        assert_eq!(b["tools"][0]["function"]["strict"], json!(true));
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(
            msgs.iter()
                .map(|m| m["role"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["system", "user", "assistant", "tool", "user"]
        );
        assert_eq!(
            msgs[2]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a.py\"}"
        );
        assert_eq!(msgs[4]["content"], "[harness] 3 steps left.");
    }

    #[test]
    fn parses_calls_and_repairs_arguments() {
        let r = from_chat_response(
            &json!({"choices": [{"finish_reason": "tool_calls", "message": {"content": null, "tool_calls": [
                {"id": "a", "function": {"name": "view", "arguments": "{\"path\": \"a.py\",}"}},
                {"id": "", "function": {"name": "view", "arguments": "not json at all"}}
            ]}}], "usage": {"prompt_tokens": 1000, "completion_tokens": 10, "prompt_tokens_details": {"cached_tokens": 900}}}),
            "m",
        )
        .unwrap();
        assert_eq!(r.stop, Stop::ToolUse);
        assert_eq!(r.usage.input_tokens, 100);
        assert_eq!(r.usage.cache_read_tokens, 900);
        let calls = r.message.tool_calls();
        assert_eq!(calls[0].2, &json!({"path": "a.py"}));
        assert_eq!(calls[1].0, "call_1");
        assert!(calls[1].2.is_string());
    }

    #[test]
    fn errors_are_classified() {
        assert!(matches!(
            classify_error(400, "This model's maximum context length is 32768 tokens"),
            ModelError::ContextOverflow(_)
        ));
        assert!(
            matches!(classify_error(400, "tool_choice=required is not supported"), ModelError::Unsupported { feature, .. } if feature == "tool_choice")
        );
        assert!(matches!(
            classify_error(429, "slow down"),
            ModelError::Transient(_)
        ));
        assert!(matches!(classify_error(503, ""), ModelError::Transient(_)));
        assert!(matches!(
            classify_error(401, "bad key"),
            ModelError::Fatal(_)
        ));
    }
}
