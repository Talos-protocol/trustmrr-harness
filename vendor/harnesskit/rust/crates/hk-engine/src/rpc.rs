//! The harness-facing JSON-RPC server (protocol `hk-engine/1`).
//!
//! Lifecycle: `initialize` (optional overrides) pins the workspace and returns the protocol, the
//! engine versions and the method list; then any `code.*`, `memory.*`, `context.pack` or `stats`
//! call; `shutdown` answers and ends the session. End of input also ends it. Calls before
//! `initialize` are rejected so a client never queries a workspace it did not configure.
//!
//! The engines open lazily on first use; `initialize` with `"warm": ["code", "memory"]` opens
//! them up front (useful to pay the indexing cost before the first question).

use crate::protocol::{code, error_response, result_response, serve, Incoming, RpcError};
use crate::service::{Service, Settings, METHODS, PROTOCOL};
use hk_context::ENGINE_VERSION;
use hk_memory::MEMORY_VERSION;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct InitParams {
    root: Option<PathBuf>,
    persist: Option<bool>,
    threads: Option<usize>,
    max_file_bytes: Option<u64>,
    refresh_interval_ms: Option<u64>,
    /// Engines to open now: "code", "memory".
    #[serde(default)]
    warm: Vec<String>,
    /// Client name and version, for logs.
    #[allow(dead_code)]
    client: Option<Value>,
}

struct Session {
    service: Service,
    initialized: bool,
}

/// Serve until `shutdown` or end of input.
pub fn run(
    settings: Settings,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> std::io::Result<()> {
    let mut s = Session {
        service: Service::new(settings),
        initialized: false,
    };
    serve(input, output, |m| handle(&mut s, m))
}

fn handle(s: &mut Session, m: Incoming) -> (Option<Value>, bool) {
    let Incoming { id, method, params } = m;
    let is_shutdown = method == "shutdown";
    let outcome = catch_unwind(AssertUnwindSafe(|| dispatch(s, &method, params)));
    let result = match outcome {
        Ok(r) => r,
        Err(panic) => {
            s.service.reset();
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            eprintln!("hk-engine: internal error in {method}: {msg}");
            Err(RpcError::new(
                code::INTERNAL_ERROR,
                format!("internal error in {method}: {msg}; the engines will be reopened on the next call"),
            ))
        }
    };
    let Some(id) = id else { return (None, false) };
    let reply = match result {
        Ok(v) => result_response(id, v),
        Err(e) => error_response(id, &e),
    };
    (Some(reply), is_shutdown)
}

fn dispatch(s: &mut Session, method: &str, params: Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => initialize(s, params),
        "shutdown" => Ok(Value::Null),
        _ if !METHODS.contains(&method) => Err(RpcError::new(
            code::METHOD_NOT_FOUND,
            format!("unknown method {method}"),
        )),
        _ if !s.initialized => Err(RpcError::new(
            code::NOT_INITIALIZED,
            "call initialize first",
        )),
        _ => s.service.call(method, params).unwrap_or_else(|| {
            Err(RpcError::new(
                code::METHOD_NOT_FOUND,
                format!("unknown method {method}"),
            ))
        }),
    }
}

fn initialize(s: &mut Session, params: Value) -> Result<Value, RpcError> {
    let p: InitParams = if params.is_null() {
        InitParams::default()
    } else {
        serde_json::from_value(params).map_err(|e| RpcError::params(e.to_string()))?
    };
    let service = &mut s.service;
    if s.initialized {
        if let Some(root) = &p.root {
            let same = root.canonicalize().ok() == service.settings.root.canonicalize().ok();
            if !same {
                return Err(RpcError::params(format!(
                    "already initialized for {}; start another engine process for {}",
                    service.settings.root.display(),
                    root.display()
                )));
            }
        }
    } else {
        let mut next = service.settings.clone();
        if let Some(r) = p.root {
            next.root = r;
        }
        if let Some(v) = p.persist {
            next.persist = v;
        }
        if let Some(t) = p.threads {
            if t == 0 || t > 256 {
                return Err(RpcError::params("threads must be between 1 and 256"));
            }
            next.threads = Some(t);
        }
        if let Some(b) = p.max_file_bytes {
            if b == 0 {
                return Err(RpcError::params("max_file_bytes must be positive"));
            }
            next.max_file_bytes = b;
        }
        if let Some(ms) = p.refresh_interval_ms {
            next.refresh_interval = Duration::from_millis(ms);
        }
        if !next.root.is_dir() {
            return Err(RpcError::params(format!(
                "{} is not a directory",
                next.root.display()
            )));
        }
        next.root = next
            .root
            .canonicalize()
            .map_err(|e| RpcError::params(format!("{}: {e}", next.root.display())))?;
        service.settings = next;
    }
    for w in &p.warm {
        match w.as_str() {
            "code" => {
                service.open_code()?;
            }
            "memory" => {
                service.open_memory()?;
            }
            other => return Err(RpcError::params(format!("warm: unknown engine {other}"))),
        }
    }
    s.initialized = true;
    Ok(json!({
        "protocol": PROTOCOL,
        "engine_version": ENGINE_VERSION,
        "memory_version": MEMORY_VERSION,
        "root": service.settings.root.display().to_string(),
        "persist": service.settings.persist,
        "methods": METHODS,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn settings(root: &std::path::Path) -> Settings {
        Settings {
            root: root.to_path_buf(),
            persist: false,
            threads: Some(2),
            max_file_bytes: 1 << 20,
            refresh_interval: Duration::ZERO,
        }
    }

    fn session(root: &std::path::Path, lines: &[Value]) -> Vec<Value> {
        let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let mut out = Vec::new();
        run(settings(root), &mut input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn req(id: u64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    #[test]
    fn full_session() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("pay.py"), "def refund(order):\n    return total(order)\n\ndef total(order):\n    return sum(order)\n").unwrap();
        let prov = json!({"run_id": "r1", "source": "agent", "evidence": ["test"]});
        let out = session(
            d.path(),
            &[
                req(1, "code.locate", json!({"query": "x"})),
                req(2, "initialize", json!({"client": {"name": "test"}})),
                req(3, "code.locate", json!({"query": "refund total"})),
                req(4, "code.symbol", json!({"name": "total"})),
                req(
                    5,
                    "code.expand",
                    json!({"id": "pay.py::total", "edges": ["calls"], "direction": "in"}),
                ),
                req(
                    6,
                    "code.slice",
                    json!({"id": "pay.py::refund", "form": "signature"}),
                ),
                req(
                    7,
                    "code.map",
                    json!({"query": "refund", "budget_tokens": 50}),
                ),
                req(8, "code.slice", json!({"id": "pay.py::nope"})),
                req(9, "code.locate", json!({"query": "x", "bogus": 1})),
                req(10, "nope", json!({})),
                req(
                    11,
                    "memory.remember",
                    json!({"draft": {"kind": "episode", "text": "Refund totals were doubled; fixed in total().", "anchors": [{"path": "pay.py", "unit": "pay.py::total"}], "provenance": prov}, "now": "2026-12-01T00:00:00Z"}),
                ),
                req(
                    12,
                    "memory.search",
                    json!({"query": "refund doubled", "now": "2026-12-02T00:00:00Z"}),
                ),
                req(
                    13,
                    "context.pack",
                    json!({"task": "refund total is wrong", "budget_tokens": 400, "now": "2026-12-02T00:00:00Z"}),
                ),
                req(14, "memory.get", json!({"ids": ["m-missing"]})),
                req(
                    15,
                    "code.units_at",
                    json!({"path": "pay.py", "ranges": [[4, 5]]}),
                ),
                req(16, "stats", Value::Null),
                req(17, "shutdown", Value::Null),
                req(18, "stats", Value::Null),
            ],
        );
        assert_eq!(out.len(), 17, "nothing is read after shutdown");
        assert_eq!(out[0]["error"]["code"], code::NOT_INITIALIZED);
        assert_eq!(out[1]["result"]["protocol"], PROTOCOL);
        assert!(out[1]["result"]["methods"].as_array().unwrap().len() > 10);
        assert_eq!(out[2]["result"]["units"][0]["id"], "pay.py::refund");
        assert_eq!(out[3]["result"]["units"][0]["id"], "pay.py::total");
        assert_eq!(out[4]["result"]["hits"][0]["unit"]["id"], "pay.py::refund");
        assert_eq!(out[5]["result"]["text"], "def refund(order)");
        assert!(out[6]["result"]["text"]
            .as_str()
            .unwrap()
            .starts_with("pay.py\n"));
        assert_eq!(out[7]["error"]["code"], code::UNKNOWN_UNIT);
        assert_eq!(out[8]["error"]["code"], code::INVALID_PARAMS);
        assert_eq!(out[9]["error"]["code"], code::METHOD_NOT_FOUND);
        let w = &out[10]["result"]["results"][0];
        assert_eq!(w["status"], "added");
        let id = w["id"].as_str().unwrap();
        assert_eq!(out[11]["result"]["hits"][0]["id"], id);
        assert_eq!(
            out[11]["result"]["hits"][0]["anchors"][0]["hash"]
                .as_str()
                .unwrap()
                .len(),
            16
        );
        assert_eq!(out[11]["result"]["hits"][0]["stale"], false);
        let pack = out[12]["result"]["text"].as_str().unwrap();
        assert!(pack.starts_with("Relevant code"), "{pack}");
        assert!(
            pack.contains("Recalled memory") && pack.contains(id),
            "{pack}"
        );
        assert_eq!(out[13]["error"]["code"], code::UNKNOWN_ITEM);
        assert_eq!(out[14]["result"]["units"][0]["id"], "pay.py::total");
        assert_eq!(out[15]["result"]["code"]["files"], 1);
        assert_eq!(out[15]["result"]["memory"]["items"], 1);
        assert_eq!(out[16]["result"], Value::Null);
    }

    #[test]
    fn initialize_validates_pins_root_and_warms() {
        let d = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let out = session(
            d.path(),
            &[
                req(1, "initialize", json!({"threads": 0})),
                req(2, "initialize", json!({"warm": ["code", "memory"]})),
                req(3, "initialize", json!({"root": other.path()})),
                req(4, "initialize", json!({"root": d.path()})),
                req(5, "initialize", json!({"warm": ["gpu"]})),
            ],
        );
        assert_eq!(out[0]["error"]["code"], code::INVALID_PARAMS);
        assert!(out[1]["result"].is_object());
        assert_eq!(out[2]["error"]["code"], code::INVALID_PARAMS);
        assert!(out[3]["result"].is_object());
        assert_eq!(out[4]["error"]["code"], code::INVALID_PARAMS);
        let missing = session(
            &d.path().join("missing"),
            &[req(1, "initialize", Value::Null)],
        );
        assert_eq!(missing[0]["error"]["code"], code::INVALID_PARAMS);
    }
}
