//! The HTTP adapters against a local server: what goes on the wire, and how errors come back.

use hk_kernel::adapters::anthropic::Anthropic;
use hk_kernel::adapters::openai_compat::OpenAiCompat;
use hk_kernel::model::SystemBlock;
use hk_kernel::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

/// Serve the given (status, body) responses in order; return the base URL and a channel of
/// the requests received as (path, headers, JSON body).
fn serve(responses: Vec<(u16, Value)>) -> (String, mpsc::Receiver<(String, String, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body) in responses {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_string();
            let mut headers = String::new();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                headers.push_str(&line.to_lowercase());
            }
            let mut buf = vec![0u8; length];
            reader.read_exact(&mut buf).unwrap();
            let _ = tx.send((
                path,
                headers,
                serde_json::from_slice(&buf).unwrap_or(Value::Null),
            ));
            let text = body.to_string();
            let mut stream = stream;
            let _ = write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
        }
    });
    (url, rx)
}

fn request(model: &str) -> StepRequest {
    StepRequest {
        model: model.into(),
        system: vec![SystemBlock {
            text: "You are careful.".into(),
            cache: true,
        }],
        messages: vec![Message::user("What is in a.py?")],
        tools: vec![ToolSpec {
            name: "fs_view".into(),
            description: "Show a file.".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        }],
        tool_choice: ToolChoice::Required,
        max_output_tokens: 512,
        temperature: Some(0.0),
        seed: Some(42),
        effort: None,
        cache_history: true,
        parallel_tool_calls: false,
        strict_tools: false,
    }
}

#[test]
fn openai_compatible_round_trip_and_errors() {
    let ok = json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "fs_view", "arguments": "{\"path\": \"a.py\"}"}}]}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 9, "prompt_tokens_details": {"cached_tokens": 100}}});
    let (url, rx) = serve(vec![
        (200, ok),
        (
            400,
            json!({"error": {"message": "This model's maximum context length is 4096 tokens."}}),
        ),
        (
            400,
            json!({"error": {"message": "\"auto\" tool choice requires --enable-auto-tool-choice; tool_choice=required unsupported"}}),
        ),
        (503, json!({"error": "loading"})),
    ]);
    let a = OpenAiCompat::new(
        "vllm",
        "Qwen/Qwen3-Coder",
        &format!("{url}/v1"),
        Some("secret".into()),
        false,
    );
    let req = request("openai-compatible:vllm/Qwen/Qwen3-Coder");

    let r = a.step(&req).unwrap();
    assert_eq!(r.stop, Stop::ToolUse);
    assert_eq!(r.message.tool_calls()[0].2, &json!({"path": "a.py"}));
    assert_eq!(
        (
            r.usage.input_tokens,
            r.usage.cache_read_tokens,
            r.usage.output_tokens
        ),
        (20, 100, 9)
    );
    let (path, headers, body) = rx.recv().unwrap();
    assert_eq!(path, "/v1/chat/completions");
    assert!(headers.contains("authorization: bearer secret"));
    assert_eq!(body["model"], "Qwen/Qwen3-Coder");
    assert_eq!(body["temperature"], json!(0.0));
    assert_eq!(body["seed"], json!(42));
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(body["parallel_tool_calls"], json!(false));
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "You are careful."})
    );

    assert!(matches!(a.step(&req), Err(ModelError::ContextOverflow(_))));
    assert!(
        matches!(a.step(&req), Err(ModelError::Unsupported { feature, .. }) if feature == "tool_choice")
    );
    assert!(matches!(a.step(&req), Err(ModelError::Transient(_))));
    // Nothing listening any more: a transport failure is worth a retry, not fatal.
    assert!(matches!(a.step(&req), Err(ModelError::Transient(_))));
}

#[test]
fn anthropic_round_trip_caches_and_drops_fallbacks_when_refused() {
    let ok = json!({"id": "msg_1", "model": "claude-haiku-5-5", "stop_reason": "tool_use",
        "content": [{"type": "thinking", "thinking": "", "signature": "sig"}, {"type": "tool_use", "id": "toolu_1", "name": "fs_view", "input": {"path": "a.py"}}],
        "usage": {"input_tokens": 12, "output_tokens": 30, "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 50}});
    let (url, rx) = serve(vec![
        (
            400,
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "fallbacks: Extra inputs are not permitted"}}),
        ),
        (200, ok),
        (
            529,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ),
    ]);
    let a = Anthropic::new(
        "claude-haiku-5-5",
        &url,
        ("x-api-key".into(), "k".into()),
        None,
        true,
    );
    let mut req = request("anthropic:claude-haiku-5-5");
    req.temperature = None;
    req.seed = None;

    let r = a.step(&req).unwrap();
    assert_eq!(r.stop, Stop::ToolUse);
    assert_eq!(r.usage.prompt_tokens(), 2062);
    assert!(
        matches!(&r.message.parts[0], Part::Opaque { provider, .. } if provider == "anthropic"),
        "reasoning is kept for replay"
    );
    let (path, headers, first) = rx.recv().unwrap();
    assert_eq!(path, "/v1/messages");
    assert!(
        headers.contains("x-api-key: k")
            && headers.contains("anthropic-version:")
            && headers.contains("anthropic-beta: server-side-fallback")
    );
    assert_eq!(first["fallbacks"], "default");
    let (_, headers, second) = rx.recv().unwrap();
    assert!(
        second.get("fallbacks").is_none() && !headers.contains("anthropic-beta"),
        "retried without the feature the endpoint refused"
    );
    assert_eq!(second["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(
        second["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        second["tool_choice"],
        json!({"type": "any", "disable_parallel_tool_use": true})
    );
    assert!(second.get("temperature").is_none());

    assert!(matches!(a.step(&req), Err(ModelError::Transient(_))));
}
