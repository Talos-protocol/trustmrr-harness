//! A run as a co-iterator: the host steps it, the engine yields effects.
//!
//! ```text
//! host                                   engine (its own thread)
//! s = Session::start(spec)          ──►  builds the harness, starts the loop
//! e = s.next(None)                  ◄──  {"kind": "tool", "name": "lookup", "input": {...}}
//! e = s.next(Some(reply))           ──►  the reply goes in; the loop runs on
//!                                   ◄──  {"kind": "check", ...}
//! …                                      …
//!                                   ◄──  {"kind": "done", "result": {...}}
//! ```
//!
//! Every transport drives a run through this one type: the stdio protocol (any language,
//! out of process), the Python binding and the Node binding (in process). The engine's loop,
//! context, checks and journal run in Rust in all three; the host only answers effects.
//!
//! Robustness:
//! - the harness lives entirely on the session's thread; nothing in it is shared;
//! - a panic in the engine ends the session with an `error` effect instead of taking the host down;
//! - [`Session::cancel`] stops the run at the next step boundary (answer any pending effect);
//! - dropping or closing a session releases the engine thread: every pending and later effect
//!   fails as "host gone", which ends the run.

use crate::host::HostLink;
use crate::launch::execute;
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub struct Session {
    effects: Receiver<Value>,
    replies: Option<Sender<Value>>,
    cancel: Arc<AtomicBool>,
    awaiting_reply: bool,
    finished: bool,
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

impl Session {
    /// Start a run described by a launch spec (JSON). Errors in the spec arrive as the first
    /// effect (`error`), so every transport reports them the same way.
    pub fn start(spec: Value) -> Session {
        let (effect_tx, effect_rx) = channel::<Value>();
        let (reply_tx, reply_rx) = channel::<Value>();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let spawned = std::thread::Builder::new().name("hk-session".into()).spawn(move || {
            let tx = effect_tx.clone();
            let outcome = catch_unwind(AssertUnwindSafe(move || {
                let link = Rc::new(HostLink::new(effect_tx, reply_rx));
                execute(spec, Some(link), Some(worker_cancel))
            }));
            let last = match outcome {
                Ok(Ok(result)) => json!({ "kind": "done", "result": result }),
                Ok(Err(message)) => json!({ "kind": "error", "message": message }),
                Err(p) => json!({ "kind": "error", "message": format!("the engine failed internally: {}", panic_message(p.as_ref())) }),
            };
            let _ = tx.send(last);
        });
        let mut s = Session {
            effects: effect_rx,
            replies: Some(reply_tx),
            cancel,
            awaiting_reply: false,
            finished: false,
        };
        if let Err(e) = spawned {
            s.finished = true;
            let (tx, rx) = channel();
            let _ = tx.send(json!({ "kind": "error", "message": format!("could not start the engine thread: {e}") }));
            s.effects = rx;
        }
        s
    }

    /// Answer the pending effect (if any) and return the next one. The first call takes `None`.
    /// After `done` or `error`, further calls return an `error` effect.
    pub fn next(&mut self, reply: Option<Value>) -> Value {
        if self.finished {
            return match self.effects.try_recv() {
                Ok(v) => v,
                Err(_) => json!({ "kind": "error", "message": "the session has ended" }),
            };
        }
        if self.awaiting_reply {
            self.awaiting_reply = false;
            if let Some(tx) = &self.replies {
                let _ = tx.send(reply.unwrap_or(Value::Null));
            }
        }
        match self.effects.recv() {
            Ok(effect) => {
                match effect.get("kind").and_then(Value::as_str) {
                    Some("done") | Some("error") => self.finished = true,
                    _ => self.awaiting_reply = true,
                }
                effect
            }
            Err(_) => {
                self.finished = true;
                json!({ "kind": "error", "message": "the engine thread ended without a result" })
            }
        }
    }

    /// Stop the run at the next step boundary. Keep answering effects until `done`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Release the engine thread now: pending and later effects fail, which ends the run.
    pub fn close(&mut self) {
        self.cancel();
        self.replies = None;
        self.finished = true;
    }

    /// The cancel flag, for a transport that must cancel while another thread is inside `next`.
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn finished(&self) -> bool {
        self.finished
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// Drive a session to its end with a handler for effects. The loop every binding runs.
pub fn drive(spec: Value, mut handle: impl FnMut(&Value) -> Value) -> Result<Value, String> {
    let mut s = Session::start(spec);
    let mut reply = None;
    loop {
        let effect = s.next(reply.take());
        match effect.get("kind").and_then(Value::as_str) {
            Some("done") => return Ok(effect["result"].clone()),
            Some("error") => return Err(effect["message"].as_str().unwrap_or("error").to_string()),
            _ => reply = Some(handle(&effect)),
        }
    }
}
