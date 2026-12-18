//! The host link: how the engine asks the host language for what only it can do.
//!
//! The engine runs the harness; the host (Python, TypeScript, any process speaking the
//! protocol) supplies the parts a user writes in their own language: tools, checks, context
//! providers, the landing step, a long-term memory store, even the model call. Each is an
//! *effect*: the engine hands the host a JSON request and waits for the JSON reply. The
//! engine never runs host code itself, so a crash or hang on either side is contained.
//!
//! Effects (`kind`) and the replies they expect:
//!
//! | kind | fields | reply |
//! |---|---|---|
//! | `model` | `role`, `request` (a step request) | `{"result": <step result>}` or `{"error": {"kind": "transient" \| "overflow" \| "unsupported" \| "fatal", "message", "feature"?}}` |
//! | `tool` | `name`, `input` | a string, or `{"content": string \| [parts], "is_error"?}`, or `{"error": string}` |
//! | `check` | `id`, `submission` | `true`, `false`, a feedback string (a failure), `{"pass": bool, "feedback"?, "kind"?, "hard"?}`, or a verdict object |
//! | `provide` | `name`, `task`, `budget_tokens` | a string, or null |
//! | `land` | `submission`, `support`, `landed` (the preset's own landing, if any) | any JSON (recorded), or `{"error": string}` |
//! | `recall` | `query`, `k` | a list of strings |
//! | `remember` | `lesson` (`text`, `key`, `tags`) | anything |
//! | `event` | `event` (a journal event; only with `progress`) | anything |
//! | `hook` | `id`, `event`, `payload` | `null` (no decision), a reason string (deny), or `{"decision", "reason", "input", "output", "context", "stop"}` (see `hk_kernel::hooks`) |
//!
//! A session ends with a `done` effect (`result`) or an `error` effect (`message`).

use hk_kernel::harness::{ContextProvider, Harness};
use hk_kernel::hooks::{tool_matches, Event, Hook, HookResult};
use hk_kernel::journal::JournalStore;
use hk_kernel::memory::{Lesson, LongTermStore};
use hk_kernel::message::Part;
use hk_kernel::model::{ModelAdapter, ModelError, StepRequest, StepResult};
use hk_kernel::tool::{ToolDef, ToolOutput, ToolSet, Touch};
use hk_kernel::verify::{Check, Verdict};
use serde::Deserialize;
use serde_json::{json, Value};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};

pub struct HostLink {
    effects: Sender<Value>,
    replies: Receiver<Value>,
}

/// The host has gone (closed the session, or its process died).
pub const HOST_GONE: &str = "the host stopped answering (the session was closed)";

impl HostLink {
    pub fn new(effects: Sender<Value>, replies: Receiver<Value>) -> HostLink {
        HostLink { effects, replies }
    }

    /// Send an effect and wait for the host's reply.
    pub fn ask(&self, effect: Value) -> Result<Value, String> {
        self.effects
            .send(effect)
            .map_err(|_| HOST_GONE.to_string())?;
        self.replies.recv().map_err(|_| HOST_GONE.to_string())
    }
}

fn error_of(v: &Value) -> Option<String> {
    match v.get("error") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(
            other
                .get("message")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| other.to_string()),
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// What the host declares

#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct HostDecl {
    #[serde(default)]
    pub tools: Vec<HostToolDecl>,
    #[serde(default)]
    pub checks: Vec<HostCheckDecl>,
    #[serde(default)]
    pub providers: Vec<String>,
    /// The host lands the result (after the harness's own landing step, if any).
    #[serde(default)]
    pub land: bool,
    /// Functions run at the run's hook points.
    #[serde(default)]
    pub hooks: Vec<HostHookDecl>,
}

impl HostDecl {
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
            && self.checks.is_empty()
            && self.providers.is_empty()
            && !self.land
            && self.hooks.is_empty()
    }
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct HostHookDecl {
    pub id: String,
    /// Events it runs on (`before_tool`, …).
    pub events: Vec<String>,
    /// Only these tools (before_tool / after_tool).
    #[serde(default)]
    pub tools: Vec<String>,
    /// A failure refuses instead of being skipped.
    #[serde(default)]
    pub fail_closed: bool,
}

pub struct HostHook {
    pub link: Rc<HostLink>,
    pub decl: HostHookDecl,
    pub events: Vec<Event>,
}

impl Hook for HostHook {
    fn id(&self) -> &str {
        &self.decl.id
    }
    fn wants(&self, event: Event, payload: &Value) -> bool {
        self.events.contains(&event) && tool_matches(&self.decl.tools, payload)
    }
    fn call(&mut self, event: Event, payload: &Value) -> Result<HookResult, String> {
        let reply = self.link.ask(json!({ "kind": "hook", "id": self.decl.id, "event": event.as_str(), "payload": payload }))?;
        HookResult::from_reply(event, reply)
    }
    fn fail_closed(&self) -> bool {
        self.decl.fail_closed
    }
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct HostToolDecl {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "empty_schema")]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
    /// What a call does to a named resource, so the context engine can drop stale copies.
    #[serde(default)]
    pub touches: Option<TouchDecl>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct TouchDecl {
    /// The argument that names the resource (`path`, `table`).
    pub arg: String,
    /// `read` (the result shows the whole resource) or `write` (the call changes it).
    pub mode: String,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct HostCheckDecl {
    pub id: String,
    /// Only for objective evidence: a hard failure blocks acceptance. Default soft.
    #[serde(default)]
    pub hard: bool,
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

// ---------------------------------------------------------------------------------------------
// The kernel's interfaces, answered by the host

pub struct HostModel {
    pub link: Rc<HostLink>,
    pub role: String,
}

impl ModelAdapter for HostModel {
    fn provider(&self) -> &str {
        "host"
    }

    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError> {
        let reply = self
            .link
            .ask(json!({ "kind": "model", "role": self.role, "request": req }))
            .map_err(ModelError::Fatal)?;
        if let Some(err) = reply.get("error").filter(|e| !e.is_null()) {
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| err.to_string());
            return Err(
                match err.get("kind").and_then(Value::as_str).unwrap_or("fatal") {
                    "transient" => ModelError::Transient(message),
                    "overflow" => ModelError::ContextOverflow(message),
                    "unsupported" => ModelError::Unsupported {
                        feature: err
                            .get("feature")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        message,
                    },
                    _ => ModelError::Fatal(message),
                },
            );
        }
        let body = reply.get("result").cloned().unwrap_or(reply);
        let mut result: StepResult = serde_json::from_value(body).map_err(|e| {
            ModelError::Fatal(format!("the host's model reply is not a step result: {e}"))
        })?;
        if result.model.is_empty() {
            result.model = req.model.clone();
        }
        Ok(result)
    }
}

pub struct HostTools {
    pub link: Rc<HostLink>,
    pub decls: Vec<HostToolDecl>,
}

pub fn tool_output(reply: Value) -> ToolOutput {
    if let Some(e) = error_of(&reply) {
        return ToolOutput::err(e);
    }
    match reply {
        Value::String(s) => ToolOutput::ok(s),
        Value::Null => ToolOutput::ok("(no output)"),
        Value::Object(ref o) if o.contains_key("content") => {
            let is_error = o.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let content = match &o["content"] {
                Value::String(s) => vec![Part::text(s.clone())],
                Value::Array(_) => serde_json::from_value::<Vec<Part>>(o["content"].clone())
                    .unwrap_or_else(|e| {
                        vec![Part::text(format!(
                            "(the host returned content the engine could not read: {e})"
                        ))]
                    }),
                other => vec![Part::text(other.to_string())],
            };
            ToolOutput { content, is_error }
        }
        other => ToolOutput::ok(serde_json::to_string_pretty(&other).unwrap_or_default()),
    }
}

impl ToolSet for HostTools {
    fn defs(&self) -> Vec<ToolDef> {
        self.decls
            .iter()
            .map(|t| {
                let d = ToolDef::new(&t.name, &t.description, t.input_schema.clone());
                if t.read_only {
                    d.read_only()
                } else {
                    d
                }
            })
            .collect()
    }

    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        match self
            .link
            .ask(json!({ "kind": "tool", "name": name, "input": input }))
        {
            Ok(reply) => tool_output(reply),
            Err(e) => ToolOutput::err(e),
        }
    }

    fn touch(&self, name: &str, input: &Value) -> Option<Touch> {
        let t = self
            .decls
            .iter()
            .find(|t| t.name == name)?
            .touches
            .as_ref()?;
        let key = input.get(&t.arg)?.as_str()?.to_string();
        Some(if t.mode == "write" {
            Touch::Write(key)
        } else {
            Touch::Read(key)
        })
    }
}

/// A host verdict in any of the accepted shapes.
pub fn verdict_of(reply: Value, id: &str, hard: bool) -> Verdict {
    if let Some(e) = error_of(&reply) {
        return Verdict::inconclusive("host_error", e);
    }
    let fail = |feedback: String, kind: Option<&str>, hard_override: Option<bool>| Verdict::Fail {
        hard: hard_override.unwrap_or(hard),
        kind: kind.unwrap_or("failed").to_string(),
        feedback,
    };
    match reply {
        Value::Bool(true) | Value::Null => Verdict::pass(),
        Value::Bool(false) => fail(format!("The check `{id}` failed."), None, None),
        Value::String(s) => fail(s, None, None),
        Value::Object(ref o) if o.contains_key("verdict") => serde_json::from_value(reply.clone())
            .unwrap_or_else(|e| Verdict::inconclusive("bad_verdict", e.to_string())),
        Value::Object(ref o) if o.contains_key("pass") => {
            if o["pass"].as_bool() == Some(true) {
                Verdict::Pass {
                    note: o
                        .get("note")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                }
            } else {
                let feedback = o
                    .get("feedback")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| format!("The check `{id}` failed."));
                // The declaration is the ceiling: a reply can make a hard check's failure soft, never the reverse.
                let reply_hard = o.get("hard").and_then(Value::as_bool).unwrap_or(true);
                fail(
                    feedback,
                    o.get("kind").and_then(Value::as_str),
                    Some(hard && reply_hard),
                )
            }
        }
        other => Verdict::inconclusive(
            "bad_verdict",
            format!("the host's reply is not a verdict: {other}"),
        ),
    }
}

pub struct HostCheck {
    pub link: Rc<HostLink>,
    pub decl: HostCheckDecl,
}

impl Check for HostCheck {
    fn id(&self) -> &str {
        &self.decl.id
    }
    fn run(&mut self, submission: &Value) -> Verdict {
        match self
            .link
            .ask(json!({ "kind": "check", "id": self.decl.id, "submission": submission }))
        {
            Ok(reply) => verdict_of(reply, &self.decl.id, self.decl.hard),
            Err(e) => Verdict::inconclusive("host_gone", e),
        }
    }
}

pub struct HostProvider {
    pub link: Rc<HostLink>,
    pub name: String,
}

impl ContextProvider for HostProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn pack(&mut self, task: &str, budget_tokens: usize) -> Option<String> {
        let reply = self.link.ask(json!({ "kind": "provide", "name": self.name, "task": task, "budget_tokens": budget_tokens })).ok()?;
        match reply {
            Value::String(s) if !s.trim().is_empty() => Some(s),
            _ => None,
        }
    }
}

pub struct HostStore {
    pub link: Rc<HostLink>,
}

impl LongTermStore for HostStore {
    fn recall(&mut self, query: &str, k: usize) -> Vec<String> {
        match self
            .link
            .ask(json!({ "kind": "recall", "query": query, "k": k }))
        {
            Ok(Value::Array(items)) => items
                .into_iter()
                .filter_map(|v| v.as_str().map(String::from))
                .take(k)
                .collect(),
            _ => Vec::new(),
        }
    }
    fn remember(&mut self, lesson: &Lesson) {
        let _ = self.link.ask(json!({ "kind": "remember", "lesson": { "text": lesson.text, "key": lesson.key, "tags": lesson.tags } }));
    }
}

/// A journal store that also shows every event to the host as it is written.
pub struct ProgressStore<S: JournalStore> {
    pub inner: S,
    pub link: Rc<HostLink>,
}

impl<S: JournalStore> JournalStore for ProgressStore<S> {
    fn load(&self) -> Vec<Value> {
        self.inner.load()
    }
    fn append(&self, event: &Value) -> Result<(), String> {
        self.inner.append(event)?;
        // Progress is advisory: a host that is gone does not fail the run's journal.
        let _ = self.link.ask(json!({ "kind": "event", "event": event }));
        Ok(())
    }
}

/// Add the host's tools, checks, providers, hooks and landing step to a harness.
pub fn attach(h: &mut Harness, decl: &HostDecl, link: &Rc<HostLink>) -> Result<(), String> {
    for d in &decl.hooks {
        let events = d
            .events
            .iter()
            .map(|e| Event::parse(e))
            .collect::<Result<Vec<_>, _>>()?;
        h.hooks.push(Box::new(HostHook {
            link: link.clone(),
            decl: d.clone(),
            events,
        }));
    }
    if !decl.tools.is_empty() {
        h.toolsets.push(Box::new(HostTools {
            link: link.clone(),
            decls: decl.tools.clone(),
        }));
    }
    for c in &decl.checks {
        h.checks.push(Box::new(HostCheck {
            link: link.clone(),
            decl: c.clone(),
        }));
    }
    for p in &decl.providers {
        h.providers.push(Box::new(HostProvider {
            link: link.clone(),
            name: p.clone(),
        }));
    }
    if decl.land {
        let mut inner = h.land.take();
        let l = link.clone();
        h.land = Some(Box::new(move |sub, support| {
            let landed = match inner.as_mut() {
                Some(f) => Some(f(sub, support)?),
                None => None,
            };
            let reply = l.ask(json!({ "kind": "land", "submission": sub, "support": support.as_str(), "landed": landed }))?;
            if let Some(e) = error_of(&reply) {
                return Err(e);
            }
            Ok(match (reply, landed) {
                (Value::Null, Some(l)) => l,
                (r, _) => r,
            })
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_in_every_accepted_shape() {
        assert_eq!(verdict_of(json!(true), "c", false), Verdict::pass());
        assert!(matches!(
            verdict_of(json!(false), "c", true),
            Verdict::Fail { hard: true, .. }
        ));
        assert!(
            matches!(verdict_of(json!("too long"), "c", false), Verdict::Fail { hard: false, ref feedback, .. } if feedback == "too long")
        );
        assert!(
            matches!(verdict_of(json!({"pass": false, "feedback": "no", "kind": "k"}), "c", true), Verdict::Fail { hard: true, ref kind, .. } if kind == "k")
        );
        assert!(matches!(
            verdict_of(json!({"pass": false, "hard": false}), "c", true),
            Verdict::Fail { hard: false, .. }
        ));
        assert!(
            matches!(
                verdict_of(json!({"pass": false, "hard": true}), "c", false),
                Verdict::Fail { hard: false, .. }
            ),
            "a soft check cannot become hard"
        );
        assert!(matches!(
            verdict_of(
                json!({"verdict": "inconclusive", "kind": "x", "detail": "y"}),
                "c",
                false
            ),
            Verdict::Inconclusive { .. }
        ));
        assert!(matches!(
            verdict_of(json!({"error": "boom"}), "c", true),
            Verdict::Inconclusive { .. }
        ));
        assert!(matches!(
            verdict_of(json!(42), "c", true),
            Verdict::Inconclusive { .. }
        ));
    }

    #[test]
    fn tool_replies_in_every_accepted_shape() {
        assert_eq!(tool_output(json!("hi")), ToolOutput::ok("hi"));
        assert!(tool_output(json!({"error": "nope"})).is_error);
        assert!(tool_output(json!({"content": "x", "is_error": true})).is_error);
        let img = tool_output(
            json!({"content": [{"type": "text", "text": "a"}, {"type": "image", "media_type": "image/png", "data": "AAAA"}]}),
        );
        assert_eq!(img.content.len(), 2);
        assert!(tool_output(json!({"rows": 3}))
            .text()
            .contains("\"rows\": 3"));
    }
}
