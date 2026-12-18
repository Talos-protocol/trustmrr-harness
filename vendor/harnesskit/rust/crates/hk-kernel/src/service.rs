//! The external driver: a harness for an agent that brings its own loop (Codex, Claude Code,
//! Cursor, any MCP host).
//!
//! The agent decides every step and calls the harness's tools; the kernel supplies everything
//! around those decisions that does not need the loop:
//! - **context up front**: [`Service::start`] returns the task, the environment's observation,
//!   each provider's pack and recalled memory, as one brief;
//! - **the environment's tools**, with argument coercion, near-miss names, repeat blocking,
//!   long results shortened to an artifact, and every call journaled;
//! - **the submission**: checks with the same hard / soft / inconclusive policy as the kernel's
//!   own loop, feedback for another attempt, then landing and long-term memory;
//! - **never empty-handed**: [`Service::finish`] (called when the agent stops) settles on the
//!   last submission or the harness's fallback and lands it.
//!
//! What stays with the agent: its loop, its context window, its model and sampling. The journal
//! uses the same events as the kernel's loop (`run.started` records `driver: "external"`).

use crate::agent::{
    apply_after_tool, args_line, collect_tools, decide, fire, run_checks, Route, Tooling,
};
use crate::context::{artifact_tool_call, head_line, ContextEngine, ContextOptions, ResultMeta};
use crate::control::{Action, POINT_CHECK_FAILED};
use crate::harness::Harness;
use crate::hooks::Event;
use crate::journal::{hash_value, short_hash, Journal, RunError};
use crate::memory::{RunSummary, StepEvent};
use crate::model::ToolSpec;
use crate::tool::{closest_name, coerce_arguments, ToolOutput};
use crate::verify::{AttemptVerdicts, Support};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// What a submission came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Submitted {
    /// Accepted: the run is finished.
    Accepted {
        support: Support,
        landed: Option<Value>,
    },
    /// Not accepted yet: the feedback, and how many attempts are left.
    Feedback { text: String, attempts_left: usize },
    /// Hard checks still failed after the last attempt: recorded as rejected, the run is finished.
    Rejected { text: String, landed: Option<Value> },
}

pub struct Service<'h> {
    h: &'h mut Harness,
    journal: Journal,
    tooling: Tooling,
    ctx: ContextEngine,
    task: String,
    started: bool,
    finished: bool,
    attempts: usize,
    soft_round: u64,
    failure_counts: BTreeMap<String, usize>,
    last_submission: Option<(Value, AttemptVerdicts)>,
    accepted: Option<(Value, Support)>,
    landed: Option<Value>,
    calls: usize,
    last_print: String,
    repeat_run: usize,
    /// Size of the brief `start` returned: it is read again on every turn of the session.
    brief_chars: usize,
}

impl<'h> Service<'h> {
    pub fn new(h: &'h mut Harness, journal: Journal) -> Result<Service<'h>, RunError> {
        let tooling = collect_tools(h)?;
        // The agent manages its own context: results are only shortened, with the full text kept as an artifact.
        let ctx = ContextEngine::new(ContextOptions::default(), usize::MAX / 4, 3.5, 12_000);
        Ok(Service {
            h,
            journal,
            tooling,
            ctx,
            task: String::new(),
            started: false,
            finished: false,
            attempts: 0,
            soft_round: 0,
            failure_counts: BTreeMap::new(),
            last_submission: None,
            accepted: None,
            landed: None,
            calls: 0,
            last_print: String::new(),
            repeat_run: 0,
            brief_chars: 0,
        })
    }

    pub fn started(&self) -> bool {
        self.started
    }
    pub fn finished(&self) -> bool {
        self.finished
    }
    pub fn harness_name(&self) -> &str {
        &self.h.name
    }
    pub fn instructions(&self) -> &str {
        &self.h.instructions
    }
    pub fn finish_name(&self) -> Option<&str> {
        self.h.finish.as_ref().map(|f| f.name.as_str())
    }

    /// The harness's tools as the agent sees them: the environment's, the harness's own, `artifact_read`, and the finish tool.
    /// Memory tools are left out: the agent keeps its own notes.
    pub fn tool_defs(&self) -> Vec<crate::tool::ToolDef> {
        self.tooling
            .defs
            .iter()
            .filter(|d| !matches!(self.tooling.routes.get(&d.spec.name), Some(Route::Memory)))
            .cloned()
            .collect()
    }

    pub fn tools(&self) -> Vec<ToolSpec> {
        self.tooling
            .defs
            .iter()
            .filter(|d| !matches!(self.tooling.routes.get(&d.spec.name), Some(Route::Memory)))
            .map(|d| d.spec.clone())
            .collect()
    }

    /// Open the run and return the brief: the task and everything code worked out for it.
    pub fn start(&mut self, task: &str, agent: &str) -> Result<String, RunError> {
        if self.started {
            return Err(RunError::Activity("the run is already started".into()));
        }
        self.started = true;
        self.task = task.trim().to_string();
        let names: Vec<String> = self.tools().iter().map(|t| t.name.clone()).collect();
        self.journal.emit(
            "run.started",
            json!({
                "harness": self.h.name, "version": self.h.version, "engine": concat!("hk-kernel/", env!("CARGO_PKG_VERSION")),
                "driver": "external", "agent": agent, "controller": self.h.controller.id(), "memory": self.h.memory.name(),
                "environment": self.h.env.name(), "tools": names, "checks": self.h.checks.iter().map(|c| c.id().to_string()).collect::<Vec<_>>(),
                "task_hash": hash_value(&json!(self.task)),
            }),
        )?;
        let started = fire(
            self.h,
            &mut self.journal,
            Event::RunStart,
            json!({ "task": self.task, "harness": self.h.name, "agent": agent }),
            None,
        )?;
        let h = &mut *self.h;
        let mut brief = String::new();
        let observation: String = self
            .journal
            .activity("env.observe", &json!({}), || Ok(h.env.observe()))?;
        if !observation.trim().is_empty() {
            brief.push_str(&format!("## Environment\n{}\n\n", observation.trim()));
        }
        let count = h.providers.iter().filter(|p| p.budgeted()).count().max(1);
        let mut packs = Vec::new();
        for p in h.providers.iter_mut() {
            let name = p.name().to_string();
            let budget = 6_000 / count;
            let t = self.task.clone();
            let pack: Option<String> = self.journal.activity(
                &format!("provider:{name}"),
                &json!({ "budget": budget }),
                || Ok(p.pack(&t, budget)),
            )?;
            if let Some(text) = pack.filter(|t| !t.trim().is_empty()) {
                packs.push((name, text));
            }
        }
        if !packs.is_empty() {
            brief.push_str("## Context gathered by the harness\nFound by search, not by understanding the task: a starting point to verify.\n");
            for (name, text) in &packs {
                brief.push_str(&format!("\n### {name}\n{}\n", text.trim()));
            }
            brief.push('\n');
        }
        let t = self.task.clone();
        let recalled: Option<String> = self.journal.activity(
            "memory.recall",
            &json!({ "policy": h.memory.name() }),
            || Ok(h.memory.recall(&t)),
        )?;
        if let Some(r) = recalled.filter(|r| !r.trim().is_empty()) {
            brief.push_str(&format!("## Recalled from earlier runs\n{}\n\n", r.trim()));
        }
        if let Some(c) = started.context_text() {
            brief.push_str(&format!("## From the project's hooks\n{}\n\n", c.trim()));
        }
        match h.finish.as_ref() {
            Some(f) => brief.push_str(&format!("## Finishing\nWhen the task is done, call `{}`. The harness checks the result; if a check fails you get the reason and can fix it and call it again.", f.name)),
            None => brief.push_str("## Finishing\nWhen the task is done, give your final answer."),
        }
        // What the brief costs: every character of it is read again on every turn of the session.
        self.brief_chars = brief.len();
        self.journal.emit("case.updated", json!({
            "brief_chars": brief.len(), "brief_tokens_est": brief.len() / 4,
            "providers": packs.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
            "provider_chars": packs.iter().map(|(n, t)| json!({ "name": n, "chars": t.len() })).collect::<Vec<_>>(),
        }))?;
        Ok(brief.trim().to_string())
    }

    /// Run one of the harness's tools for the agent.
    pub fn call(&mut self, raw_name: &str, raw_input: &Value) -> Result<ToolOutput, RunError> {
        if self.finished {
            return Ok(ToolOutput::err(
                "This run is finished: the result was submitted.",
            ));
        }
        self.calls += 1;
        let call_id = format!("x{}", self.calls);
        self.journal.emit(
            "tool.call",
            json!({ "call_id": call_id, "name": raw_name, "input": raw_input }),
        )?;
        let names: Vec<String> = self
            .tooling
            .defs
            .iter()
            .map(|d| d.spec.name.clone())
            .collect();
        let mut note = String::new();
        let name = if self.tooling.routes.contains_key(raw_name) {
            raw_name.to_string()
        } else if let Some(n) = closest_name(raw_name, names.iter().map(String::as_str)) {
            note = format!("[ran as `{n}`: there is no tool named `{raw_name}`]\n");
            n.to_string()
        } else {
            return self.result(
                &call_id,
                ToolOutput::err(format!(
                    "There is no tool named `{raw_name}`. The tools are: {}.",
                    names.join(", ")
                )),
            );
        };
        if matches!(self.tooling.routes[&name], Route::Finish) {
            return self.result(
                &call_id,
                ToolOutput::err(format!("Submit with `{name}` through the submission tool.")),
            );
        }
        let def = self
            .tooling
            .def(&name)
            .expect("routed tool has a definition")
            .clone();
        let input = match coerce_arguments(&def.spec, raw_input) {
            Ok(v) => v,
            Err(e) => return self.result(&call_id, ToolOutput::err(e)),
        };
        let pre = fire(
            self.h,
            &mut self.journal,
            Event::BeforeTool,
            json!({ "tool": name, "input": input, "read_only": def.read_only }),
            Some("input"),
        )?;
        if let Some((hook, why)) = pre.denied {
            return self.result(
                &call_id,
                ToolOutput::err(format!(
                    "Not run: the project's `{hook}` hook refused this call. {why}"
                )),
            );
        }
        if let Some(c) = pre.context_text() {
            note.push_str(&format!("[harness] {c}\n"));
        }
        let input = match pre.input {
            Some(v) => coerce_arguments(&def.spec, &v).unwrap_or(v),
            None => input,
        };
        let print = short_hash(&format!("{name} {input}"));
        self.repeat_run = if print == self.last_print {
            self.repeat_run + 1
        } else {
            1
        };
        self.last_print = print;
        if self.repeat_run >= 3 {
            return self.result(&call_id, ToolOutput::err(format!("Not run: this is the same call {} times in a row ({name} with identical arguments), and it gave the same result each time. Do something different.", self.repeat_run)));
        }
        let touch = match self.tooling.routes[&name] {
            Route::Env => self.h.env.touch(&name, &input),
            Route::Set(i) => self.h.toolsets[i].touch(&name, &input),
            _ => None,
        };
        let route = match self.tooling.routes[&name] {
            Route::Env => 0,
            Route::Set(i) => i + 1,
            Route::Artifact => usize::MAX,
            _ => usize::MAX - 1,
        };
        let (h, ctx) = (&mut *self.h, &self.ctx);
        let out: ToolOutput = self.journal.activity(&format!("tool:{name}"), &input, || {
            Ok(match route {
                0 => h.env.call(&name, &input),
                usize::MAX => artifact_tool_call(&ctx.artifacts, &input, 12_000),
                r if r < usize::MAX - 1 => h.toolsets[r - 1].call(&name, &input),
                _ => h
                    .memory
                    .call(&name, &input)
                    .unwrap_or_else(|| ToolOutput::err(format!("Unknown tool: {name}"))),
            })
        })?;
        let post = fire(
            self.h,
            &mut self.journal,
            Event::AfterTool,
            json!({ "tool": name, "input": input, "output": out.text(), "is_error": out.is_error }),
            None,
        )?;
        let out = apply_after_tool(out, &post);
        let args = args_line(&input);
        let (mut out, artifact) = self.ctx.admit(&name, &args, out);
        if !note.is_empty() {
            out.content.insert(0, crate::message::Part::text(note));
        }
        self.h.memory.observe(&StepEvent {
            turn: self.calls,
            tool: &name,
            input: &input,
            output: &out,
            touch: touch.as_ref(),
        });
        self.ctx.record(ResultMeta {
            call_id: call_id.clone(),
            tool: name.clone(),
            args,
            turn: self.calls,
            chars: out.text().len(),
            read_only: def.read_only,
            keep: def.keep,
            touch,
            is_error: out.is_error,
            has_image: false,
            head: head_line(&out),
            artifact,
        });
        self.result(&call_id, out)
    }

    fn result(&mut self, call_id: &str, out: ToolOutput) -> Result<ToolOutput, RunError> {
        self.journal.emit(
            "tool.result",
            json!({ "call_id": call_id, "is_error": out.is_error, "content": out.text() }),
        )?;
        Ok(out)
    }

    /// The agent submits its result: check it, and accept, give feedback, or record it as rejected.
    pub fn submit(&mut self, raw: &Value) -> Result<Submitted, RunError> {
        if self.finished {
            return Ok(Submitted::Feedback {
                text: "This run is already finished.".into(),
                attempts_left: 0,
            });
        }
        let Some(f) = self.h.finish.as_ref() else {
            return Err(RunError::Activity("this harness has no finish tool".into()));
        };
        let spec = ToolSpec {
            name: f.name.clone(),
            description: f.description.clone(),
            input_schema: f.schema.clone(),
        };
        let shaped = match (
            &f.repair,
            coerce_arguments(
                &ToolSpec {
                    input_schema: json!({ "type": "object" }),
                    ..spec.clone()
                },
                raw,
            ),
        ) {
            (Some(repair), Ok(c)) => repair(c),
            _ => raw.clone(),
        };
        let submission = match coerce_arguments(&spec, &shaped) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Submitted::Feedback {
                    text: e,
                    attempts_left: self.h.budgets.max_attempts.saturating_sub(self.attempts),
                })
            }
        };
        let pre = fire(
            self.h,
            &mut self.journal,
            Event::BeforeSubmit,
            json!({ "submission": submission, "attempt": self.attempts + 1 }),
            Some("submission"),
        )?;
        if let Some((hook, why)) = pre.denied {
            return Ok(Submitted::Feedback {
                text: format!("Not checked yet: the project's `{hook}` hook sent this back. {why}"),
                attempts_left: self.h.budgets.max_attempts.saturating_sub(self.attempts),
            });
        }
        let submission = pre.input.unwrap_or(submission);
        self.journal.emit("tool.call", json!({ "call_id": format!("submit{}", self.attempts + 1), "name": spec.name, "input": submission }))?;
        self.attempts += 1;
        let verdicts = run_checks(self.h, &mut self.journal, &submission, self.attempts)?;
        let support = verdicts.support();
        let checked = fire(
            self.h,
            &mut self.journal,
            Event::AfterCheck,
            json!({ "submission": submission, "attempt": self.attempts, "support": support.as_str(),
                    "hard": verdicts.hard.iter().map(|(c, k, _)| format!("{c}:{k}")).collect::<Vec<_>>(),
                    "soft": verdicts.soft.iter().map(|(c, k, _)| format!("{c}:{k}")).collect::<Vec<_>>() }),
            None,
        )?;
        let extra = checked
            .context_text()
            .map(|c| format!("\n[harness] {c}"))
            .unwrap_or_default();
        let max = self.h.budgets.max_attempts;
        if !verdicts.hard.is_empty() {
            let (check, kind, _) = &verdicts.hard[0];
            let n = self
                .failure_counts
                .entry(format!("{check}:{kind}"))
                .or_default();
            *n += 1;
            let repeated = *n >= 2;
            let mut text = format!(
                "Not accepted (attempt {} of {max}).\n{}",
                self.attempts,
                verdicts.feedback()
            );
            if repeated {
                text.push_str("\nThis is the same failure again. Fixing it the same way will not work: re-read the task and the failure, and change your approach.");
            }
            text.push_str(&extra);
            self.last_submission = Some((submission, verdicts));
            if self.attempts >= max {
                let landed = self.settle("hard checks still failed after the last attempt")?;
                return Ok(Submitted::Rejected {
                    text: format!(
                        "{text}\nNo attempts are left: the result was recorded as rejected."
                    ),
                    landed,
                });
            }
            return Ok(Submitted::Feedback {
                text,
                attempts_left: max - self.attempts,
            });
        }
        if !verdicts.soft.is_empty() {
            self.soft_round += 1;
            let (check, kind, _) = verdicts.soft[0].clone();
            let d = decide(
                self.h,
                &mut self.journal,
                POINT_CHECK_FAILED,
                json!({ "check": check, "kind": kind, "hard": false, "attempt": self.attempts, "soft_round": self.soft_round }),
            )?;
            if !matches!(d, Action::Accept(_) | Action::Continue) {
                let text = format!("Before this is accepted, look at these (they may be wrong; fix what is real, then submit again, or submit unchanged if they are wrong):\n{}{extra}", verdicts.feedback());
                self.last_submission = Some((submission, verdicts));
                return Ok(Submitted::Feedback {
                    text,
                    attempts_left: max.saturating_sub(self.attempts),
                });
            }
        }
        self.accepted = Some((submission, support));
        let landed = self.settle("")?;
        Ok(Submitted::Accepted { support, landed })
    }

    /// End the run when the agent stops: settle on the best result there is and land it.
    /// Returns the run's result record. Does nothing more after the run is finished.
    pub fn finish(&mut self, reason: &str) -> Result<Value, RunError> {
        if !self.finished {
            if !self.started {
                let t = self.task.clone();
                self.start(&t, "unknown")?;
            }
            self.settle(reason)?;
        }
        Ok(self.result_record())
    }

    pub fn result_record(&self) -> Value {
        json!({
            "harness": self.h.name,
            "outcome": if self.accepted.is_some() { "finished" } else { "exhausted" },
            "support": self.final_support().map(|s| s.as_str()),
            "attempts": self.attempts,
            "tool_calls": self.calls,
            "submission": self.accepted.as_ref().map(|(v, _)| v.clone()).or_else(|| self.last_submission.as_ref().map(|(v, _)| v.clone())),
            "landed": self.landed,
            "environment": self.h.env.name(),
            "proof_checks": self.h.proof,
            "brief_chars": self.brief_chars,
        })
    }

    fn final_support(&self) -> Option<Support> {
        match (&self.accepted, &self.last_submission) {
            (Some((_, s)), _) => Some(*s),
            (None, Some((_, v))) => Some(v.support().min(Support::Unverified)),
            (None, None) => self.landed.as_ref().map(|_| Support::Unverified),
        }
    }

    fn settle(&mut self, reason: &str) -> Result<Option<Value>, RunError> {
        let mut result: Option<(Value, Support)> = self.accepted.clone();
        if result.is_none() {
            if let Some((v, verdicts)) = &self.last_submission {
                result = Some((v.clone(), verdicts.support().min(Support::Unverified)));
            } else if let Some(fallback) = self.h.fallback.as_mut() {
                let produced: Option<Value> =
                    self.journal
                        .activity("fallback", &json!({}), || Ok(fallback()))?;
                result = produced.map(|v| (v, Support::Unverified));
            }
        }
        let mut landed = None;
        let mut why = reason.to_string();
        if let (Some((submission, support)), Some(land)) = (result.as_ref(), self.h.land.as_mut()) {
            match self.journal.activity::<Value, _>(
                "land",
                &json!({ "support": support.as_str() }),
                || land(submission, *support),
            ) {
                Ok(v) => landed = Some(v),
                Err(RunError::Activity(m)) => {
                    why = if why.is_empty() {
                        format!("landing the result failed: {m}")
                    } else {
                        format!("{why}; landing the result failed: {m}")
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if let (Some((submission, support)), Some(f)) = (result.as_ref(), self.h.lessons.as_mut()) {
            let lessons = f(submission, *support);
            self.h.memory.finish(&RunSummary {
                task: self.task.clone(),
                outcome: if self.accepted.is_some() {
                    "finished".into()
                } else {
                    "exhausted".into()
                },
                support: support.as_str().into(),
                steps: self.calls,
                lessons,
            });
        }
        self.landed = landed.clone();
        self.finished = true;
        let support = result.as_ref().map(|(_, s)| s.as_str());
        fire(
            self.h,
            &mut self.journal,
            Event::RunEnd,
            json!({ "outcome": if self.accepted.is_some() { "finished" } else { "exhausted" }, "support": support, "reason": why,
                    "submission": result.as_ref().map(|(v, _)| v.clone()), "landed": landed }),
            None,
        )?;
        self.journal.emit("run.finished", json!({ "outcome": if self.accepted.is_some() { "finished" } else { "exhausted" }, "support": support, "reason": why, "attempts": self.attempts, "tool_calls": self.calls, "landed": landed, "has_result": result.is_some(), "driver": "external" }))?;
        Ok(landed)
    }
}
