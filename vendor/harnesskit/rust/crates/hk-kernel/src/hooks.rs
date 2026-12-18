//! Hooks: code that runs at fixed points of a run and may change what happens next.
//!
//! A hook is any [`Hook`]: a Rust built-in, a command (JSON in, JSON out), or a function in the
//! host language answered over the session protocol. The kernel fires the same [`Event`]s
//! whether it drives the loop itself or an outside agent drives it ([`crate::service`]), so one
//! policy holds in an embedded run, in host mode and (through `harnesskit hook`) in the host
//! agent's own tools.
//!
//! What a hook can do, by event:
//!
//! | event | payload | what a result may do |
//! |---|---|---|
//! | `run_start` | `task`, `harness`, `model` | add `context` to the first message (brief); `stop` |
//! | `before_model` | `step`, `tokens` | add `context` to this step's view (not stored); `stop` |
//! | `after_model` | `step`, `text`, `calls` | `stop` |
//! | `before_tool` | `tool`, `input`, `read_only` | `deny` (the tool does not run; the reason is the result), rewrite `input`, add `context` |
//! | `after_tool` | `tool`, `input`, `output`, `is_error` | replace `output` (redaction), add `context` |
//! | `before_submit` | `submission`, `attempt` | `deny` (feedback, not checked, no attempt used), rewrite `input` (the submission) |
//! | `after_check` | `submission`, `attempt`, `support`, `hard`, `soft` | add `context` to the feedback; `stop` |
//! | `on_stuck` | `step`, `error_streak`, `repeats` | add `context` to the nudge |
//! | `run_end` | `outcome`, `support`, `reason`, `submission`, `landed` | observe only |
//!
//! Every hook call is a journaled activity, so a replay gives the same decisions without
//! running the hooks again. Hooks run in priority order; the first `deny` or `stop` ends the
//! chain, a rewritten input is what the next hook sees, and contexts are concatenated. A hook
//! that fails is skipped (fail open) unless it is declared fail closed, in which case its
//! failure denies.

use crate::journal::{hash_value, Journal, RunError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    RunStart,
    BeforeModel,
    AfterModel,
    BeforeTool,
    AfterTool,
    BeforeSubmit,
    AfterCheck,
    OnStuck,
    RunEnd,
}

impl Event {
    pub const ALL: [Event; 9] = [
        Event::RunStart,
        Event::BeforeModel,
        Event::AfterModel,
        Event::BeforeTool,
        Event::AfterTool,
        Event::BeforeSubmit,
        Event::AfterCheck,
        Event::OnStuck,
        Event::RunEnd,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Event::RunStart => "run_start",
            Event::BeforeModel => "before_model",
            Event::AfterModel => "after_model",
            Event::BeforeTool => "before_tool",
            Event::AfterTool => "after_tool",
            Event::BeforeSubmit => "before_submit",
            Event::AfterCheck => "after_check",
            Event::OnStuck => "on_stuck",
            Event::RunEnd => "run_end",
        }
    }

    pub fn parse(s: &str) -> Result<Event, String> {
        let n = s.trim().replace('-', "_").to_lowercase();
        Event::ALL
            .iter()
            .copied()
            .find(|e| e.as_str() == n)
            .ok_or_else(|| {
                format!(
                    "unknown hook event \"{s}\" ({})",
                    Event::ALL
                        .iter()
                        .map(|e| e.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
    }
}

/// What a hook decided. Every field is optional; an empty result means "no decision".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HookResult {
    /// `deny`: refuse (a tool call, a submission). `ask` is treated as `deny` when no person
    /// can answer (an embedded run); a host agent's own hook shows it to its user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A replacement for the tool input or the submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// A replacement for a tool's output text (after_tool).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Text added for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// End the run, for this reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
}

impl HookResult {
    pub fn allow() -> HookResult {
        HookResult::default()
    }
    pub fn deny(reason: impl Into<String>) -> HookResult {
        HookResult {
            decision: Some("deny".into()),
            reason: Some(reason.into()),
            ..Default::default()
        }
    }
    pub fn context(text: impl Into<String>) -> HookResult {
        HookResult {
            context: Some(text.into()),
            ..Default::default()
        }
    }
    pub fn denied(&self) -> bool {
        matches!(
            self.decision.as_deref(),
            Some("deny") | Some("block") | Some("ask")
        )
    }
    pub fn is_empty(&self) -> bool {
        *self == HookResult::default()
    }

    /// A reply from a command or a host function, in any of the accepted shapes:
    /// `null`, `true` (no decision); `false` (deny); a string (deny with that reason, or for
    /// `after_tool` the new output); `{"decision", "reason", "input", "output", "context", "stop"}`;
    /// the shorthands `{"deny": reason}`, `{"feedback": text}` (deny), `{"allow": true}`,
    /// `{"block": reason}`; and the Claude Code shape `{"hookSpecificOutput": {"permissionDecision", ...}}`.
    pub fn from_reply(event: Event, reply: Value) -> Result<HookResult, String> {
        match reply {
            Value::Null | Value::Bool(true) => Ok(HookResult::allow()),
            Value::Bool(false) => Ok(HookResult::deny(format!(
                "a {} hook refused this",
                event.as_str()
            ))),
            Value::String(s) if event == Event::AfterTool => Ok(HookResult {
                output: Some(s),
                ..Default::default()
            }),
            Value::String(s) if s.trim().is_empty() => Ok(HookResult::allow()),
            Value::String(s) => Ok(HookResult::deny(s)),
            Value::Object(mut o) => {
                if let Some(Value::String(e)) = o.get("error") {
                    return Err(e.clone());
                }
                if let Some(Value::Object(h)) = o.remove("hookSpecificOutput") {
                    for (k, v) in h {
                        o.entry(k).or_insert(v);
                    }
                }
                let s = |o: &serde_json::Map<String, Value>, k: &str| {
                    o.get(k).and_then(Value::as_str).map(String::from)
                };
                let mut r = HookResult {
                    decision: s(&o, "decision").or_else(|| s(&o, "permissionDecision")),
                    reason: s(&o, "reason")
                        .or_else(|| s(&o, "permissionDecisionReason"))
                        .or_else(|| s(&o, "message")),
                    input: o
                        .get("input")
                        .or_else(|| o.get("updatedInput"))
                        .or_else(|| o.get("submission"))
                        .cloned(),
                    output: s(&o, "output"),
                    context: s(&o, "context").or_else(|| s(&o, "additionalContext")),
                    stop: s(&o, "stop"),
                };
                for key in ["deny", "block", "feedback"] {
                    if let Some(v) = o.get(key) {
                        match v {
                            Value::String(t) => {
                                r.decision = Some("deny".into());
                                r.reason = Some(t.clone());
                            }
                            Value::Bool(true) => r.decision = Some("deny".into()),
                            _ => {}
                        }
                    }
                }
                if o.get("allow") == Some(&Value::Bool(true)) && r.decision.is_none() {
                    r.decision = Some("allow".into());
                }
                if let Some(d) = r.decision.as_deref() {
                    if !matches!(d, "allow" | "deny" | "ask" | "block") {
                        return Err(format!(
                            "a hook decision is allow, deny or ask, not \"{d}\""
                        ));
                    }
                }
                if r.decision.as_deref() == Some("allow") {
                    r.decision = None;
                }
                if r.denied() && r.reason.is_none() {
                    r.reason = Some(format!("a {} hook refused this", event.as_str()));
                }
                Ok(r)
            }
            other => Err(format!("a hook replied {other}, which is not a decision")),
        }
    }
}

pub trait Hook {
    /// Unique among the run's hooks; journaled with each decision.
    fn id(&self) -> &str;
    /// Whether this hook wants this event with this payload (an event list, a tool filter).
    fn wants(&self, event: Event, payload: &Value) -> bool;
    fn call(&mut self, event: Event, payload: &Value) -> Result<HookResult, String>;
    /// A failure denies instead of being skipped.
    fn fail_closed(&self) -> bool {
        false
    }
}

/// A hook from a closure, for Rust users and tests.
pub struct FnHook<F: FnMut(Event, &Value) -> Result<HookResult, String>> {
    pub id: String,
    pub events: Vec<Event>,
    pub tools: Vec<String>,
    pub f: F,
}

impl<F: FnMut(Event, &Value) -> Result<HookResult, String>> FnHook<F> {
    pub fn new(id: &str, events: &[Event], f: F) -> Self {
        FnHook {
            id: id.into(),
            events: events.to_vec(),
            tools: Vec::new(),
            f,
        }
    }
    pub fn tools(mut self, tools: &[&str]) -> Self {
        self.tools = tools.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// True when a hook limited to `tools` wants a payload (no limit, or the payload's tool is listed).
pub fn tool_matches(tools: &[String], payload: &Value) -> bool {
    if tools.is_empty() {
        return true;
    }
    match payload.get("tool").and_then(Value::as_str) {
        Some(t) => tools.iter().any(|x| x == t || x == "*"),
        None => true,
    }
}

impl<F: FnMut(Event, &Value) -> Result<HookResult, String>> Hook for FnHook<F> {
    fn id(&self) -> &str {
        &self.id
    }
    fn wants(&self, event: Event, payload: &Value) -> bool {
        self.events.contains(&event) && tool_matches(&self.tools, payload)
    }
    fn call(&mut self, event: Event, payload: &Value) -> Result<HookResult, String> {
        (self.f)(event, payload)
    }
}

/// The combined answer of every hook that fired.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fired {
    /// Set when a hook denied: its id and reason.
    pub denied: Option<(String, String)>,
    pub input: Option<Value>,
    pub output: Option<String>,
    pub context: Vec<String>,
    pub stop: Option<String>,
}

impl Fired {
    pub fn context_text(&self) -> Option<String> {
        if self.context.is_empty() {
            None
        } else {
            Some(self.context.join("\n"))
        }
    }
}

/// Fire an event at every hook that wants it, journaled. Payload fields named in
/// `rewrite_key` (the tool input or the submission) are updated between hooks, so each hook
/// sees what the previous ones decided.
pub fn fire(
    hooks: &mut [Box<dyn Hook>],
    journal: &mut Journal,
    event: Event,
    mut payload: Value,
    rewrite_key: Option<&str>,
) -> Result<Fired, RunError> {
    let mut fired = Fired::default();
    for hook in hooks.iter_mut() {
        if !hook.wants(event, &payload) {
            continue;
        }
        let id = hook.id().to_string();
        let fail_closed = hook.fail_closed();
        let reply: Result<HookResult, RunError> = journal.activity(
            &format!("hook:{id}:{}", event.as_str()),
            &json!({ "event": event.as_str(), "payload": hash_value(&payload) }),
            || hook.call(event, &payload),
        );
        let r = match reply {
            Ok(r) => r,
            Err(RunError::Activity(m)) => {
                journal.emit(
                    "hook.error",
                    json!({ "hook": id, "event": event.as_str(), "message": m, "fail_closed": fail_closed }),
                )?;
                if fail_closed {
                    fired.denied = Some((
                        id.clone(),
                        format!(
                            "the {id} hook failed ({m}), and it is set to refuse when it fails"
                        ),
                    ));
                    break;
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        if r.is_empty() {
            continue;
        }
        journal.emit(
            "hook.decision",
            json!({ "hook": id, "event": event.as_str(), "result": r }),
        )?;
        if let Some(c) = r.context.filter(|c| !c.trim().is_empty()) {
            fired.context.push(c);
        }
        if let Some(o) = r.output {
            if event == Event::AfterTool {
                payload["output"] = json!(o);
            }
            fired.output = Some(o);
        }
        if let (Some(v), Some(key)) = (r.input, rewrite_key) {
            payload[key] = v.clone();
            fired.input = Some(v);
        }
        if let Some(s) = r.stop {
            fired.stop = Some(s);
            break;
        }
        if matches!(
            r.decision.as_deref(),
            Some("deny") | Some("block") | Some("ask")
        ) {
            let reason = r
                .reason
                .unwrap_or_else(|| format!("the {id} hook refused this"));
            fired.denied = Some((id, reason));
            break;
        }
    }
    Ok(fired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::MemStore;

    #[test]
    fn replies_in_every_shape() {
        let e = Event::BeforeTool;
        assert!(HookResult::from_reply(e, Value::Null).unwrap().is_empty());
        assert!(HookResult::from_reply(e, json!(false)).unwrap().denied());
        let r = HookResult::from_reply(e, json!("Deploys go through CI.")).unwrap();
        assert!(r.denied() && r.reason.as_deref() == Some("Deploys go through CI."));
        let r = HookResult::from_reply(e, json!({"deny": "no"})).unwrap();
        assert!(r.denied() && r.reason.as_deref() == Some("no"));
        let r =
            HookResult::from_reply(Event::BeforeSubmit, json!({"feedback": "Give a %."})).unwrap();
        assert!(r.denied());
        let r = HookResult::from_reply(e, json!({"hookSpecificOutput": {"permissionDecision": "deny", "permissionDecisionReason": "x"}})).unwrap();
        assert!(r.denied() && r.reason.as_deref() == Some("x"));
        let r = HookResult::from_reply(Event::AfterTool, json!("[redacted]")).unwrap();
        assert_eq!(r.output.as_deref(), Some("[redacted]"));
        assert!(HookResult::from_reply(e, json!({"decision": "maybe"})).is_err());
        assert!(HookResult::from_reply(e, json!({"allow": true}))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_chain_rewrites_then_stops_at_the_first_denial_and_replays() {
        let mut hooks: Vec<Box<dyn Hook>> = vec![
            Box::new(FnHook::new("rewrite", &[Event::BeforeTool], |_, p| {
                let cmd = p["input"]["command"]
                    .as_str()
                    .unwrap_or("")
                    .replace("rm -rf /", "true");
                Ok(HookResult {
                    input: Some(json!({ "command": cmd })),
                    context: Some("rewritten".into()),
                    ..Default::default()
                })
            })),
            Box::new(
                FnHook::new("no-deploy", &[Event::BeforeTool], |_, p| {
                    Ok(
                        if p["input"]["command"]
                            .as_str()
                            .unwrap_or("")
                            .contains("kubectl")
                        {
                            HookResult::deny("Deploys go through CI.")
                        } else {
                            HookResult::allow()
                        },
                    )
                })
                .tools(&["shell"]),
            ),
            Box::new(FnHook::new("never", &[Event::BeforeTool], |_, _| {
                panic!("not reached after a denial")
            })),
        ];
        let store = std::rc::Rc::new(MemStore::new());
        let mut j = Journal::open(Box::new(store.clone()), "r1");
        let f = fire(
            &mut hooks[..2],
            &mut j,
            Event::BeforeTool,
            json!({"tool": "shell", "input": {"command": "rm -rf / && ls"}}),
            Some("input"),
        )
        .unwrap();
        assert_eq!(f.input, Some(json!({"command": "true && ls"})));
        assert!(f.denied.is_none());
        let f = fire(
            &mut hooks,
            &mut j,
            Event::BeforeTool,
            json!({"tool": "shell", "input": {"command": "kubectl apply"}}),
            Some("input"),
        )
        .unwrap();
        assert_eq!(f.denied.as_ref().unwrap().0, "no-deploy");
        // Another tool: the shell-only hook does not fire.
        let f = fire(
            &mut hooks[1..2],
            &mut j,
            Event::BeforeTool,
            json!({"tool": "fs_edit", "input": {"command": "kubectl"}}),
            Some("input"),
        )
        .unwrap();
        assert!(f.denied.is_none());

        // Replay: the same decisions without calling the hooks.
        let mut silent: Vec<Box<dyn Hook>> = vec![
            Box::new(FnHook::new("rewrite", &[Event::BeforeTool], |_, _| {
                panic!("replayed")
            })),
            Box::new(
                FnHook::new("no-deploy", &[Event::BeforeTool], |_, _| panic!("replayed"))
                    .tools(&["shell"]),
            ),
        ];
        let mut j2 = Journal::open(Box::new(store.clone()), "r1");
        let f = fire(
            &mut silent,
            &mut j2,
            Event::BeforeTool,
            json!({"tool": "shell", "input": {"command": "rm -rf / && ls"}}),
            Some("input"),
        )
        .unwrap();
        assert_eq!(f.input, Some(json!({"command": "true && ls"})));
    }

    #[test]
    fn a_failing_hook_is_skipped_unless_it_fails_closed() {
        struct Broken(bool);
        impl Hook for Broken {
            fn id(&self) -> &str {
                "broken"
            }
            fn wants(&self, _: Event, _: &Value) -> bool {
                true
            }
            fn call(&mut self, _: Event, _: &Value) -> Result<HookResult, String> {
                Err("timed out".into())
            }
            fn fail_closed(&self) -> bool {
                self.0
            }
        }
        let mut j = Journal::open(Box::new(MemStore::new()), "r");
        let mut open: Vec<Box<dyn Hook>> = vec![Box::new(Broken(false))];
        assert!(fire(&mut open, &mut j, Event::BeforeTool, json!({}), None)
            .unwrap()
            .denied
            .is_none());
        let mut closed: Vec<Box<dyn Hook>> = vec![Box::new(Broken(true))];
        let f = fire(&mut closed, &mut j, Event::BeforeTool, json!({}), None).unwrap();
        assert!(f.denied.unwrap().1.contains("timed out"));
    }
}
