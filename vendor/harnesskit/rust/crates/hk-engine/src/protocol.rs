//! JSON-RPC 2.0 over newline-delimited JSON on stdio.
//!
//! One message per line, UTF-8, in both directions. Requests carry an `id` and get exactly one
//! response; notifications (no `id`) get none. Batches (arrays) are answered with an array of the
//! responses to their requests. Lines longer than [`MAX_LINE`] are rejected without being
//! buffered whole.

use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

/// Longest accepted message, in bytes.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// JSON-RPC error codes used by the daemon.
pub mod code {
    /// Invalid JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// Not a valid request object.
    pub const INVALID_REQUEST: i64 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Bad parameters.
    pub const INVALID_PARAMS: i64 = -32602;
    /// A bug in the daemon (a panic was caught).
    pub const INTERNAL_ERROR: i64 = -32603;
    /// An engine failed (I/O, store, grammar).
    pub const ENGINE_ERROR: i64 = -32001;
    /// A method was called before `initialize`.
    pub const NOT_INITIALIZED: i64 = -32002;
    /// A unit id is not in the index.
    pub const UNKNOWN_UNIT: i64 = -32004;
    /// A memory item id is unknown.
    pub const UNKNOWN_ITEM: i64 = -32005;
    /// An evidence passage, document or collection is unknown.
    pub const UNKNOWN_PASSAGE: i64 = -32006;
    /// A requirement-register operation broke the register's rules.
    pub const REGISTER_RULE: i64 = -32007;
}

/// An error to send back to the client.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// JSON-RPC error code.
    pub code: i64,
    /// Human-readable message.
    pub message: String,
}

impl RpcError {
    /// Shorthand constructor.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
        }
    }

    /// Bad parameters.
    pub fn params(message: impl Into<String>) -> Self {
        RpcError::new(code::INVALID_PARAMS, message)
    }
}

/// A request or notification after validation.
#[derive(Debug)]
pub struct Incoming {
    /// None for notifications.
    pub id: Option<Value>,
    /// Method name.
    pub method: String,
    /// Parameters (null when absent).
    pub params: Value,
}

/// Turn one JSON value into a request, or the error response it deserves.
pub fn parse_message(v: Value) -> Result<Incoming, Value> {
    let Value::Object(mut m) = v else {
        return Err(error_response(
            Value::Null,
            &RpcError::new(code::INVALID_REQUEST, "a request must be a JSON object"),
        ));
    };
    let id = m.remove("id");
    if let Some(id) = &id {
        if !(id.is_string() || id.is_number() || id.is_null()) {
            return Err(error_response(
                Value::Null,
                &RpcError::new(
                    code::INVALID_REQUEST,
                    "id must be a string, a number or null",
                ),
            ));
        }
    }
    let rid = id.clone().unwrap_or(Value::Null);
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(error_response(
            rid,
            &RpcError::new(code::INVALID_REQUEST, "jsonrpc must be \"2.0\""),
        ));
    }
    let Some(Value::String(method)) = m.remove("method") else {
        return Err(error_response(
            rid,
            &RpcError::new(code::INVALID_REQUEST, "method must be a string"),
        ));
    };
    let params = m.remove("params").unwrap_or(Value::Null);
    if !(params.is_object() || params.is_array() || params.is_null()) {
        return Err(error_response(
            rid,
            &RpcError::new(
                code::INVALID_REQUEST,
                "params must be an object or an array",
            ),
        ));
    }
    Ok(Incoming { id, method, params })
}

/// A success response.
pub fn result_response(id: Value, result: impl Serialize) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An error response.
pub fn error_response(id: Value, e: &RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": e.code, "message": e.message } })
}

/// What the read loop got from one line.
pub enum Line {
    /// A complete line (without the newline).
    Text(String),
    /// The line exceeded [`MAX_LINE`]; it was skipped.
    TooLong,
    /// End of input.
    Eof,
}

/// Read one line, enforcing [`MAX_LINE`] without buffering an oversized line.
pub fn read_line(r: &mut impl BufRead) -> io::Result<Line> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            if buf.is_empty() && !too_long {
                return Ok(Line::Eof);
            }
            break;
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > MAX_LINE + 1 {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take);
        if done {
            break;
        }
    }
    if too_long {
        return Ok(Line::TooLong);
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    Ok(Line::Text(String::from_utf8_lossy(&buf).into_owned()))
}

/// Write one message and flush.
pub fn write_message(w: &mut impl Write, v: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *w, v)?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Run a JSON-RPC loop: read lines, hand each request to `handle`, write the responses.
/// `handle` returns the response (`None` for notifications) and whether to stop after writing
/// it (used by `shutdown`). End of input stops the loop.
pub fn serve(
    input: &mut impl BufRead,
    output: &mut impl Write,
    mut handle: impl FnMut(Incoming) -> (Option<Value>, bool),
) -> io::Result<()> {
    loop {
        let line = match read_line(input)? {
            Line::Eof => return Ok(()),
            Line::TooLong => {
                write_message(
                    output,
                    &error_response(
                        Value::Null,
                        &RpcError::new(
                            code::INVALID_REQUEST,
                            format!("message longer than {MAX_LINE} bytes"),
                        ),
                    ),
                )?;
                continue;
            }
            Line::Text(t) => t,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_message(
                    output,
                    &error_response(
                        Value::Null,
                        &RpcError::new(code::PARSE_ERROR, format!("invalid JSON: {e}")),
                    ),
                )?;
                continue;
            }
        };
        let mut stop = false;
        let reply = match value {
            Value::Array(items) if items.is_empty() => Some(error_response(
                Value::Null,
                &RpcError::new(code::INVALID_REQUEST, "empty batch"),
            )),
            Value::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    match parse_message(item) {
                        Ok(inc) => {
                            let (r, s) = handle(inc);
                            out.extend(r);
                            stop |= s;
                        }
                        Err(resp) => out.push(resp),
                    }
                }
                (!out.is_empty()).then_some(Value::Array(out))
            }
            v => match parse_message(v) {
                Ok(inc) => {
                    let (r, s) = handle(inc);
                    stop = s;
                    r
                }
                Err(resp) => Some(resp),
            },
        };
        if let Some(r) = reply {
            write_message(output, &r)?;
        }
        if stop {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_requests() {
        assert!(parse_message(json!({"jsonrpc": "2.0", "id": 1, "method": "x"})).is_ok());
        let n = parse_message(json!({"jsonrpc": "2.0", "method": "note"})).unwrap();
        assert!(n.id.is_none());
        for bad in [
            json!(5),
            json!({"id": 1, "method": "x"}),
            json!({"jsonrpc": "2.0", "id": 1}),
            json!({"jsonrpc": "2.0", "id": {}, "method": "x"}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "x", "params": 3}),
        ] {
            let e = parse_message(bad).unwrap_err();
            assert_eq!(e["error"]["code"], code::INVALID_REQUEST);
        }
    }

    #[test]
    fn serve_handles_lines_batches_garbage_and_stop() {
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"echo\",\"params\":{\"a\":1}}\n\nnot json\n[{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"echo\"},{\"jsonrpc\":\"2.0\",\"method\":\"note\"}]\n[]\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"stop\"}\n{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"echo\"}\n";
        let mut out = Vec::new();
        serve(&mut &input[..], &mut out, |m| {
            match (m.id, m.method.as_str()) {
                (None, _) => (None, false),
                (Some(id), "stop") => (Some(result_response(id, "bye")), true),
                (Some(id), _) => (Some(result_response(id, m.params)), false),
            }
        })
        .unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["result"]["a"], 1);
        assert_eq!(lines[1]["error"]["code"], code::PARSE_ERROR);
        assert_eq!(
            lines[2].as_array().unwrap().len(),
            1,
            "the notification in the batch gets no response"
        );
        assert_eq!(lines[3]["error"]["code"], code::INVALID_REQUEST);
        assert_eq!(lines[4]["result"], "bye");
    }

    #[test]
    fn oversized_lines_are_skipped() {
        let mut data = vec![b'x'; MAX_LINE + 10];
        data.push(b'\n');
        data.extend_from_slice(b"ok\n");
        let mut r = &data[..];
        assert!(matches!(read_line(&mut r).unwrap(), Line::TooLong));
        assert!(matches!(read_line(&mut r).unwrap(), Line::Text(t) if t == "ok"));
        assert!(matches!(read_line(&mut r).unwrap(), Line::Eof));
    }
}
