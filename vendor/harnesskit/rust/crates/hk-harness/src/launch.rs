//! One way to start a run, for every caller: the command line, the stdio protocol and the
//! in-process bindings all describe a run as a [`LaunchSpec`] (JSON) and call [`execute`];
//! host mode builds its harness with the same [`assemble`]. There is no second code path to
//! drift.
//!
//! [`assemble`] is where a project's configuration (`harnesskit.toml`) meets a harness: the
//! preset or spec, then the project's hooks (policy, claims, commands, the host's functions),
//! its skills (selected per task, `skill_read`), its shared memory and board, and web tools.

use crate::board::Board;
use crate::config::{find_root, Config};
use crate::host::{self, HostDecl, HostLink, HostModel, HostStore, ProgressStore};
use crate::lessons::{EngineLessons, FileLessons};
use crate::policy::{project_hooks, Actor};
use crate::presets::{self, PresetOptions, PRESETS};
use crate::sandbox::SandboxMode;
use crate::shared::{Shared, SharedProvider, SharedTools};
use crate::skills::{self, Seen, SkillTools, SkillsProvider};
use crate::spec::{self, HarnessSpec};
use hk_kernel::adapters::handle_for;
use hk_kernel::journal::{FileStore, Journal, JournalStore};
use hk_kernel::memory::{LongTerm, MemoryPolicy, NoMemory, Stack, WorkingState};
use hk_kernel::{run, Harness, ModelHandle, ModelProfile, Models, RunOptions};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

pub const PROTOCOL: &str = "hk-harness/1";

/// A preset name, the path of a spec file, or a spec given inline.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum HarnessRef {
    Name(String),
    Inline(Box<HarnessSpec>),
}

/// A model: `"<provider>:<model>"`, `"host"`, or `{"ref", "host", "profile"}`.
#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub enum ModelRef {
    Ref(String),
    Full(ModelDecl),
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ModelDecl {
    /// The model ref. For a host model it chooses the profile (and is the name in the journal).
    #[serde(rename = "ref", default)]
    pub model: Option<String>,
    /// The host makes the model calls (any SDK, any provider).
    #[serde(default)]
    pub host: bool,
    /// Profile field overrides.
    #[serde(default)]
    pub profile: Option<Value>,
}

fn one() -> u64 {
    1
}
fn dot() -> PathBuf {
    PathBuf::from(".")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpec {
    /// `hk-harness/1` when given.
    #[serde(default)]
    pub protocol: Option<String>,
    /// Default: `[harness] default` in the project's config, else `solve`.
    #[serde(default)]
    pub harness: Option<HarnessRef>,
    #[serde(default = "dot")]
    pub root: PathBuf,
    pub task: String,
    /// Default: `[harness] model` in the project's config.
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub advisor: Option<ModelRef>,
    #[serde(default)]
    pub plan: bool,
    #[serde(default)]
    pub review: bool,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub corpus: Option<PathBuf>,
    /// `auto` (default), `os` or `none`.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// `shared` (the project's store and board), `run` (working notes only), `off`, or one of
    /// `none`, `working_state`, `lessons`, `engine`, `host`. Default: the project's `memory.mode`.
    #[serde(default)]
    pub memory: Option<String>,
    /// Resume this run when its journal exists. Default: a new id.
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default = "one")]
    pub seed: u64,
    /// Write every model request to the run directory.
    #[serde(default)]
    pub trace: bool,
    /// Show every journal event to the host as it is written (`event` effects).
    #[serde(default)]
    pub progress: bool,
    /// What the host supplies.
    #[serde(default)]
    pub host: HostDecl,
    /// For an inline harness: the directory its commands see as `HK_SPEC_DIR`. Default: the root.
    #[serde(default)]
    pub spec_dir: Option<PathBuf>,
    /// Extra skill folders, besides the project's.
    #[serde(default)]
    pub skills: Vec<PathBuf>,
    /// Use the project's hooks and policy (default true).
    #[serde(default)]
    pub hooks: Option<bool>,
    /// Where `harnesskit.toml` and the shared memory are, when the root is elsewhere (a
    /// worktree of the project). Default: the nearest folder up from the root with a config, or
    /// the git repository.
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// How this run appears to other agents on the board.
    #[serde(default)]
    pub agent: Option<String>,
    /// Who this run is on the board (claims made under this owner are its own). Default: the run.
    #[serde(default)]
    pub owner: Option<String>,
    /// A replay of a recorded run: nothing is written back to the project (memory, board).
    #[serde(default)]
    pub replay: bool,
}

fn model_handle(
    m: &ModelRef,
    role: &str,
    link: Option<&Rc<HostLink>>,
) -> Result<ModelHandle, String> {
    let (reference, is_host, overrides) = match m {
        ModelRef::Ref(s) if s == "host" => (None, true, None),
        ModelRef::Ref(s) => (Some(s.clone()), false, None),
        ModelRef::Full(d) => (d.model.clone(), d.host, d.profile.clone()),
    };
    if !is_host {
        let r = reference.ok_or(format!("the {role} model needs a `ref`"))?;
        if let Some(original) = r.strip_prefix("replay:") {
            // A replay answers every call from the journal; reaching the model means it diverged.
            let mut profile = ModelProfile::for_model(original);
            if let Some(o) = &overrides {
                profile = profile.with_overrides(o)?;
            }
            return Ok(ModelHandle {
                model: original.to_string(),
                adapter: Box::new(ReplayOnly),
                profile,
            });
        }
        return handle_for(&r, overrides.as_ref());
    }
    let link = link.ok_or(format!("the {role} model is a host model, but this run has no host (use the stdio protocol or a language binding)"))?;
    let name = reference.unwrap_or_else(|| "host".into());
    let mut profile = ModelProfile::for_model(&name);
    if let Some(o) = &overrides {
        profile = profile.with_overrides(o)?;
    }
    Ok(ModelHandle {
        model: name,
        adapter: Box::new(HostModel {
            link: link.clone(),
            role: role.to_string(),
        }),
        profile,
    })
}

struct ReplayOnly;

impl hk_kernel::ModelAdapter for ReplayOnly {
    fn provider(&self) -> &str {
        "replay"
    }
    fn step(
        &self,
        _req: &hk_kernel::StepRequest,
    ) -> Result<hk_kernel::StepResult, hk_kernel::ModelError> {
        Err(hk_kernel::ModelError::Fatal("the replay needed a model call the journal does not have: the run diverged from its journal (the code or the inputs changed)".into()))
    }
}

fn new_run_id(label: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let label: String = label
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{label}-{:x}{:x}", nanos & 0xffff_ffff_ffff, pid & 0xffff)
}

/// Keep the harness's own state (memory, runs, worktrees) out of the repository's status and
/// diffs, locally. The project's skills and hook scripts in `.harness/` stay visible to git.
pub fn exclude_from_git(root: &Path) {
    let info = root.join(".git").join("info");
    if !info.is_dir() {
        return;
    }
    let file = info.join("exclude");
    let current = fs::read_to_string(&file).unwrap_or_default();
    let mut out: Vec<String> = current
        .lines()
        .filter(|l| l.trim() != ".harness/")
        .map(String::from)
        .collect();
    let mut changed = out.len() != current.lines().count();
    for l in crate::install::IGNORED {
        if !out.iter().any(|x| x.trim() == *l) {
            out.push(l.to_string());
            changed = true;
        }
    }
    if changed {
        let _ = fs::write(&file, format!("{}\n", out.join("\n")));
    }
}

/// The harness a reference names: a preset, a spec file (relative paths also against the root), or an inline spec.
pub fn build_harness(
    r: HarnessRef,
    root: &Path,
    profile: &ModelProfile,
    opts: &PresetOptions,
    spec_dir: Option<PathBuf>,
) -> Result<(Harness, String), String> {
    match r {
        HarnessRef::Name(n) if PRESETS.iter().any(|(p, _)| *p == n) => {
            Ok((presets::build(&n, root, profile, opts)?, n))
        }
        HarnessRef::Name(path) => {
            let p = PathBuf::from(&path);
            let p = if p.is_relative() && !p.is_file() {
                root.join(&p)
            } else {
                p
            };
            if !p.is_file() {
                return Err(format!(
                    "\"{path}\" is neither a preset ({}) nor a spec file",
                    PRESETS
                        .iter()
                        .map(|(n, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let s = spec::load(&p)?;
            let name = s.name.clone();
            Ok((spec::build(s, &p, root, profile, opts)?, name))
        }
        HarnessRef::Inline(s) => {
            let dir = spec_dir.unwrap_or_else(|| root.to_path_buf());
            let name = s.name.clone();
            Ok((
                spec::build(*s, &dir.join("inline.json"), root, profile, opts)?,
                name,
            ))
        }
    }
}

/// A memory policy by name (the older names; `shared`, `run` and `off` are handled by [`assemble`]).
pub fn memory_policy(
    m: &str,
    root: &Path,
    run_id: &str,
    link: Option<&Rc<HostLink>>,
) -> Result<Box<dyn MemoryPolicy>, String> {
    Ok(match m {
        "none" | "off" => Box::new(NoMemory),
        "working_state" | "run" => Box::new(WorkingState::new()),
        "lessons" => Box::new(Stack(vec![
            Box::new(WorkingState::new()),
            Box::new(LongTerm::new(FileLessons::new(root), 6)),
        ])),
        "engine" => Box::new(Stack(vec![
            Box::new(WorkingState::new()),
            Box::new(LongTerm::new(EngineLessons::open(root, run_id)?, 6)),
        ])),
        "host" => {
            let l = link.cloned().ok_or("memory \"host\" needs a host")?;
            Box::new(Stack(vec![
                Box::new(WorkingState::new()) as Box<dyn MemoryPolicy>,
                Box::new(LongTerm::new(HostStore { link: l }, 6)),
            ]))
        }
        other => {
            return Err(format!(
                "unknown memory \"{other}\" (shared, run, off, none, working_state, lessons, engine, host)"
            ))
        }
    })
}

/// A run id: the label and a unique suffix.
pub fn fresh_run_id(label: &str) -> String {
    new_run_id(label)
}

/// Lock a run directory for this process (a second process on the same run is refused).
pub fn lock_run(run_dir: &Path, run_id: &str) -> Result<fs::File, String> {
    fs::create_dir_all(run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(run_dir.join("journal.lock"))
        .map_err(|e| format!("{}: {e}", run_dir.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => Err(format!(
            "run {run_id} is already running in another process"
        )),
        Err(fs::TryLockError::Error(e)) => Err(format!("locking run {run_id}: {e}")),
    }
}

/// Sanitised run id.
pub fn clean_run_id(id: &str) -> String {
    id.replace(
        |c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.'),
        "_",
    )
}

// ---------------------------------------------------------------------------------------------
// Assembly

/// What [`assemble`] needs besides the harness reference.
pub struct AssembleOpts<'a> {
    /// The workspace the harness works on.
    pub root: &'a Path,
    /// Where the config and shared memory are (default: found from the root).
    pub project: Option<&'a Path>,
    pub profile: &'a ModelProfile,
    pub preset: PresetOptions,
    pub spec_dir: Option<PathBuf>,
    pub run_id: Option<String>,
    /// A memory name (see [`LaunchSpec::memory`]); default from the config.
    pub memory: Option<String>,
    /// Who this run is on the board.
    pub actor: Option<Actor>,
    /// The model name, for provenance.
    pub model: Option<String>,
    /// Host mode: an agent with its own loop (shared tools are offered to it).
    pub host_mode: bool,
    pub link: Option<Rc<HostLink>>,
    pub host: HostDecl,
    pub hooks: bool,
    pub extra_skills: Vec<PathBuf>,
    /// Offer the board and memory tools in an embedded run (team runs).
    pub shared_tools: bool,
}

pub struct Assembled {
    pub harness: Harness,
    pub label: String,
    pub run_id: String,
    pub config: Config,
    pub project: PathBuf,
    pub shared: Option<Rc<Shared>>,
    pub skills_seen: Seen,
}

impl Assembled {
    /// Settle what the run leaves in the project: claims released, trusted notes, skill outcomes.
    pub fn finish(&self, support: Option<&str>) {
        let seen = self.skills_seen.borrow().clone();
        match &self.shared {
            Some(s) => s.finish(support, &seen),
            None => {
                if !seen.is_empty() && self.config.memory.mode != "off" {
                    if let Ok(b) = Board::open(&self.config.memory_dir(&self.project)) {
                        let _ = b.record_skills(
                            &self.run_id,
                            &self.label,
                            &seen,
                            support,
                            crate::board::now_ms(),
                        );
                    }
                }
            }
        }
    }
}

/// The project config for a workspace (and the folder it was found in).
pub fn project_config(root: &Path, project: Option<&Path>) -> Result<(Config, PathBuf), String> {
    let project = match project {
        Some(p) => fs::canonicalize(p).map_err(|e| format!("project {}: {e}", p.display()))?,
        None => find_root(root),
    };
    Ok((Config::load(&project)?, project))
}

/// Build a harness for a run, with everything the project declares.
pub fn assemble(r: Option<HarnessRef>, o: AssembleOpts) -> Result<Assembled, String> {
    let (cfg, project) = project_config(o.root, o.project)?;
    let r = r.unwrap_or_else(|| {
        HarnessRef::Name(
            cfg.harness
                .default
                .clone()
                .unwrap_or_else(|| "solve".into()),
        )
    });
    let (mut harness, label) = build_harness(r, o.root, o.profile, &o.preset, o.spec_dir.clone())?;
    // A model ladder working on an action that cannot be undone runs its tiers in draft: the
    // result is recorded but not landed, and the ladder lands the accepted one itself, once.
    if std::env::var("HK_DEFER_LAND").is_ok_and(|v| v == "1") && harness.land.is_some() {
        harness.land = Some(Box::new(|_, support| {
            Ok(serde_json::json!({ "deferred": true, "support": support.as_str() }))
        }));
    }
    let run_id = clean_run_id(&o.run_id.clone().unwrap_or_else(|| new_run_id(&label)));
    let actor = o.actor.clone().unwrap_or_else(|| Actor {
        owner: format!("run:{run_id}"),
        label: format!(
            "harnesskit {label}{}",
            o.model
                .as_deref()
                .map(|m| format!(" ({m})"))
                .unwrap_or_default()
        ),
    });
    let memory = o.memory.clone().unwrap_or_else(|| cfg.memory.mode.clone());

    // Memory: the shared store and board, or one of the per-run policies.
    let mut shared = None;
    if memory == "shared" {
        let s = Shared::open(
            &project,
            &cfg,
            actor.clone(),
            &run_id,
            &label,
            o.model.as_deref(),
        )?;
        // Lessons the harness derives are written to the shared store; recall comes through
        // the provider below, with ids the agent can give feedback on.
        let dir = cfg.memory_dir(&project);
        harness.memory = Box::new(Stack(vec![
            Box::new(WorkingState::new()),
            Box::new(LongTerm::new(
                EngineLessons::open_dir(&project, &dir, &run_id, &actor.label, o.model.as_deref())?,
                0,
            )),
        ]));
        harness.providers.push(Box::new(SharedProvider {
            shared: s.clone(),
            k: cfg.memory.recall,
        }));
        if o.host_mode || o.shared_tools {
            harness.toolsets.push(Box::new(SharedTools(s.clone())));
        }
        shared = Some(s);
    } else {
        harness.memory = memory_policy(&memory, &project, &run_id, o.link.as_ref())?;
    }

    // Skills: chosen per task, the rest readable.
    let seen: Seen = Rc::default();
    let mut dirs = cfg.skill_dirs(&project);
    dirs.extend(o.extra_skills.iter().map(|p| {
        if p.is_absolute() {
            p.clone()
        } else {
            project.join(p)
        }
    }));
    let (loaded, _problems) = skills::load(&dirs);
    let loaded: Vec<_> = loaded
        .into_iter()
        .filter(|s| s.applies_to(&label) && !s.name.is_empty())
        .collect();
    if !loaded.is_empty() {
        let stats = shared
            .as_ref()
            .map(|s| s.board.skill_stats().unwrap_or_default())
            .unwrap_or_default();
        let all = Rc::new(loaded);
        // Skills go first: they shape how the model reads everything after them.
        harness.providers.insert(
            0,
            Box::new(SkillsProvider {
                skills: all.clone(),
                harness: label.clone(),
                k: cfg.skills.top_k,
                stats,
                seen: seen.clone(),
            }),
        );
        harness.toolsets.push(Box::new(SkillTools {
            skills: all,
            harness: label.clone(),
            seen: seen.clone(),
        }));
    }

    // Web.
    if let Some(p) = &cfg.web.provider {
        harness.toolsets.push(Box::new(crate::web::WebTools::new(
            p,
            cfg.web.url.as_deref(),
        )?));
    }

    // Hooks: the project's policy and commands, then the host's functions.
    if o.hooks {
        let mut hooks = project_hooks(
            o.root,
            &with_abs_memory(&cfg, &project),
            &label,
            &run_id,
            Some(&actor),
        )?;
        hooks.append(&mut harness.hooks);
        harness.hooks = hooks;
    }
    if let Some(l) = &o.link {
        host::attach(&mut harness, &o.host, l)?;
    }
    Ok(Assembled {
        harness,
        label,
        run_id,
        config: cfg,
        project,
        shared,
        skills_seen: seen,
    })
}

/// The config with the memory path made absolute against the project (for a worktree root).
fn with_abs_memory(cfg: &Config, project: &Path) -> Config {
    let mut c = cfg.clone();
    c.memory.path = cfg.memory_dir(project).to_string_lossy().to_string();
    c
}

fn model_json(m: &ModelRef) -> Value {
    match m {
        ModelRef::Ref(s) => json!(s),
        ModelRef::Full(d) => json!({ "ref": d.model, "host": d.host, "profile": d.profile }),
    }
}

/// The model for a run: the spec's, else the project's.
fn resolve_model(
    m: Option<ModelRef>,
    cfg: &Config,
    role: &str,
) -> Result<Option<ModelRef>, String> {
    Ok(match m {
        Some(m) => Some(m),
        None => {
            let from_cfg = if role == "main" {
                cfg.harness.model.clone()
            } else {
                cfg.harness.advisor.clone()
            };
            match (from_cfg, cfg.profile_json().filter(|_| role == "main")) {
                (Some(r), Some(p)) => Some(ModelRef::Full(ModelDecl { model: Some(r), host: false, profile: Some(p) })),
                (Some(r), None) => Some(ModelRef::Ref(r)),
                (None, _) if role == "main" => {
                    return Err("no model: give one (--model provider:model) or set [harness] model in harnesskit.toml".into())
                }
                _ => None,
            }
        }
    })
}

/// Run a launch spec to its end and return the result (also written to the run directory).
/// `link` is the host, when there is one; `cancel` stops the run at the next step boundary.
pub fn execute(
    raw: Value,
    link: Option<Rc<HostLink>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    let mut spec: LaunchSpec =
        serde_json::from_value(raw.clone()).map_err(|e| format!("invalid launch spec: {e}"))?;
    if let Some(p) = spec.protocol.as_deref().filter(|p| *p != PROTOCOL) {
        return Err(format!("this engine speaks {PROTOCOL}, not {p}"));
    }
    let root =
        fs::canonicalize(&spec.root).map_err(|e| format!("root {}: {e}", spec.root.display()))?;
    if spec.task.trim().is_empty() {
        return Err("the task is empty".into());
    }
    if !spec.host.is_empty() && link.is_none() {
        return Err(
            "this run declares host tools, checks, providers, hooks or landing, but has no host"
                .into(),
        );
    }
    let (cfg, _) = project_config(&root, spec.project.as_deref())?;
    let main_ref = resolve_model(spec.model.clone(), &cfg, "main")?.expect("main model");
    let main = model_handle(&main_ref, "main", link.as_ref())?;
    let advisor_ref = resolve_model(spec.advisor.clone(), &cfg, "advisor")?;
    let advisor = match &advisor_ref {
        Some(a) => Some(model_handle(a, "advisor", link.as_ref())?),
        None => None,
    };
    let plan = spec.plan || cfg.harness.plan && advisor.is_some();
    let review = spec.review || cfg.harness.review && advisor.is_some();
    if (plan || review) && advisor.is_none() {
        return Err("plan and review need an advisor model".into());
    }
    let opts = PresetOptions {
        corpus: spec.corpus.clone(),
        max_steps: spec.max_steps.or(cfg.harness.max_steps),
        plan,
        review,
        sandbox: SandboxMode::parse(
            spec.sandbox
                .as_deref()
                .or(cfg.harness.sandbox.as_deref())
                .unwrap_or("auto"),
        )?,
        host_mode: false,
    };
    let actor = match (&spec.owner, &spec.agent) {
        (Some(o), a) => Some(Actor {
            owner: o.clone(),
            label: a.clone().unwrap_or_else(|| o.clone()),
        }),
        (None, Some(a)) => Some(Actor {
            owner: format!("{a}:{}", std::process::id()),
            label: a.clone(),
        }),
        (None, None) => None,
    };
    let mut a = assemble(
        spec.harness.take(),
        AssembleOpts {
            root: &root,
            project: spec.project.as_deref(),
            profile: &main.profile,
            preset: opts.clone(),
            spec_dir: spec.spec_dir.clone(),
            run_id: spec.run_id.clone(),
            memory: spec.memory.clone(),
            actor,
            model: Some(main.model.clone()),
            host_mode: false,
            link: link.clone(),
            host: spec.host.clone(),
            hooks: spec.hooks.unwrap_or(true),
            extra_skills: spec.skills.clone(),
            shared_tools: false,
        },
    )?;
    if let Some(n) = opts.max_steps {
        a.harness.budgets.max_steps = n;
    }
    let run_id = a.run_id.clone();

    exclude_from_git(&root);
    let run_dir = root.join(".harness").join("runs").join(&run_id);
    fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    // One process per run: a second one on the same journal would interleave events.
    let lock = lock_run(&run_dir, &run_id)?;
    let journal_path = run_dir.join("journal.jsonl");
    // What started the run, so `harnesskit runs replay` can rebuild it without a model.
    let mut launch = raw.clone();
    launch["run_id"] = json!(run_id);
    launch["root"] = json!(root);
    // The models as resolved (a replay must not depend on the config at the time).
    launch["model"] = model_json(&main_ref);
    if let Some(a) = &advisor_ref {
        launch["advisor"] = model_json(a);
    }
    let _ = fs::write(
        run_dir.join("launch.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&launch).unwrap_or_default()
        ),
    );
    let store: Box<dyn JournalStore> = match (&link, spec.progress) {
        (Some(l), true) => Box::new(ProgressStore {
            inner: FileStore::new(&journal_path),
            link: l.clone(),
        }),
        _ => Box::new(FileStore::new(&journal_path)),
    };
    let mut journal = Journal::open(store, &run_id);
    let resumed = journal.resumed();
    let environment = hk_kernel::Environment::name(a.harness.env.as_ref());
    let model_name = main.model.clone();
    let advisor_name = advisor.as_ref().map(|a| a.model.clone());

    let models = Models { main, advisor };
    let started = Instant::now();
    let result = run(
        &mut a.harness,
        &models,
        &spec.task,
        &mut journal,
        &RunOptions {
            seed: spec.seed,
            trace_dir: spec.trace.then(|| run_dir.join("requests")),
            cancel,
        },
    )
    .map_err(|e| format!("run {run_id}: {e}"))?;
    drop(lock);
    if !spec.replay {
        a.finish(result.support.map(|s| s.as_str()));
    }

    if let Some(landed) = result.landed.as_ref().filter(|l| l.is_object()) {
        let _ = fs::write(
            run_dir.join("case.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(landed).unwrap_or_default()
            ),
        );
    }
    let out = json!({
        "run_id": run_id,
        "harness": a.label,
        "model": model_name,
        "advisor": advisor_name,
        "environment": environment,
        "resumed": resumed,
        "outcome": result.outcome,
        "support": result.support.map(|s| s.as_str()),
        "reason": result.reason,
        "steps": result.steps,
        "consults": result.consults,
        "usage": result.usage,
        "usage_by_model": result.usage_by_model,
        "submission": result.submission,
        "landed": result.landed,
        "final_text": result.final_text,
        "skills": a.skills_seen.borrow().clone(),
        "journal": journal_path,
        "wall_ms": started.elapsed().as_millis() as u64,
    });
    let _ = fs::write(
        run_dir.join("result.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&out).unwrap_or_default()
        ),
    );
    Ok(out)
}
