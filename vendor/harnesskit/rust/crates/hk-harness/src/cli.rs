//! The `harnesskit` command.
//!
//! ```text
//! harnesskit init --agent claude-code --agent codex     # connect agents to this project
//! harnesskit run --task "fix the refund bug"            # a run with the project's model and harness
//! harnesskit run --issue acme/shop#12 --model anthropic:claude-haiku-5-5
//! harnesskit team --task "move money to integer cents"  # plan, run in worktrees, merge
//! harnesskit runs | runs show <id> | runs replay <id>
//! harnesskit memory review | search <q> | list | accept <id> | reject <id> | forget <id>
//! harnesskit board | board release <resource> | board post <kind> <text>
//! harnesskit skills list | lint | report | show <name>
//! harnesskit doctor | sync | uninstall
//! harnesskit mcp | hook --host <agent> --event <e> | serve     # used by agents and bindings
//! ```

use crate::board::{now_ms, Board};
use crate::config::{find_root, Config};
use crate::install::{self, InitOptions, Launcher};
use crate::launch::{execute, project_config};
use crate::presets::PRESETS;
use crate::skills;
use clap::{Parser, Subcommand};
use hk_memory::{ListQuery, Memory, MemoryConfig, SearchOptions, Status};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "harnesskit", version, about = "HarnessKit: one harness engine for every agent, script and model in a project", long_about = None)]
struct Cli {
    /// The project folder (default: found from the current folder).
    #[arg(long = "project", global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect agents to this project: config, MCP server, native hooks, compiled skills.
    Init(InitArgs),
    /// Refresh the connected agents after editing harnesskit.toml or the skills.
    Sync {
        #[arg(long)]
        launcher: Option<String>,
    },
    /// Disconnect agents (all when none is named). Config, skills and memory stay.
    Uninstall {
        #[arg(long = "agent")]
        agents: Vec<String>,
    },
    /// Run a harness on a task with a model.
    Run(Box<RunArgs>),
    /// Split a change across several agents: plan, run each task in its own worktree, merge.
    Team(TeamArgs),
    /// Recorded runs.
    Runs {
        #[command(subcommand)]
        what: Option<RunsCmd>,
        /// Only the last 7 days.
        #[arg(long)]
        week: bool,
        #[arg(long)]
        json: bool,
    },
    /// The project's shared memory.
    Memory {
        #[command(subcommand)]
        what: MemoryCmd,
    },
    /// What agents working here now hold and posted.
    Board {
        #[command(subcommand)]
        what: Option<BoardCmd>,
    },
    /// The project's skills.
    Skills {
        #[command(subcommand)]
        what: SkillsCmd,
    },
    /// What the model ladder's conductor learned from this project's record, and what it would do.
    Models {
        #[command(subcommand)]
        what: Option<ModelsCmd>,
        /// Only this kind of task (a harness).
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Check the setup: config, agents, launcher, sandbox, models, memory, skills.
    Doctor,
    /// Serve one harness run over MCP on stdio (what connected agents start).
    Mcp(McpArgs),
    /// An agent's native hook (what connected agents run on their own tools).
    Hook {
        #[arg(long)]
        host: String,
        /// pre-tool, session-start, prompt or session-end.
        #[arg(long, default_value = "pre-tool")]
        event: String,
    },
    /// Serve the session protocol (JSON-RPC, one message per line) on stdio, for any language.
    Serve,
    /// List the built-in harnesses.
    Harnesses,
    /// Have a kit built for your own kind of work: it asks you about the work, writes the kit, and proves it.
    Build(BuildArgs),
    /// Your own kits: prove one works, or start one by hand.
    Kit {
        #[command(subcommand)]
        what: KitCmd,
    },
    /// The user guide, offline: a page (`kits`), a section (`kits#solve`), or a search.
    Guide {
        /// A page or `page#section`. Without it: the list of pages.
        topic: Option<String>,
        /// Words to look for across the guide.
        #[arg(long)]
        search: Option<String>,
    },
    /// The profile the engine plans by for a model.
    Profile {
        #[arg(long)]
        model: String,
        #[arg(long)]
        profile: Option<String>,
    },
}

#[derive(clap::Args)]
struct BuildArgs {
    /// What you need agents to do, in your own words. Left out: asked at the terminal, or the
    /// interview in progress is continued.
    need: Option<String>,
    /// Build with this model's API (`<provider>:<model>`) instead of your Claude Code login.
    #[arg(long, conflicts_with = "agent")]
    model: Option<String>,
    /// `claude-code`: build on the model ladder, through your Claude Code login.
    #[arg(long)]
    agent: Option<String>,
    /// Answers to the open questions, as a JSON file: {"<question id>": "<answer>"}.
    #[arg(long)]
    answers: Option<PathBuf>,
    /// Forget the interview in progress and start over.
    #[arg(long)]
    fresh: bool,
    #[arg(long)]
    max_steps: Option<usize>,
    #[arg(long)]
    sandbox: Option<String>,
    /// Print the run's full record as JSON instead of the summary.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum KitCmd {
    /// Prove a kit works, without a model: it loads, its checks pass and fail their samples,
    /// its tools answer, and its scripted runs end as expected. Nothing real is done.
    Check {
        /// The kit's spec (a JSON file).
        spec: PathBuf,
        /// A finished kit: missing samples are failures, not warnings.
        #[arg(long)]
        strict: bool,
        /// Every decision in requirements.json must name its source.
        #[arg(long)]
        traced: bool,
        /// The interview the decisions cite (default: interview.json beside the spec).
        #[arg(long)]
        interview: Option<PathBuf>,
        /// Skip the scripted runs.
        #[arg(long)]
        no_runs: bool,
        #[arg(long)]
        json: bool,
    },
    /// Start a kit by hand: a small working kit with a check, a landing step and samples.
    New {
        name: String,
        /// Where kits live (default: .harness/kits in the project).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// The scripts' language: python or node.
        #[arg(long, default_value = "python")]
        lang: String,
    },
}

#[derive(clap::Args)]
struct InitArgs {
    /// claude-code, codex, cursor, copilot, antigravity, devin (repeat for several).
    #[arg(long = "agent")]
    agents: Vec<String>,
    /// The default model for `harnesskit run` and scripts.
    #[arg(long)]
    model: Option<String>,
    /// How agents start harnesskit (default: how this project installed it).
    #[arg(long)]
    launcher: Option<String>,
    /// Copy HarnessKit's starter skills into .harness/skills.
    #[arg(long)]
    starter_skills: bool,
}

#[derive(clap::Args)]
struct McpArgs {
    /// A preset or a spec file (default: the project's).
    #[arg(long)]
    harness: Option<String>,
    #[arg(long = "root", default_value = ".")]
    workspace: PathBuf,
    #[arg(long)]
    task_file: Option<PathBuf>,
    #[arg(long)]
    run_id: Option<String>,
    #[arg(long)]
    sandbox: Option<String>,
    /// shared (default from the config), run, off.
    #[arg(long)]
    memory: Option<String>,
    #[arg(long)]
    corpus: Option<PathBuf>,
    /// The agent's model, to size tool results for it.
    #[arg(long)]
    model: Option<String>,
}

#[derive(clap::Args, Default)]
struct RunArgs {
    /// A preset (see `harnesskit harnesses`), a spec file, or `team` (default: the project's).
    #[arg(long)]
    harness: Option<String>,
    /// The workspace (default: the project).
    #[arg(long, alias = "root")]
    workspace: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["task_file", "issue"])]
    task: Option<String>,
    #[arg(long, conflicts_with = "issue")]
    task_file: Option<PathBuf>,
    /// A GitHub issue as the task: owner/repo#12, its URL, or #12.
    #[arg(long)]
    issue: Option<String>,
    /// `<provider>:<model>` (default: the project's).
    #[arg(long)]
    model: Option<String>,
    /// A stronger model consulted when the run is stuck.
    #[arg(long)]
    advisor: Option<String>,
    /// Model profile overrides as JSON.
    #[arg(long)]
    profile: Option<String>,
    #[arg(long)]
    plan: bool,
    #[arg(long)]
    review: bool,
    /// shared, run, off (default: the project's).
    #[arg(long)]
    memory: Option<String>,
    #[arg(long)]
    sandbox: Option<String>,
    #[arg(long)]
    run_id: Option<String>,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    #[arg(long)]
    max_steps: Option<usize>,
    #[arg(long)]
    corpus: Option<PathBuf>,
    /// Extra skill folders.
    #[arg(long = "skills")]
    skills: Vec<PathBuf>,
    /// Run without the project's hooks and policy.
    #[arg(long)]
    no_hooks: bool,
    /// Run an agent instead of the engine's own loop: `claude-code` or `codex` climbs the model ladder
    /// (cheapest model first; the task moves up only when the evidence says so).
    #[arg(long)]
    agent: Option<String>,
    /// The ladder, cheapest first (required for Codex; otherwise [models] ladder).
    #[arg(long)]
    ladder: Option<String>,
    /// Reviews results no test proves before they are accepted (default: [models] verifier; `none` for none).
    #[arg(long)]
    verifier: Option<String>,
    /// keep (a stronger model continues from the earlier changes) or reset.
    #[arg(long)]
    handoff: Option<String>,
    /// Do not start at the tier similar earlier tasks needed.
    #[arg(long)]
    no_route: bool,
    /// The ladder without the conductor: every unproven result goes to the verifier.
    #[arg(long)]
    no_learn: bool,
    /// What a right result is worth, in dollars (default: [models] value).
    #[arg(long)]
    value: Option<f64>,
    /// Share of accepted results audited by the next model (default: [models] audit).
    #[arg(long)]
    audit: Option<f64>,
    /// Checks the conductor may use, comma-separated: agree, review (default: [models] judges).
    #[arg(long)]
    judges: Option<String>,
    /// Draft beside a person and never land; give what they did later with `harnesskit models truth`.
    #[arg(long)]
    shadow: bool,
    /// Never give a model a second try with advice; move up instead.
    #[arg(long)]
    no_retry: bool,
    #[arg(long)]
    out: Option<PathBuf>,
    /// Write a new directory containing result.json, report.md and README.md.
    #[arg(long)]
    report_dir: Option<PathBuf>,
    #[arg(long)]
    trace: bool,
}

#[derive(clap::Args)]
struct TeamArgs {
    /// `claude-code`: the planner and every task run in Claude Code (your login): the planner on
    /// the ladder's top tier, each task on the ladder from its cheapest tier.
    #[arg(long)]
    agent: Option<String>,
    /// The change to make (a planner writes the plan).
    #[arg(long, conflicts_with = "plan")]
    task: Option<String>,
    /// A plan file (JSON: goal and tasks with id, task, files, depends_on, model).
    #[arg(long)]
    plan: Option<PathBuf>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    advisor: Option<String>,
    #[arg(long)]
    planner: Option<String>,
    #[arg(long)]
    parallel: Option<usize>,
    /// The command that must pass after each merge (default: the project's tests).
    #[arg(long)]
    check: Option<String>,
    #[arg(long)]
    sandbox: Option<String>,
    #[arg(long)]
    max_steps: Option<usize>,
    /// Plan only.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum RunsCmd {
    /// A run's result and its last events.
    Show { id: String },
    /// Re-run a recorded run from its journal without calling a model; for a model ladder,
    /// re-derive the conductor's decisions from the record as it stood.
    Replay { id: String },
}

#[derive(Subcommand)]
enum MemoryCmd {
    /// Proposed and quarantined items: accept or reject each.
    Review,
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        k: usize,
    },
    List {
        /// active, proposed, quarantined, retired.
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    Accept {
        ids: Vec<String>,
    },
    Reject {
        ids: Vec<String>,
    },
    /// Delete items (their text leaves the store).
    Forget {
        ids: Vec<String>,
    },
    Stats,
}

#[derive(Subcommand)]
enum BoardCmd {
    /// Free a claim whoever holds it (`file:src/a.py`, `task:refunds`, or a path).
    Release { resource: String },
    /// Post for the agents: finding, decision, question or status.
    Post { kind: String, text: String },
}

#[derive(Subcommand)]
enum ModelsCmd {
    /// What the person actually did on a task a ladder drafted in shadow (`run --shadow`): a JSON
    /// file with the submission they would have made. Every attempt is labeled against it.
    Truth {
        ladder: String,
        /// The submission, as JSON (for example {"answer": "…"} or {"files": ["src/a.py"]}).
        file: PathBuf,
    },
    /// Say whether a ladder's result was right: the conductor learns from it.
    Rate {
        /// The ladder id (`harnesskit run --agent claude-code` prints it).
        ladder: String,
        /// right or wrong.
        verdict: String,
    },
}

#[derive(Subcommand)]
enum SkillsCmd {
    List,
    /// Check names, descriptions, size, references and overlaps.
    Lint,
    /// How runs that saw each skill ended.
    Report,
    Show {
        name: String,
    },
    /// Write the skills into the connected agents' folders.
    Compile,
}

/// Panics: a closed stdout (`harnesskit runs | head`) ends the command quietly, as other Unix
/// tools do; anything else is a bug, said once with the version, instead of a bare Rust panic.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        if msg.contains("Broken pipe")
            || msg.contains("os error 32")
            || msg.contains("os error 232")
        {
            std::process::exit(0);
        }
        let at = info
            .location()
            .map(|l| format!(" at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let _ = writeln!(
            io::stderr(),
            "harnesskit {}: internal error{at}: {msg}\nThis is a bug in harnesskit. Rerun with RUST_BACKTRACE=1 and report the output.",
            env!("CARGO_PKG_VERSION")
        );
        if std::env::var_os("RUST_BACKTRACE").is_some() {
            let _ = writeln!(
                io::stderr(),
                "{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }));
}

/// The project's state folder (`.harness/memory`), when something has created it. Read-only
/// commands look before they open it, so running them in any folder leaves nothing behind.
fn state_dir(root: &Path) -> Result<Option<PathBuf>, String> {
    let (cfg, project) = project_config(root, None)?;
    let dir = cfg.memory_dir(&project);
    Ok(dir.is_dir().then_some(dir))
}

pub fn main() -> ExitCode {
    install_panic_hook();
    let cli = Cli::parse();
    if let Some(r) = &cli.root {
        if !r.is_dir() {
            eprintln!("harnesskit: --project {}: not a folder", r.display());
            return ExitCode::from(2);
        }
    }
    let explicit_project = cli.root.clone();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = cli
        .root
        .clone()
        .map(|r| fs::canonicalize(&r).unwrap_or(r))
        .unwrap_or_else(|| find_root(&cwd));
    let r = match cli.command {
        Command::Init(a) => init(&root, &cwd, a),
        Command::Sync { launcher } => install::sync(&root, launcher.as_deref().map(parse_launcher))
            .map(|c| report_changes(&c, "Nothing to update.")),
        Command::Uninstall { agents } => {
            install::uninstall(&root, &agents).map(|c| report_changes(&c, "Nothing to remove."))
        }
        Command::Run(a) => run_cmd(&root, *a),
        Command::Team(a) => team_cmd(&root, a),
        Command::Runs { what, week, json } => runs_cmd(&root, what, week, json),
        Command::Memory { what } => memory_cmd(&root, what),
        Command::Board { what } => board_cmd(&root, what),
        Command::Skills { what } => skills_cmd(&root, what),
        Command::Models {
            what,
            harness,
            json,
        } => models_cmd(&root, what, harness, json),
        Command::Doctor => doctor(&root),
        Command::Mcp(m) => mcp_cmd(m, explicit_project),
        Command::Hook { host, event } => {
            let mut stdin = String::new();
            let _ = io::stdin().read_to_string(&mut stdin);
            let r = crate::hookcmd::run(&host, &event, &stdin, &cwd);
            print!("{}", r.stdout);
            eprint!("{}", r.stderr);
            return ExitCode::from(r.exit.clamp(0, 255) as u8);
        }
        Command::Serve => {
            crate::server::serve(BufReader::new(io::stdin()), Box::new(io::stdout()));
            Ok(ExitCode::SUCCESS)
        }
        Command::Harnesses => {
            for (name, about) in PRESETS {
                println!("{name:<8} {about}");
            }
            println!("team     Split a change across several agents (harnesskit team).");
            println!("\nOr a spec file (JSON): an environment, tools, a result schema, checks and a landing step as commands.");
            Ok(ExitCode::SUCCESS)
        }
        Command::Profile { model, profile } => profile_cmd(&model, profile.as_deref()),
        Command::Build(a) => build_cmd(&root, a),
        Command::Kit { what } => kit_cmd(&root, &cwd, what),
        Command::Guide { topic, search } => match (topic, search) {
            (Some(t), _) => crate::guide::lookup(&t).map(|page| {
                println!("{page}");
                ExitCode::SUCCESS
            }),
            (None, Some(q)) => {
                println!("{}", crate::guide::search(&q, 12));
                Ok(ExitCode::SUCCESS)
            }
            (None, None) => {
                print!("{}", crate::guide::index());
                Ok(ExitCode::SUCCESS)
            }
        },
    };
    match r {
        Ok(c) => c,
        Err(e) => {
            eprintln!("harnesskit: {e}");
            ExitCode::from(2)
        }
    }
}

fn parse_launcher(s: &str) -> Launcher {
    let mut p = s.split_whitespace().map(String::from);
    Launcher {
        command: p.next().unwrap_or_else(|| "harnesskit".into()),
        args: p.collect(),
    }
}

fn report_changes(c: &[install::Change], none: &str) -> ExitCode {
    if c.is_empty() {
        println!("{none}");
    }
    for x in c {
        println!("  {:<44} {}", x.path, x.what);
    }
    ExitCode::SUCCESS
}

fn parse_json(text: Option<&str>) -> Result<Option<Value>, String> {
    match text {
        None => Ok(None),
        Some(t) => serde_json::from_str(t)
            .map(Some)
            .map_err(|e| format!("not valid JSON ({e}): {t}")),
    }
}

// ---------------------------------------------------------------------------------------------

fn starter_skills_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("HARNESSKIT_STARTER_SKILLS") {
        if !d.trim().is_empty() {
            return Some(PathBuf::from(d));
        }
    }
    // Next to the binary (packages ship them there), or the repository's skills/ in a checkout.
    let exe = std::env::current_exe().ok()?;
    for base in exe.ancestors().skip(1).take(6) {
        for c in [base.join("skills"), base.join("share/harnesskit/skills")] {
            if c.join("README.md").is_file()
                || c.is_dir() && skills::load(std::slice::from_ref(&c)).0.len() > 2
            {
                return Some(c);
            }
        }
    }
    None
}

fn init(root: &Path, cwd: &Path, a: InitArgs) -> Result<ExitCode, String> {
    // `init` sets up the folder it is run in unless --root says otherwise.
    let target = if root.join(crate::config::CONFIG_FILE).is_file() {
        root.to_path_buf()
    } else {
        fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
    };
    let starter = if a.starter_skills {
        Some(starter_skills_dir().ok_or(
            "the starter skills were not found next to this binary (set HARNESSKIT_STARTER_SKILLS)",
        )?)
    } else {
        None
    };
    let changes = install::init(
        &target,
        &InitOptions {
            agents: a.agents.clone(),
            model: a.model.clone(),
            launcher: a.launcher.as_deref().map(parse_launcher),
            starter_skills: starter,
        },
    )?;
    println!("HarnessKit in {}", target.display());
    let _ = report_changes(&changes, "Already set up; nothing changed.");
    let cfg = Config::load(&target)?;
    if !cfg.agents.installed.is_empty() {
        println!();
        for id in &cfg.agents.installed {
            if let Ok(h) = install::host(id) {
                println!("  {}", h.note);
            }
        }
    }
    if cfg.harness.model.is_none() {
        println!(
            "\nSet [harness] model in harnesskit.toml to use `harnesskit run` without --model."
        );
    }
    println!("\nNext: open your agent here and give it a task; it calls hk_start. `harnesskit doctor` checks the setup.");
    Ok(ExitCode::SUCCESS)
}

fn run_cmd(root: &Path, a: RunArgs) -> Result<ExitCode, String> {
    let workspace = a
        .workspace
        .clone()
        .map(|w| fs::canonicalize(&w).unwrap_or(w))
        .unwrap_or_else(|| root.to_path_buf());
    let task = match (&a.task, &a.task_file, &a.issue) {
        (Some(t), _, _) => t.clone(),
        (None, Some(f), _) => {
            fs::read_to_string(f).map_err(|e| format!("--task-file {}: {e}", f.display()))?
        }
        (None, None, Some(i)) => crate::github::issue_task(i, &workspace)?,
        (None, None, None) => {
            return Err("give the task with --task, --task-file or --issue".into())
        }
    };
    if let Some(dir) = &a.report_dir {
        if a.harness.as_deref() == Some("team") {
            return Err("--report-dir is not supported for team runs".into());
        }
        crate::report::prepare(dir, a.out.as_deref())?;
    }
    if let Some(agent) = a.agent.clone() {
        return ladder_cmd(root, &workspace, task, &agent, &a);
    }
    if a.harness.as_deref() == Some("team") {
        return team_cmd(
            root,
            TeamArgs {
                agent: None,
                task: Some(task),
                plan: None,
                model: a.model,
                advisor: a.advisor,
                planner: None,
                parallel: None,
                check: None,
                sandbox: a.sandbox,
                max_steps: a.max_steps,
                dry_run: false,
            },
        );
    }
    let mut spec = json!({ "root": workspace, "project": root, "task": task, "seed": a.seed, "plan": a.plan, "review": a.review, "trace": a.trace });
    if let Some(h) = &a.harness {
        spec["harness"] = json!(h);
    }
    if let Some(m) = &a.model {
        spec["model"] = match parse_json(a.profile.as_deref())? {
            Some(p) => json!({ "ref": m, "profile": p }),
            None => json!(m),
        };
    }
    for (k, v) in [
        ("advisor", a.advisor.clone()),
        ("memory", a.memory.clone()),
        ("sandbox", a.sandbox.clone()),
        ("run_id", a.run_id.clone()),
    ] {
        if let Some(v) = v {
            spec[k] = json!(v);
        }
    }
    if let Some(n) = a.max_steps {
        spec["max_steps"] = json!(n);
    }
    if let Some(c) = &a.corpus {
        spec["corpus"] = json!(c);
    }
    if !a.skills.is_empty() {
        spec["skills"] = json!(a.skills);
    }
    if a.no_hooks {
        spec["hooks"] = json!(false);
    }
    let out = execute(spec, None, None)?;
    let text = serde_json::to_string_pretty(&out).unwrap_or_default();
    if let Some(dir) = &a.report_dir {
        crate::report::write(dir, &out, &text, &task)?;
    }
    if let Some(p) = &a.out {
        fs::write(p, format!("{text}\n")).map_err(|e| format!("--out {}: {e}", p.display()))?;
    }
    println!("{text}");
    let s = |k: &str| out[k].as_str().unwrap_or("").to_string();
    eprintln!(
        "harnesskit: run {} {} in {} steps, support {}{}",
        s("run_id"),
        s("outcome"),
        out["steps"],
        out["support"].as_str().unwrap_or("none"),
        if s("reason").is_empty() {
            String::new()
        } else {
            format!(" ({})", s("reason"))
        }
    );
    Ok(if s("outcome") == "error" {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

fn kit_cmd(root: &Path, cwd: &Path, what: KitCmd) -> Result<ExitCode, String> {
    match what {
        KitCmd::Check {
            spec,
            strict,
            traced,
            interview,
            no_runs,
            json,
        } => {
            // A relative spec is looked up from the current folder, then from the project.
            let spec = if spec.is_relative() && !cwd.join(&spec).is_file() {
                root.join(&spec)
            } else {
                spec
            };
            let report = crate::kit::check(&crate::kit::CheckOptions {
                spec,
                project: root.to_path_buf(),
                strict,
                traced,
                interview,
                no_runs,
            });
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "passed": report.passed(), "kit": report.kit, "spec": report.spec, "lines": report.lines })).unwrap_or_default()
                );
            } else {
                print!("{}", report.render());
            }
            Ok(if report.passed() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        KitCmd::New { name, dir, lang } => {
            let dir = dir.unwrap_or_else(|| root.join(".harness").join("kits"));
            let spec = crate::kit::scaffold(&dir, &name, &lang)?;
            let shown = spec
                .strip_prefix(root)
                .unwrap_or(&spec)
                .display()
                .to_string();
            println!("Wrote {shown} with its scripts, samples and README.");
            println!("  Prove it works:  harnesskit kit check {shown}");
            println!("  Then edit kit.json and the scripts, and check again.");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths)
            .any(|d| d.join(program).is_file() || d.join(format!("{program}.exe")).is_file())
    })
}

/// `harnesskit build`: the builder kit, with the person at the terminal.
fn build_cmd(root: &Path, a: BuildArgs) -> Result<ExitCode, String> {
    use crate::kit::Interview;
    let ledger = crate::builder::ledger_path(root);
    if a.fresh {
        let _ = fs::remove_file(&ledger);
    }
    if let Some(file) = &a.answers {
        let n = crate::builder::merge_answers(root, file)?;
        eprintln!(
            "harnesskit: {n} answer{} recorded",
            if n == 1 { "" } else { "s" }
        );
    }
    let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
    let in_progress = Interview::load(&ledger).ok().filter(|i| !i.need.is_empty());
    let need = match (
        a.need.clone().filter(|n| !n.trim().is_empty()),
        &in_progress,
    ) {
        (Some(n), _) => n,
        (None, Some(i)) => {
            eprintln!(
                "harnesskit: continuing the interview in progress ({} answered, {} open). --fresh starts over.\n  Need: {}",
                i.questions.len() - i.open().len(),
                i.open().len(),
                i.need
            );
            i.need.clone()
        }
        (None, None) if interactive => {
            eprintln!("What kind of work do you need a kit for? Describe it in your own words:\n  what a task looks like, what a good result is, and where results should go.");
            eprint!("> ");
            let mut line = String::new();
            io::stdin()
                .lock()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            if line.trim().is_empty() {
                return Err("nothing to build: say what you need".into());
            }
            line.trim().to_string()
        }
        (None, None) => {
            return Err(
                "say what you need: harnesskit build \"<the work you need a kit for>\"".into(),
            )
        }
    };

    let (cfg, _) = project_config(root, None)?;
    let claude = std::env::var("HARNESSKIT_CLAUDE").unwrap_or_else(|_| cfg.models.claude.clone());
    let ladder = match (&a.model, &a.agent) {
        (Some(_), _) => false,
        (None, Some(agent)) if matches!(agent.as_str(), "claude-code" | "claude") => true,
        (None, Some(agent)) => return Err(format!("--agent {agent}: the builder runs on claude-code, or on a model API with --model")),
        (None, None) if cfg.harness.model.is_some() => false,
        (None, None) if on_path(&claude) || Path::new(&claude).is_file() => true,
        (None, None) => return Err("the builder needs a model. Either sign in to Claude Code (https://claude.com/claude-code) so it can use your login, or name a model API: harnesskit build --model anthropic:claude-sonnet-5-5 \"…\" (or set [harness] model in harnesskit.toml)".into()),
    };
    eprintln!(
        "HarnessKit builder ({}). It reads this project, asks you about the work, then writes a kit\ninto .harness/kits/ and proves it works. Nothing else in the project is changed.{}",
        if ladder { "your Claude Code login".to_string() } else { a.model.clone().or(cfg.harness.model.clone()).unwrap_or_default() },
        if interactive { "" } else { "\nNobody is at a terminal: its questions will be recorded for you to answer." }
    );

    let started = std::time::SystemTime::now();
    std::env::set_var(crate::builder::NEED_ENV, &need);
    let out = if ladder {
        // A tier is an agent session with nobody in its chat: its questions come to this terminal.
        if std::env::var_os("HK_ASK").is_none() {
            std::env::set_var("HK_ASK", if interactive { "terminal" } else { "nobody" });
        }
        // A person may take a while to answer: do not let a question time the tool call out.
        if std::env::var_os("MCP_TOOL_TIMEOUT").is_none() {
            std::env::set_var("MCP_TOOL_TIMEOUT", "7200000");
        }
        let mut o = crate::ladder::LadderOptions::from_config(root, &cfg, need.clone())?;
        o.harness = Some("build".into());
        o.timeout = std::time::Duration::from_secs(4 * 3600);
        // A kit that passes `kit check` is proven; there is nothing to audit by building it twice.
        o.audit = 0.0;
        // The need reads like a task ("answer refund requests"). Say what the job is, so no
        // model starts doing the work itself.
        o.brief = Some(crate::builder::BRIEF.into());
        // Designing a kit is harder than using one: the cheapest model does not start.
        o.start = o
            .ladder
            .iter()
            .position(|t| !t.model.contains("haiku"))
            .or(Some(o.ladder.len().saturating_sub(1)));
        crate::ladder::climb(&o)?
    } else {
        let mut spec = json!({ "root": root, "project": root, "task": need, "harness": "build", "memory": "run" });
        if let Some(m) = &a.model {
            spec["model"] = json!(m);
        }
        if let Some(sb) = &a.sandbox {
            spec["sandbox"] = json!(sb);
        }
        if let Some(n) = a.max_steps {
            spec["max_steps"] = json!(n);
        }
        execute(spec, None, None)?
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    }

    // What is on disk says how it ended, whichever way it ran: an accepted kit has its
    // interview beside it; otherwise the interview in progress has the open questions.
    // (A kit folder alone proves nothing: the builder may have written files and then stopped
    // for an answer. The interview in progress is removed only when a kit is accepted.)
    let kits = if ledger.is_file() {
        PathBuf::new()
    } else {
        root.join(".harness").join("kits")
    };
    let built = fs::read_dir(kits)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|d| {
            fs::metadata(d.join(crate::kit::INTERVIEW_FILE))
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= started)
        })
        .find_map(|d| {
            fs::read_dir(&d)
                .ok()?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| {
                    p.extension().is_some_and(|x| x == "json") && crate::spec::load(p).is_ok()
                })
        });
    if let Some(spec) = built {
        let shown = spec
            .strip_prefix(root)
            .unwrap_or(&spec)
            .display()
            .to_string();
        let readme = spec.with_file_name("README.md");
        eprintln!("\nBuilt and proven: {shown}");
        eprintln!(
            "  Read how to use it:      {}",
            readme.strip_prefix(root).unwrap_or(&readme).display()
        );
        eprintln!("  Run it:                  harnesskit run --harness {shown} --agent claude-code --task \"…\"");
        eprintln!("  After changing it:       harnesskit kit check {shown}");
        if !a.json {
            println!("{shown}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let interview = Interview::load(&ledger).unwrap_or_default();
    let open = interview.open();
    if !open.is_empty() {
        eprintln!(
            "\nThe builder needs {} answer{} before it can build:",
            open.len(),
            if open.len() == 1 { "" } else { "s" }
        );
        for q in &open {
            eprintln!("  {}: {}", q.id, q.question.trim());
            for o in &q.options {
                eprintln!("      - {o}");
            }
        }
        eprintln!("Answer at a terminal with `harnesskit build`, or with a file:\n  harnesskit build --answers answers.json     ({{\"{}\": \"<your answer>\"}})", open[0].id);
        return Ok(ExitCode::from(3));
    }
    eprintln!("\nThe builder stopped before a kit passed its checks ({}). Your answers are kept: run `harnesskit build` to continue.", out["reason"].as_str().filter(|r| !r.is_empty()).or(out["outcome"].as_str()).unwrap_or("no result"));
    Ok(ExitCode::from(1))
}

fn ladder_cmd(
    root: &Path,
    workspace: &Path,
    task: String,
    agent: &str,
    a: &RunArgs,
) -> Result<ExitCode, String> {
    use crate::ladder::AgentBackend;
    let backend = match agent {
        "claude-code" | "claude" => AgentBackend::ClaudeCode,
        "codex" => AgentBackend::Codex,
        _ => return Err(format!("--agent {agent}: use claude-code or codex")),
    };
    let is_codex = backend == AgentBackend::Codex;
    if is_codex && a.ladder.is_none() {
        return Err("--agent codex requires --ladder with Codex model IDs, cheapest first".into());
    }
    let parse = if is_codex {
        crate::codex::parse_tier
    } else {
        crate::ladder::Tier::parse
    };
    let (cfg, _) = project_config(root, None)?;
    let mut o = crate::ladder::LadderOptions::from_config(workspace, &cfg, task)?;
    o.agent = backend;
    o.harness = a.harness.clone();
    if let Some(l) = &a.ladder {
        o.ladder = l.split(',').map(parse).collect::<Result<Vec<_>, _>>()?;
    }
    if is_codex {
        // Never silently use the Claude verifier or pricing-based learning for Codex.
        o.verifier = None;
        o.route = false;
        o.learn = false;
    }
    if let Some(v) = &a.verifier {
        o.verifier = if v == "none" || v.is_empty() {
            None
        } else {
            Some(parse(v)?)
        };
    }
    if let Some(h) = &a.handoff {
        o.reset = h == "reset";
    }
    if a.no_route {
        o.route = false;
    }
    if a.no_learn {
        o.learn = false;
    }
    if a.shadow {
        o.shadow = true;
    }
    if a.no_retry {
        o.retry = false;
    }
    if let Some(v) = a.value {
        o.value = v;
    }
    if let Some(x) = a.audit {
        o.audit = x.clamp(0.0, 1.0);
    }
    if let Some(j) = &a.judges {
        o.judges = j
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
    }
    o.id = a.run_id.clone();
    let r = crate::ladder::climb(&o)?;
    let text = serde_json::to_string_pretty(&r).unwrap_or_default();
    if let Some(dir) = &a.report_dir {
        crate::report::write(dir, &r, &text, &o.task)?;
    }
    if let Some(p) = &a.out {
        fs::write(p, format!("{text}\n")).map_err(|e| format!("--out {}: {e}", p.display()))?;
    }
    println!("{text}");
    let steps: Vec<String> = r["attempts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            format!(
                "{} ({}, {})",
                x["model"].as_str().unwrap_or(""),
                x["decision"]
                    .as_str()
                    .unwrap_or("")
                    .split(':')
                    .next()
                    .unwrap_or(""),
                if is_codex {
                    "cost unreported".into()
                } else {
                    format!("${:.4}", x["session"]["cost_usd"].as_f64().unwrap_or(0.0))
                }
            )
        })
        .collect();
    eprintln!(
        "harnesskit: {} · {} · {}",
        steps.join(" → "),
        if r["accepted"] == true {
            "accepted"
        } else {
            "not accepted"
        },
        if is_codex {
            "cost unreported (Codex reports tokens)".into()
        } else {
            format!("${:.4}", r["cost_usd"].as_f64().unwrap_or(0.0))
        }
    );
    Ok(ExitCode::SUCCESS)
}

fn team_cmd(root: &Path, a: TeamArgs) -> Result<ExitCode, String> {
    let (cfg, _) = project_config(root, None)?;
    let model = match &a.agent {
        Some(_) => a.model.clone().unwrap_or_default(),
        None => a
            .model
            .clone()
            .or(cfg.harness.model.clone())
            .ok_or("give --model or set [harness] model in harnesskit.toml")?,
    };
    let plan = match &a.plan {
        Some(p) => Some(
            serde_json::from_str(
                &fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
            )
            .map_err(|e| format!("{}: {e}", p.display()))?,
        ),
        None => None,
    };
    let r = crate::team::run_team(crate::team::TeamOptions {
        root: root.to_path_buf(),
        goal: a.task.clone(),
        plan,
        model,
        advisor: a.advisor.clone().or(cfg.harness.advisor.clone()),
        planner: a.planner.clone().or(cfg.team.planner.clone()),
        parallel: a.parallel.unwrap_or(cfg.team.parallel),
        check: a.check.clone(),
        sandbox: a.sandbox.clone().or(cfg.harness.sandbox.clone()),
        max_steps: a.max_steps,
        dry_run: a.dry_run,
        agent: a.agent.clone(),
    })?;
    println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    if let Some(results) = r["results"].as_array() {
        eprintln!(
            "harnesskit team: {} of {} tasks merged",
            r["merged"],
            results.len()
        );
        for x in results {
            eprintln!(
                "  {:<16} {:<13} {}",
                x["id"].as_str().unwrap_or(""),
                x["status"].as_str().unwrap_or(""),
                x["detail"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(100)
                    .collect::<String>()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn mcp_cmd(m: McpArgs, project: Option<PathBuf>) -> Result<ExitCode, String> {
    let sandbox = m
        .sandbox
        .as_deref()
        .map(crate::sandbox::SandboxMode::parse)
        .transpose()?;
    let o = crate::mcp::McpOptions {
        harness: m.harness,
        root: m.workspace,
        task_file: m.task_file,
        run_id: m.run_id,
        sandbox,
        memory: m.memory,
        corpus: m.corpus,
        model: m.model,
        project,
    };
    crate::mcp::serve(o, BufReader::new(io::stdin()), io::stdout())?;
    Ok(ExitCode::SUCCESS)
}

fn profile_cmd(model: &str, overrides: Option<&str>) -> Result<ExitCode, String> {
    hk_kernel::adapters::adapter_for(model)?;
    let mut p = hk_kernel::ModelProfile::for_model(model);
    if let Some(o) = parse_json(overrides)? {
        p = p.with_overrides(&o)?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({ "model": model, "prompt_budget_tokens": p.prompt_budget(), "profile": p })
        )
        .unwrap_or_default()
    );
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------------------------
// runs

fn run_dirs(root: &Path) -> Vec<(std::time::SystemTime, PathBuf)> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(root.join(".harness/runs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            (
                e.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH),
                e.path(),
            )
        })
        .collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.0));
    v
}

fn read_json(p: &Path) -> Option<Value> {
    fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn runs_cmd(
    root: &Path,
    what: Option<RunsCmd>,
    week: bool,
    as_json: bool,
) -> Result<ExitCode, String> {
    match what {
        None => {
            let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 86_400);
            let mut rows = Vec::new();
            for (t, d) in run_dirs(root) {
                if week && t < cutoff {
                    continue;
                }
                let r = read_json(&d.join("result.json")).unwrap_or(json!({}));
                let id = d
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                rows.push(json!({ "run_id": id, "harness": r["harness"], "model": r["model"], "outcome": r.get("outcome").cloned().unwrap_or(json!("running")), "support": r["support"], "steps": r["steps"], "tokens": r["usage"]["input_tokens"].as_u64().unwrap_or(0) + r["usage"]["output_tokens"].as_u64().unwrap_or(0), "wall_ms": r["wall_ms"], "driver": if r.get("tool_calls").is_some() { "agent" } else { "engine" } }));
            }
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).unwrap_or_default()
                );
            } else if rows.is_empty() {
                println!("No runs yet in {}.", root.display());
            } else {
                println!(
                    "{:<34} {:<8} {:<34} {:<10} {:<10} {:>6} {:>9}",
                    "run", "harness", "model", "outcome", "support", "steps", "tokens"
                );
                for r in &rows {
                    let s = |k: &str| r[k].as_str().unwrap_or("-").to_string();
                    println!(
                        "{:<34} {:<8} {:<34} {:<10} {:<10} {:>6} {:>9}",
                        s("run_id"),
                        s("harness"),
                        s("model").chars().take(34).collect::<String>(),
                        s("outcome"),
                        s("support"),
                        r["steps"]
                            .as_u64()
                            .map(|n| n.to_string())
                            .unwrap_or("-".into()),
                        r["tokens"]
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(RunsCmd::Show { id }) => {
            let d = root.join(".harness/runs").join(&id);
            let r = read_json(&d.join("result.json"))
                .ok_or(format!("no result for run {id} in {}", d.display()))?;
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            let journal = fs::read_to_string(d.join("journal.jsonl")).unwrap_or_default();
            let events: Vec<Value> = journal
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            println!("\n{} journal events; the last ones:", events.len());
            for e in events
                .iter()
                .rev()
                .take(12)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                println!(
                    "  {:>5} {:<18} {}",
                    e["seq"],
                    e["type"].as_str().unwrap_or(""),
                    e["data"].to_string().chars().take(110).collect::<String>()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(RunsCmd::Replay { id })
            if root
                .join(".harness/ladders")
                .join(&id)
                .join("ladder.json")
                .is_file() =>
        {
            replay_ladder(root, &id)
        }
        Some(RunsCmd::Replay { id }) => {
            let d = root.join(".harness/runs").join(&id);
            let mut launch = read_json(&d.join("launch.json")).ok_or(format!("run {id} has no launch.json (only runs started by harnesskit run or a binding can be replayed)"))?;
            let original = read_json(&d.join("result.json"));
            let model = launch.get("model").cloned().unwrap_or(Value::Null);
            let model_ref = model
                .as_str()
                .map(String::from)
                .or_else(|| model.get("ref").and_then(Value::as_str).map(String::from))
                .ok_or("the recorded run used a host model; replay it from the host")?;
            let replay_id = format!("{id}-replay-{:x}", now_ms() & 0xffffff);
            let rd = root.join(".harness/runs").join(&replay_id);
            fs::create_dir_all(&rd).map_err(|e| e.to_string())?;
            fs::copy(d.join("journal.jsonl"), rd.join("journal.jsonl"))
                .map_err(|e| format!("journal: {e}"))?;
            launch["model"] = match model.get("profile") {
                Some(p) => json!({ "ref": format!("replay:{model_ref}"), "profile": p }),
                None => json!(format!("replay:{model_ref}")),
            };
            if let Some(a) = launch
                .get("advisor")
                .and_then(Value::as_str)
                .map(String::from)
            {
                launch["advisor"] = json!(format!("replay:{a}"));
            }
            launch["run_id"] = json!(replay_id);
            launch["replay"] = json!(true);
            // A journal is keyed by its run id: rewrite it for the copy.
            let text = fs::read_to_string(rd.join("journal.jsonl")).map_err(|e| e.to_string())?;
            fs::write(
                rd.join("journal.jsonl"),
                text.replace(&format!("\"{id}:"), &format!("\"{replay_id}:"))
                    .replace(
                        &format!("\"run_id\":\"{id}\""),
                        &format!("\"run_id\":\"{replay_id}\""),
                    ),
            )
            .map_err(|e| e.to_string())?;
            let out = execute(launch, None, None)?;
            let same = original
                .as_ref()
                .map(|o| o["submission"] == out["submission"] && o["support"] == out["support"])
                .unwrap_or(false);
            println!("{}", serde_json::to_string_pretty(&json!({ "replay": replay_id, "of": id, "outcome": out["outcome"], "support": out["support"], "submission": out["submission"], "same_result": same })).unwrap_or_default());
            eprintln!(
                "harnesskit: replayed {id} from its journal without a model call: {}",
                if same {
                    "same result"
                } else {
                    "the result differs"
                }
            );
            Ok(if same {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
    }
}

// ---------------------------------------------------------------------------------------------
// memory

fn open_memory(root: &Path) -> Result<(Memory, Config), String> {
    let (cfg, project) = project_config(root, None)?;
    let dir = cfg.memory_dir(&project);
    let m = Memory::open(
        &project,
        MemoryConfig {
            dir: Some(dir.clone()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("memory at {}: {e}", dir.display()))?;
    Ok((m, cfg))
}

fn show_hit(h: &hk_memory::Hit) {
    println!(
        "{} [{}] {}",
        h.id,
        h.status.as_str(),
        h.text.replace('\n', " ")
    );
    let who: Vec<String> = h
        .provenance
        .iter()
        .map(|p| {
            let ev: Vec<&str> = p
                .evidence
                .iter()
                .filter(|e| e.starts_with("agent:") || e.starts_with("model:"))
                .map(String::as_str)
                .collect();
            format!("{} {}", p.run_id, ev.join(" "))
        })
        .collect();
    println!(
        "    {} · by {}{}{}",
        h.kind.as_str(),
        who.join("; "),
        if h.untrusted {
            " · from untrusted text"
        } else {
            ""
        },
        h.status_reason
            .as_deref()
            .map(|r| format!(" · {r}"))
            .unwrap_or_default()
    );
}

fn memory_cmd(root: &Path, what: MemoryCmd) -> Result<ExitCode, String> {
    let read_only = matches!(
        what,
        MemoryCmd::Review | MemoryCmd::Search { .. } | MemoryCmd::List { .. } | MemoryCmd::Stats
    );
    if read_only && state_dir(root)?.is_none() {
        println!("No shared memory in this project yet: agents' runs add to it.");
        return Ok(ExitCode::SUCCESS);
    }
    let (mut m, _) = open_memory(root)?;
    let now = now_ms();
    match what {
        MemoryCmd::Search { query, k } => {
            let r = m
                .search(
                    &SearchOptions {
                        query,
                        k,
                        include_proposed: true,
                        ..Default::default()
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            if r.hits.is_empty() {
                println!("Nothing matches.");
            }
            for h in &r.hits {
                show_hit(h);
            }
        }
        MemoryCmd::List { status, limit } => {
            let statuses = match status.as_deref() {
                Some(s) => vec![serde_json::from_value::<Status>(json!(s)).map_err(|_| {
                    format!("unknown status {s} (active, proposed, quarantined or retired)")
                })?],
                None => vec![],
            };
            let items = m
                .list(
                    &ListQuery {
                        statuses,
                        limit: Some(limit),
                        ..Default::default()
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            if items.is_empty() {
                println!("No items.");
            }
            for h in &items {
                show_hit(h);
            }
        }
        MemoryCmd::Accept { ids } | MemoryCmd::Reject { ids } if ids.is_empty() => {
            return Err("give item ids".into())
        }
        MemoryCmd::Accept { ids } => {
            for id in ids {
                m.review(&id, true, "accepted by a person", now)
                    .map_err(|e| e.to_string())?;
                println!("accepted {id}");
            }
        }
        MemoryCmd::Reject { ids } => {
            for id in ids {
                m.review(&id, false, "rejected by a person", now)
                    .map_err(|e| e.to_string())?;
                println!("rejected {id}");
            }
        }
        MemoryCmd::Forget { ids } => {
            let r = m
                .forget(
                    &hk_memory::ForgetSelector {
                        ids,
                        ..Default::default()
                    },
                    "forgotten on request",
                    now,
                )
                .map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string(&r).unwrap_or_default());
        }
        MemoryCmd::Stats => println!(
            "{}",
            serde_json::to_string_pretty(&m.stats()).unwrap_or_default()
        ),
        MemoryCmd::Review => {
            let pending = m
                .list(
                    &ListQuery {
                        statuses: vec![Status::Proposed, Status::Quarantined],
                        limit: Some(200),
                        ..Default::default()
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            if pending.is_empty() {
                println!("Nothing to review.");
                return Ok(ExitCode::SUCCESS);
            }
            let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
            println!(
                "{} item(s) to review{}",
                pending.len(),
                if interactive {
                    ": [a]ccept, [r]eject, [s]kip, [q]uit"
                } else {
                    ""
                }
            );
            let stdin = io::stdin();
            for h in &pending {
                println!();
                show_hit(h);
                if !interactive {
                    continue;
                }
                print!("  > ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                if stdin.lock().read_line(&mut line).is_err() {
                    break;
                }
                match line.trim() {
                    "a" | "accept" | "y" => {
                        m.review(&h.id, true, "accepted in review", now)
                            .map_err(|e| e.to_string())?;
                        println!("  accepted");
                    }
                    "r" | "reject" | "n" => {
                        m.review(&h.id, false, "rejected in review", now)
                            .map_err(|e| e.to_string())?;
                        println!("  rejected");
                    }
                    "q" | "quit" => break,
                    _ => println!("  skipped"),
                }
            }
            if !interactive {
                println!("\nAccept with `harnesskit memory accept <id>…`, reject with `harnesskit memory reject <id>…`.");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Re-derive a ladder's decisions from the project's record as it stood when the ladder started,
/// with the same seed, and report any that come out differently.
fn replay_ladder(root: &Path, id: &str) -> Result<ExitCode, String> {
    let (cfg, project) = project_config(root, None)?;
    let rec = read_json(&root.join(".harness/ladders").join(id).join("ladder.json"))
        .ok_or(format!("ladder {id} has no ladder.json"))?;
    let c = &rec["conductor"];
    if c.is_null() {
        println!("Ladder {id} ran without the conductor: its decisions were fixed rules, nothing to re-derive.");
        return Ok(ExitCode::SUCCESS);
    }
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let harness = rec["harness"].as_str().unwrap_or("").to_string();
    let b = Board::open(&cfg.memory_dir(&project))?;
    let rows = b.experience_before(&harness, id)?;
    let mut cond = crate::conductor::Conductor::new(
        strings(&c["tiers"]),
        strings(&c["judges"]),
        c["value_usd"].as_f64().unwrap_or(1.0),
        crate::conductor::Experience::from_rows(&rows, rec["task"].as_str().unwrap_or("")),
        id,
    )
    .with_minute(c["minute_usd"].as_f64().unwrap_or(0.0));
    let decisions = c["decisions"].as_array().cloned().unwrap_or_default();
    let diverged = cond.replay(&decisions);
    if diverged.is_empty() {
        println!(
            "Ladder {id}: all {} decisions re-derived from the record of {} earlier attempts, the same as recorded.",
            decisions.len(),
            rows.len()
        );
        Ok(ExitCode::SUCCESS)
    } else {
        println!(
            "Ladder {id}: {} of {} decisions came out differently:",
            diverged.len(),
            decisions.len()
        );
        for d in &diverged {
            println!("  {d}");
        }
        Ok(ExitCode::from(1))
    }
}

fn models_cmd(
    root: &Path,
    what: Option<ModelsCmd>,
    harness: Option<String>,
    json_out: bool,
) -> Result<ExitCode, String> {
    if what.is_none() && state_dir(root)?.is_none() {
        println!("No ladder has run in this project yet: `harnesskit run --agent claude-code --task \"…\"`.");
        return Ok(ExitCode::SUCCESS);
    }
    let (cfg, project) = project_config(root, None)?;
    let b = Board::open(&cfg.memory_dir(&project))?;
    if let Some(ModelsCmd::Truth { ladder, file }) = &what {
        let truth: Value = serde_json::from_str(
            &fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?,
        )
        .map_err(|e| format!("{}: {e}", file.display()))?;
        let rec = read_json(
            &project
                .join(".harness/ladders")
                .join(ladder)
                .join("ladder.json"),
        )
        .ok_or(format!("no ladder {ladder} in this project"))?;
        let harness = rec["harness"].as_str().unwrap_or("").to_string();
        let fp = match crate::spec::LadderHooks::for_harness(&harness, &project)
            .and_then(|h| h.fingerprint(&truth))
        {
            Some(f) => f.map(|f| format!("a:{f}")),
            None => crate::conductor::fingerprint(&truth),
        }
        .ok_or("the file has no answer or files to compare against")?;
        let n = b.label_by_truth(ladder, &fp)?;
        println!("Labeled {n} attempt(s) of {ladder} against what the person did.");
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(ModelsCmd::Rate { ladder, verdict }) = what {
        let right = match verdict.as_str() {
            "right" | "good" | "yes" => true,
            "wrong" | "bad" | "no" => false,
            v => return Err(format!("say right or wrong, not \"{v}\"")),
        };
        let n = b.rate_ladder(&ladder, right)?;
        if n == 0 {
            return Err(format!("no ladder {ladder} in this project's record"));
        }
        println!(
            "Recorded: {ladder} was {}.",
            if right { "right" } else { "wrong" }
        );
        return Ok(ExitCode::SUCCESS);
    }
    let tiers: Vec<String> = cfg
        .models
        .ladder
        .iter()
        .map(|t| crate::ladder::Tier::parse(t).map(|t| t.label()))
        .collect::<Result<_, _>>()?;
    let judges: Vec<String> = cfg
        .models
        .judges
        .iter()
        .filter(|j| j.as_str() != "review" || !cfg.models.verifier.is_empty())
        .cloned()
        .collect();
    let mut out = Vec::new();
    for (h, _) in b.experience_kinds()? {
        if harness.as_ref().is_some_and(|x| *x != h) {
            continue;
        }
        let rows = b.experience(&h)?;
        out.push(crate::conductor::report(
            &rows,
            &h,
            &tiers,
            &judges,
            cfg.models.value,
        ));
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return Ok(ExitCode::SUCCESS);
    }
    if out.is_empty() {
        println!("No ladder has run in this project yet: `harnesskit run --agent claude-code --task \"…\"`.");
        return Ok(ExitCode::SUCCESS);
    }
    let pct = |v: &serde_json::Value| {
        v.as_f64()
            .map(|x| format!("{:.0}%", 100.0 * x))
            .unwrap_or_else(|| "–".into())
    };
    for r in &out {
        println!(
            "{} ({} ladders): would start at {}; a first unproven result → {}",
            r["harness"].as_str().unwrap_or(""),
            r["ladders"],
            r["would_start_at"].as_str().unwrap_or(""),
            match &r["first_unproven_result"] {
                v if v["do"] == "check" => format!("check: {}", v["with"].as_str().unwrap_or("")),
                v if v["do"] == "escalate" => "send up".into(),
                _ => "accept".into(),
            }
        );
        for m in r["models"].as_array().into_iter().flatten() {
            println!(
                "  {:<24} {:>3} attempts · tests proved {:>3} · no result {:>3} · unproven right {:>4} of {:>4} labeled · ${}",
                m["model"].as_str().unwrap_or(""),
                m["attempts"].as_f64().unwrap_or(0.0) as i64,
                m["tests_proved"].as_f64().unwrap_or(0.0) as i64,
                m["no_result"].as_f64().unwrap_or(0.0) as i64,
                pct(&m["unproven_right"]),
                m["unproven_labeled"].as_f64().unwrap_or(0.0).round() as i64,
                m["mean_cost_usd"].as_f64().map(|c| format!("{c:.4}")).unwrap_or_else(|| "–".into())
            );
        }
        for c in r["checks"].as_array().into_iter().flatten() {
            if c["check"] == "none" {
                continue;
            }
            println!(
                "  check {:<6} on {:<18} {:>3} runs · passes right results {:>4} · catches wrong ones {:>4} · ${}",
                c["check"].as_str().unwrap_or(""),
                c["model"].as_str().unwrap_or(""),
                c["runs"].as_f64().unwrap_or(0.0) as i64,
                pct(&c["passes_right"]),
                pct(&c["catches_wrong"]),
                c["mean_cost_usd"].as_f64().map(|x| format!("{x:.4}")).unwrap_or_else(|| "–".into())
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn board_cmd(root: &Path, what: Option<BoardCmd>) -> Result<ExitCode, String> {
    if what.is_none() && state_dir(root)?.is_none() {
        println!("No board in this project yet: agents' runs create it.");
        return Ok(ExitCode::SUCCESS);
    }
    let (cfg, project) = project_config(root, None)?;
    let b = Board::open(&cfg.memory_dir(&project))?;
    let now = now_ms();
    match what {
        None => {
            let claims = b.claims(now)?;
            let active = b.active(now, 30 * 60_000)?;
            println!(
                "Agents active in the last 30 min: {}",
                if active.is_empty() {
                    "none".into()
                } else {
                    active
                        .iter()
                        .map(|(_, l, r)| {
                            format!(
                                "{l}{}",
                                r.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            );
            println!("\nClaims:");
            if claims.is_empty() {
                println!("  none");
            }
            for c in claims {
                println!(
                    "  {:<40} {} · {} more min{}",
                    c.resource,
                    c.label,
                    (c.expires_ms - now) / 60_000 + 1,
                    c.note.map(|n| format!(" · {n}")).unwrap_or_default()
                );
            }
            println!("\nRecent posts:");
            let posts = b.posts(now - 7 * 86_400_000, 20)?;
            if posts.is_empty() {
                println!("  none");
            }
            for p in posts {
                println!(
                    "  #{} [{}] {}: {}",
                    p.id,
                    p.kind,
                    p.label,
                    p.text.replace('\n', " ")
                );
            }
        }
        Some(BoardCmd::Release { resource }) => {
            let r = if resource.contains(':') {
                resource
            } else {
                crate::board::file_resource(&resource)
            };
            println!("released {} claim(s) on {r}", b.force_release(&r)?);
        }
        Some(BoardCmd::Post { kind, text }) => {
            let id = b.post(
                "person",
                &std::env::var("USER").unwrap_or_else(|_| "a person".into()),
                &kind,
                &text,
                None,
                now,
            )?;
            println!("posted #{id}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn skills_cmd(root: &Path, what: SkillsCmd) -> Result<ExitCode, String> {
    let (cfg, project) = project_config(root, None)?;
    let dirs = cfg.skill_dirs(&project);
    let (list, problems) = skills::load(&dirs);
    let dir = cfg.memory_dir(&project);
    let stats = if dir.is_dir() {
        Board::open(&dir)
            .and_then(|b| b.skill_stats())
            .unwrap_or_default()
    } else {
        Default::default()
    };
    match what {
        SkillsCmd::List => {
            if list.is_empty() {
                println!("No skills in {}. Add folders with a SKILL.md there (or run `harnesskit init --starter-skills`).", cfg.skills.paths.join(", "));
            }
            for s in &list {
                let st = stats.get(&s.name);
                println!(
                    "{:<28} {:<10} {}{}",
                    s.name,
                    if s.harness.is_empty() {
                        "any".into()
                    } else {
                        s.harness.join(",")
                    },
                    s.summary(),
                    st.map(|x| format!(" ({} runs)", x.runs))
                        .unwrap_or_default()
                );
            }
        }
        SkillsCmd::Lint => {
            let f = skills::lint(&list, &problems);
            let errors = f.iter().filter(|x| x.level == "error").count();
            for x in &f {
                println!("{}: {}: {}", x.level, x.path, x.message);
            }
            println!(
                "{} skill(s), {errors} error(s), {} warning(s)",
                list.len(),
                f.len() - errors
            );
            return Ok(if errors > 0 {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            });
        }
        SkillsCmd::Report => {
            println!(
                "{:<28} {:>5} {:>9} {:>8} {:>7} {:>6}  ",
                "skill", "runs", "verified", "partial", "failed", "score"
            );
            for s in &list {
                let st = stats.get(&s.name).cloned().unwrap_or_default();
                println!(
                    "{:<28} {:>5} {:>9} {:>8} {:>7} {:>6.2}  {}",
                    s.name,
                    st.runs,
                    st.verified,
                    st.partial,
                    st.failed,
                    st.prior(),
                    if st.harmful() {
                        "← mostly bad outcomes: review or remove it"
                    } else {
                        ""
                    }
                );
            }
            for (name, st) in &stats {
                if !list.iter().any(|s| &s.name == name) {
                    println!(
                        "{:<28} {:>5} {:>9} {:>8} {:>7} {:>6.2}  (no longer in the project)",
                        name,
                        st.runs,
                        st.verified,
                        st.partial,
                        st.failed,
                        st.prior()
                    );
                }
            }
            println!("\nScore: how often runs that saw the skill ended verified (a partial counts half), from 0.5 with no runs. Selection weights relevance by it.");
        }
        SkillsCmd::Show { name } => {
            let out = skills::read_skill(&list, &json!({ "name": name }));
            println!("{}", out.text());
        }
        SkillsCmd::Compile => {
            return install::sync(&project, None)
                .map(|c| report_changes(&c, "The agents' skill folders are up to date."));
        }
    }
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------------------------
// doctor

fn doctor(root: &Path) -> Result<ExitCode, String> {
    let mut bad = 0;
    let mut line = |ok: Option<bool>, what: &str, detail: String| {
        let mark = match ok {
            Some(true) => "ok  ",
            Some(false) => {
                bad += 1;
                "FAIL"
            }
            None => "note",
        };
        println!("{mark} {what:<22} {detail}");
    };
    println!(
        "harnesskit {} · project {}",
        env!("CARGO_PKG_VERSION"),
        root.display()
    );
    let cfg = match Config::load(root) {
        Ok(c) => {
            line(
                Some(true),
                "config",
                if root.join(crate::config::CONFIG_FILE).is_file() {
                    "harnesskit.toml".into()
                } else {
                    "no harnesskit.toml (defaults; `harnesskit init` writes one)".into()
                },
            );
            c
        }
        Err(e) => {
            line(Some(false), "config", e);
            return Ok(ExitCode::from(1));
        }
    };
    line(
        Some(root.join(".git").exists()),
        "git",
        if root.join(".git").exists() {
            "repository".into()
        } else {
            "not a git repository (checks that compare with the start need git)".into()
        },
    );
    let l = install::detect_launcher(root);
    line(None, "launcher", l.line(&[]));
    for id in &cfg.agents.installed {
        match install::host(id) {
            Ok(h) => {
                let present = [h.id].iter().all(|_| true);
                let mcp_ok = fs::read_to_string(root.join(match h.id {
                    "claude-code" => ".mcp.json",
                    "codex" => ".codex/config.toml",
                    "cursor" => ".cursor/mcp.json",
                    "copilot" => ".github/mcp.json",
                    "antigravity" => ".agents/mcp_config.json",
                    _ => ".devin/mcp_config.json",
                }))
                .map(|t| t.contains("harnesskit"))
                .unwrap_or(false);
                line(
                    Some(present && mcp_ok),
                    h.label,
                    if mcp_ok {
                        "MCP server and hooks configured".into()
                    } else {
                        "the MCP entry is missing: run `harnesskit sync`".into()
                    },
                );
            }
            Err(e) => line(Some(false), "agent", e),
        }
    }
    if cfg.agents.installed.is_empty() {
        line(
            None,
            "agents",
            "none connected (`harnesskit init --agent claude-code`)".into(),
        );
    }
    match crate::sandbox::Sandbox::open(root, crate::sandbox::SandboxMode::Auto) {
        Ok(s) => line(Some(true), "sandbox", s.describe().into()),
        Err(e) => line(None, "sandbox", e),
    }
    if cfg!(windows) {
        line(
            None,
            "sandbox",
            "Windows: commands run without an OS sandbox".into(),
        );
    }
    for (role, m) in [
        ("model", cfg.harness.model.clone()),
        ("advisor", cfg.harness.advisor.clone()),
    ] {
        if let Some(m) = m {
            match hk_kernel::adapters::adapter_for(&m) {
                Ok(_) => line(Some(true), role, m),
                Err(e) => line(Some(false), role, format!("{m}: {e}")),
            }
        }
    }
    if cfg.memory.mode == "shared" && !cfg.memory_dir(root).is_dir() {
        line(
            None,
            "shared memory",
            format!(
                "{} (not created yet; the first run creates it)",
                cfg.memory_dir(root).display()
            ),
        );
    } else if cfg.memory.mode == "shared" {
        let dir = cfg.memory_dir(root);
        match Board::open(&dir) {
            Ok(_) => line(
                Some(true),
                "shared memory",
                format!(
                    "{} ({})",
                    dir.display(),
                    Memory::open(
                        root,
                        MemoryConfig {
                            dir: Some(dir.clone()),
                            ..Default::default()
                        }
                    )
                    .map(|m| format!("{} items", m.stats().items))
                    .unwrap_or_else(|e| e.to_string())
                ),
            ),
            Err(e) => line(Some(false), "shared memory", e),
        }
    } else {
        line(None, "memory", format!("mode {}", cfg.memory.mode));
    }
    let (list, problems) = skills::load(&cfg.skill_dirs(root));
    let f = skills::lint(&list, &problems);
    let errors = f.iter().filter(|x| x.level == "error").count();
    line(
        Some(errors == 0),
        "skills",
        format!(
            "{} skill(s), {errors} error(s), {} warning(s){}",
            list.len(),
            f.len() - errors,
            if errors > 0 {
                " (harnesskit skills lint)"
            } else {
                ""
            }
        ),
    );
    if let Some(p) = &cfg.web.provider {
        match crate::web::WebTools::new(p, cfg.web.url.as_deref()) {
            Ok(_) => line(Some(true), "web", p.clone()),
            Err(e) => line(Some(false), "web", e),
        }
    }
    for h in &cfg.hooks {
        let first = h.command.split_whitespace().next().unwrap_or("");
        let exists = !first.contains('/') || root.join(first).exists() || Path::new(first).exists();
        line(
            Some(exists),
            "hook",
            format!(
                "{} → {}{}",
                h.event.join(","),
                h.command,
                if exists { "" } else { " (not found)" }
            ),
        );
    }
    Ok(if bad > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}
