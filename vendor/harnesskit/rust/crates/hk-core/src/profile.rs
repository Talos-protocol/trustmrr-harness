//! Opt-in phase timing for diagnosing performance: set `HK_ENGINE_PROFILE=1` (or the older
//! `HK_CONTEXT_PROFILE=1`) and the engines print one line per phase to stderr. Off by default;
//! costs one branch per phase when off.

use std::sync::LazyLock;
use std::time::Instant;

static ENABLED: LazyLock<bool> = LazyLock::new(|| {
    ["HK_ENGINE_PROFILE", "HK_CONTEXT_PROFILE"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0"))
});

/// Times consecutive phases of one operation.
pub struct Timer {
    scope: &'static str,
    last: Option<Instant>,
}

impl Timer {
    /// Start timing `scope` (a no-op unless profiling is enabled).
    pub fn start(scope: &'static str) -> Timer {
        Timer {
            scope,
            last: ENABLED.then(Instant::now),
        }
    }

    /// Print the time since the last lap (or the start) under `phase`.
    pub fn lap(&mut self, phase: &str) {
        if let Some(t) = self.last {
            eprintln!(
                "hk profile {}.{}: {:.2} ms",
                self.scope,
                phase,
                t.elapsed().as_secs_f64() * 1000.0
            );
            self.last = Some(Instant::now());
        }
    }
}
