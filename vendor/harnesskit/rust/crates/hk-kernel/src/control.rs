//! Control: the small decisions a run makes that are not the task itself.
//!
//! The kernel asks a [`Controller`] at named decision points and acts on the answer. Points
//! are strings and observations are JSON, so a harness can add its own points and a learned
//! policy can replace the rules one point at a time. Every decision that is not `Continue`
//! is journaled with its observation.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Asked once before the first step.
pub const POINT_START: &str = "start";
/// Asked after every step whose tool calls ran.
pub const POINT_STEP: &str = "step";
/// Asked when a check rejected a submission.
pub const POINT_CHECK_FAILED: &str = "check_failed";
/// Asked when a submission passed its hard checks, before it is accepted.
pub const POINT_BEFORE_ACCEPT: &str = "before_accept";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", content = "arg", rename_all = "snake_case")]
pub enum Action {
    Continue,
    /// Append this text to what the model sees next.
    Nudge(String),
    /// Ask the advisor model, for this reason (`plan`, `stuck`, `review`).
    Consult(String),
    /// Send the check's feedback back for another attempt.
    Retry,
    /// Take the submission as it is.
    Accept(String),
    /// End the run now.
    Stop(String),
}

pub trait Controller {
    /// Recorded with every decision (`rules@1`, `my-policy@<sha>`).
    fn id(&self) -> &str;
    fn decide(&mut self, point: &str, obs: &Value) -> Action;
    /// False for a controller whose answers can differ between identical calls (a model):
    /// its decisions are then journaled as activities and replayed, not recomputed.
    fn deterministic(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
pub struct RuleOptions {
    /// Consecutive failed tool calls before the run counts as stuck.
    pub stuck_errors: u64,
    /// Of the last six calls, how many repeat an earlier identical call before the run counts as stuck.
    pub stuck_repeats: u64,
    /// Steps between two stuck interventions.
    pub stuck_cooldown: u64,
    /// Steps left at which the model is told to wrap up.
    pub warn_steps_left: u64,
    /// Ask the advisor for a plan before the first step.
    pub plan: bool,
    /// Ask the advisor to review a submission before it is accepted.
    pub review: bool,
    /// Feedback rounds for soft check failures before the submission is accepted as it is.
    pub soft_retries: u64,
}

impl Default for RuleOptions {
    fn default() -> Self {
        RuleOptions {
            stuck_errors: 3,
            stuck_repeats: 4,
            stuck_cooldown: 6,
            warn_steps_left: 3,
            plan: false,
            review: false,
            soft_retries: 1,
        }
    }
}

/// The default controller: rules as data.
pub struct RuleController {
    pub opts: RuleOptions,
    last_stuck_step: Option<u64>,
}

impl RuleController {
    pub fn new(opts: RuleOptions) -> RuleController {
        RuleController {
            opts,
            last_stuck_step: None,
        }
    }
}

impl Default for RuleController {
    fn default() -> Self {
        RuleController::new(RuleOptions::default())
    }
}

fn n(obs: &Value, key: &str) -> u64 {
    obs.get(key).and_then(Value::as_u64).unwrap_or(0)
}
fn b(obs: &Value, key: &str) -> bool {
    obs.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub const STUCK_NUDGE: &str = "[harness] Your recent steps are not making progress: the same calls are repeating or failing. Stop and think about why. State in one sentence what you now believe the problem is, then try a different approach: look at a different place, re-read the task, or simplify what you are attempting.";

impl Controller for RuleController {
    fn id(&self) -> &str {
        "rules@1"
    }

    fn decide(&mut self, point: &str, obs: &Value) -> Action {
        match point {
            POINT_START => {
                if self.opts.plan && b(obs, "advisor") {
                    Action::Consult("plan".into())
                } else {
                    Action::Continue
                }
            }
            POINT_STEP => {
                let step = n(obs, "step");
                let stuck = n(obs, "error_streak") >= self.opts.stuck_errors
                    || n(obs, "repeats_in_window") >= self.opts.stuck_repeats;
                let cooled = self
                    .last_stuck_step
                    .is_none_or(|s| step >= s + self.opts.stuck_cooldown);
                if stuck && cooled {
                    self.last_stuck_step = Some(step);
                    return if b(obs, "advisor") && n(obs, "consults_left") > 0 {
                        Action::Consult("stuck".into())
                    } else {
                        Action::Nudge(STUCK_NUDGE.into())
                    };
                }
                let left = n(obs, "steps_left");
                if left > 0 && left == self.opts.warn_steps_left {
                    let finish = obs.get("finish_tool").and_then(Value::as_str);
                    return Action::Nudge(match finish {
                        Some(f) => format!("[harness] {left} steps left. Finish what you can and call {f} before they run out; an unfinished result is better than none."),
                        None => format!("[harness] {left} steps left. Wrap up and give your final answer."),
                    });
                }
                Action::Continue
            }
            POINT_CHECK_FAILED => {
                if b(obs, "hard") {
                    return Action::Retry;
                }
                if n(obs, "soft_round") <= self.opts.soft_retries {
                    Action::Retry
                } else {
                    Action::Accept(format!(
                        "{}: accepted after {} feedback round(s)",
                        obs.get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("soft check"),
                        self.opts.soft_retries
                    ))
                }
            }
            POINT_BEFORE_ACCEPT => {
                if self.opts.review
                    && b(obs, "advisor")
                    && n(obs, "consults_left") > 0
                    && !b(obs, "reviewed")
                {
                    Action::Consult("review".into())
                } else {
                    Action::Continue
                }
            }
            _ => Action::Continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stuck_goes_to_the_advisor_when_there_is_one() {
        let mut c = RuleController::default();
        assert_eq!(c.decide(POINT_STEP, &json!({"step": 4, "error_streak": 3, "advisor": true, "consults_left": 2, "steps_left": 20})), Action::Consult("stuck".into()));
        // Cooldown: not again right away.
        assert_eq!(c.decide(POINT_STEP, &json!({"step": 5, "error_streak": 4, "advisor": true, "consults_left": 1, "steps_left": 19})), Action::Continue);
        let mut c = RuleController::default();
        assert!(matches!(
            c.decide(
                POINT_STEP,
                &json!({"step": 4, "repeats_in_window": 4, "advisor": false, "steps_left": 20})
            ),
            Action::Nudge(_)
        ));
    }

    #[test]
    fn warns_once_near_the_end_and_names_the_finish_tool() {
        let mut c = RuleController::default();
        let a = c.decide(
            POINT_STEP,
            &json!({"step": 27, "steps_left": 3, "finish_tool": "submit"}),
        );
        assert!(
            matches!(&a, Action::Nudge(t) if t.contains("submit") && t.contains("3 steps left"))
        );
        assert_eq!(
            c.decide(POINT_STEP, &json!({"step": 28, "steps_left": 2})),
            Action::Continue
        );
    }

    #[test]
    fn soft_failures_never_block_for_long() {
        let mut c = RuleController::default();
        assert_eq!(
            c.decide(POINT_CHECK_FAILED, &json!({"hard": true, "soft_round": 9})),
            Action::Retry
        );
        assert_eq!(
            c.decide(POINT_CHECK_FAILED, &json!({"hard": false, "soft_round": 1})),
            Action::Retry
        );
        assert!(matches!(
            c.decide(
                POINT_CHECK_FAILED,
                &json!({"hard": false, "soft_round": 2, "kind": "own_tests_fail"})
            ),
            Action::Accept(_)
        ));
    }
}
