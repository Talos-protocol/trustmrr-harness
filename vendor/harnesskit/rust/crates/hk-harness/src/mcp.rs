//! `hk-harness mcp`: a harness for an agent that brings its own loop (Codex, Claude Code,
//! Cursor, any MCP host), over MCP on stdio.
//!
//! The agent calls `hk_start` with the task and gets back what the harness worked out for it;
//! it uses the harness's tools (the environment's, sandboxed and journaled) alongside its own;
//! it finishes with the harness's finish tool, which runs the checks and either accepts and
//! lands the result or says what to fix. When the agent's session ends without an accepted
//! result, the harness lands the best it has (the last submission, or its fallback), so a run
//! never leaves nothing behind.
//!
//! The journal, the case file and the result are written to `<root>/.harness/runs/<run id>/`,
//! in the same format as a run the kernel drives itself.

use crate::board::{agent_identity, now_ms};
use crate::launch::{
    assemble, exclude_from_git, lock_run, project_config, AssembleOpts, HarnessRef,
};
use crate::policy::Actor;
use crate::presets::PresetOptions;
use crate::sandbox::SandboxMode;
use hk_kernel::journal::{FileStore, Journal};
use hk_kernel::message::Part;
use hk_kernel::service::{Service, Submitted};
use hk_kernel::ModelProfile;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
pub const START_TOOL: &str = "hk_start";

#[derive(Debug, Clone)]
pub struct McpOptions {
    /// Default: the project's `[harness] default`.
    pub harness: Option<String>,
    pub root: PathBuf,
    /// The task, when the launcher knows it (`hk_start` may still pass it).
    pub task_file: Option<PathBuf>,
    pub run_id: Option<String>,
    /// Default: the project's, else auto.
    pub sandbox: Option<SandboxMode>,
    pub memory: Option<String>,
    pub corpus: Option<PathBuf>,
    /// The agent's model, to size tool results for it. Default: a strong hosted model's profile.
    pub model: Option<String>,
    /// Where harnesskit.toml and the shared memory are (default: found from the root).
    pub project: Option<PathBuf>,
}

fn text_content(parts: &[Part]) -> Vec<Value> {
    parts
        .iter()
        .map(|p| match p {
            Part::Image { media_type, data } => json!({ "type": "image", "data": data, "mimeType": media_type }),
            other => json!({ "type": "text", "text": hk_kernel::message::parts_text(std::slice::from_ref(other)) }),
        })
        .collect()
}

fn tool_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }], "isError": is_error })
}

struct State<'h> {
    service: Service<'h>,
    run_dir: PathBuf,
    task_file_text: String,
    agent: String,
    task: String,
    /// The harness's instructions, when they are too long to rely on the host showing all of
    /// them from the server's `instructions`: they then lead the reply to the start tool.
    charter: Option<String>,
    escalation: Option<Escalation>,
    consult: Option<ConsultCtx>,
    /// The shared board, to let go of this agent's files as soon as its result is accepted.
    shared: Option<std::rc::Rc<crate::shared::Shared>>,
}

/// Asking a stronger model for advice without handing the task over.
struct ConsultCtx {
    root: PathBuf,
    cfg: crate::config::Config,
    used: usize,
}

const CONSULT_TOOL: &str = "consult";

const CONSULTANT: &str = "You advise another AI agent that is working on a task. You get the task, its question and its work so far. You have no tools: answer from what is given. Be concrete: name the file, the function, the step. Answer in at most eight short lines. If its approach is wrong, say what to do instead.";

/// Handing a task up the model ladder from an agent's own session.
struct Escalation {
    root: PathBuf,
    cfg: crate::config::Config,
    harness: String,
    /// The session's model, when the launcher said (`--model`).
    model: Option<String>,
    auto: bool,
    used: bool,
}

const ESCALATE_TOOL: &str = "escalate";

/// The ladder tier a model is on (`anthropic:claude-haiku-5-5` is on `haiku`).
fn tier_of(ladder: &[crate::ladder::Tier], model: &str) -> Option<usize> {
    let m = model
        .strip_prefix("anthropic:")
        .unwrap_or(model)
        .to_lowercase();
    ladder
        .iter()
        .position(|t| m == t.model.to_lowercase() || m.contains(&t.model.to_lowercase()))
}

impl State<'_> {
    fn ensure_started(&mut self, task: Option<&str>) -> Result<Option<String>, String> {
        if self.service.started() {
            return Ok(None);
        }
        let task = task
            .filter(|t| !t.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| self.task_file_text.clone());
        let agent = self.agent.clone();
        self.task = task.clone();
        self.service
            .start(&task, &agent)
            .map(Some)
            .map_err(|e| e.to_string())
    }

    fn write_records(&self, result: &Value) {
        if let Some(landed) = result.get("landed").filter(|l| l.is_object()) {
            let _ = fs::write(
                self.run_dir.join("case.json"),
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(landed).unwrap_or_default()
                ),
            );
        }
        let _ = fs::write(
            self.run_dir.join("result.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(result).unwrap_or_default()
            ),
        );
    }

    fn call(&mut self, name: &str, args: &Value) -> Value {
        if name == START_TOOL {
            let task = args.get("task").and_then(Value::as_str);
            return match self.ensure_started(task) {
                Ok(Some(brief)) => match &self.charter {
                    Some(c) => tool_result(
                        format!("## Your instructions for this task\nThese are the harness's instructions. Follow them; the task text says what the work is about.\n\n{c}\n\n{brief}"),
                        false,
                    ),
                    None => tool_result(brief, false),
                },
                Ok(None) => {
                    tool_result("The run is already started. Continue with the task.", false)
                }
                Err(e) => tool_result(e, true),
            };
        }
        if let Err(e) = self.ensure_started(None) {
            return tool_result(e, true);
        }
        if Some(name) == self.service.finish_name() {
            return match self.service.submit(args) {
                Ok(Submitted::Accepted { support, landed }) => {
                    let result = self.service.result_record();
                    self.write_records(&result);
                    // The work is done: free its files for other agents now, not when the
                    // session ends.
                    if let Some(s) = &self.shared {
                        let _ = s.board.release(&s.actor.owner, None);
                    }
                    let summary = landed
                        .map(|l| {
                            format!(
                                "\nRecorded: {}",
                                serde_json::to_string(&l).unwrap_or_default()
                            )
                        })
                        .unwrap_or_default();
                    tool_result(
                        format!(
                            "Accepted (support: {}). The task is complete; stop here.{summary}",
                            support.as_str()
                        ),
                        false,
                    )
                }
                Ok(Submitted::Feedback {
                    text,
                    attempts_left,
                }) => tool_result(format!("{text}\n({attempts_left} attempt(s) left.)"), true),
                Ok(Submitted::Rejected { text, .. }) => {
                    let result = self.service.result_record();
                    self.write_records(&result);
                    if self.escalation.as_ref().is_some_and(|e| e.auto && !e.used) {
                        let up = self.escalate(
                            &format!("Its result was rejected by the harness's checks:\n{text}"),
                            None,
                        );
                        return tool_result(format!("{text}\n\n{up}"), true);
                    }
                    tool_result(text, true)
                }
                Err(e) => tool_result(e.to_string(), true),
            };
        }
        if name == CONSULT_TOOL && self.consult.is_some() {
            let q = args
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if q.is_empty() {
                return tool_result("Say what you want advice on in `question`.", true);
            }
            return tool_result(self.consult(&q), false);
        }
        if name == ESCALATE_TOOL && self.escalation.is_some() {
            let why = args
                .get("why")
                .and_then(Value::as_str)
                .unwrap_or("the agent could not finish it")
                .to_string();
            let model = args
                .get("your_model")
                .and_then(Value::as_str)
                .map(String::from);
            return tool_result(
                self.escalate(&format!("The agent handed it up: {why}"), model.as_deref()),
                false,
            );
        }
        match self.service.call(name, args) {
            Ok(out) => json!({ "content": text_content(&out.content), "isError": out.is_error }),
            Err(e) => tool_result(e.to_string(), true),
        }
    }

    fn tools(&self) -> Value {
        let mut list = vec![json!({
            "name": START_TOOL,
            "description": "Start here. Pass the task text; returns the context the harness gathered for it (the relevant code or data, what the tests say now, recalled lessons) and how to finish.",
            "inputSchema": { "type": "object", "properties": { "task": { "type": "string", "description": "The task, verbatim." } }, "additionalProperties": false },
            "annotations": { "title": "Start the harness run", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
        })];
        let finish = self.service.finish_name().map(String::from);
        for d in self.service.tool_defs() {
            list.push(json!({ "name": d.spec.name, "description": d.spec.description, "inputSchema": d.spec.input_schema, "annotations": annotations(&d.spec.name, d.read_only, finish.as_deref()) }));
        }
        if let Some(c) = &self.consult {
            list.push(json!({
                "name": CONSULT_TOOL,
                "description": format!("Ask a stronger model for advice when you are unsure how to go on: how to approach the task, why a check keeps failing, which of two fixes is right. It reads the task, your question and your current changes and answers in a few lines; you keep the task. Cheaper than handing the task up. At most {} per task.", c.cfg.models.consults),
                "inputSchema": { "type": "object", "properties": { "question": { "type": "string", "description": "What you need to know, with what you have tried." } }, "required": ["question"], "additionalProperties": false },
                "annotations": { "title": "Ask a stronger model for advice", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            }));
        }
        if let Some(e) = &self.escalation {
            list.push(json!({
                "name": ESCALATE_TOOL,
                "description": format!("Hand this task to a stronger model when you cannot finish it: your result keeps failing the checks, or the task needs more than you can do. The harness runs the next model on the project's ladder ({}) in this folder, tells it what you tried, checks its result, and tells you the outcome.", e.cfg.models.ladder.join(" → ")),
                "inputSchema": { "type": "object", "properties": { "why": { "type": "string", "description": "What you tried and where you are stuck." }, "your_model": { "type": "string", "description": "Your own model id, if you know it." } }, "required": ["why"], "additionalProperties": false },
                "annotations": { "title": "Hand the task to a stronger model", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            }));
        }
        Value::Array(list)
    }

    /// Ask the consult model (`[models] consult`, else the strongest on the ladder) for advice.
    fn consult(&mut self, question: &str) -> String {
        let Some(c) = self.consult.as_mut() else {
            return "Consulting is off in this project.".into();
        };
        if c.used >= c.cfg.models.consults {
            return "You have used the consults this task allows. Decide with what you know and go on.".into();
        }
        let model = if c.cfg.models.consult.trim().is_empty() {
            c.cfg.models.ladder.last().cloned().unwrap_or_default()
        } else {
            c.cfg.models.consult.clone()
        };
        let tier = match crate::ladder::Tier::parse(&model) {
            Ok(t) => t,
            Err(e) => return format!("Could not consult: {e}"),
        };
        c.used += 1;
        let task = if self.task.trim().is_empty() {
            self.task_file_text.clone()
        } else {
            self.task.clone()
        };
        let material =
            crate::ladder::review_material(&c.root, &crate::ladder::working_diff(&c.root));
        let prompt = format!(
            "## The task\n{}\n\n## The agent's question\n{question}\n{material}\nAnswer the question.",
            task.trim()
        );
        let bin = std::env::var("HARNESSKIT_CLAUDE")
            .ok()
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| c.cfg.models.claude.clone());
        let session = crate::ladder::run_claude(&crate::ladder::ClaudeRun {
            bin: &bin,
            root: &c.root,
            tier: &tier,
            prompt,
            mcp: None,
            lean_system: Some(CONSULTANT.into()),
            extra: vec![],
            timeout: std::time::Duration::from_secs(600),
            log: Some(
                self.run_dir
                    .join(format!("consult-{}.events.jsonl", c.used)),
            ),
            env: vec![],
        });
        // Kept for the ladder's accounting and for the record.
        let path = self.run_dir.join("consults.json");
        let mut all: Vec<Value> = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        all.push(json!({ "model": tier.label(), "question": question, "session": session }));
        let _ = fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::to_string_pretty(&all).unwrap_or_default()
            ),
        );
        if session.is_error || session.final_text.trim().is_empty() {
            return format!(
                "The consult did not complete ({}). Go on with what you know.",
                session.final_text.trim()
            );
        }
        format!(
            "Advice from {} (consult {} of {}):\n{}",
            tier.label(),
            c.used,
            c.cfg.models.consults,
            session.final_text.trim()
        )
    }

    /// Run the ladder from the tier above this session's, and say what came of it.
    fn escalate(&mut self, why: &str, model_hint: Option<&str>) -> String {
        let Some(e) = self.escalation.as_mut() else {
            return "Escalation is off in this project.".into();
        };
        if e.used {
            return "This task was already handed up the ladder once in this session.".into();
        }
        let mut o =
            match crate::ladder::LadderOptions::from_config(&e.root, &e.cfg, self.task.clone()) {
                Ok(o) => o,
                Err(err) => return format!("Could not hand the task up: {err}"),
            };
        let current = model_hint
            .or(e.model.as_deref())
            .and_then(|m| tier_of(&o.ladder, m));
        // An unknown session model is taken as the ladder's first tier.
        let start = current.map(|c| c + 1).unwrap_or(1);
        if start >= o.ladder.len() {
            return "There is no stronger model above this one on the project's ladder.".into();
        }
        e.used = true;
        o.harness = Some(e.harness.clone());
        o.start = Some(start);
        o.route = false;
        o.prior = Some(why.to_string());
        o.id = Some(format!(
            "{}-up",
            self.run_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "session".into())
        ));
        match crate::ladder::climb(&o) {
            Ok(r) => {
                let _ = fs::write(
                    self.run_dir.join("escalation.json"),
                    format!("{}\n", serde_json::to_string_pretty(&r).unwrap_or_default()),
                );
                let path: Vec<String> = r["attempts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| a["model"].as_str().unwrap_or("").to_string())
                    .collect();
                if r["accepted"] == true {
                    format!("Handed up the model ladder ({}): {} finished the task and its result was accepted (support: {}). The changes are in the working tree. The task is done; stop here and report what was done.", path.join(" → "), r["final_model"].as_str().unwrap_or(""), r["support"].as_str().unwrap_or("none"))
                } else {
                    format!("Handed up the model ladder ({}), but no model's result was accepted. The last attempt's changes are in the working tree; report that the task is not done and why.", path.join(" → "))
                }
            }
            Err(err) => format!("Could not hand the task up: {err}"),
        }
    }
}

/// MCP tool annotations, stated honestly. Hosts use them to decide what runs without asking
/// (Codex runs annotated non-destructive tools under a no-approval policy, and refuses the rest).
fn annotations(name: &str, read_only: bool, finish: Option<&str>) -> Value {
    // Commands and whole-file overwrites can destroy work; everything else reads, or edits in place, or submits.
    let destructive = !read_only && matches!(name, "shell" | "fs_write");
    let title = if Some(name) == finish {
        "Submit the result for checking".to_string()
    } else {
        name.replace('_', " ")
    };
    json!({ "title": title, "readOnlyHint": read_only, "destructiveHint": destructive, "idempotentHint": read_only, "openWorldHint": false })
}

fn instructions(
    name: &str,
    harness_instructions: &str,
    finish: Option<&str>,
    shared: bool,
    claims: &str,
) -> String {
    let finish = match finish {
        Some(f) => format!("Finish by calling `{f}`: the harness checks the result, and either accepts it or tells you exactly what to fix (then call it again)."),
        None => "Finish with your final answer.".to_string(),
    };
    // What happens to a file another agent holds follows `[policy] claims`.
    let held = match claims {
        "block" => " Files you edit are held for you; files another agent holds are refused.",
        "warn" => " Files you edit are held for you; when another agent holds a file you edit, you are told: read it again and keep both changes.",
        _ => "",
    };
    let shared = if shared {
        format!(" Memory and the board are shared with every other agent in this project: `memory_search` and `memory_note` for what lasts (how tests run, root causes, pitfalls), `board_post` and `board_read` for what others need now.{held}")
    } else {
        String::new()
    };
    format!(
        "HarnessKit harness `{name}`.\n\n{}\n\nStart by calling `{START_TOOL}` with the task text: it returns the context the harness gathered for this task, the project's skills chosen for it, and what other agents here know and hold. This server's tools work on the same workspace as yours; its shell is sandboxed and every call is recorded.{shared} {finish}",
        harness_instructions.trim()
    )
}

/// Serve one harness run over MCP until stdin closes.
pub fn serve(o: McpOptions, input: impl BufRead, mut output: impl Write) -> Result<(), String> {
    let root =
        fs::canonicalize(&o.root).map_err(|e| format!("--root {}: {e}", o.root.display()))?;
    let (cfg, _) = project_config(&root, o.project.as_deref())?;
    let profile =
        ModelProfile::for_model(o.model.as_deref().unwrap_or("anthropic:claude-opus-5-5"));
    let sandbox = match o.sandbox {
        Some(s) => s,
        None => SandboxMode::parse(cfg.harness.sandbox.as_deref().unwrap_or("auto"))?,
    };
    let opts = PresetOptions {
        corpus: o.corpus.clone(),
        max_steps: None,
        plan: false,
        review: false,
        sandbox,
        host_mode: true,
    };
    let (owner, agent_label) = agent_identity("agent", None);
    let mut a = assemble(
        o.harness.clone().map(HarnessRef::Name),
        AssembleOpts {
            root: &root,
            project: o.project.as_deref(),
            profile: &profile,
            preset: opts,
            spec_dir: None,
            run_id: o.run_id.clone(),
            memory: o.memory.clone(),
            actor: Some(Actor {
                owner,
                label: agent_label,
            }),
            model: o.model.clone(),
            host_mode: true,
            link: None,
            host: Default::default(),
            hooks: true,
            extra_skills: Vec::new(),
            shared_tools: true,
        },
    )?;
    let label = a.label.clone();
    let run_id = a.run_id.clone();
    let mut harness = std::mem::replace(&mut a.harness, hk_kernel::Harness::new("", ""));
    exclude_from_git(&root);
    let run_dir = root.join(".harness").join("runs").join(&run_id);
    let _lock = lock_run(&run_dir, &run_id)?;
    let journal_path = run_dir.join("journal.jsonl");
    if journal_path.exists() {
        return Err(format!("run {run_id} already has a journal; an agent's session cannot be resumed, so give a new run id"));
    }
    let journal = Journal::open(Box::new(FileStore::new(&journal_path)), &run_id);
    let task_file_text = match &o.task_file {
        Some(p) => {
            fs::read_to_string(p).map_err(|e| format!("--task-file {}: {e}", p.display()))?
        }
        None => String::new(),
    };
    let finish = harness.finish.as_ref().map(|f| f.name.clone());
    let instr = instructions(
        &label,
        &harness.instructions,
        finish.as_deref(),
        a.shared.is_some(),
        &cfg.policy.claims,
    );
    // Hosts cut long server instructions short (Claude Code at about 2,000 characters).
    let charter =
        (harness.instructions.len() > 1500).then(|| harness.instructions.trim().to_string());
    let service = Service::new(&mut harness, journal).map_err(|e| e.to_string())?;
    let escalation = if a.config.models.escalation != "off"
        && std::env::var_os("HK_ESCALATED").is_none()
        && !a.config.models.ladder.is_empty()
    {
        Some(Escalation {
            root: a.project.clone(),
            cfg: a.config.clone(),
            harness: label.clone(),
            model: o.model.clone(),
            auto: a.config.models.escalation == "auto",
            used: false,
        })
    } else {
        None
    };
    let consult = (std::env::var("HK_LADDER_AGENT").as_deref() != Ok("codex")
        && a.config.models.consults > 0
        && (!a.config.models.ladder.is_empty() || !a.config.models.consult.is_empty()))
    .then(|| ConsultCtx {
        root: o.root.clone(),
        cfg: a.config.clone(),
        used: 0,
    });
    let mut st = State {
        service,
        run_dir: run_dir.clone(),
        task_file_text,
        agent: "unknown".into(),
        task: String::new(),
        charter,
        escalation,
        consult,
        shared: a.shared.clone(),
    };

    let send = |out: &mut dyn Write, v: Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(
                    &mut output,
                    json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("invalid JSON: {e}") } }),
                );
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else { continue }; // notifications need no answer
        let result: Result<Value, (i64, String)> = match method {
            "initialize" => {
                if let Some(n) = params.pointer("/clientInfo/name").and_then(Value::as_str) {
                    st.agent = n.to_string();
                    if let Some(s) = &a.shared {
                        let _ = s.board.seen(
                            &s.actor.owner,
                            &format!("{} ({n})", s.actor.label),
                            Some(&run_id),
                            now_ms(),
                        );
                    }
                }
                let asked = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                let version = if PROTOCOL_VERSIONS.contains(&asked) {
                    asked
                } else {
                    PROTOCOL_VERSIONS[0]
                };
                Ok(
                    json!({ "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": { "name": "harnesskit", "version": env!("CARGO_PKG_VERSION") }, "instructions": instr }),
                )
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": st.tools() })),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                // A failure inside the harness is a tool error the agent can see, never a dead server.
                Ok(
                    catch_unwind(AssertUnwindSafe(|| st.call(&name, &args))).unwrap_or_else(|_| {
                        tool_result(
                            "The harness failed internally on this call; try another approach.",
                            true,
                        )
                    }),
                )
            }
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            other => Err((-32601, format!("unknown method {other}"))),
        };
        let reply = match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        };
        send(&mut output, reply);
    }
    // The agent's session ended: land the best result there is.
    let reason = if st.service.finished() {
        ""
    } else {
        "the agent ended without an accepted result"
    };
    if let Ok(result) = st.service.finish(reason) {
        st.write_records(&result);
        drop(st);
        a.finish(result.get("support").and_then(Value::as_str));
    }
    Ok(())
}

/// Read the run's result after a session (for launchers and tests).
pub fn read_result(root: &Path, run_id: &str) -> Option<Value> {
    fs::read_to_string(
        root.join(".harness")
            .join("runs")
            .join(run_id)
            .join("result.json"),
    )
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok())
}
