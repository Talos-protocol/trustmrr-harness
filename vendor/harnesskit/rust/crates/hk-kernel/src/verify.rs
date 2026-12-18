//! Checks: how a submission is verified.
//!
//! A check says how far its verdict can be trusted. Only objective evidence blocks:
//! - **hard**: the work is wrong on evidence nobody wrote for the occasion (no change was
//!   made, a named file does not exist, a test that passed before now fails).
//! - **soft**: evidence the model produced, or that may itself be wrong (its own tests, a
//!   quote that did not verify). It earns feedback, never a failed run.
//! - **inconclusive**: the check could not run. It neither passes nor fails the work.
//!
//! A run always ends with a result when one exists; what the checks found is reported as its
//! support, not by withholding it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Pass {
        #[serde(default)]
        note: String,
    },
    Fail {
        hard: bool,
        /// A short class of failure (`no_change`, `regression`), for policies and calibration.
        kind: String,
        /// What the model is told.
        feedback: String,
    },
    Inconclusive {
        kind: String,
        detail: String,
    },
}

impl Verdict {
    pub fn pass() -> Verdict {
        Verdict::Pass {
            note: String::new(),
        }
    }
    pub fn hard(kind: &str, feedback: impl Into<String>) -> Verdict {
        Verdict::Fail {
            hard: true,
            kind: kind.into(),
            feedback: feedback.into(),
        }
    }
    pub fn soft(kind: &str, feedback: impl Into<String>) -> Verdict {
        Verdict::Fail {
            hard: false,
            kind: kind.into(),
            feedback: feedback.into(),
        }
    }
    pub fn inconclusive(kind: &str, detail: impl Into<String>) -> Verdict {
        Verdict::Inconclusive {
            kind: kind.into(),
            detail: detail.into(),
        }
    }
}

/// A verification of the submission. Side effects (running tests, reading files) happen in
/// `run`; the kernel journals the verdict, so a replay does not run the check again.
pub trait Check {
    fn id(&self) -> &str;
    fn run(&mut self, submission: &Value) -> Verdict;
}

/// A check from a closure.
pub struct FnCheck<F: FnMut(&Value) -> Verdict> {
    id: String,
    f: F,
}

impl<F: FnMut(&Value) -> Verdict> FnCheck<F> {
    pub fn new(id: &str, f: F) -> FnCheck<F> {
        FnCheck {
            id: id.to_string(),
            f,
        }
    }
}

impl<F: FnMut(&Value) -> Verdict> Check for FnCheck<F> {
    fn id(&self) -> &str {
        &self.id
    }
    fn run(&mut self, submission: &Value) -> Verdict {
        (self.f)(submission)
    }
}

/// How well an accepted result is supported by its checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// A hard check still failed when the run ended. The result is reported, flagged.
    Rejected,
    /// Accepted with soft failures left, or without the model finishing.
    Unverified,
    /// No failure, but a check could not run or a soft failure was accepted by policy.
    Partial,
    /// Every check passed.
    Verified,
}

impl Support {
    pub fn as_str(self) -> &'static str {
        match self {
            Support::Rejected => "rejected",
            Support::Unverified => "unverified",
            Support::Partial => "partial",
            Support::Verified => "verified",
        }
    }
}

/// The verdicts of one attempt, summarised.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttemptVerdicts {
    pub hard: Vec<(String, String, String)>, // check, kind, feedback
    pub soft: Vec<(String, String, String)>,
    pub inconclusive: Vec<(String, String)>, // check, kind
}

impl AttemptVerdicts {
    pub fn support(&self) -> Support {
        if !self.hard.is_empty() {
            Support::Rejected
        } else if !self.soft.is_empty() {
            Support::Unverified
        } else if !self.inconclusive.is_empty() {
            Support::Partial
        } else {
            Support::Verified
        }
    }

    /// The feedback for the model: hard failures first.
    pub fn feedback(&self) -> String {
        let mut out = String::new();
        for (check, _, fb) in &self.hard {
            out.push_str(&format!("[{check}] {fb}\n"));
        }
        for (check, _, fb) in &self.soft {
            out.push_str(&format!("[{check}, advisory] {fb}\n"));
        }
        out.trim_end().to_string()
    }
}
