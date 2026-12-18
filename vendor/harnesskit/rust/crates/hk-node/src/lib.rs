//! The engine's session co-iterator in the Node.js process (N-API).
//!
//! Messages cross the boundary as JSON text, the same messages as the stdio protocol, so the
//! TypeScript client treats this and the out-of-process transport alike. `next` runs on the
//! libuv thread pool and returns a Promise, so the event loop never waits on the engine.

use hk_harness::session::Session;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[napi]
pub struct NativeSession {
    inner: Arc<Mutex<Session>>,
    cancel: Arc<AtomicBool>,
}

pub struct NextTask {
    inner: Arc<Mutex<Session>>,
    reply: Option<serde_json::Value>,
}

impl Task for NextTask {
    type Output = String;
    type JsValue = String;

    fn compute(&mut self) -> Result<Self::Output> {
        let mut s = self
            .inner
            .lock()
            .map_err(|_| Error::from_reason("session lock poisoned"))?;
        Ok(s.next(self.reply.take()).to_string())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

#[napi]
impl NativeSession {
    /// Start a run from a launch spec given as JSON text.
    #[napi(constructor)]
    pub fn new(spec_json: String) -> Result<Self> {
        let spec: serde_json::Value = serde_json::from_str(&spec_json)
            .map_err(|e| Error::from_reason(format!("launch spec is not JSON: {e}")))?;
        let session = Session::start(spec);
        let cancel = session.cancel_handle();
        Ok(NativeSession {
            inner: Arc::new(Mutex::new(session)),
            cancel,
        })
    }

    /// Answer the pending effect (JSON text, or null for the first call) and resolve to the next effect as JSON text.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn next(&self, reply_json: Option<String>) -> Result<AsyncTask<NextTask>> {
        let reply = match reply_json {
            Some(t) => Some(
                serde_json::from_str(&t)
                    .map_err(|e| Error::from_reason(format!("reply is not JSON: {e}")))?,
            ),
            None => None,
        };
        Ok(AsyncTask::new(NextTask {
            inner: self.inner.clone(),
            reply,
        }))
    }

    /// Stop the run at the next step boundary (keep answering effects until `done`).
    #[napi]
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Release the engine now.
    #[napi]
    pub fn close(&self) {
        self.cancel();
        if let Ok(mut s) = self.inner.try_lock() {
            s.close();
        }
    }
}

#[napi]
pub fn protocol() -> String {
    hk_harness::launch::PROTOCOL.to_string()
}

#[napi]
pub fn engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
