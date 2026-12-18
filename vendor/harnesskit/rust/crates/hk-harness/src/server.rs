//! `hk-harness serve`: the session protocol as JSON-RPC 2.0 over stdio, one JSON message per
//! line. Any language that can start a process and read lines can drive the engine.
//!
//! | method | params | result |
//! |---|---|---|
//! | `initialize` | `{client?}` | `{protocol, engine_version, presets, effects}` |
//! | `session.start` | a launch spec | `{session, effect}` (the first effect) |
//! | `session.next` | `{session, reply}` | `{effect}` |
//! | `session.cancel` | `{session}` | `null` (keep answering effects until `done`) |
//! | `session.close` | `{session}` | `null` |
//! | `shutdown` | — | `null`, then the process exits |
//!
//! Requests are handled concurrently, so several sessions run side by side; each session
//! answers its own requests in order. When stdin closes, every session is closed and the
//! process exits, so a host that dies never leaves engines behind. Diagnostics go to stderr.

use crate::launch::PROTOCOL;
use crate::presets::PRESETS;
use crate::session::Session;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A session and its cancel flag (reachable while a `next` call holds the session).
type Entry = (Arc<Mutex<Session>>, Arc<std::sync::atomic::AtomicBool>);
type Sessions = Arc<Mutex<HashMap<u64, Entry>>>;

const EFFECTS: &[&str] = &[
    "model", "tool", "check", "provide", "land", "recall", "remember", "event", "done", "error",
];

fn respond(
    out: &Arc<Mutex<Box<dyn Write + Send>>>,
    id: &Value,
    result: Result<Value, (i64, String)>,
) {
    let msg = match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    };
    if let Ok(mut w) = out.lock() {
        let _ = writeln!(w, "{msg}");
        let _ = w.flush();
    }
}

fn session_of(sessions: &Sessions, params: &Value) -> Result<(u64, Entry), (i64, String)> {
    let id = params
        .get("session")
        .and_then(Value::as_u64)
        .ok_or((-32602, "`session` (a number) is required".to_string()))?;
    let s = sessions
        .lock()
        .map_err(|_| (-32603, "internal lock poisoned".to_string()))?
        .get(&id)
        .cloned();
    s.map(|s| (id, s))
        .ok_or((-32004, format!("no session {id} (it ended or was closed)")))
}

/// Serve until stdin closes or `shutdown`.
pub fn serve(input: impl BufRead, output: Box<dyn Write + Send>) {
    let out = Arc::new(Mutex::new(output));
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    let mut workers = Vec::new();

    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if line.len() > 64 * 1024 * 1024 {
            respond(
                &out,
                &Value::Null,
                Err((-32600, "message too large".into())),
            );
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                respond(
                    &out,
                    &Value::Null,
                    Err((-32700, format!("invalid JSON: {e}"))),
                );
                continue;
            }
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method.as_str() {
            "initialize" => respond(
                &out,
                &id,
                Ok(
                    json!({ "protocol": PROTOCOL, "engine_version": env!("CARGO_PKG_VERSION"), "presets": PRESETS.iter().map(|(n, _)| *n).collect::<Vec<_>>(), "effects": EFFECTS }),
                ),
            ),
            "shutdown" => {
                respond(&out, &id, Ok(Value::Null));
                break;
            }
            "session.cancel" => match session_of(&sessions, &params) {
                Ok((_, (_, cancel))) => {
                    cancel.store(true, Ordering::SeqCst);
                    respond(&out, &id, Ok(Value::Null));
                }
                Err(e) => respond(&out, &id, Err(e)),
            },
            "session.close" => match session_of(&sessions, &params) {
                Ok((sid, (s, cancel))) => {
                    cancel.store(true, Ordering::SeqCst);
                    if let Ok(mut m) = sessions.lock() {
                        m.remove(&sid);
                    }
                    // Idle: close now. Busy: the pending `next` holds the last reference, and dropping it closes the session.
                    if let Ok(mut g) = s.try_lock() {
                        g.close();
                    }
                    respond(&out, &id, Ok(Value::Null));
                }
                Err(e) => respond(&out, &id, Err(e)),
            },
            "session.start" | "session.next" => {
                let (out, sessions, next_id) = (out.clone(), sessions.clone(), next_id.clone());
                workers.push(std::thread::spawn(move || {
                    let result = if method == "session.start" {
                        let sid = next_id.fetch_add(1, Ordering::SeqCst);
                        let started = Session::start(params);
                        let cancel = started.cancel_handle();
                        let session = Arc::new(Mutex::new(started));
                        if let Ok(mut m) = sessions.lock() {
                            m.insert(sid, (session.clone(), cancel));
                        }
                        let effect = session.lock().map(|mut g| g.next(None)).unwrap_or_else(|_| json!({ "kind": "error", "message": "internal lock poisoned" }));
                        if matches!(effect.get("kind").and_then(Value::as_str), Some("done") | Some("error")) {
                            if let Ok(mut m) = sessions.lock() {
                                m.remove(&sid);
                            }
                        }
                        Ok(json!({ "session": sid, "effect": effect }))
                    } else {
                        match session_of(&sessions, &params) {
                            Ok((sid, (s, _))) => {
                                let reply = params.get("reply").cloned();
                                let effect = s.lock().map(|mut g| g.next(reply)).unwrap_or_else(|_| json!({ "kind": "error", "message": "internal lock poisoned" }));
                                if matches!(effect.get("kind").and_then(Value::as_str), Some("done") | Some("error")) {
                                    if let Ok(mut m) = sessions.lock() {
                                        m.remove(&sid);
                                    }
                                }
                                Ok(json!({ "effect": effect }))
                            }
                            Err(e) => Err(e),
                        }
                    };
                    respond(&out, &id, result);
                }));
                workers.retain(|w| !w.is_finished());
            }
            "" => respond(&out, &id, Err((-32600, "a request needs a method".into()))),
            other => respond(&out, &id, Err((-32601, format!("unknown method {other}")))),
        }
    }
    // The host is gone or asked to stop: stop every run and release the idle ones now.
    let entries: Vec<Entry> = match sessions.lock() {
        Ok(mut m) => m.drain().map(|(_, e)| e).collect(),
        Err(_) => Vec::new(),
    };
    for (s, cancel) in entries {
        cancel.store(true, Ordering::SeqCst);
        if let Ok(mut g) = s.try_lock() {
            g.close();
        }
    }
}
