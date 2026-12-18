//! A harness declared as data.
//!
//! A spec names an environment, adds tools, a result schema, checks and a landing step, and
//! picks memory, control and budget settings. Tools, checks and the landing step are
//! commands, so they can be written in any language:
//!
//! - a **tool** gets its arguments as JSON on stdin (and in `HK_ARGS`); stdout is the result;
//!   a non-zero exit makes it an error the model sees;
//! - a **check** gets the submission as JSON on stdin; exit 0 passes, exit 2 means it could
//!   not run, any other exit fails with stdout as the feedback. A check is soft unless the
//!   spec says `"hard": true`: declare a check hard only when its evidence is objective;
//! - **land** gets `{"submission", "support"}` on stdin; JSON on stdout is recorded.
//!
//! For a model ladder, a spec can also say:
//!
//! - `"proof": true` on a check: its pass proves the result (a refund within policy, a level
//!   cleared, loudness in range), so the ladder accepts it without a review;
//! - `"irreversible": true`: landing acts on the world (a message sent, a payment made). Every
//!   tier then works in draft (landing is held back), nothing is run twice to check or audit it,
//!   and the ladder lands the accepted result once;
//! - `"fingerprint"`: a command that prints a submission in a canonical form, so two attempts can
//!   be compared (the same resolution, the same edit list, the same move).
//!
//! Commands run in the workspace root with `HK_ROOT` and `HK_SPEC_DIR` set.

use crate::corpus::CorpusEnv;
use crate::data::DataEnv;
use crate::exec::run_shell_with_input;
use crate::presets::{self, PresetOptions};
use crate::sandbox::SandboxMode;
use crate::workspace::{Workspace, WorkspaceOptions};
use hk_kernel::control::{RuleController, RuleOptions};
use hk_kernel::harness::{FinishSpec, Harness};
use hk_kernel::memory::{NoMemory, WorkingState};
use hk_kernel::tool::{ToolDef, ToolOutput, ToolSet};
use hk_kernel::verify::{FnCheck, Verdict};
use hk_kernel::ModelProfile;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EnvSpec {
    /// `workspace`, `corpus`, `data` or `none`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub read_only: bool,
    pub shell: Option<bool>,
    pub code_index: Option<bool>,
    /// `corpus`: the documents file, relative to the workspace root.
    pub corpus: Option<String>,
    /// `workspace`: isolation for the model's commands (`auto`, `os`, `none`). Default: the run's setting.
    pub sandbox: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct CommandTool {
    pub name: String,
    pub description: String,
    #[serde(default = "empty_schema")]
    pub input_schema: Value,
    pub command: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct CommandCheck {
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub hard: bool,
    /// Its pass proves the result right (not merely that nothing looks wrong): a model ladder
    /// accepts a proven result without a review.
    #[serde(default)]
    pub proof: bool,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishDecl {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub schema: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandDecl {
    pub command: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct BudgetDecl {
    pub max_steps: Option<usize>,
    pub max_attempts: Option<usize>,
    pub max_consults: Option<usize>,
    pub max_tokens: Option<u64>,
    pub max_wall_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ControlDecl {
    pub plan: Option<bool>,
    pub review: Option<bool>,
    pub soft_retries: Option<u64>,
    pub stuck_errors: Option<u64>,
    pub stuck_repeats: Option<u64>,
    pub warn_steps_left: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ContextDecl {
    pub keep_recent_turns: Option<usize>,
    pub maintain_every: Option<usize>,
    pub high_water: Option<f64>,
    pub low_water: Option<f64>,
    pub supersede: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessSpec {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    /// Start from a preset (`solve`, `locate`, `answer`, `analyze`, `bare`) and change it.
    #[serde(default)]
    pub extends: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub environment: Option<EnvSpec>,
    #[serde(default)]
    pub tools: Vec<CommandTool>,
    #[serde(default)]
    pub finish: Option<FinishDecl>,
    #[serde(default)]
    pub checks: Vec<CommandCheck>,
    #[serde(default)]
    pub advisory: Vec<String>,
    #[serde(default)]
    pub land: Option<LandDecl>,
    /// Landing acts on the world and cannot be undone (a message sent, a payment made, a post
    /// published). A model ladder then lands only the accepted result, once: tiers work in draft,
    /// and nothing is run twice to check or audit it.
    #[serde(default)]
    pub irreversible: bool,
    /// A command that gets a submission as JSON on stdin and prints it in a canonical form, so two
    /// attempts can be compared (the same resolution, the same edit list, the same move). Default:
    /// the submission's answer or first file.
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// `working_state` (default) or `none`.
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub budgets: BudgetDecl,
    #[serde(default)]
    pub control: ControlDecl,
    #[serde(default)]
    pub context: ContextDecl,
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}
fn default_timeout() -> u64 {
    120
}

struct CommandTools {
    root: PathBuf,
    spec_dir: PathBuf,
    tools: Vec<CommandTool>,
}

/// Set while `harnesskit kit check` tries a kit out: its commands then see `HK_DRY_RUN=1`, so a
/// script that acts on the world (sends, pays, posts) can leave the world alone.
static DRY_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_dry_run(on: bool) {
    DRY_RUN.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn run_command(
    root: &Path,
    spec_dir: &Path,
    command: &str,
    stdin: &Value,
    timeout_s: u64,
) -> crate::exec::ExecResult {
    let input = stdin.to_string();
    let (root_s, dir_s) = (root.to_string_lossy(), spec_dir.to_string_lossy());
    let mut env: Vec<(&str, &str)> = vec![
        ("HK_ROOT", &root_s),
        ("HK_SPEC_DIR", &dir_s),
        ("HK_ARGS", &input),
    ];
    if DRY_RUN.load(std::sync::atomic::Ordering::Relaxed) {
        env.push(("HK_DRY_RUN", "1"));
    }
    run_shell_with_input(root, command, &input, timeout_s, &env)
}

/// Run one of a spec's tools the way a run would.
pub fn tool_output(root: &Path, spec_dir: &Path, t: &CommandTool, input: &Value) -> ToolOutput {
    let name = &t.name;
    let r = run_command(root, spec_dir, &t.command, input, t.timeout_s);
    if r.timed_out {
        return ToolOutput::err(format!(
            "{name} did not finish within {} seconds.",
            t.timeout_s
        ));
    }
    if r.code == Some(0) {
        ToolOutput::ok(if r.stdout.trim().is_empty() {
            "(no output)".to_string()
        } else {
            r.stdout.trim_end().to_string()
        })
    } else {
        ToolOutput::err(format!(
            "{name} failed (exit {}):\n{}",
            r.code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into()),
            r.combined().trim_end()
        ))
    }
}

/// Run one of a spec's checks on a submission the way a run would.
pub fn check_verdict(root: &Path, spec_dir: &Path, c: &CommandCheck, sub: &Value) -> Verdict {
    let res = run_command(root, spec_dir, &c.command, sub, c.timeout_s);
    if res.timed_out {
        return Verdict::inconclusive(
            "timeout",
            format!("did not finish within {} seconds", c.timeout_s),
        );
    }
    match res.code {
        Some(0) => Verdict::Pass {
            note: res.stdout.trim().chars().take(200).collect(),
        },
        Some(2) | Some(126) | Some(127) | None => Verdict::inconclusive(
            "could_not_run",
            res.combined().trim().chars().take(400).collect::<String>(),
        ),
        Some(_) => {
            let feedback = if res.stdout.trim().is_empty() {
                res.stderr.trim().to_string()
            } else {
                res.stdout.trim().to_string()
            };
            let feedback = if feedback.is_empty() {
                format!("The check `{}` failed.", c.id)
            } else {
                feedback
            };
            Verdict::Fail {
                hard: c.hard,
                kind: c.kind.clone().unwrap_or_else(|| "failed".into()),
                feedback,
            }
        }
    }
}

/// Run a spec's fingerprint command on a submission.
pub fn fingerprint_output(
    root: &Path,
    spec_dir: &Path,
    command: &str,
    sub: &Value,
) -> Result<String, String> {
    let r = run_command(root, spec_dir, command, sub, 60);
    if r.ok() && !r.stdout.trim().is_empty() {
        Ok(r.stdout.trim().to_string())
    } else if r.ok() {
        Err("it printed nothing".into())
    } else {
        Err(r.combined().trim().chars().take(300).collect())
    }
}

impl ToolSet for CommandTools {
    fn defs(&self) -> Vec<ToolDef> {
        self.tools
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
        let Some(t) = self.tools.iter().find(|t| t.name == name) else {
            return ToolOutput::err(format!("Unknown tool: {name}"));
        };
        tool_output(&self.root, &self.spec_dir, t, input)
    }
}

pub fn load(path: &Path) -> Result<HarnessSpec, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("harness spec {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("harness spec {}: {e}", path.display()))
}

/// What a model ladder needs from a spec file besides the harness: whether landing cannot be
/// undone, how to compare two results, and how to land the accepted one itself.
pub struct LadderHooks {
    pub irreversible: bool,
    fingerprint: Option<String>,
    land: Option<String>,
    root: PathBuf,
    spec_dir: PathBuf,
}

impl LadderHooks {
    /// The hooks of a harness reference, when it names a spec file.
    pub fn for_harness(harness: &str, root: &Path) -> Option<LadderHooks> {
        let p = PathBuf::from(harness);
        let p = if p.is_relative() { root.join(&p) } else { p };
        if !p.is_file() {
            return None;
        }
        let s = load(&p).ok()?;
        let spec_dir = spec_dir_of(&p);
        Some(LadderHooks {
            irreversible: s.irreversible,
            fingerprint: s.fingerprint,
            land: s.land.map(|l| l.command),
            root: root.to_path_buf(),
            spec_dir,
        })
    }

    /// The spec's canonical form of a submission, when it has a fingerprint command.
    pub fn fingerprint(&self, submission: &Value) -> Option<Option<String>> {
        let cmd = self.fingerprint.as_ref()?;
        let res = run_command(&self.root, &self.spec_dir, cmd, submission, 60);
        Some(
            (res.code == Some(0))
                .then(|| res.stdout.trim().to_string())
                .filter(|s| !s.is_empty()),
        )
    }

    /// Land an accepted result (the ladder holds landing back while tiers work in draft).
    pub fn land(&self, submission: &Value, support: &str) -> Option<Result<Value, String>> {
        let cmd = self.land.as_ref()?;
        let res = run_command(
            &self.root,
            &self.spec_dir,
            cmd,
            &json!({ "submission": submission, "support": support }),
            120,
        );
        Some(if res.ok() {
            Ok(serde_json::from_str(res.stdout.trim())
                .unwrap_or_else(|_| json!({ "output": res.stdout.trim() })))
        } else {
            Err(format!(
                "the land command failed: {}",
                res.combined().trim()
            ))
        })
    }
}

/// The folder a spec file is in, absolute: what `HK_SPEC_DIR` is set to. A bare file name
/// (`refund.json`) has an empty parent, which must not become an empty `HK_SPEC_DIR`.
fn spec_dir_of(spec_path: &Path) -> PathBuf {
    let abs = std::fs::canonicalize(spec_path).unwrap_or_else(|_| spec_path.to_path_buf());
    let dir = abs
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

/// Build the harness a spec describes, for a workspace root.
pub fn build(
    spec: HarnessSpec,
    spec_path: &Path,
    root: &Path,
    profile: &ModelProfile,
    opts: &PresetOptions,
) -> Result<Harness, String> {
    let spec_dir = spec_dir_of(spec_path);
    let root =
        std::fs::canonicalize(root).map_err(|e| format!("workspace {}: {e}", root.display()))?;

    let mut h = match &spec.extends {
        Some(base) => presets::build(base, &root, profile, opts)?,
        None => {
            let instructions = spec
                .instructions
                .clone()
                .ok_or("a harness spec needs `instructions` (or `extends` a preset)")?;
            let mut h = Harness::new(&spec.name, &instructions);
            let env = spec.environment.as_ref();
            match env.map(|e| e.kind.as_str()).unwrap_or("none") {
                "workspace" => {
                    let e = env.expect("kind was read from it");
                    let ws = Workspace::open(
                        &root,
                        WorkspaceOptions {
                            sandbox: match &e.sandbox {
                                Some(m) => SandboxMode::parse(m)?,
                                None => opts.sandbox,
                            },
                            view_lines: profile.view_lines as usize,
                            read_only: e.read_only,
                            shell: e.shell.unwrap_or(!e.read_only),
                            code_index: e.code_index.unwrap_or(true),
                            ..Default::default()
                        },
                    )?;
                    h = h.env(ws);
                }
                "corpus" => {
                    let file = env
                        .and_then(|e| e.corpus.clone())
                        .map(|c| root.join(c))
                        .unwrap_or_else(|| root.join(".harnesskit").join("corpus.json"));
                    h = h.env(CorpusEnv::from_file(&file)?);
                }
                "data" => h = h.env(DataEnv::open(&root)?),
                "none" | "" => {}
                other => {
                    return Err(format!(
                        "unknown environment kind \"{other}\" (workspace, corpus, data, none)"
                    ))
                }
            }
            h
        }
    };
    h.name = spec.name.clone();
    if let Some(v) = spec.version {
        h.version = v;
    }
    if let (Some(i), true) = (&spec.instructions, spec.extends.is_some()) {
        h.instructions = format!("{}\n\n{}", h.instructions, i);
    }
    if !spec.tools.is_empty() {
        h.toolsets.push(Box::new(CommandTools {
            root: root.clone(),
            spec_dir: spec_dir.clone(),
            tools: spec.tools,
        }));
    }
    if let Some(f) = spec.finish {
        h.finish = Some(FinishSpec::new(
            &f.name,
            if f.description.is_empty() {
                "Finish the task with your result."
            } else {
                &f.description
            },
            f.schema,
        ));
    }
    for c in spec.checks {
        if c.proof {
            h.proof.push(c.id.clone());
        }
        let (r, d) = (root.clone(), spec_dir.clone());
        h.checks
            .push(Box::new(FnCheck::new(&c.id.clone(), move |sub| {
                check_verdict(&r, &d, &c, sub)
            })));
    }
    h.advisory.extend(spec.advisory);
    if let Some(l) = spec.land {
        let (r, d) = (root.clone(), spec_dir.clone());
        h.land = Some(Box::new(move |sub, support| {
            let res = run_command(
                &r,
                &d,
                &l.command,
                &json!({ "submission": sub, "support": support.as_str() }),
                120,
            );
            if !res.ok() {
                return Err(format!(
                    "the land command failed: {}",
                    res.combined().trim()
                ));
            }
            Ok(serde_json::from_str(res.stdout.trim())
                .unwrap_or_else(|_| json!({ "output": res.stdout.trim() })))
        }));
    }
    match spec.memory.as_deref() {
        Some("none") => h.memory = Box::new(NoMemory),
        Some("working_state") => h.memory = Box::new(WorkingState::new()),
        None => {}
        Some(other) => {
            return Err(format!(
                "unknown memory policy \"{other}\" (working_state, none)"
            ))
        }
    }
    let b = spec.budgets;
    if let Some(v) = b.max_steps {
        h.budgets.max_steps = v;
    }
    if let Some(v) = b.max_attempts {
        h.budgets.max_attempts = v;
    }
    if let Some(v) = b.max_consults {
        h.budgets.max_consults = v;
    }
    h.budgets.max_tokens = b.max_tokens.or(h.budgets.max_tokens);
    h.budgets.max_wall_ms = b.max_wall_ms.or(h.budgets.max_wall_ms);
    let c = spec.control;
    if c.plan.is_some()
        || c.review.is_some()
        || c.soft_retries.is_some()
        || c.stuck_errors.is_some()
        || c.stuck_repeats.is_some()
        || c.warn_steps_left.is_some()
    {
        let d = RuleOptions::default();
        h.controller = Box::new(RuleController::new(RuleOptions {
            plan: c.plan.unwrap_or(opts.plan),
            review: c.review.unwrap_or(opts.review),
            soft_retries: c.soft_retries.unwrap_or(d.soft_retries),
            stuck_errors: c.stuck_errors.unwrap_or(d.stuck_errors),
            stuck_repeats: c.stuck_repeats.unwrap_or(d.stuck_repeats),
            warn_steps_left: c.warn_steps_left.unwrap_or(d.warn_steps_left),
            ..d
        }));
    }
    let x = spec.context;
    if let Some(v) = x.keep_recent_turns {
        h.context.keep_recent_turns = v;
    }
    if let Some(v) = x.maintain_every {
        h.context.maintain_every = v;
    }
    if let Some(v) = x.high_water {
        h.context.high_water = v;
    }
    if let Some(v) = x.low_water {
        h.context.low_water = v;
    }
    if let Some(v) = x.supersede {
        h.context.supersede = v;
    }
    Ok(h)
}
