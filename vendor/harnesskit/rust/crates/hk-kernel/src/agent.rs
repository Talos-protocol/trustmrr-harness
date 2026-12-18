//! The run loop.
//!
//! One conversation, held by one model, from the task to an accepted result. Around the
//! model's decisions the loop does what code does better than a model, and more of it the
//! weaker the model is: it front-loads context, repairs and coerces tool calls, recovers
//! calls written as text, blocks repeated calls, keeps the view inside the window, detects
//! a stuck run and brings in the advisor, forces a finish when steps run out, verifies the
//! result with checks that block only on objective evidence, and never ends empty-handed
//! when a result exists.

use crate::context::{
    artifact_tool_call, artifact_tool_def, clip, head_line, ContextEngine, ResultMeta,
};
use crate::control::{Action, POINT_BEFORE_ACCEPT, POINT_CHECK_FAILED, POINT_START, POINT_STEP};
use crate::harness::{Harness, Models};
use crate::hooks::{Event, Fired};
use crate::journal::{hash_value, short_hash, Journal, RunError};
use crate::memory::{RunSummary, StepEvent};
use crate::message::{message_chars, Message, Part, Role};
use crate::model::{
    ModelError, ModelHandle, StepRequest, StepResult, Stop, SystemBlock, ToolChoice, ToolSpec,
    Usage,
};
use crate::profile::{CacheMode, ModelProfile, Tier};
use crate::tool::{closest_name, coerce_arguments, repair_json, EnvStatus, ToolDef, ToolOutput};
use crate::verify::{AttemptVerdicts, Support, Verdict};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The model finished and the result was accepted.
    Finished,
    /// Steps, tokens, time or attempts ran out; the result (if any) is the best the run had.
    Exhausted,
    /// The environment ended the episode.
    EnvDone,
    /// The controller stopped the run.
    Stopped,
    /// The model refused.
    Refused,
    /// The model endpoint failed in a way retries did not fix.
    Error,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub seed: u64,
    /// Write every request sent to the model as `step-<n>.json` in this directory: exactly
    /// what the model saw on each step. Not part of the journal; skipped on replay.
    pub trace_dir: Option<std::path::PathBuf>,
    /// Set from another thread to stop the run at the next step boundary (outcome `stopped`).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            seed: 1,
            trace_dir: None,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub outcome: Outcome,
    /// How well the result is supported by its checks. None when there is no result.
    pub support: Option<Support>,
    pub submission: Option<Value>,
    /// What the harness's `land` hook returned.
    pub landed: Option<Value>,
    pub final_text: String,
    pub steps: usize,
    pub usage: Usage,
    pub usage_by_model: BTreeMap<String, Usage>,
    pub consults: usize,
    pub reason: String,
}

/// What a model call produced, as journaled.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CallOutcome {
    Ok { result: StepResult },
    Overflow { message: String },
    Unsupported { feature: String, message: String },
}

pub(crate) enum Route {
    Env,
    Set(usize),
    Memory,
    Artifact,
    Finish,
}

pub(crate) struct Tooling {
    pub(crate) defs: Vec<ToolDef>,
    pub(crate) routes: BTreeMap<String, Route>,
}

impl Tooling {
    pub(crate) fn specs(&self) -> Vec<ToolSpec> {
        self.defs.iter().map(|d| d.spec.clone()).collect()
    }
    pub(crate) fn def(&self, name: &str) -> Option<&ToolDef> {
        self.defs.iter().find(|d| d.spec.name == name)
    }
}

pub(crate) fn collect_tools(h: &Harness) -> Result<Tooling, RunError> {
    let mut defs = Vec::new();
    let mut routes = BTreeMap::new();
    let mut add = |d: ToolDef, r: Route, defs: &mut Vec<ToolDef>| -> Result<(), RunError> {
        if routes.contains_key(&d.spec.name) {
            return Err(RunError::Activity(format!(
                "tool `{}` is declared more than once (providers reject duplicate tool names)",
                d.spec.name
            )));
        }
        routes.insert(d.spec.name.clone(), r);
        defs.push(d);
        Ok(())
    };
    for d in h.env.defs() {
        add(d, Route::Env, &mut defs)?;
    }
    for (i, s) in h.toolsets.iter().enumerate() {
        for d in s.defs() {
            add(d, Route::Set(i), &mut defs)?;
        }
    }
    for d in h.memory.defs() {
        add(d, Route::Memory, &mut defs)?;
    }
    add(artifact_tool_def(), Route::Artifact, &mut defs)?;
    if let Some(f) = &h.finish {
        add(
            ToolDef::new(&f.name, &f.description, f.schema.clone()).keep(),
            Route::Finish,
            &mut defs,
        )?;
    }
    Ok(Tooling { defs, routes })
}

/// How-to-work guidance, by what the model can do. Stable for the run (it is in the cached prefix).
fn working_rules(profile: &ModelProfile, finish: Option<&str>, has_note: bool) -> String {
    let mut r: Vec<String> = Vec::new();
    if profile.tier == Tier::Weak {
        r.push("Work in small steps: after each tool result, decide the one next action.".into());
    }
    if profile.parallel_tool_calls {
        r.push("Independent tool calls (several reads or searches) can go in one step.".into());
    } else {
        r.push("Make one tool call per step and wait for its result.".into());
    }
    r.push("Tool arguments are one JSON object that matches the tool's schema.".into());
    r.push("Copy paths, names, numbers and quoted text exactly from tool results; never write them from memory.".into());
    r.push("Do not repeat a call that already gave you its answer. If a call fails, read the error and change the call.".into());
    if profile.tier != Tier::Strong {
        r.push(
            "Do what the task states. Do not add features, files or changes it did not ask for."
                .into(),
        );
        r.push("Before finishing, re-read the task and check each thing it asks for against what you produced.".into());
    }
    if has_note {
        r.push("Older steps are removed from this conversation when it grows long. Save what you must remember with `note`.".into());
    }
    match finish {
        Some(f) => r.push(format!(
            "Finish only by calling `{f}`. A reply without that call is not a result."
        )),
        None => r.push("When you are done, reply with your final answer and no tool call.".into()),
    }
    format!(
        "## How to work\n{}",
        r.iter()
            .map(|l| format!("- {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// A tool call the model wrote as text instead of making it: a `<tool_call>` block or a JSON
/// object naming an offered tool. Returns the name and arguments.
fn text_tool_call(text: &str, names: &[String]) -> Option<(String, Value)> {
    let candidates: Vec<&str> = match (text.find("<tool_call>"), text.find("</tool_call>")) {
        (Some(a), Some(b)) if b > a => vec![&text[a + 11..b]],
        _ => {
            let mut v = Vec::new();
            if let Some(i) = text.find("```") {
                v.push(&text[i..]);
            }
            if let Some(i) = text.find('{') {
                v.push(&text[i..]);
            }
            v
        }
    };
    for c in candidates {
        let Some(v) = serde_json::from_str::<Value>(c.trim())
            .ok()
            .or_else(|| repair_json(c))
        else {
            continue;
        };
        let name = v
            .get("name")
            .or_else(|| v.get("tool"))
            .or_else(|| v.get("function"))
            .and_then(Value::as_str);
        let args = v
            .get("arguments")
            .or_else(|| v.get("parameters"))
            .or_else(|| v.get("input"))
            .or_else(|| v.get("args"));
        if let (Some(name), Some(args)) = (name, args) {
            if names.iter().any(|n| n == name) {
                let args = match args {
                    Value::String(s) => serde_json::from_str(s)
                        .ok()
                        .or_else(|| repair_json(s))
                        .unwrap_or(Value::Null),
                    other => other.clone(),
                };
                return Some((name.to_string(), args));
            }
        }
    }
    None
}

fn call_model(handle: &ModelHandle, req: &StepRequest) -> Result<CallOutcome, String> {
    let mut delay_ms = 1_000u64;
    let mut last = String::new();
    for attempt in 0..5 {
        match handle.adapter.step(req) {
            Ok(result) => return Ok(CallOutcome::Ok { result }),
            Err(ModelError::ContextOverflow(message)) => {
                return Ok(CallOutcome::Overflow { message })
            }
            Err(ModelError::Unsupported { feature, message }) => {
                return Ok(CallOutcome::Unsupported { feature, message })
            }
            Err(ModelError::Fatal(m)) => return Err(m),
            Err(ModelError::Transient(m)) => {
                last = m;
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    delay_ms = (delay_ms * 2).min(30_000);
                }
            }
        }
    }
    Err(format!("the model endpoint kept failing: {last}"))
}

struct Advice<'a> {
    reason: &'a str,
    task: &'a str,
    trace: Vec<String>,
    working: Option<String>,
    latest: String,
    material: String,
}

fn consult(
    journal: &mut Journal,
    advisor: &ModelHandle,
    a: Advice,
    step: usize,
    usage: &mut Usage,
    by_model: &mut BTreeMap<String, Usage>,
) -> Result<String, RunError> {
    let ask = match a.reason {
        "plan" => "The agent has not started. Give it a short plan: where to look first, the approach, and the one mistake most likely on this task. Under 200 words.",
        "review" => "The agent says it is finished. Check its result against the task. If it is right, reply with the single word APPROVE. If not, list each concrete problem and what to change, most important first. Under 200 words.",
        _ => "The agent is stuck: its recent steps repeat or fail. Say what it is getting wrong and give the next one to three concrete actions. Under 200 words.",
    };
    let mut user = format!("## Task given to the agent\n{}\n", clip(a.task, 8_000));
    if !a.trace.is_empty() {
        user.push_str(&format!(
            "\n## What the agent did (most recent last)\n{}\n",
            a.trace
                .iter()
                .map(|l| format!("- {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if let Some(w) = &a.working {
        user.push_str(&format!("\n{w}\n"));
    }
    if !a.latest.is_empty() {
        user.push_str(&format!(
            "\n## Latest result the agent saw\n{}\n",
            clip(&a.latest, 4_000)
        ));
    }
    if !a.material.is_empty() {
        user.push_str(&format!(
            "\n## The agent's result\n{}\n",
            clip(&a.material, 12_000)
        ));
    }
    user.push_str(&format!("\n## Your job\n{ask}"));
    let req = StepRequest {
        model: advisor.model.clone(),
        system: vec![SystemBlock {
            text: "You advise a less capable AI agent that is doing a task with tools. You cannot use the tools yourself. Be specific: name files, functions, commands and values. Do not restate the task. Do not do the task for the agent.".into(),
            cache: false,
        }],
        messages: vec![Message::user(user)],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
        max_output_tokens: advisor.profile.max_output_tokens.min(2_000),
        temperature: advisor.profile.temperature,
        seed: None,
        effort: advisor.profile.effort.clone(),
        cache_history: false,
        parallel_tool_calls: false,
        strict_tools: false,
    };
    let input = json!({ "reason": a.reason, "request": hash_value(&serde_json::to_value(&req).unwrap_or(Value::Null)) });
    let result: StepResult = journal.activity("advisor.consult", &input, || {
        match call_model(advisor, &req)? {
            CallOutcome::Ok { result } => Ok(result),
            CallOutcome::Overflow { message } | CallOutcome::Unsupported { message, .. } => {
                Err(message)
            }
        }
    })?;
    journal.emit("model.response", json!({ "phase": "advisor", "step": step, "stop": result.stop, "usage": result.usage, "model": result.model, "reason": a.reason }))?;
    usage.add(&result.usage);
    by_model
        .entry(result.model.clone())
        .or_default()
        .add(&result.usage);
    Ok(result.message.text().trim().to_string())
}

fn advice_text(reason: &str, advice: &str) -> String {
    let what = match reason {
        "plan" => "A plan from a senior reviewer",
        "review" => "A review of your result by a senior reviewer",
        _ => "Advice from a senior reviewer who looked at your recent steps",
    };
    format!("[{what}. Weigh it and verify it yourself; it may be wrong.]\n{advice}")
}

fn is_advisory(list: &[String], check: &str, kind: &str) -> bool {
    list.iter()
        .any(|a| a == check || *a == format!("{check}:{kind}"))
}

/// Run every check on a submission. Each check is a journaled activity.
pub(crate) fn run_checks(
    h: &mut Harness,
    journal: &mut Journal,
    submission: &Value,
    attempt: usize,
) -> Result<AttemptVerdicts, RunError> {
    let mut out = AttemptVerdicts::default();
    for check in h.checks.iter_mut() {
        let id = check.id().to_string();
        let verdict: Verdict = journal.activity(
            &format!("check:{id}"),
            &json!({ "attempt": attempt, "submission": hash_value(submission) }),
            || Ok(check.run(submission)),
        )?;
        match &verdict {
            Verdict::Pass { note } => journal.emit("verify.result", json!({ "gate": id, "pass": true, "status": "pass", "attempt": attempt, "note": note }))?,
            Verdict::Fail { hard, kind, feedback } => {
                if is_advisory(&h.advisory, &id, kind) {
                    journal.emit("verify.result", json!({ "gate": id, "pass": true, "status": "advisory", "attempt": attempt, "kind": kind, "problems": clip(feedback, 600) }))?;
                    out.inconclusive.push((id.clone(), kind.clone()));
                    continue;
                }
                journal.emit("verify.result", json!({ "gate": id, "pass": false, "status": if *hard { "hard" } else { "soft" }, "attempt": attempt, "kind": kind, "hard": hard, "problems": clip(feedback, 600) }))?;
                if *hard {
                    out.hard.push((id.clone(), kind.clone(), feedback.clone()));
                    // A hard failure ends the attempt: later checks would judge work already known to be wrong.
                    break;
                }
                out.soft.push((id.clone(), kind.clone(), feedback.clone()));
            }
            Verdict::Inconclusive { kind, detail } => {
                journal.emit("verify.result", json!({ "gate": id, "pass": true, "status": "inconclusive", "attempt": attempt, "kind": kind, "detail": clip(detail, 300) }))?;
                out.inconclusive.push((id.clone(), kind.clone()));
            }
        }
    }
    Ok(out)
}

/// Drive a harness on a task to its end.
pub fn run(
    h: &mut Harness,
    models: &Models,
    task: &str,
    journal: &mut Journal,
    opts: &RunOptions,
) -> Result<RunResult, RunError> {
    let started = Instant::now();
    let mut profile = models.main.profile.clone();
    let tooling = collect_tools(h)?;
    let finish_name: Option<String> = h.finish.as_ref().map(|f| f.name.clone());
    let has_note = tooling.routes.contains_key(crate::memory::NOTE_TOOL);
    let names: Vec<String> = tooling.defs.iter().map(|d| d.spec.name.clone()).collect();

    let system_text = format!(
        "{}\n\n{}",
        h.instructions.trim(),
        working_rules(&profile, finish_name.as_deref(), has_note)
    );
    let system = vec![SystemBlock {
        text: system_text.clone(),
        cache: true,
    }];
    let specs = tooling.specs();
    let fixed_chars = system_text.len()
        + specs
            .iter()
            .map(|s| s.name.len() + s.description.len() + s.input_schema.to_string().len() + 24)
            .sum::<usize>();

    journal.emit(
        "run.started",
        json!({
            "harness": h.name, "version": h.version, "engine": concat!("hk-kernel/", env!("CARGO_PKG_VERSION")),
            "model": models.main.model, "advisor": models.advisor.as_ref().map(|a| a.model.clone()),
            "profile": serde_json::to_value(&profile).unwrap_or(Value::Null),
            "seed": opts.seed, "controller": h.controller.id(), "memory": h.memory.name(), "environment": h.env.name(),
            "tools": names, "checks": h.checks.iter().map(|c| c.id().to_string()).collect::<Vec<_>>(),
            "task_hash": hash_value(&json!(task)),
        }),
    )?;

    let started_hooks = fire(
        h,
        journal,
        Event::RunStart,
        json!({ "task": task, "harness": h.name, "model": models.main.model }),
        None,
    )?;
    let mut context_options = h.context.clone();
    if profile.append_only {
        // Edit the history only when the window forces it.
        context_options.maintain_every = usize::MAX;
    }
    let mut ctx = ContextEngine::new(
        context_options,
        profile.prompt_budget(),
        profile.chars_per_token,
        profile.max_result_chars,
    );
    ctx.set_fixed_chars(fixed_chars);

    // The first message: the task, then everything code can work out before the model starts.
    let mut first = task.trim().to_string();
    let observation: String =
        journal.activity("env.observe", &json!({}), || Ok(h.env.observe()))?;
    if !observation.trim().is_empty() {
        first.push_str(&format!("\n\n## Environment\n{}", observation.trim()));
    }
    let pack_budget = (ctx.budget_tokens() / 5).clamp(400, 6_000);
    let mut packs = Vec::new();
    let provider_count = h.providers.iter().filter(|p| p.budgeted()).count().max(1);
    for p in h.providers.iter_mut() {
        let name = p.name().to_string();
        let share = pack_budget / provider_count;
        let pack: Option<String> = journal.activity(
            &format!("provider:{name}"),
            &json!({ "budget": share }),
            || Ok(p.pack(task, share)),
        )?;
        if let Some(text) = pack.filter(|t| !t.trim().is_empty()) {
            packs.push((name, text));
        }
    }
    if !packs.is_empty() {
        first.push_str("\n\n## Context gathered by the harness before you started\nThis was found by search, not by understanding the task: use it as a starting point and verify it.");
        for (name, text) in &packs {
            first.push_str(&format!("\n\n### {name}\n{}", text.trim()));
        }
    }
    let recalled: Option<String> = journal.activity(
        "memory.recall",
        &json!({ "policy": h.memory.name() }),
        || Ok(h.memory.recall(task)),
    )?;
    if let Some(r) = recalled.filter(|r| !r.trim().is_empty()) {
        first.push_str(&format!("\n\n## Recalled from earlier runs\n{}", r.trim()));
    }
    if let Some(c) = started_hooks.context_text() {
        first.push_str(&format!("\n\n## From the project's hooks\n{}", c.trim()));
    }

    let mut usage = Usage::default();
    let mut by_model: BTreeMap<String, Usage> = BTreeMap::new();
    let mut consults = 0usize;
    let advisor = models.advisor.as_ref();
    let max_consults = if advisor.is_some() {
        h.budgets.max_consults
    } else {
        0
    };

    let start_action = decide(
        h,
        journal,
        POINT_START,
        json!({ "advisor": advisor.is_some(), "consults_left": max_consults }),
    )?;
    if let (Action::Consult(reason), Some(adv)) = (&start_action, advisor) {
        let advice = consult(
            journal,
            adv,
            Advice {
                reason,
                task: &first,
                trace: Vec::new(),
                working: None,
                latest: String::new(),
                material: String::new(),
            },
            0,
            &mut usage,
            &mut by_model,
        );
        consults += 1;
        if let Ok(a) = advice {
            if !a.is_empty() {
                first.push_str(&format!("\n\n{}", advice_text(reason, &a)));
            }
        }
    }

    let mut history: Vec<Message> = vec![Message::user(first)];
    let mut outcome = Outcome::Exhausted;
    let mut reason = String::new();
    let mut final_text = String::new();
    let mut accepted: Option<(Value, Support)> = None;
    let mut last_submission: Option<(Value, AttemptVerdicts)> = None;
    let mut best_snapshot: Option<(Support, String)> = None;
    let mut steps = 0usize;
    let mut attempts = 0usize;
    let mut soft_round = 0u64;
    let mut reviewed = false;
    let mut error_streak = 0u64;
    let mut no_call_streak = 0usize;
    let mut overflow_retries = 0usize;
    let mut last_print = String::new();
    let mut repeat_run = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    let mut window: VecDeque<bool> = VecDeque::new();
    let mut force: Option<ToolChoice> = None;
    let mut unstick = false;
    let mut failure_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut call_seq = 0usize;
    let mut strip_opaque = false;
    let mut hook_stop: Option<String> = started_hooks.stop.clone();

    'run: for step in 0..h.budgets.max_steps {
        if let Some(why) = hook_stop.take() {
            outcome = Outcome::Stopped;
            reason = format!("a hook stopped the run: {why}");
            break;
        }
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst))
        {
            outcome = Outcome::Stopped;
            reason = "the run was cancelled".into();
            journal.emit("run.cancelled", json!({ "step": step }))?;
            break;
        }
        if let Some(ms) = h.budgets.max_wall_ms {
            if started.elapsed().as_millis() as u64 > ms && !journal.replaying() {
                reason = "the time budget ran out".into();
                journal.emit("budget.exceeded", json!({ "kind": "wall_ms", "limit": ms }))?;
                break;
            }
        }
        if let Some(max) = h.budgets.max_tokens {
            if usage.total() > max {
                reason = "the token budget ran out".into();
                journal.emit(
                    "budget.exceeded",
                    json!({ "kind": "tokens", "used": usage.total(), "limit": max }),
                )?;
                break;
            }
        }
        steps = step + 1;
        journal.emit("step.started", json!({ "step": step }))?;

        let mut view = ctx.compile(&history);
        if !ctx.notes.is_empty() {
            journal.emit("context.applied", json!({ "step": step, "notes": ctx.notes, "tokens": ctx.estimate_tokens(&history), "budget": ctx.budget_tokens() }))?;
        }
        if profile.append_only {
            // Once the history has been edited, reasoning bound to the unedited one cannot be replayed.
            if ctx.stubbed() > 0 || ctx.compacted_messages() > 0 {
                strip_opaque = true;
            }
        } else if let Some(tail) = h.memory.tail() {
            if let Some(last) = view.last_mut() {
                last.parts.push(Part::text(format!("\n\n{tail}")));
            }
        }
        let before_model = fire(
            h,
            journal,
            Event::BeforeModel,
            json!({ "step": step, "tokens": ctx.estimate_tokens(&history) }),
            None,
        )?;
        if let Some(why) = before_model.stop {
            outcome = Outcome::Stopped;
            reason = format!("a hook stopped the run: {why}");
            break;
        }
        if let Some(c) = before_model.context_text() {
            if let Some(last) = view.last_mut() {
                last.parts.push(Part::text(format!("\n\n[harness] {c}")));
            }
        }
        if strip_opaque {
            for m in view.iter_mut() {
                m.parts.retain(|p| !matches!(p, Part::Opaque { .. }));
            }
        }
        let sent_chars: usize = view.iter().map(message_chars).sum::<usize>() + fixed_chars;
        let tool_choice = match force.take() {
            Some(c) if profile.forced_tool_choice => c,
            _ => ToolChoice::Auto,
        };
        let temperature = if unstick {
            profile.unstick_temperature.or(profile.temperature)
        } else {
            profile.temperature
        };
        unstick = false;
        let req = StepRequest {
            model: models.main.model.clone(),
            system: system.clone(),
            messages: view,
            tools: specs.clone(),
            tool_choice,
            max_output_tokens: profile.max_output_tokens,
            temperature,
            seed: if profile.seeded {
                Some(opts.seed.wrapping_mul(1_000_003).wrapping_add(step as u64))
            } else {
                None
            },
            effort: profile.effort.clone(),
            cache_history: profile.cache == CacheMode::Explicit,
            parallel_tool_calls: profile.parallel_tool_calls,
            strict_tools: profile.strict_tools,
        };
        let request_hash = hash_value(&serde_json::to_value(&req).unwrap_or(Value::Null));
        journal.emit(
            "model.request",
            json!({ "step": step, "request_hash": request_hash }),
        )?;
        if let (Some(dir), false) = (&opts.trace_dir, journal.replaying()) {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(
                dir.join(format!("step-{step:03}.json")),
                serde_json::to_string_pretty(&req).unwrap_or_default(),
            );
        }
        let call = journal.activity::<CallOutcome, _>(
            "model.call",
            &json!({ "request": request_hash }),
            || call_model(&models.main, &req),
        );
        let result = match call {
            Ok(CallOutcome::Ok { result }) => result,
            Ok(CallOutcome::Overflow { message }) => {
                overflow_retries += 1;
                journal.emit("context.applied", json!({ "step": step, "notes": [format!("the endpoint reported a context overflow; shrinking the view ({})", clip(&message, 160))] }))?;
                if overflow_retries > 3 {
                    outcome = Outcome::Error;
                    reason =
                        format!("the prompt does not fit the model's context window: {message}");
                    break;
                }
                ctx.force_shrink(&history);
                continue;
            }
            Ok(CallOutcome::Unsupported { feature, message }) => {
                // Degrade the profile and go on: a harness written for one endpoint still runs on another.
                let known = match feature.as_str() {
                    "tool_choice" => {
                        profile.forced_tool_choice = false;
                        true
                    }
                    "strict_tools" => {
                        profile.strict_tools = false;
                        true
                    }
                    "temperature" => {
                        profile.temperature = None;
                        profile.unstick_temperature = None;
                        true
                    }
                    "seed" => {
                        profile.seeded = false;
                        true
                    }
                    "effort" => {
                        profile.effort = None;
                        true
                    }
                    "parallel_tool_calls" => {
                        profile.parallel_tool_calls = false;
                        true
                    }
                    "thinking_replay" if !strip_opaque => {
                        strip_opaque = true;
                        true
                    }
                    _ => false,
                };
                journal.emit(
                    "model.retry",
                    json!({ "step": step, "dropped": feature, "message": clip(&message, 200) }),
                )?;
                if !known {
                    outcome = Outcome::Error;
                    reason = message;
                    break;
                }
                continue;
            }
            Err(RunError::Activity(m)) => {
                outcome = Outcome::Error;
                reason = m;
                break;
            }
            Err(e) => return Err(e),
        };
        journal.emit("model.response", json!({ "step": step, "stop": result.stop, "usage": result.usage, "model": result.model, "parts": result.message.parts }))?;
        usage.add(&result.usage);
        by_model
            .entry(result.model.clone())
            .or_default()
            .add(&result.usage);
        ctx.calibrate(sent_chars, result.usage.prompt_tokens());

        let mut assistant = result.message.clone();
        final_text = assistant.text();
        if result.stop == Stop::Refusal {
            history.push(assistant);
            outcome = Outcome::Refused;
            reason = "the model refused".into();
            break;
        }
        // A call written as text is still a call.
        if assistant.tool_calls().is_empty() {
            if let Some((name, input)) = text_tool_call(&final_text, &names) {
                call_seq += 1;
                assistant.parts.push(Part::ToolCall {
                    id: format!("text-{call_seq}"),
                    name,
                    input,
                    raw: None,
                });
                journal.emit("tool.recovered", json!({ "step": step, "from": "text" }))?;
            }
        }
        let calls: Vec<(String, String, Value)> = assistant
            .tool_calls()
            .into_iter()
            .map(|(id, n, i)| (id.to_string(), n.to_string(), i.clone()))
            .collect();
        history.push(assistant);
        let after_model = fire(
            h,
            journal,
            Event::AfterModel,
            json!({ "step": step, "text": clip(&final_text, 4_000), "calls": calls.iter().map(|(_, n, i)| json!({ "name": n, "input": i })).collect::<Vec<_>>() }),
            None,
        )?;
        if let Some(why) = after_model.stop {
            outcome = Outcome::Stopped;
            reason = format!("a hook stopped the run: {why}");
            break;
        }

        if calls.is_empty() {
            if finish_name.is_none() {
                // The answer is the text. Verify it like any submission.
                let mut submission = json!({ "text": final_text });
                let pre = fire(
                    h,
                    journal,
                    Event::BeforeSubmit,
                    json!({ "submission": submission, "attempt": attempts + 1 }),
                    Some("submission"),
                )?;
                if let Some((_, why)) = pre.denied {
                    history.push(Message::user(format!("Your answer was not accepted yet:\n{why}\nFix it and give your final answer again.")));
                    continue;
                }
                if let Some(v) = pre.input {
                    submission = v;
                }
                attempts += 1;
                let verdicts = run_checks(h, journal, &submission, attempts)?;
                let support = verdicts.support();
                if verdicts.hard.is_empty() && (verdicts.soft.is_empty() || soft_round >= 1) {
                    accepted = Some((submission, support));
                    outcome = Outcome::Finished;
                    break;
                }
                if !verdicts.hard.is_empty() && attempts >= h.budgets.max_attempts {
                    last_submission = Some((submission, verdicts));
                    reason = "the answer still failed a check after every attempt".into();
                    break;
                }
                if verdicts.hard.is_empty() {
                    soft_round += 1;
                }
                history.push(Message::user(format!("Your answer was checked and needs work:\n{}\nFix it and give your final answer again.", verdicts.feedback())));
                last_submission = Some((submission, verdicts));
                continue;
            }
            no_call_streak += 1;
            if no_call_streak > 2 {
                reason = "the model stopped calling tools".into();
                break;
            }
            let f = finish_name.as_deref().unwrap_or_default();
            let why = if result.stop == Stop::MaxTokens {
                "Your reply was cut off at the output limit before any tool call. Take a smaller step: one tool call with short arguments."
            } else {
                "You replied without calling a tool, so nothing happened."
            };
            history.push(Message::user(format!(
                "{why} If the task is done, call `{f}` now; otherwise make the next tool call."
            )));
            if no_call_streak >= 2 {
                force = Some(ToolChoice::Required);
            }
            continue;
        }
        no_call_streak = 0;

        let turn = history.iter().filter(|m| m.role == Role::Assistant).count();
        let mut results: Vec<Part> = Vec::new();
        let mut finish_call: Option<(String, Value)> = None;
        let mut latest_text = String::new();
        for (call_id, raw_name, raw_input) in &calls {
            journal.emit(
                "tool.call",
                json!({ "step": step, "call_id": call_id, "name": raw_name, "input": raw_input }),
            )?;
            let mut note = String::new();
            let name = match tooling.routes.contains_key(raw_name) {
                true => raw_name.clone(),
                false => match closest_name(raw_name, names.iter().map(String::as_str)) {
                    Some(n) => {
                        note = format!("[ran as `{n}`: there is no tool named `{raw_name}`]\n");
                        n.to_string()
                    }
                    None => {
                        let out = ToolOutput::err(format!(
                            "There is no tool named `{raw_name}`. The tools are: {}.",
                            names.join(", ")
                        ));
                        finish_tool_result(journal, &mut results, step, call_id, &out)?;
                        error_streak += 1;
                        window_push(&mut window, false);
                        continue;
                    }
                },
            };
            let def = tooling.def(&name).expect("routed tool has a definition");
            let mut input = raw_input.clone();
            if matches!(tooling.routes[&name], Route::Finish) {
                if let Some(repair) = h.finish.as_ref().and_then(|f| f.repair.as_ref()) {
                    if let Ok(c) = coerce_arguments(
                        &ToolSpec {
                            input_schema: json!({ "type": "object" }),
                            ..def.spec.clone()
                        },
                        &input,
                    ) {
                        input = repair(c);
                    }
                }
            }
            let input = match coerce_arguments(&def.spec, &input) {
                Ok(v) => v,
                Err(e) => {
                    let out = ToolOutput::err(e);
                    finish_tool_result(journal, &mut results, step, call_id, &out)?;
                    error_streak += 1;
                    window_push(&mut window, false);
                    continue;
                }
            };
            let print = short_hash(&format!("{name} {input}"));
            repeat_run = if print == last_print {
                repeat_run + 1
            } else {
                1
            };
            last_print = print.clone();
            let seen_before = !seen.insert(print) && def.read_only;
            window_push(&mut window, seen_before);
            if repeat_run >= 3 {
                let out = ToolOutput::err(format!(
                    "Not run: this is the same call {repeat_run} times in a row ({name} with identical arguments), and it gave the same result each time. Repeating it cannot help. Do something different: change the arguments, look somewhere else, or finish with what you have."
                ));
                journal.emit(
                    "budget.warning",
                    json!({ "kind": "repeated_call", "name": name, "repeats": repeat_run }),
                )?;
                finish_tool_result(journal, &mut results, step, call_id, &out)?;
                error_streak += 1;
                unstick = true;
                continue;
            }
            let mut input = input;
            if !matches!(tooling.routes[&name], Route::Finish) {
                let pre = fire(
                    h,
                    journal,
                    Event::BeforeTool,
                    json!({ "tool": name, "input": input, "read_only": def.read_only }),
                    Some("input"),
                )?;
                if let Some((hook, why)) = pre.denied {
                    let out = ToolOutput::err(format!(
                        "Not run: the project's `{hook}` hook refused this call. {why}"
                    ));
                    finish_tool_result(journal, &mut results, step, call_id, &out)?;
                    error_streak += 1;
                    continue;
                }
                if let Some(c) = pre.context_text() {
                    note.push_str(&format!("[harness] {c}\n"));
                }
                if let Some(v) = pre.input {
                    input = coerce_arguments(&def.spec, &v).unwrap_or(v);
                }
            }
            if matches!(tooling.routes[&name], Route::Finish) {
                if finish_call.is_some() {
                    // Every call needs a result; only the first submission of a step is judged.
                    let out = ToolOutput::err(
                        "Only one submission per step is judged; this one was ignored.",
                    );
                    finish_tool_result(journal, &mut results, step, call_id, &out)?;
                    continue;
                }
                finish_call = Some((call_id.clone(), input));
                continue;
            }
            let touch = match tooling.routes[&name] {
                Route::Env => h.env.touch(&name, &input),
                Route::Set(i) => h.toolsets[i].touch(&name, &input),
                _ => None,
            };
            let window_chars = profile.max_result_chars;
            let out: ToolOutput = journal.activity(&format!("tool:{name}"), &input, || {
                Ok(match tooling.routes[&name] {
                    Route::Env => h.env.call(&name, &input),
                    Route::Set(i) => h.toolsets[i].call(&name, &input),
                    Route::Memory => h
                        .memory
                        .call(&name, &input)
                        .unwrap_or_else(|| ToolOutput::err(format!("Unknown tool: {name}"))),
                    Route::Artifact => artifact_tool_call(&ctx.artifacts, &input, window_chars),
                    Route::Finish => unreachable!(),
                })
            })?;
            let post = fire(
                h,
                journal,
                Event::AfterTool,
                json!({ "tool": name, "input": input, "output": out.text(), "is_error": out.is_error }),
                None,
            )?;
            let out = apply_after_tool(out, &post);
            let args_line = args_line(&input);
            let (mut out, artifact) = ctx.admit(&name, &args_line, out);
            if !note.is_empty() {
                out.content.insert(0, Part::text(note));
            }
            h.memory.observe(&StepEvent {
                turn,
                tool: &name,
                input: &input,
                output: &out,
                touch: touch.as_ref(),
            });
            ctx.record(ResultMeta {
                call_id: call_id.clone(),
                tool: name.clone(),
                args: args_line,
                turn,
                chars: out.text().len(),
                read_only: def.read_only,
                keep: def.keep,
                touch,
                is_error: out.is_error,
                has_image: out.content.iter().any(|p| matches!(p, Part::Image { .. })),
                head: head_line(&out),
                artifact,
            });
            error_streak = if out.is_error { error_streak + 1 } else { 0 };
            latest_text = out.text();
            finish_tool_result(journal, &mut results, step, call_id, &out)?;
        }

        // The submission, after the step's other calls.
        if let Some((call_id, submission)) = finish_call.take() {
            let pre = fire(
                h,
                journal,
                Event::BeforeSubmit,
                json!({ "submission": submission, "attempt": attempts + 1 }),
                Some("submission"),
            )?;
            if let Some((hook, why)) = pre.denied {
                let out = ToolOutput::err(format!("Not checked yet: the project's `{hook}` hook sent this back. {why}\nFix it, then call `{}` again.", finish_name.as_deref().unwrap_or("submit")));
                finish_tool_result(journal, &mut results, step, &call_id, &out)?;
            } else {
                finish_call = Some((call_id, pre.input.unwrap_or(submission)));
            }
        }
        if let Some((call_id, submission)) = finish_call {
            attempts += 1;
            let verdicts = run_checks(h, journal, &submission, attempts)?;
            let support = verdicts.support();
            let checked = fire(
                h,
                journal,
                Event::AfterCheck,
                json!({ "submission": submission, "attempt": attempts, "support": support.as_str(),
                        "hard": verdicts.hard.iter().map(|(c, k, _)| format!("{c}:{k}")).collect::<Vec<_>>(),
                        "soft": verdicts.soft.iter().map(|(c, k, _)| format!("{c}:{k}")).collect::<Vec<_>>() }),
                None,
            )?;
            if let Some(why) = checked.stop.clone() {
                hook_stop = Some(why);
            }
            if let Some(handle) = journal.activity::<Option<String>, _>(
                "env.snapshot",
                &json!({ "attempt": attempts }),
                || Ok(h.env.snapshot()),
            )? {
                if best_snapshot.as_ref().is_none_or(|(s, _)| support >= *s) {
                    best_snapshot = Some((support, handle));
                }
            }
            let mut feedback: Option<String> = None;
            let mut accept = false;
            if !verdicts.hard.is_empty() {
                let (check, kind, _) = &verdicts.hard[0];
                let n = failure_counts.entry(format!("{check}:{kind}")).or_default();
                *n += 1;
                let mut fb = format!(
                    "Not accepted yet (attempt {attempts} of {}).\n{}",
                    h.budgets.max_attempts,
                    verdicts.feedback()
                );
                if *n >= 2 {
                    fb.push_str(&format!("\nThis is the same failure {n} times. Fixing it the same way again will not work: re-read the task and the failure, and change your approach."));
                }
                feedback = Some(fb);
            } else if !verdicts.soft.is_empty() {
                soft_round += 1;
                let (check, kind, _) = &verdicts.soft[0];
                let d = decide(
                    h,
                    journal,
                    POINT_CHECK_FAILED,
                    json!({ "check": check, "kind": kind, "hard": false, "attempt": attempts, "soft_round": soft_round }),
                )?;
                match d {
                    Action::Accept(_) | Action::Continue => accept = true,
                    _ => feedback = Some(format!("Before this is accepted, look at these (they may be wrong; fix what is real, then submit again):\n{}", verdicts.feedback())),
                }
            } else {
                accept = true;
            }
            if accept && !reviewed {
                let d = decide(
                    h,
                    journal,
                    POINT_BEFORE_ACCEPT,
                    json!({ "advisor": advisor.is_some(), "consults_left": max_consults.saturating_sub(consults), "reviewed": reviewed, "support": support.as_str() }),
                )?;
                if let (Action::Consult(why), Some(adv)) = (&d, advisor) {
                    reviewed = true;
                    let material = match h.review_material.as_mut() {
                        Some(f) => journal.activity(
                            "review.material",
                            &json!({ "attempt": attempts }),
                            || Ok(f(&submission)),
                        )?,
                        None => submission.to_string(),
                    };
                    consults += 1;
                    if let Ok(review) = consult(
                        journal,
                        adv,
                        Advice {
                            reason: why,
                            task,
                            trace: ctx.trace_lines(20),
                            working: h.memory.tail(),
                            latest: String::new(),
                            material,
                        },
                        step,
                        &mut usage,
                        &mut by_model,
                    ) {
                        let approved = review.trim_start().to_uppercase().starts_with("APPROVE");
                        journal.emit("verify.result", json!({ "gate": "advisor.review", "pass": approved, "status": if approved { "pass" } else { "soft" }, "attempt": attempts, "kind": "review" }))?;
                        if !approved && !review.is_empty() {
                            accept = false;
                            feedback = Some(format!("{}\nFix what is real, then submit again. If the review is wrong, submit again unchanged.", advice_text(why, &review)));
                        }
                    }
                }
            }
            if accept {
                let out = ToolOutput::ok("Accepted.");
                finish_tool_result(journal, &mut results, step, &call_id, &out)?;
                history.push(Message {
                    role: Role::Tool,
                    parts: results,
                });
                accepted = Some((submission, support));
                outcome = Outcome::Finished;
                break 'run;
            }
            let mut feedback = feedback.unwrap_or_default();
            if let Some(c) = checked.context_text() {
                feedback.push_str(&format!("\n[harness] {c}"));
            }
            let out = ToolOutput::err(feedback);
            finish_tool_result(journal, &mut results, step, &call_id, &out)?;
            let hard_left = !verdicts.hard.is_empty();
            last_submission = Some((submission, verdicts));
            if hard_left && attempts >= h.budgets.max_attempts {
                history.push(Message {
                    role: Role::Tool,
                    parts: results,
                });
                reason = format!("the result still failed a check after {attempts} attempts");
                break 'run;
            }
            error_streak = 0;
        }

        // Decisions after the step.
        let steps_left = h.budgets.max_steps - (step + 1);
        let obs = json!({
            "step": step + 1, "max_steps": h.budgets.max_steps, "steps_left": steps_left,
            "error_streak": error_streak, "repeats_in_window": window.iter().filter(|b| **b).count(),
            "advisor": advisor.is_some(), "consults_left": max_consults.saturating_sub(consults),
            "finish_tool": finish_name, "attempts": attempts, "tokens": usage.total(),
        });
        let decision = decide(h, journal, POINT_STEP, obs)?;
        let stuck = matches!(&decision, Action::Consult(w) if w == "stuck")
            || matches!(&decision, Action::Nudge(t) if t == crate::control::STUCK_NUDGE);
        if stuck {
            let f = fire(
                h,
                journal,
                Event::OnStuck,
                json!({ "step": step + 1, "error_streak": error_streak, "repeats": window.iter().filter(|b| **b).count() }),
                None,
            )?;
            if let Some(c) = f.context_text() {
                results.push(Part::text(format!("\n[harness] {c}")));
            }
        }
        match decision {
            Action::Nudge(text) => {
                results.push(Part::text(format!("\n{text}")));
                unstick = true;
            }
            Action::Consult(why) => {
                if let Some(adv) = advisor {
                    consults += 1;
                    let a = Advice {
                        reason: &why,
                        task,
                        trace: ctx.trace_lines(25),
                        working: h.memory.tail(),
                        latest: latest_text.clone(),
                        material: String::new(),
                    };
                    match consult(journal, adv, a, step, &mut usage, &mut by_model) {
                        Ok(advice) if !advice.is_empty() => {
                            results.push(Part::text(format!("\n{}", advice_text(&why, &advice))))
                        }
                        _ => results.push(Part::text(format!("\n{}", crate::control::STUCK_NUDGE))),
                    }
                    window.clear();
                    error_streak = 0;
                }
            }
            Action::Stop(why) => {
                history.push(Message {
                    role: Role::Tool,
                    parts: results,
                });
                outcome = Outcome::Stopped;
                reason = why;
                break 'run;
            }
            _ => {}
        }
        history.push(Message {
            role: Role::Tool,
            parts: results,
        });

        if h.env.episodic() {
            let status: EnvStatus =
                journal.activity("env.status", &json!({ "step": step }), || {
                    Ok(h.env.status())
                })?;
            if let Some(done) = status.done {
                journal.emit(
                    "case.updated",
                    json!({ "env_done": done, "score": status.score }),
                )?;
                outcome = Outcome::EnvDone;
                reason = done;
                break;
            }
        }
    }

    if outcome == Outcome::Exhausted && reason.is_empty() {
        reason = format!("the step budget ({}) ran out", h.budgets.max_steps);
        journal.emit(
            "budget.exceeded",
            json!({ "kind": "steps", "limit": h.budgets.max_steps }),
        )?;
    }

    // Out of steps without an accepted result: one forced step to hand over what there is.
    if accepted.is_none() && outcome == Outcome::Exhausted && last_submission.is_none() {
        if let Some(f) = h.finish.as_ref() {
            let finish_spec = ToolSpec {
                name: f.name.clone(),
                description: f.description.clone(),
                input_schema: f.schema.clone(),
            };
            let mut view = ctx.compile(&history);
            let ask = format!("No steps are left. Call `{}` now with the best result you have; do not call any other tool.", f.name);
            match view.last_mut() {
                Some(last) if last.role != Role::Assistant => {
                    last.parts.push(Part::text(format!("\n\n{ask}")))
                }
                _ => view.push(Message::user(ask)),
            }
            let req = StepRequest {
                model: models.main.model.clone(),
                system: system.clone(),
                messages: view,
                tools: vec![finish_spec.clone()],
                tool_choice: if profile.forced_tool_choice {
                    ToolChoice::Tool(f.name.clone())
                } else {
                    ToolChoice::Auto
                },
                max_output_tokens: profile.max_output_tokens,
                temperature: profile.temperature,
                seed: if profile.seeded {
                    Some(opts.seed.wrapping_mul(1_000_003).wrapping_add(999_983))
                } else {
                    None
                },
                effort: profile.effort.clone(),
                cache_history: false,
                parallel_tool_calls: false,
                strict_tools: profile.strict_tools,
            };
            let request_hash = hash_value(&serde_json::to_value(&req).unwrap_or(Value::Null));
            journal.emit(
                "model.request",
                json!({ "step": "forced_finish", "request_hash": request_hash }),
            )?;
            if let Ok(CallOutcome::Ok { result }) = journal.activity::<CallOutcome, _>(
                "model.call",
                &json!({ "request": request_hash }),
                || call_model(&models.main, &req),
            ) {
                journal.emit("model.response", json!({ "step": "forced_finish", "stop": result.stop, "usage": result.usage, "model": result.model, "parts": result.message.parts }))?;
                usage.add(&result.usage);
                by_model
                    .entry(result.model.clone())
                    .or_default()
                    .add(&result.usage);
                let text = result.message.text();
                let call = result
                    .message
                    .tool_calls()
                    .into_iter()
                    .find(|(_, n, _)| *n == f.name)
                    .map(|(_, _, i)| i.clone())
                    .or_else(|| {
                        text_tool_call(&text, std::slice::from_ref(&f.name)).map(|(_, i)| i)
                    });
                if let Some(raw) = call {
                    let shaped = match (
                        &f.repair,
                        coerce_arguments(
                            &ToolSpec {
                                input_schema: json!({ "type": "object" }),
                                ..finish_spec.clone()
                            },
                            &raw,
                        ),
                    ) {
                        (Some(repair), Ok(c)) => repair(c),
                        _ => raw,
                    };
                    if let Ok(submission) = coerce_arguments(&finish_spec, &shaped) {
                        attempts += 1;
                        let verdicts = run_checks(h, journal, &submission, attempts)?;
                        last_submission = Some((submission, verdicts));
                    }
                }
            }
        }
    }

    // Settle on a result: the accepted one, else the last submission, else what code can produce.
    let mut result: Option<(Value, Support)> = accepted;
    if result.is_none() {
        if let Some((submission, verdicts)) = last_submission {
            let support = verdicts.support().min(Support::Unverified);
            // A later attempt may be worse than an earlier one: go back to the best state the environment saved.
            if let Some((best, handle)) = &best_snapshot {
                if *best > verdicts.support() {
                    let restored: bool =
                        journal.activity("env.restore", &json!({ "handle": handle }), || {
                            Ok(h.env.restore(handle))
                        })?;
                    journal.emit(
                        "case.updated",
                        json!({ "restored_best_attempt": restored, "support": best.as_str() }),
                    )?;
                }
            }
            result = Some((submission, support));
        } else if let Some(fallback) = h.fallback.as_mut() {
            let produced: Option<Value> =
                journal.activity("fallback", &json!({}), || Ok(fallback()))?;
            if let Some(v) = produced {
                journal.emit("case.updated", json!({ "fallback": true }))?;
                result = Some((v, Support::Unverified));
            }
        }
    }

    let mut landed = None;
    if let (Some((submission, support)), Some(land)) = (result.as_ref(), h.land.as_mut()) {
        let l: Result<Value, RunError> =
            journal.activity("land", &json!({ "support": support.as_str() }), || {
                land(submission, *support)
            });
        match l {
            Ok(v) => landed = Some(v),
            Err(RunError::Activity(m)) => {
                reason = if reason.is_empty() {
                    format!("landing the result failed: {m}")
                } else {
                    format!("{reason}; landing the result failed: {m}")
                }
            }
            Err(e) => return Err(e),
        }
    }

    let lessons = match (result.as_ref(), h.lessons.as_mut()) {
        (Some((submission, support)), Some(f)) if !journal.replaying() => f(submission, *support),
        _ => Vec::new(),
    };
    if !journal.replaying() {
        h.memory.finish(&RunSummary {
            task: task.to_string(),
            outcome: serde_json::to_value(&outcome)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            support: result
                .as_ref()
                .map(|(_, s)| s.as_str().to_string())
                .unwrap_or_default(),
            steps,
            lessons,
        });
    }

    let support = result.as_ref().map(|(_, s)| *s);
    fire(
        h,
        journal,
        Event::RunEnd,
        json!({ "outcome": outcome, "support": support.map(|s| s.as_str()), "reason": reason, "steps": steps,
                "submission": result.as_ref().map(|(v, _)| v.clone()), "landed": landed }),
        None,
    )?;
    journal.emit(
        "run.finished",
        json!({
            "outcome": outcome, "support": support.map(|s| s.as_str()), "reason": reason, "steps": steps, "attempts": attempts,
            "consults": consults, "usage": usage, "landed": landed, "has_result": result.is_some(),
            "context": { "stubbed": ctx.stubbed(), "compacted_messages": ctx.compacted_messages(), "artifacts": ctx.artifacts.len() },
        }),
    )?;

    Ok(RunResult {
        outcome,
        support,
        submission: result.map(|(v, _)| v),
        landed,
        final_text,
        steps,
        usage,
        usage_by_model: by_model,
        consults,
        reason,
    })
}

/// Fire a hook event (nothing happens, and nothing is journaled, when no hook wants it).
pub(crate) fn fire(
    h: &mut Harness,
    journal: &mut Journal,
    event: Event,
    payload: Value,
    rewrite_key: Option<&str>,
) -> Result<Fired, RunError> {
    if h.hooks.is_empty() {
        return Ok(Fired::default());
    }
    crate::hooks::fire(&mut h.hooks, journal, event, payload, rewrite_key)
}

/// A tool output with its text replaced (a hook redacted it), and context appended.
pub(crate) fn apply_after_tool(mut out: ToolOutput, f: &Fired) -> ToolOutput {
    if let Some(text) = &f.output {
        let images: Vec<Part> = out
            .content
            .iter()
            .filter(|p| matches!(p, Part::Image { .. }))
            .cloned()
            .collect();
        out.content = vec![Part::text(text.clone())];
        out.content.extend(images);
    }
    if let Some(c) = f.context_text() {
        out.content.push(Part::text(format!("\n[harness] {c}")));
    }
    out
}

fn window_push(window: &mut VecDeque<bool>, repeat: bool) {
    window.push_back(repeat);
    if window.len() > 6 {
        window.pop_front();
    }
}

pub(crate) fn args_line(input: &Value) -> String {
    match input.as_object() {
        Some(o) => o
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => format!("{k}={}", clip(&s.replace('\n', "⏎"), 80)),
                other => format!("{k}={}", clip(&other.to_string(), 60)),
            })
            .collect::<Vec<_>>()
            .join(", "),
        None => clip(&input.to_string(), 120),
    }
}

fn finish_tool_result(
    journal: &mut Journal,
    results: &mut Vec<Part>,
    step: usize,
    call_id: &str,
    out: &ToolOutput,
) -> Result<(), RunError> {
    journal.emit("tool.result", json!({ "step": step, "call_id": call_id, "is_error": out.is_error, "content": out.text() }))?;
    results.push(Part::ToolResult {
        call_id: call_id.to_string(),
        content: out.content.clone(),
        is_error: out.is_error,
    });
    Ok(())
}

/// Ask the controller. A decision other than `Continue` is journaled with its observation;
/// a controller that is not deterministic is journaled as an activity and replayed.
pub(crate) fn decide(
    h: &mut Harness,
    journal: &mut Journal,
    point: &str,
    obs: Value,
) -> Result<Action, RunError> {
    let action = if h.controller.deterministic() {
        h.controller.decide(point, &obs)
    } else {
        let c = &mut h.controller;
        journal.activity(&format!("decide.{point}"), &obs, || {
            Ok(c.decide(point, &obs))
        })?
    };
    if action != Action::Continue {
        journal.emit("decision", json!({ "point": point, "controller": h.controller.id(), "obs": obs, "action": action }))?;
    }
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_calls_written_as_text() {
        let names = vec!["view".to_string(), "finish".to_string()];
        assert_eq!(text_tool_call("<tool_call>\n{\"name\": \"view\", \"arguments\": {\"path\": \"a.py\"}}\n</tool_call>", &names), Some(("view".into(), json!({"path": "a.py"}))));
        assert_eq!(text_tool_call("I will call it:\n```json\n{\"name\": \"finish\", \"arguments\": \"{\\\"answer\\\": \\\"42\\\"}\"}\n```", &names), Some(("finish".into(), json!({"answer": "42"}))));
        assert_eq!(
            text_tool_call("{\"name\": \"other\", \"arguments\": {}}", &names),
            None
        );
        assert_eq!(text_tool_call("The answer is 42.", &names), None);
    }

    #[test]
    fn rules_follow_the_profile() {
        let weak = working_rules(&ModelProfile::default(), Some("submit"), true);
        assert!(
            weak.contains("one tool call per step")
                && weak.contains("`submit`")
                && weak.contains("`note`")
        );
        let strong = working_rules(
            &ModelProfile::for_model("anthropic:claude-opus-5-5"),
            None,
            false,
        );
        assert!(strong.contains("can go in one step") && !strong.contains("small steps"));
    }
}
