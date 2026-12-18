//! `hk_harness_native`: the engine's session co-iterator, in the Python process.
//!
//! Messages cross the boundary as JSON text, the same messages as the stdio protocol, so the
//! Python client treats this and the out-of-process transport alike. `next` releases the GIL
//! while the engine works (model calls, tool runs, checks), so other Python threads keep running.

use hk_harness::session::Session;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::sync::Mutex;

#[pyclass(module = "hk_harness_native")]
struct NativeSession {
    inner: Mutex<Session>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[pymethods]
impl NativeSession {
    /// Start a run from a launch spec given as JSON text.
    #[new]
    fn new(spec_json: &str) -> PyResult<Self> {
        let spec: serde_json::Value = serde_json::from_str(spec_json)
            .map_err(|e| PyValueError::new_err(format!("launch spec is not JSON: {e}")))?;
        let session = Session::start(spec);
        let cancel = session.cancel_handle();
        Ok(NativeSession {
            inner: Mutex::new(session),
            cancel,
        })
    }

    /// Answer the pending effect (JSON text, or None) and return the next effect as JSON text.
    #[pyo3(signature = (reply_json=None))]
    fn next(&self, py: Python<'_>, reply_json: Option<String>) -> PyResult<String> {
        let reply = match reply_json {
            Some(t) => Some(
                serde_json::from_str(&t)
                    .map_err(|e| PyValueError::new_err(format!("reply is not JSON: {e}")))?,
            ),
            None => None,
        };
        py.detach(|| {
            let mut s = self
                .inner
                .lock()
                .map_err(|_| PyRuntimeError::new_err("session lock poisoned"))?;
            Ok(s.next(reply).to_string())
        })
    }

    /// Stop the run at the next step boundary (keep answering effects until `done`).
    fn cancel(&self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Release the engine now.
    fn close(&self) {
        self.cancel();
        if let Ok(mut s) = self.inner.try_lock() {
            s.close();
        }
    }
}

#[pymodule]
fn hk_harness_native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<NativeSession>()?;
    m.add("PROTOCOL", hk_harness::launch::PROTOCOL)?;
    m.add("ENGINE_VERSION", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
