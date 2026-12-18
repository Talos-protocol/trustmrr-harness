//! `harnesskit team`: a larger change split across several agents.
//!
//! 1. **Plan.** A plan is a list of tasks, each with the files it owns and the tasks it depends
//!    on. Give one (`--plan plan.json`) or let a planner model write it (the `plan` preset:
//!    read-only, its result checked as a valid task graph).
//! 2. **Run.** Tasks run in waves (a task starts when the tasks it depends on are merged), up to
//!    `parallel` at once, each in its own git worktree from the integration branch, each with
//!    its own model if the plan says so (mechanical tasks on a cheap model, a design decision on
//!    a strong one). Every task's run shares the project's memory and board: it holds its task
//!    and files, and sees what the others hold and post.
//! 3. **Merge.** A merge queue merges finished tasks in plan order and runs the project's check
//!    after each merge; a merge that conflicts is retried once on top of the new state, and a
//!    merge that breaks the check is undone. Nothing is pushed.
//!
//! The working tree must be clean when it starts (merges happen there).

use crate::board::{now_ms, Board};
use crate::config::Config;
use crate::exec::{run_argv, run_shell, tail};
use crate::presets::PresetOptions;
use crate::workspace::{Workspace, WorkspaceOptions};
use hk_kernel::harness::{FinishSpec, Harness};
use hk_kernel::verify::{FnCheck, Verdict};
use hk_kernel::ModelProfile;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// What the agent is told to do.
    pub task: String,
    /// Paths or globs this task may change.
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// A model for this task (default: the team's).
    #[serde(default)]
    pub model: Option<String>,
    /// A harness for this task (default `solve`).
    #[serde(default)]
    pub harness: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default)]
    pub goal: String,
    pub tasks: Vec<Task>,
}

/// Problems that make a plan unusable; empty when it is valid.
pub fn validate(p: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    if p.tasks.is_empty() {
        out.push("the plan has no tasks".into());
    }
    let mut ids = BTreeSet::new();
    for t in &p.tasks {
        if t.id.trim().is_empty()
            || !t
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            out.push(format!(
                "task id \"{}\" must be letters, digits, - or _",
                t.id
            ));
        }
        if !ids.insert(t.id.clone()) {
            out.push(format!("task id \"{}\" is used twice", t.id));
        }
        if t.task.trim().len() < 10 {
            out.push(format!(
                "task {} needs a task description an agent can act on",
                t.id
            ));
        }
        if t.files.is_empty() {
            out.push(format!(
                "task {} must list the files (or globs) it changes",
                t.id
            ));
        }
    }
    for t in &p.tasks {
        for d in &t.depends_on {
            if !ids.contains(d) {
                out.push(format!(
                    "task {} depends on {d}, which is not in the plan",
                    t.id
                ));
            }
            if d == &t.id {
                out.push(format!("task {} depends on itself", t.id));
            }
        }
    }
    if out.is_empty() && waves(p).is_none() {
        out.push("the dependencies form a cycle".into());
    }
    out
}

/// Tasks grouped into waves: each wave depends only on earlier waves. None on a cycle.
/// Within a wave, tasks whose files overlap are split so they never run at once.
pub fn waves(p: &Plan) -> Option<Vec<Vec<String>>> {
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut left: Vec<&Task> = p.tasks.iter().collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let ready: Vec<&Task> = left
            .iter()
            .copied()
            .filter(|t| t.depends_on.iter().all(|d| done.contains(d)))
            .collect();
        if ready.is_empty() {
            return None;
        }
        // Split overlapping file sets.
        let mut groups: Vec<Vec<&Task>> = Vec::new();
        for t in ready {
            match groups
                .iter_mut()
                .find(|g| g.iter().all(|o| !files_overlap(&o.files, &t.files)))
            {
                Some(g) => g.push(t),
                None => groups.push(vec![t]),
            }
        }
        for g in groups {
            for t in &g {
                done.insert(t.id.clone());
            }
            out.push(g.iter().map(|t| t.id.clone()).collect());
        }
        left.retain(|t| !done.contains(&t.id));
    }
    Some(out)
}

fn files_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| {
        b.iter().any(|y| {
            crate::board::covers(&format!("file:{x}"), &format!("file:{y}"))
                || crate::board::covers(&format!("file:{y}"), &format!("file:{x}"))
        })
    })
}

// ---------------------------------------------------------------------------------------------
// The planner

const PLAN: &str = "You plan a change that several agents will make at the same time, each in its own copy of the repository. Read enough of the code to know where the change goes, then split it into tasks.

A good plan:
- has tasks that can be done independently: each owns its files (paths or globs), and two tasks that can run at once never own the same file;
- orders tasks with depends_on only where one task needs another's result (a shared type before its users);
- says in each task exactly what to change and how to know it is done (the test or behaviour), so an agent that sees only that task can do it;
- keeps tasks small: one concern each. A one-file change is one task;
- names a stronger model only for a task that needs design judgment, if you were told which models exist.

You cannot change files. Finish by calling `plan`.";

/// The `plan` preset: a read-only look at the code, then a checked task graph.
pub fn plan_harness(
    root: &Path,
    profile: &ModelProfile,
    o: &PresetOptions,
) -> Result<Harness, String> {
    let ws = Workspace::open(
        root,
        WorkspaceOptions {
            sandbox: o.sandbox,
            view_lines: profile.view_lines as usize,
            read_only: true,
            shell: false,
            ..Default::default()
        },
    )?;
    let mut h = Harness::new("plan", PLAN).env(ws.clone());
    h.budgets.max_steps = o.max_steps.unwrap_or(30);
    h.budgets.max_attempts = 3;
    let schema = json!({ "type": "object", "properties": {
        "goal": { "type": "string" },
        "tasks": { "type": "array", "minItems": 1, "items": { "type": "object", "properties": {
            "id": { "type": "string", "description": "Short, letters-digits-dashes." },
            "title": { "type": "string" },
            "task": { "type": "string", "description": "Everything an agent needs to do this task alone." },
            "files": { "type": "array", "items": { "type": "string" }, "description": "Paths or globs it changes." },
            "depends_on": { "type": "array", "items": { "type": "string" } },
            "model": { "type": "string" } },
          "required": ["id", "task", "files"], "additionalProperties": false } } },
        "required": ["tasks"], "additionalProperties": false });
    h.finish = Some(FinishSpec::new(
        "plan",
        "Submit the plan: the tasks, the files each owns, and their dependencies.",
        schema,
    ));
    h = h.check(FnCheck::new(
        "plan.valid",
        |sub: &Value| match serde_json::from_value::<Plan>(sub.clone()) {
            Ok(p) => {
                let problems = validate(&p);
                if problems.is_empty() {
                    Verdict::pass()
                } else {
                    Verdict::hard(
                        "invalid_plan",
                        format!("The plan cannot run: {}.", problems.join("; ")),
                    )
                }
            }
            Err(e) => Verdict::hard(
                "invalid_plan",
                format!("The plan is not in the expected shape: {e}"),
            ),
        },
    ));
    let files: BTreeSet<String> = ws.files().into_iter().collect();
    h = h.check(FnCheck::new("plan.files", move |sub: &Value| {
        let mut unknown = Vec::new();
        for t in sub["tasks"].as_array().into_iter().flatten() {
            for f in t["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let glob = f.contains(['*', '?', '[']);
                let dir = files.iter().any(|x| x.starts_with(&format!("{}/", f.trim_end_matches('/'))));
                let parent_exists = Path::new(f).parent().map(|p| p.as_os_str().is_empty() || files.iter().any(|x| x.starts_with(&format!("{}/", p.display())))).unwrap_or(true);
                if !glob && !dir && !files.contains(f) && !parent_exists {
                    unknown.push(f.to_string());
                }
            }
        }
        if unknown.is_empty() {
            Verdict::pass()
        } else {
            Verdict::soft("unknown_files", format!("These paths are not in the repository and no folder of theirs is: {}. Check them (a new file is fine inside an existing folder).", unknown.join(", ")))
        }
    }));
    Ok(h)
}

// ---------------------------------------------------------------------------------------------
// Running

pub struct TeamOptions {
    pub root: PathBuf,
    pub goal: Option<String>,
    pub plan: Option<Plan>,
    pub model: String,
    pub advisor: Option<String>,
    pub planner: Option<String>,
    pub parallel: usize,
    pub check: Option<String>,
    pub sandbox: Option<String>,
    pub max_steps: Option<usize>,
    /// Plan only; run nothing.
    pub dry_run: bool,
    /// `claude-code`: the planner and the tasks run as Claude Code sessions on the model ladder.
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskReport {
    pub id: String,
    pub model: String,
    /// `merged`, `failed`, `conflict`, `check_failed`, `no_change`, `skipped` (a dependency failed).
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub support: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outside_files: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub branch: String,
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut argv = vec![
        "git",
        "-c",
        "user.email=harnesskit@localhost",
        "-c",
        "user.name=HarnessKit team",
    ];
    argv.extend_from_slice(args);
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let r = run_argv(root, &argv, "", 120, &[]);
    if r.ok() {
        Ok(r.stdout.trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            tail(&r.combined(), 600)
        ))
    }
}

fn clean_tree(root: &Path) -> Result<(), String> {
    let s = git(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    let dirty: Vec<&str> = s
        .lines()
        .filter(|l| {
            !l[3.min(l.len())..].starts_with(".harness/") && !l.ends_with("harnesskit.toml")
        })
        .collect();
    if dirty.is_empty() {
        Ok(())
    } else {
        Err(format!("the working tree has uncommitted changes ({}); commit or stash them first: merges happen here", dirty.iter().take(5).map(|l| l.trim()).collect::<Vec<_>>().join(", ")))
    }
}

/// The plan for a goal, written by the planner model.
pub fn make_plan(o: &TeamOptions, goal: &str) -> Result<Plan, String> {
    let planner = o
        .planner
        .clone()
        .or_else(|| o.advisor.clone())
        .unwrap_or_else(|| o.model.clone());
    let mut task = format!("Plan this change for a team of agents working in parallel:\n\n{goal}\n\nAt most {} tasks run at once.", o.parallel.max(1));
    task.push_str(&format!(" The team's default model is {}.", o.model));
    if let Some(a) = &o.advisor {
        task.push_str(&format!(" A stronger model, {a}, is available for a task that needs design judgment (set its `model`)."));
    }
    let r = if o.agent.is_some() {
        // Claude Code: the planner is the ladder's top tier (or --planner), in the plan preset.
        let cfg = Config::load(&o.root)?;
        let mut l = crate::ladder::LadderOptions::from_config(&o.root, &cfg, task.clone())?;
        let top = o
            .planner
            .clone()
            .map(|p| crate::ladder::Tier::parse(&p))
            .transpose()?
            .unwrap_or_else(|| l.ladder.last().cloned().expect("a ladder tier"));
        l.ladder = vec![top];
        l.verifier = None;
        l.route = false;
        l.harness = Some("plan".into());
        l.id = Some(format!("team-plan-{:x}", now_ms()));
        let rec = crate::ladder::climb(&l)?;
        let run = rec["final_run"].as_str().unwrap_or("").to_string();
        fs::read_to_string(o.root.join(".harness/runs").join(&run).join("result.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .ok_or_else(|| format!("the planner's session left no result ({run})"))?
    } else {
        crate::launch::execute(
            json!({ "harness": "plan", "root": o.root, "task": task, "model": planner, "memory": "shared", "sandbox": o.sandbox, "agent": "team planner" }),
            None,
            None,
        )?
    };
    let sub = r
        .get("submission")
        .cloned()
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            format!(
                "the planner produced no plan ({})",
                r["reason"].as_str().unwrap_or("")
            )
        })?;
    let plan: Plan = serde_json::from_value(sub)
        .map_err(|e| format!("the planner's plan is not usable: {e}"))?;
    let problems = validate(&plan);
    if !problems.is_empty() {
        return Err(format!(
            "the planner's plan is not usable: {}",
            problems.join("; ")
        ));
    }
    Ok(plan)
}

fn task_text(t: &Task, plan: &Plan, retry: bool) -> String {
    let mut s = String::new();
    if !plan.goal.is_empty() {
        s.push_str(&format!(
            "You are one of several agents making this change together: {}\n\n",
            plan.goal
        ));
    }
    s.push_str(&format!("Your task ({}): {}\n\n{}\n\nChange only these files: {}. Other agents own the rest; if your task needs a change elsewhere, say so in your summary (and with board_post) instead of making it.",
        t.id, t.title, t.task.trim(), t.files.join(", ")));
    if retry {
        s.push_str("\n\nA first attempt conflicted with work other agents merged meanwhile. This copy already has their work: redo the task on top of it.");
    }
    s
}

/// Run a team: plan (unless given), run each wave in worktrees, merge in order. Returns the report.
pub fn run_team(o: TeamOptions) -> Result<Value, String> {
    let root = fs::canonicalize(&o.root).map_err(|e| format!("{}: {e}", o.root.display()))?;
    git(&root, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|_| "a team needs a git repository".to_string())?;
    let cfg = Config::load(&root)?;
    let plan = match (&o.plan, &o.goal) {
        (Some(p), _) => {
            let problems = validate(p);
            if !problems.is_empty() {
                return Err(format!("the plan cannot run: {}", problems.join("; ")));
            }
            p.clone()
        }
        (None, Some(g)) => {
            let mut p = make_plan(&o, g)?;
            if p.goal.is_empty() {
                p.goal = g.clone();
            }
            p
        }
        (None, None) => return Err("give a goal (--task) or a plan (--plan)".into()),
    };
    let team_id = format!("team-{:x}", now_ms());
    let dir = root.join(".harness/team").join(&team_id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::write(
        dir.join("plan.json"),
        serde_json::to_string_pretty(&plan).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let order = waves(&plan).ok_or("the plan's dependencies form a cycle")?;
    if o.dry_run {
        return Ok(json!({ "team": team_id, "plan": plan, "waves": order, "dry_run": true }));
    }
    clean_tree(&root)?;
    crate::launch::exclude_from_git(&root);
    let check = o.check.clone().or(cfg.team.check.clone()).or_else(|| {
        Workspace::open(
            &root,
            WorkspaceOptions {
                read_only: true,
                code_index: false,
                ..Default::default()
            },
        )
        .ok()
        .and_then(|ws| crate::testing::detect_command(&ws))
    });
    let board = Board::open(&cfg.memory_dir(&root))?;
    // The check's failures before any merge: a merge may not add to them.
    let mut failing: BTreeSet<String> = match &check {
        Some(c) => {
            let r = run_shell(&root, c, 1_800);
            if r.ok() {
                BTreeSet::new()
            } else {
                crate::testing::parse_failures(&r.combined())
            }
        }
        None => BTreeSet::new(),
    };
    let by_id: BTreeMap<String, Task> = plan
        .tasks
        .iter()
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let mut reports: BTreeMap<String, TaskReport> = BTreeMap::new();
    let parallel = o.parallel.max(1);

    for wave in &order {
        // Skip tasks whose dependencies did not merge.
        let mut runnable = Vec::new();
        for id in wave {
            let t = &by_id[id];
            if let Some(bad) = t
                .depends_on
                .iter()
                .find(|d| reports.get(*d).is_none_or(|r| r.status != "merged"))
            {
                reports.insert(
                    id.clone(),
                    TaskReport {
                        id: id.clone(),
                        model: t.model.clone().unwrap_or(o.model.clone()),
                        status: "skipped".into(),
                        support: None,
                        run_id: None,
                        outside_files: vec![],
                        detail: format!("{bad} did not merge"),
                        branch: String::new(),
                    },
                );
            } else {
                runnable.push(t.clone());
            }
        }
        for chunk in runnable.chunks(parallel) {
            let base = git(&root, &["rev-parse", "HEAD"])?;
            let results: Vec<TaskReport> = std::thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|t| {
                        let (root, base, team_id, plan) =
                            (root.clone(), base.clone(), team_id.clone(), plan.clone());
                        let o = &o;
                        let board_dir = cfg.memory_dir(&root);
                        s.spawn(move || {
                            run_task(&root, &team_id, t, &plan, &base, o, &board_dir, false)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| TaskReport {
                            id: "?".into(),
                            model: String::new(),
                            status: "failed".into(),
                            support: None,
                            run_id: None,
                            outside_files: vec![],
                            detail: "the task's thread failed".into(),
                            branch: String::new(),
                        })
                    })
                    .collect()
            });
            // The merge queue, in plan order.
            for mut r in results {
                if r.status == "ready" {
                    merge(&root, &mut r, check.as_deref(), &mut failing);
                    if r.status == "conflict" {
                        // Once more, on top of what merged meanwhile.
                        let t = &by_id[&r.id];
                        let _ = git(&root, &["branch", "-D", &r.branch]);
                        let base = git(&root, &["rev-parse", "HEAD"])?;
                        let mut again = run_task(
                            &root,
                            &team_id,
                            t,
                            &plan,
                            &base,
                            &o,
                            &cfg.memory_dir(&root),
                            true,
                        );
                        if again.status == "ready" {
                            merge(&root, &mut again, check.as_deref(), &mut failing);
                        }
                        r = again;
                    }
                }
                let _ = board.release(&format!("team:{team_id}/{}", r.id), None);
                reports.insert(r.id.clone(), r);
            }
        }
    }
    // Merged branches are gone; the others stay for a person to look at.
    for r in reports.values() {
        if r.status == "merged" && !r.branch.is_empty() {
            let _ = git(&root, &["branch", "-D", &r.branch]);
        }
    }
    let _ = git(&root, &["worktree", "prune"]);
    let merged = reports.values().filter(|r| r.status == "merged").count();
    let report = json!({
        "team": team_id, "goal": plan.goal, "check": check, "merged": merged, "tasks": plan.tasks.len(),
        "results": plan.tasks.iter().map(|t| serde_json::to_value(&reports[&t.id]).unwrap_or(Value::Null)).collect::<Vec<_>>(),
    });
    fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn run_task(
    root: &Path,
    team_id: &str,
    t: &Task,
    plan: &Plan,
    base: &str,
    o: &TeamOptions,
    memory_dir: &Path,
    retry: bool,
) -> TaskReport {
    let model = t.model.clone().unwrap_or_else(|| o.model.clone());
    let branch = format!("hk/{team_id}/{}{}", t.id, if retry { "-2" } else { "" });
    let mut rep = TaskReport {
        id: t.id.clone(),
        model: model.clone(),
        status: "failed".into(),
        support: None,
        run_id: None,
        outside_files: vec![],
        detail: String::new(),
        branch: branch.clone(),
    };
    let wt = root.join(".harness/worktrees").join(team_id).join(format!(
        "{}{}",
        t.id,
        if retry { "-2" } else { "" }
    ));
    if let Err(e) = git(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &wt.to_string_lossy(),
            base,
        ],
    ) {
        rep.detail = e;
        return rep;
    }
    let owner = format!("team:{team_id}/{}", t.id);
    if let Ok(b) = Board::open(memory_dir) {
        let label = format!("team task {} ({model})", t.id);
        let lease = 4 * 3_600_000;
        let _ = b.claim(
            &format!("task:{}", t.id),
            &owner,
            &label,
            Some(&t.title),
            lease,
            now_ms(),
        );
        for f in &t.files {
            let _ = b.claim(
                &format!("file:{f}"),
                &owner,
                &label,
                Some(&t.title),
                lease,
                now_ms(),
            );
        }
    }
    let spec = json!({
        "harness": t.harness.clone().unwrap_or_else(|| "solve".into()), "root": wt, "project": root,
        "task": task_text(t, plan, retry), "model": model, "advisor": o.advisor, "memory": "shared",
        "sandbox": o.sandbox, "max_steps": o.max_steps, "agent": format!("team task {} ({model})", t.id), "owner": owner,
        "run_id": format!("{team_id}-{}{}", t.id, if retry { "-2" } else { "" }),
    });
    // The run is the task's owner on the board, so the files claimed for it are its own.
    let result = match &o.agent {
        None => crate::launch::execute(spec, None, None),
        Some(_) => run_task_on_ladder(root, &wt, t, plan, retry, &owner, team_id),
    };
    match result {
        Ok(r) => {
            rep.support = r["support"].as_str().map(String::from);
            rep.run_id = r["run_id"].as_str().map(String::from);
            // A result the ladder accepted (a reviewer approved what no test proves) counts too.
            let ok = matches!(rep.support.as_deref(), Some("verified") | Some("partial"))
                || r["accepted"] == true;
            let _ = git(&wt, &["add", "-A"]);
            let changed = git(&wt, &["diff", "--cached", "--name-only"]).unwrap_or_default();
            let changed: Vec<String> = changed
                .lines()
                .filter(|l| !l.starts_with(".harness/"))
                .map(String::from)
                .collect();
            if changed.is_empty() {
                rep.status = "no_change".into();
                rep.detail = r["reason"].as_str().unwrap_or("").to_string();
            } else if !ok {
                rep.status = "failed".into();
                rep.detail = format!(
                    "support {}: {}",
                    rep.support.as_deref().unwrap_or("none"),
                    r["reason"].as_str().unwrap_or("")
                );
            } else {
                rep.outside_files = changed
                    .iter()
                    .filter(|f| {
                        !t.files.iter().any(|g| {
                            crate::board::covers(&format!("file:{g}"), &format!("file:{f}"))
                        })
                    })
                    .cloned()
                    .collect();
                match git(
                    &wt,
                    &[
                        "commit",
                        "-q",
                        "-m",
                        &format!(
                            "{} (harnesskit {team_id} task {})",
                            if t.title.is_empty() { &t.id } else { &t.title },
                            t.id
                        ),
                    ],
                ) {
                    Ok(_) => rep.status = "ready".into(),
                    Err(e) => rep.detail = e,
                }
            }
        }
        Err(e) => rep.detail = e,
    }
    let _ = git(
        root,
        &["worktree", "remove", "--force", &wt.to_string_lossy()],
    );
    rep
}

/// Merge a task's branch. With a check, the merge stays only when the check passes or fails
/// on no test that was not already failing before (other tasks may still be on their way).
/// A task as Claude Code sessions on the model ladder, in its worktree, on the project's memory
/// and board. A task the plan gives a model starts at that model's tier.
fn run_task_on_ladder(
    root: &Path,
    wt: &Path,
    t: &Task,
    plan: &Plan,
    retry: bool,
    owner: &str,
    team_id: &str,
) -> Result<Value, String> {
    let cfg = Config::load(root)?;
    let mut l = crate::ladder::LadderOptions::from_config(wt, &cfg, task_text(t, plan, retry))?;
    l.harness = Some(t.harness.clone().unwrap_or_else(|| "solve".into()));
    l.project = Some(root.to_path_buf());
    l.owner = Some(owner.to_string());
    l.id = Some(format!(
        "{team_id}-{}{}",
        t.id,
        if retry { "-2" } else { "" }
    ));
    if let Some(m) = &t.model {
        let want = m.strip_prefix("anthropic:").unwrap_or(m).to_lowercase();
        l.start = l.ladder.iter().position(|x| {
            want.contains(&x.model.to_lowercase()) || x.model.to_lowercase().contains(&want)
        });
    }
    let rec = crate::ladder::climb(&l)?;
    // The shape `execute` returns, for the rest of the team's bookkeeping.
    Ok(json!({
        "support": if rec["accepted"] == true { rec["support"].clone() } else { json!("rejected") },
        "run_id": rec["final_run"],
        "reason": rec["attempts"].as_array().into_iter().flatten().map(|a| format!("{}: {}", a["model"].as_str().unwrap_or(""), a["decision"].as_str().unwrap_or("").lines().next().unwrap_or(""))).collect::<Vec<_>>().join(" → "),
        "accepted": rec["accepted"],
        "ladder": rec,
    }))
}

fn merge(root: &Path, r: &mut TaskReport, check: Option<&str>, failing: &mut BTreeSet<String>) {
    match git(root, &["merge", "--no-ff", "--no-edit", "-q", &r.branch]) {
        Ok(_) => {}
        Err(e) => {
            let _ = git(root, &["merge", "--abort"]);
            r.status = "conflict".into();
            r.detail = e;
            return;
        }
    }
    if let Some(c) = check {
        let res = run_shell(root, c, 1_800);
        if res.ok() {
            failing.clear();
        } else {
            let now = crate::testing::parse_failures(&res.combined());
            let new: Vec<&String> = now.iter().filter(|t| !failing.contains(*t)).collect();
            if now.is_empty() || !new.is_empty() {
                let _ = git(root, &["reset", "--hard", "-q", "ORIG_HEAD"]);
                r.status = "check_failed".into();
                r.detail = format!(
                    "`{c}` {} after merging: {}",
                    if new.is_empty() {
                        "failed".to_string()
                    } else {
                        format!(
                            "has new failures ({})",
                            new.iter()
                                .map(|s| s.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    },
                    tail(&res.combined(), 800)
                );
                return;
            }
            *failing = now;
        }
    }
    r.status = "merged".into();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, files: &[&str], deps: &[&str]) -> Task {
        Task {
            id: id.into(),
            title: id.into(),
            task: format!("Do the {id} part of it."),
            files: files.iter().map(|s| s.to_string()).collect(),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            model: None,
            harness: None,
        }
    }

    #[test]
    fn plans_validate_and_split_into_waves_without_overlap() {
        let p = Plan {
            goal: "g".into(),
            tasks: vec![
                t("types", &["src/types.py"], &[]),
                t("a", &["src/a.py"], &["types"]),
                t("b", &["src/b/**"], &["types"]),
                t("b2", &["src/b/x.py"], &["types"]),
            ],
        };
        assert!(validate(&p).is_empty());
        assert_eq!(
            waves(&p).unwrap(),
            vec![vec!["types"], vec!["a", "b"], vec!["b2"]]
        );
        let cyc = Plan {
            goal: String::new(),
            tasks: vec![t("x", &["x"], &["y"]), t("y", &["y"], &["x"])],
        };
        assert!(validate(&cyc).iter().any(|e| e.contains("cycle")));
        let bad = Plan {
            goal: String::new(),
            tasks: vec![t("x", &[], &["nope"]), t("x", &["a"], &[])],
        };
        let e = validate(&bad).join("; ");
        assert!(
            e.contains("used twice")
                && e.contains("must list the files")
                && e.contains("not in the plan"),
            "{e}"
        );
    }
}
