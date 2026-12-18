//! Ready-made harnesses on the kernel. Each is a configuration, not a program: an
//! environment, what code can work out before the model starts, a result schema, checks
//! that block only on objective evidence, and where the result lands.

use crate::corpus::CorpusEnv;
use crate::data::DataEnv;
use crate::exec::tail;
use crate::sandbox::SandboxMode;
use crate::testing::{detect_command, run_tests, test_file, TestRun};
use crate::workspace::{Workspace, WorkspaceOptions};
use hk_kernel::control::{RuleController, RuleOptions};
use hk_kernel::harness::{Budgets, FinishSpec, FnProvider, Harness};
use hk_kernel::memory::{Lesson, NoMemory};
use hk_kernel::verify::{FnCheck, Verdict};
use hk_kernel::{ModelProfile, Support};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const PRESETS: &[(&str, &str)] = &[
    ("solve", "Change code in a workspace and prove the change (coding)."),
    ("locate", "Find the files a report is about, without changing anything (triage)."),
    ("answer", "Answer a question from a set of documents, following facts across them (research)."),
    ("analyze", "Answer a question about CSV or SQLite data with SQL (data analysis)."),
    ("bare", "The kernel's loop with plain file and shell tools: no code index, no front-loaded context, no checks."),
    ("plan", "Split a larger change into tasks with the files each owns and their order (the team planner; read-only)."),
    ("build", "Build a kit for your own kind of work: it interviews you, writes the kit, and proves it works."),
];

#[derive(Debug, Clone)]
pub struct PresetOptions {
    /// The documents to answer from (`answer`). Default `<root>/.harnesskit/corpus.json`.
    pub corpus: Option<PathBuf>,
    pub max_steps: Option<usize>,
    /// Ask the advisor for a plan before the first step.
    pub plan: bool,
    /// Ask the advisor to review the result before it is accepted.
    pub review: bool,
    /// Isolation for the commands the model runs.
    pub sandbox: SandboxMode,
    /// An agent with its own chat drives the run (MCP), so a question for the person goes
    /// through the agent.
    pub host_mode: bool,
}

impl Default for PresetOptions {
    fn default() -> Self {
        PresetOptions {
            corpus: None,
            max_steps: None,
            plan: false,
            review: false,
            sandbox: SandboxMode::Auto,
            host_mode: false,
        }
    }
}

fn controller(o: &PresetOptions, soft_retries: u64) -> RuleController {
    RuleController::new(RuleOptions {
        plan: o.plan,
        review: o.review,
        soft_retries,
        ..Default::default()
    })
}

fn budgets(o: &PresetOptions, steps: usize, attempts: usize) -> Budgets {
    Budgets {
        max_steps: o.max_steps.unwrap_or(steps),
        max_attempts: attempts,
        ..Default::default()
    }
}

pub fn build(
    name: &str,
    root: &Path,
    profile: &ModelProfile,
    o: &PresetOptions,
) -> Result<Harness, String> {
    match name {
        "solve" => solve(root, profile, o),
        "locate" => locate(root, profile, o),
        "answer" => answer(root, o),
        "analyze" => analyze(root, o),
        "bare" => bare(root, profile, o),
        "plan" => crate::team::plan_harness(root, profile, o),
        "build" => crate::builder::build_harness(root, profile, o),
        _ => Err(format!(
            "unknown harness \"{name}\" (presets: {})",
            PRESETS
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// solve

const SOLVE: &str = "You are a software engineer working in a repository. Make the change the task asks for and prove that it works.

How the work goes:
1. Read the task carefully. List for yourself everything it asks for: each behaviour, each example, each edge case, each exact message or output format.
2. Find the code. Start from the context the harness gathered; use code_locate when you do not know where something is, then fs_view to read it. Read the code you will change before changing it.
3. Make the smallest change that does everything the task states. Follow the style of the code around it. Do not change or delete existing tests.
4. Run the tests with shell. If something fails, read the failure and decide whether the code or your understanding is wrong before you change anything.
5. When the task is done and the tests pass, call submit with a short summary.";

struct SolveState {
    command: Option<String>,
    baseline: Option<TestRun>,
    /// The baseline being taken in the background, when it is.
    pending: Option<crate::testing::Baseline>,
    /// A test command seen to run tests in this workspace (the detected one, or the one the
    /// agent reported). Only this one is remembered for later runs.
    proven: Option<String>,
}

fn solve(root: &Path, profile: &ModelProfile, o: &PresetOptions) -> Result<Harness, String> {
    let ws = Workspace::open(
        root,
        WorkspaceOptions {
            sandbox: o.sandbox,
            view_lines: profile.view_lines as usize,
            ..Default::default()
        },
    )?;
    let state = Rc::new(RefCell::new(SolveState {
        command: None,
        baseline: None,
        pending: None,
        proven: None,
    }));

    let mut h = Harness::new("solve", SOLVE).env(ws.clone());
    h.version = "0.1.0".into();
    h.budgets = budgets(o, 60, 4);
    h.controller = Box::new(controller(o, 1));
    h.finish = Some(FinishSpec::new(
        "submit",
        "Finish the task. Call this once the change is made and you have run the tests.",
        json!({"type":"object","properties":{"summary":{"type":"string","minLength":1,"description":"What you changed and why, in two or three sentences."},"test_command":{"type":"string","description":"The command you used to run the tests, if you ran any."}},"required":["summary"],"additionalProperties":false}),
    ));

    // What code can know before the model starts: where the task points, and what the tests say now.
    let w = ws.clone();
    h.providers.push(Box::new(FnProvider::new("Code related to the task", move |task, budget| w.map(task, budget.clamp(300, 2_000)).map(|m| format!("Files and definitions ranked by relevance to the task (`line: signature`):\n{m}")))));
    // Small files the task points at are shown whole: a model that can already see the code
    // spends its first step changing it instead of opening it.
    let w = ws.clone();
    h.providers.push(Box::new(FnProvider::new(
        "The most relevant files",
        move |task, budget| {
            let mut left = budget * 3;
            let mut out = String::new();
            for f in w.locate_files(task, 6) {
                let Some(text) = w.read(&f) else { continue };
                let lines = text.lines().count();
                if lines == 0 || lines > 160 || text.len() > left {
                    continue;
                }
                left -= text.len();
                let body: String = text
                    .lines()
                    .enumerate()
                    .map(|(i, l)| format!("{:>5}  {l}\n", i + 1))
                    .collect();
                out.push_str(&format!("{f} (whole file, {lines} lines)\n{body}\n"));
                if out.matches("(whole file").count() >= 3 {
                    break;
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(format!("{}\nThese are the files as they are now. To change one, pass its text (without the line numbers) to fs_edit.", out.trim_end()))
            }
        },
    )));
    let (w, st) = (ws.clone(), state.clone());
    h.providers.push(Box::new(FnProvider::new("Tests", move |_, _| {
        let command = detect_command(&w)?;
        // A large repository's whole suite is too slow to run up front: name the command and leave the baseline out.
        if w.files().len() > 1_500 {
            st.borrow_mut().command = Some(command.clone());
            return Some(format!("The tests run with `{command}`. The repository is large: run only the tests near your change, not the whole suite."));
        }
        // A quick suite runs here and now, so the brief can name the tests that fail before the
        // change. A slow one does not hold the agent up: it is taken again in the background on
        // a copy of the code, and the regression check waits for it at the first submit.
        let quick = std::env::var("HK_BASELINE_QUICK_S")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10);
        let run = run_tests(&w, &command, quick);
        if run.timed_out {
            if let Some(b) = crate::testing::Baseline::start(&w, &command, 180) {
                let mut s = st.borrow_mut();
                s.command = Some(command.clone());
                s.pending = Some(b);
                return Some(format!("The tests run with `{command}`. They take a while here, so the harness is recording how they stand before your change in the background, on a copy of the code: start working. Run only the tests near your change; any test that passes now must still pass when you finish."));
            }
        }
        let run = if run.timed_out { run_tests(&w, &command, 170) } else { run };
        let text = if run.timed_out {
            format!("The tests run with `{command}`. They did not finish within 3 minutes; run only the tests near your change.")
        } else if !run.ran {
            format!("The tests are meant to run with `{command}`, but that did not work here:\n{}", run.tail(600))
        } else if run.failing.is_empty() && run.code == Some(0) {
            format!("The tests run with `{command}`. They all pass before your change.")
        } else {
            let names: Vec<&String> = run.failing.iter().take(15).collect();
            format!(
                "The tests run with `{command}`. Before your change {} fail{}:\n{}\nIf the task is about these, they are your target. Any other test that passes now must still pass when you finish.",
                if run.failing.is_empty() { "some".to_string() } else { run.failing.len().to_string() },
                if run.failing.len() > 15 { " (first 15 shown)" } else { "" },
                if names.is_empty() { run.tail(800) } else { names.iter().map(|n| format!("- {n}")).collect::<Vec<_>>().join("\n") }
            )
        };
        let mut s = st.borrow_mut();
        if run.ran {
            s.proven = Some(command.clone());
        }
        s.command = Some(command);
        s.baseline = Some(run);
        Some(text)
    })));

    let w = ws.clone();
    h.checks.push(Box::new(FnCheck::new("change.exists", move |_| {
        let (changed, deleted) = w.changes();
        if changed.is_empty() && deleted.is_empty() {
            Verdict::hard("no_change", "No file in the workspace was changed. The task asks for a change to the code: make it with fs_edit or fs_write, then submit.")
        } else {
            Verdict::Pass { note: format!("{} file(s) changed", changed.len() + deleted.len()) }
        }
    })));
    let w = ws.clone();
    h.checks
        .push(Box::new(FnCheck::new("change.parses", move |_| {
            let (changed, _) = w.changes();
            let errors: Vec<String> = changed
                .iter()
                .filter_map(|f| w.check_syntax(f).map(|e| format!("{f}:\n{e}")))
                .collect();
            if errors.is_empty() {
                Verdict::pass()
            } else {
                Verdict::hard(
                    "syntax",
                    format!(
                        "These changed files do not parse:\n{}\nFix them, then submit.",
                        errors.join("\n")
                    ),
                )
            }
        })));
    let (w, st) = (ws.clone(), state.clone());
    h.checks.push(Box::new(FnCheck::new("tests.regression", move |sub| {
        // A baseline still being taken in the background: wait for it now.
        let pending = st.borrow_mut().pending.take();
        if let Some(b) = pending {
            let run = b.finish();
            let mut s = st.borrow_mut();
            if run.ran {
                s.proven = s.command.clone();
            }
            s.baseline = Some(run);
        }
        // The detected command did not run here (a project with its own test runner): the
        // command the agent reports is the evidence, and it is remembered when it runs.
        let unusable = st.borrow().baseline.as_ref().is_some_and(|b| !b.ran);
        if unusable {
            if let Some(c) = sub.get("test_command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
                let r = run_tests(&w, c, 180);
                if r.ran {
                    st.borrow_mut().proven = Some(c.to_string());
                }
                return if !r.ran {
                    Verdict::inconclusive("tests_did_not_run", r.tail(300))
                } else if r.green() {
                    Verdict::pass()
                } else {
                    Verdict::soft("own_tests_fail", format!("`{c}` fails:\n{}", r.tail(2_500)))
                };
            }
        }
        let s = st.borrow();
        let Some(command) = s.command.clone() else {
            // No detected suite: fall back to the command the model says it ran, as soft evidence only.
            return match sub.get("test_command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
                Some(c) => {
                    let r = run_tests(&w, c, 180);
                    drop(s);
                    if r.ran {
                        st.borrow_mut().proven = Some(c.to_string());
                    }
                    if !r.ran {
                        Verdict::inconclusive("tests_did_not_run", r.tail(300))
                    } else if r.green() {
                        Verdict::pass()
                    } else {
                        Verdict::soft("own_tests_fail", format!("`{c}` fails:\n{}", r.tail(2_500)))
                    }
                }
                None => Verdict::inconclusive("no_test_command", "no test command was detected or given"),
            };
        };
        let Some(base) = s.baseline.as_ref().filter(|b| b.ran) else {
            return Verdict::inconclusive("no_baseline", "the tests could not be run before the change");
        };
        let now = run_tests(&w, &command, 240);
        if now.timed_out {
            return Verdict::inconclusive("timeout", "the tests did not finish in time");
        }
        if !now.ran {
            // They ran before and cannot run now: the change broke the suite itself.
            return Verdict::hard("suite_broken", format!("`{command}` ran before your change and cannot run now:\n{}\nA file you changed probably fails to import. Fix it, then submit.", now.tail(2_500)));
        }
        let files = w.files();
        let existed = |id: &str| test_file(id, &files).is_none_or(|f| w.0.borrow().baseline.contains_key(&f));
        let regressions: BTreeSet<&String> = now.failing.iter().filter(|id| !base.failing.contains(*id) && existed(id)).collect();
        let own: Vec<&String> = now.failing.iter().filter(|id| !existed(id)).collect();
        if !regressions.is_empty() {
            let list: Vec<String> = regressions.iter().take(12).map(|r| format!("- {r}")).collect();
            return Verdict::hard("regression", format!("These tests passed before your change and fail now:\n{}\n\n{}\n\nYour change broke them. Fix the code (not the tests), run `{command}`, then submit.", list.join("\n"), now.tail(3_000)));
        }
        if !own.is_empty() {
            return Verdict::soft("own_tests_fail", format!("Tests you added fail:\n{}\n\n{}\nCheck each failing expectation against the task: the test may be wrong, or the code.", own.iter().take(8).map(|r| format!("- {r}")).collect::<Vec<_>>().join("\n"), now.tail(2_000)));
        }
        if now.code != Some(0) && base.code == Some(0) && now.failing.is_empty() {
            return Verdict::soft("suite_fails", format!("`{command}` passed before your change and exits with an error now:\n{}", now.tail(2_000)));
        }
        // Tests that failed before and still fail: if the task is about them, it is not done.
        let still: Vec<&String> = now.failing.iter().filter(|id| base.failing.contains(*id)).collect();
        if !still.is_empty() && still.len() == base.failing.len() {
            return Verdict::soft("still_failing", format!("The tests that failed before your change still fail:\n{}\nIf the task is about them, it is not done yet. If they are unrelated to the task, submit again unchanged.", still.iter().take(10).map(|t| format!("- {t}")).collect::<Vec<_>>().join("\n")));
        }
        Verdict::Pass { note: format!("{} failing before, {} now", base.failing.len(), now.failing.len()) }
    })));

    let w = ws.clone();
    h.review_material = Some(Box::new(move |sub| {
        let diff = if w.root().join(".git").exists() {
            w.exec("git diff --no-color -- . ':!.harness' ':!.harnesskit'; git status --short -- . ':!.harness' ':!.harnesskit'", 30).combined()
        } else {
            String::new()
        };
        let (changed, _) = w.changes();
        format!(
            "Summary given by the agent: {}\n\nChanged files: {}\n\n{}",
            sub["summary"].as_str().unwrap_or(""),
            changed.join(", "),
            tail(&diff, 10_000)
        )
    }));
    let w = ws.clone();
    h.fallback = Some(Box::new(move || {
        let (changed, deleted) = w.changes();
        if changed.is_empty() && deleted.is_empty() {
            None
        } else {
            Some(
                json!({ "summary": "The run ended without a submission; the changes made so far are kept." }),
            )
        }
    }));
    let w = ws.clone();
    h.land = Some(Box::new(move |sub, support| {
        let (changed, deleted) = w.changes();
        Ok(
            json!({ "solution": { "summary": sub["summary"], "changed": changed, "deleted": deleted, "support": support.as_str() } }),
        )
    }));
    let st = state.clone();
    h.lessons = Some(Box::new(move |_, support| {
        let s = st.borrow();
        // Only a command seen to run tests here is worth telling the next run.
        match (&s.proven, support >= Support::Partial) {
            (Some(c), true) => vec![Lesson {
                text: format!("The tests of this repository run with `{c}`."),
                key: Some("test_command".into()),
                tags: vec!["solve".into()],
            }],
            _ => Vec::new(),
        }
    }));
    Ok(h)
}

// ---------------------------------------------------------------------------------------------
// locate

const LOCATE: &str = "You investigate a report (an issue, a bug, a request) against a repository and find the source files that must change to resolve it. You do not change anything.

How the work goes:
1. Read the report. Note the names it gives: functions, classes, modules, options, error messages, file paths.
2. Start from the ranked files the harness gathered. Open the most likely ones with fs_view or code_symbol and check that the behaviour the report describes is implemented there. A file that only mentions a name is not the place; the place is where the behaviour is implemented.
3. Follow the code when the first file only calls into another.
4. Call report with the files that must change, the most likely first, at most five. Give repository-relative paths exactly as the tools show them. Source files, not tests.";

/// The workspace file a model's path means: the path itself, or the one file it is a suffix of.
pub fn resolve_file(ws: &Workspace, raw: &str, files: &[String]) -> Option<String> {
    let mut p = raw
        .trim()
        .trim_matches(|c| c == '`' || c == '"' || c == '\'')
        .replace('\\', "/");
    if let Some((path, tail)) = p.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == '-') {
            p = path.to_string();
        }
    }
    for prefix in ["./", "a/", "b/", "/"] {
        if let Some(rest) = p.strip_prefix(prefix) {
            if files.iter().any(|f| f == rest) {
                return Some(rest.to_string());
            }
        }
    }
    if files.contains(&p) {
        return Some(p);
    }
    let _ = ws;
    let suffix: Vec<&String> = files
        .iter()
        .filter(|f| f.ends_with(&format!("/{p}")) || p.ends_with(&format!("/{f}")))
        .collect();
    if suffix.len() == 1 {
        return Some(suffix[0].clone());
    }
    // A dotted module name.
    if !p.contains('/') && p.contains('.') && !p.ends_with(".py") {
        let as_path = format!("{}.py", p.replace('.', "/"));
        let hits: Vec<&String> = files
            .iter()
            .filter(|f| **f == as_path || f.ends_with(&format!("/{as_path}")))
            .collect();
        if hits.len() == 1 {
            return Some(hits[0].clone());
        }
    }
    None
}

fn is_test_path(p: &str) -> bool {
    let l = p.to_lowercase();
    l.starts_with("tests/")
        || l.starts_with("test/")
        || l.contains("/tests/")
        || l.contains("/test/")
        || l.rsplit('/').next().is_some_and(|b| {
            b.starts_with("test_")
                || b.ends_with("_test.py")
                || b.contains(".test.")
                || b.contains(".spec.")
        })
}

fn submitted_files(sub: &Value) -> Vec<String> {
    sub["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn locate(root: &Path, profile: &ModelProfile, o: &PresetOptions) -> Result<Harness, String> {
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
    let task_cell: Rc<RefCell<String>> = Rc::default();

    let mut h = Harness::new("locate", LOCATE).env(ws.clone());
    h.budgets = budgets(o, 30, 3);
    h.controller = Box::new(controller(o, 1));
    let mut finish = FinishSpec::new(
        "report",
        "Report the files that must change. Call this once you have checked the most likely file.",
        json!({"type":"object","properties":{"files":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":5,"description":"Repository-relative paths, the most likely first."},"reason":{"type":"string","description":"One or two sentences: what in the first file must change."}},"required":["files"],"additionalProperties":false}),
    );
    finish.repair = Some(Box::new(|mut v| {
        // A list sent as one string, or as objects with a path.
        let fixed: Option<Vec<Value>> = match &v["files"] {
            Value::String(s) => Some(
                s.split([',', '\n'])
                    .map(|p| p.trim().trim_start_matches("- ").to_string())
                    .filter(|p| !p.is_empty())
                    .map(Value::String)
                    .collect(),
            ),
            Value::Array(a) => Some(
                a.iter()
                    .filter_map(|x| {
                        x.as_str()
                            .map(String::from)
                            .or_else(|| x["path"].as_str().map(String::from))
                            .or_else(|| x["file"].as_str().map(String::from))
                    })
                    .take(5)
                    .map(Value::String)
                    .collect(),
            ),
            _ => None,
        };
        if let (Some(f), Some(obj)) = (fixed, v.as_object_mut()) {
            obj.insert("files".into(), Value::Array(f));
        }
        v
    }));
    h.finish = Some(finish);

    let (w, tc) = (ws.clone(), task_cell.clone());
    h.providers.push(Box::new(FnProvider::new("Where the report points", move |task, budget| {
        *tc.borrow_mut() = task.to_string();
        let files = w.locate_files(task, 10);
        if files.is_empty() {
            return None;
        }
        let mut out = format!("Files ranked by how well they match the report (a starting point, not the answer):\n{}", files.iter().enumerate().map(|(i, f)| format!("{}. {f}", i + 1)).collect::<Vec<_>>().join("\n"));
        if let Some(map) = w.map(task, budget.clamp(300, 1_500)) {
            out.push_str(&format!("\n\nDefinitions in them that match (`line: signature`):\n{map}"));
        }
        Some(out)
    })));

    let w = ws.clone();
    h.checks.push(Box::new(FnCheck::new("files.exist", move |sub| {
        let files = w.files();
        let given = submitted_files(sub);
        let resolved: Vec<String> = given.iter().filter_map(|g| resolve_file(&w, g, &files)).collect();
        if resolved.is_empty() {
            return Verdict::hard("no_such_file", format!("None of these are files in the repository: {}. Paths are relative to the repository root, as fs_list and code_locate show them. Find the right paths, then report again.", given.join(", ")));
        }
        Verdict::Pass { note: format!("{} of {} paths resolved", resolved.len(), given.len()) }
    })));
    let w = ws.clone();
    h.checks.push(Box::new(FnCheck::new("files.source", move |sub| {
        let files = w.files();
        let resolved: Vec<String> = submitted_files(sub).iter().filter_map(|g| resolve_file(&w, g, &files)).collect();
        if !resolved.is_empty() && resolved.iter().all(|f| is_test_path(f)) {
            Verdict::soft("only_tests", "Every file you reported is a test. The report asks which source files must change; name the code the tests exercise.")
        } else {
            Verdict::pass()
        }
    })));

    let (w, tc) = (ws.clone(), task_cell.clone());
    h.fallback = Some(Box::new(move || {
        let files = w.locate_files(&tc.borrow(), 5);
        if files.is_empty() {
            None
        } else {
            Some(
                json!({ "files": files, "reason": "Ranked by the code index; the model did not report." }),
            )
        }
    }));
    let (w, tc) = (ws.clone(), task_cell.clone());
    h.land = Some(Box::new(move |sub, support| {
        let all = w.files();
        let mut out: Vec<String> = Vec::new();
        for g in submitted_files(sub) {
            if let Some(f) = resolve_file(&w, &g, &all) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        let from_model = out.len();
        // Fill the remaining places from the code index: the model's files stay first.
        for f in w.locate_files(&tc.borrow(), 10) {
            if out.len() >= 5 {
                break;
            }
            if !out.contains(&f) && !is_test_path(&f) {
                out.push(f);
            }
        }
        out.truncate(5);
        fs::write(
            w.root().join("localization.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&json!({ "files": out })).unwrap_or_default()
            ),
        )
        .map_err(|e| e.to_string())?;
        Ok(
            json!({ "root_cause": [{ "locations": out, "summary": sub["reason"] }], "files": out, "from_model": from_model, "support": support.as_str() }),
        )
    }));
    Ok(h)
}

// ---------------------------------------------------------------------------------------------
// answer

const ANSWER: &str = "You answer a question from a set of passages. The answer is in the passages. Most passages are distractors: they mention similar names but do not answer the question.

How the work goes:
1. Break the question into the facts it needs, in order. \"The capital of the country where X was born\" needs two facts: where X was born, then the capital of that country.
2. Settle one fact at a time. Find the passage that states it, and carry its answer into the next fact. A later fact's passage usually does not share words with the question; it shares the name you just found.
3. Check every part of the question is covered by a step. A question with four linked parts needs four steps.
4. Call answer with your steps, and the final answer: the answer to the last step, as short as possible (a name, a date, a number, a short phrase), copied in the passage's own words.

The passages always contain the answer. Never reply that it is unknown or not stated: re-read the passages for the step you could not settle.";

fn is_non_answer(a: &str) -> bool {
    let l = a.trim().to_lowercase();
    let l = l.trim_matches(|c: char| !c.is_alphanumeric());
    if l.is_empty() {
        return true;
    }
    const EXACT: &[&str] = &[
        "unknown",
        "n/a",
        "na",
        "none",
        "no answer",
        "not found",
        "not specified",
        "not stated",
        "not mentioned",
        "not given",
        "not provided",
        "not available",
        "unanswerable",
        "unclear",
        "cannot be determined",
        "cannot determine",
        "insufficient information",
        "i don't know",
        "i do not know",
    ];
    const INSIDE: &[&str] = &[
        "not specified in",
        "not stated in",
        "not mentioned in",
        "does not say",
        "does not mention",
        "does not specify",
        "do not mention",
        "do not specify",
        "cannot be determined",
        "no information",
        "not enough information",
        "unable to determine",
        "is not provided",
        "are not provided",
    ];
    EXACT.contains(&l) || INSIDE.iter().any(|k| l.contains(k))
}

/// The short answer as a grader expects it: no label, quotes, citation markers or final period.
pub fn clean_answer(a: &str) -> String {
    let mut s = a.trim().to_string();
    for label in ["final answer:", "answer:"] {
        if s.to_lowercase().starts_with(label) {
            s = s[label.len()..].trim().to_string();
        }
    }
    // Citation markers such as [c2], [P3] or [P1, P4].
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find(']') else {
            break;
        };
        let inner = &rest[open + 1..open + close];
        let is_marker = !inner.is_empty()
            && inner.split([',', ';']).all(|t| {
                let t = t.trim();
                t.len() >= 2
                    && t.len() <= 5
                    && t.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && t[1..].chars().all(|c| c.is_ascii_digit())
            });
        out.push_str(&rest[..open]);
        if !is_marker {
            out.push_str(&rest[open..open + close + 1]);
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    let s = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s
        .trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '*' || c == '“' || c == '”')
        .trim();
    // A final period goes, unless it ends an abbreviation ("D.C.").
    let last_word = s.split_whitespace().last().unwrap_or("");
    let abbreviation = last_word.trim_end_matches('.').contains('.');
    if abbreviation {
        s.to_string()
    } else {
        s.trim_end_matches('.').trim().to_string()
    }
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .filter(|w| !matches!(*w, "a" | "an" | "the"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn answer(root: &Path, o: &PresetOptions) -> Result<Harness, String> {
    let path = o
        .corpus
        .clone()
        .unwrap_or_else(|| root.join(".harnesskit").join("corpus.json"));
    let corpus = CorpusEnv::from_file(&path)?;
    if corpus.is_empty() {
        return Err(format!("the corpus at {} has no passages", path.display()));
    }
    let root = root.to_path_buf();

    let mut h = Harness::new("answer", ANSWER).env(corpus.clone());
    h.budgets = budgets(o, 16, 3);
    h.controller = Box::new(controller(o, 1));
    let mut finish = FinishSpec::new(
        "answer",
        "Give the final answer. List the steps first, then the answer.",
        json!({"type":"object","properties":{
            "steps":{"type":"array","description":"One entry per fact, in order.","items":{"type":"object","properties":{"fact":{"type":"string","description":"The fact this step settles, as a question."},"passage":{"type":"string","description":"The passage that states it, e.g. P7."},"answer":{"type":"string","description":"The answer to this step, in the passage's words."}},"required":["fact","answer"]}},
            "answer":{"type":"string","minLength":1,"description":"The final short answer: the answer to the last step."}},
            "required":["steps","answer"],"additionalProperties":false}),
    );
    finish.repair = Some(Box::new(|mut v| {
        if let Some(obj) = v.as_object_mut() {
            let steps = match obj.get("steps") {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|s| {
                        if s.is_string() {
                            json!({ "fact": s, "answer": "" })
                        } else {
                            s.clone()
                        }
                    })
                    .collect(),
                Some(Value::String(s)) => vec![json!({ "fact": s, "answer": "" })],
                _ => Vec::new(),
            };
            obj.insert("steps".into(), Value::Array(steps));
            if let Some(a) = obj
                .get("answer")
                .filter(|a| a.is_number())
                .map(|a| a.to_string())
            {
                obj.insert("answer".into(), Value::String(a));
            }
        }
        v
    }));
    h.finish = Some(finish);

    let c = corpus.clone();
    h.providers.push(Box::new(FnProvider::new("Passages", move |task, budget| {
        let total: usize = c.0.borrow().passages.iter().map(|p| p.text.len() + p.title.len() + 12).sum();
        let n = c.len();
        // A corpus that fits is shown whole: nothing can then be missed by a search.
        if total / 3 <= budget {
            let mut order = c.ranked(task, n);
            for i in 0..n {
                if !order.contains(&i) {
                    order.push(i);
                }
            }
            Some(format!("All {n} passages, the ones most related to the question first:\n\n{}", c.render(&order)))
        } else {
            let top = c.ranked(task, 8);
            Some(format!("The corpus has {n} passages. These {} match the question best; use search and related to find the rest:\n\n{}", top.len(), c.render(&top)))
        }
    })));

    h.checks.push(Box::new(FnCheck::new("answer.given", |sub| {
        if is_non_answer(sub["answer"].as_str().unwrap_or("")) {
            Verdict::hard("non_answer", "That is not an answer. The passages contain the answer. Find the step you could not settle, search for the name from the step before it, read the passages again, and answer with a name, date, number or short phrase.")
        } else {
            Verdict::pass()
        }
    })));
    let c = corpus.clone();
    h.checks.push(Box::new(FnCheck::new("answer.in_passages", move |sub| {
        let a = clean_answer(sub["answer"].as_str().unwrap_or(""));
        if c.surface_form(&a).is_some() {
            Verdict::pass()
        } else {
            Verdict::soft("not_in_passages", format!("\"{a}\" does not appear in any passage. The answer should be copied from a passage in its own words. Check the last step: which passage states it, and how does that passage write it?"))
        }
    })));
    let c = corpus.clone();
    h.checks.push(Box::new(FnCheck::new("steps.chain", move |sub| {
        let steps = sub["steps"].as_array().cloned().unwrap_or_default();
        let Some(last) = steps.iter().rev().find(|s| !s["answer"].as_str().unwrap_or("").trim().is_empty()) else {
            return Verdict::pass();
        };
        let (final_a, last_a) = (norm(&clean_answer(sub["answer"].as_str().unwrap_or(""))), norm(&clean_answer(last["answer"].as_str().unwrap_or(""))));
        if !final_a.is_empty() && !last_a.is_empty() && final_a != last_a && !final_a.contains(&last_a) && !last_a.contains(&final_a) {
            return Verdict::soft("not_last_step", format!("Your final answer (\"{}\") is not the answer of your last step (\"{}\"). The final answer is what the last step found. If a step is missing, add it.", sub["answer"].as_str().unwrap_or(""), last["answer"].as_str().unwrap_or("")));
        }
        for (i, s) in steps.iter().enumerate() {
            let (alias, a) = (s["passage"].as_str().unwrap_or("").trim(), norm(s["answer"].as_str().unwrap_or("")));
            if alias.is_empty() || a.is_empty() {
                continue;
            }
            match c.passage_text(alias) {
                None => return Verdict::soft("step_unsupported", format!("Step {} cites {alias}, which is not a passage. Passages are named P1 to P{}.", i + 1, c.len())),
                Some(text) if !norm(&text).contains(&a) => {
                    let title_ok = c.index_of(alias).is_some_and(|ix| norm(&c.0.borrow().passages[ix].title).contains(&a));
                    if !title_ok {
                        return Verdict::soft("step_unsupported", format!("Step {} says {alias} gives \"{}\", but {alias} does not contain that. Re-read {alias}, or find the passage that does state it.", i + 1, s["answer"].as_str().unwrap_or("")));
                    }
                }
                _ => {}
            }
        }
        Verdict::pass()
    })));

    let c = corpus.clone();
    h.review_material = Some(Box::new(move |sub| {
        let cited: Vec<usize> = sub["steps"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| c.index_of(s["passage"].as_str().unwrap_or("")))
                    .collect()
            })
            .unwrap_or_default();
        format!(
            "{}\n\nPassages cited:\n{}",
            serde_json::to_string_pretty(sub).unwrap_or_default(),
            c.render(&cited)
        )
    }));
    let c = corpus.clone();
    h.land = Some(Box::new(move |sub, support| {
        let cleaned = clean_answer(sub["answer"].as_str().unwrap_or(""));
        // Land the answer in the corpus's own wording when it has one.
        let landed = c
            .surface_form(&cleaned)
            .filter(|s| norm(s) == norm(&cleaned))
            .unwrap_or(cleaned);
        fs::write(root.join("ANSWER.txt"), format!("{landed}\n")).map_err(|e| e.to_string())?;
        Ok(json!({ "answer": landed, "answer_support": support.as_str(), "steps": sub["steps"] }))
    }));
    Ok(h)
}

// ---------------------------------------------------------------------------------------------
// analyze

const ANALYZE: &str = "You answer a question about data by querying it with SQL (SQLite).

How the work goes:
1. Read the question and the tables. Decide which tables and columns it needs.
2. Before filtering on a text column, look at how its values are written (data_profile, or SELECT DISTINCT). Check for nulls and duplicates in what you aggregate.
3. Write one query that computes the answer. Let SQL do the arithmetic; do not compute from rows by hand.
4. Check the result is plausible: the right units, the right number of rows, no join that multiplied rows.
5. Call answer with the final query and the answer taken from its result.";

fn analyze(root: &Path, o: &PresetOptions) -> Result<Harness, String> {
    let data = DataEnv::open(root)?;
    let root = root.to_path_buf();
    let mut h = Harness::new("analyze", ANALYZE).env(data.clone());
    h.budgets = budgets(o, 30, 3);
    h.controller = Box::new(controller(o, 1));
    h.finish = Some(FinishSpec::new(
        "answer",
        "Give the answer and the query that produced it.",
        json!({"type":"object","properties":{"sql":{"type":"string","minLength":1,"description":"The final query."},"answer":{"type":"string","minLength":1,"description":"The answer, taken from the query's result, stated briefly."}},"required":["sql","answer"],"additionalProperties":false}),
    ));
    let d = data.clone();
    h.providers
        .push(Box::new(FnProvider::new("The data", move |_, budget| {
            Some(d.describe(budget * 3))
        })));
    let d = data.clone();
    h.checks.push(Box::new(FnCheck::new("sql.runs", move |sub| match d.query(sub["sql"].as_str().unwrap_or(""), 1) {
        Ok((_, _, 0)) => Verdict::soft("empty_result", "The final query returns no rows. Check its filters against how the values are actually written."),
        Ok(_) => Verdict::pass(),
        Err(e) => Verdict::hard("sql_error", format!("The final query does not run: {e}. Fix it with data_sql, then answer again.")),
    })));
    let d = data.clone();
    h.checks.push(Box::new(FnCheck::new("answer.from_result", move |sub| {
        let Ok((_, rows, _)) = d.query(sub["sql"].as_str().unwrap_or(""), 200) else { return Verdict::pass() };
        let cells: Vec<f64> = rows.iter().flatten().filter_map(|c| c.replace(',', "").parse::<f64>().ok()).collect();
        let answer = sub["answer"].as_str().unwrap_or("");
        let mut missing = Vec::new();
        let mut token = String::new();
        for ch in answer.chars().chain(std::iter::once(' ')) {
            if ch.is_ascii_digit() || (ch == '.' || ch == ',') && !token.is_empty() {
                token.push(ch);
            } else if !token.is_empty() {
                let t = token.trim_end_matches(['.', ',']).replace(',', "");
                if let Ok(n) = t.parse::<f64>() {
                    // Years, ranks and small counts in prose are not results; compare the rest.
                    let in_result = cells.iter().any(|c| (c - n).abs() <= 0.006 * c.abs().max(1.0)) || rows.iter().flatten().any(|c| c.contains(&t));
                    if !in_result && t.len() > 1 {
                        missing.push(t);
                    }
                }
                token.clear();
            }
        }
        if missing.is_empty() || cells.is_empty() {
            Verdict::pass()
        } else {
            Verdict::soft("not_from_result", format!("These numbers in your answer are not in the final query's result: {}. Take the answer from the result, or give the query that produces it.", missing.join(", ")))
        }
    })));
    let d = data.clone();
    h.review_material = Some(Box::new(move |sub| {
        let result = match d.query(sub["sql"].as_str().unwrap_or(""), 20) {
            Ok((cols, rows, total)) => format!(
                "{}\n{}\n[{total} rows]",
                cols.join(" | "),
                rows.iter()
                    .map(|r| r.join(" | "))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            Err(e) => format!("error: {e}"),
        };
        format!(
            "Answer: {}\n\nQuery:\n{}\n\nResult:\n{result}\n\nSchema:\n{}",
            sub["answer"].as_str().unwrap_or(""),
            sub["sql"].as_str().unwrap_or(""),
            d.describe(4_000)
        )
    }));
    h.land = Some(Box::new(move |sub, support| {
        let out =
            json!({ "answer": sub["answer"], "sql": sub["sql"], "support": support.as_str() });
        fs::write(
            root.join("answer.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&out).unwrap_or_default()
            ),
        )
        .map_err(|e| e.to_string())?;
        Ok(out)
    }));
    Ok(h)
}

// ---------------------------------------------------------------------------------------------
// bare

fn bare(root: &Path, profile: &ModelProfile, o: &PresetOptions) -> Result<Harness, String> {
    let ws = Workspace::open(
        root,
        WorkspaceOptions {
            sandbox: o.sandbox,
            view_lines: profile.view_lines as usize,
            code_index: false,
            ..Default::default()
        },
    )?;
    let mut h = Harness::new("bare", "You are an agent working in a directory of files. Use the tools to inspect files, change them and run commands. When the task is done, reply with a short summary and stop calling tools.").env(ws);
    h.memory = Box::new(NoMemory);
    h.budgets = budgets(o, 60, 1);
    h.land = Some(Box::new(|sub, _| Ok(json!({ "final_text": sub["text"] }))));
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_cleaned_for_exact_match() {
        assert_eq!(
            clean_answer("Answer: March 11, 2011 [c2]."),
            "March 11, 2011"
        );
        assert_eq!(
            clean_answer("\"Al-Aqsa Mosque\" [P3, P7]"),
            "Al-Aqsa Mosque"
        );
        assert_eq!(clean_answer("  the   Rio  Linda "), "the Rio Linda");
        assert_eq!(clean_answer("Washington D.C."), "Washington D.C.");
        assert_eq!(clean_answer("values [1, 2] kept"), "values [1, 2] kept");
    }

    #[test]
    fn non_answers_are_recognised() {
        for a in [
            "",
            "Unknown",
            "Not specified in the passages.",
            "The passages do not mention this",
            "N/A",
            "cannot be determined",
        ] {
            assert!(is_non_answer(a), "{a}");
        }
        for a in ["Paris", "None of the Above (album)", "1969", "No Doubt"] {
            assert!(!is_non_answer(a), "{a}");
        }
    }

    #[test]
    fn test_paths() {
        assert!(
            is_test_path("tests/test_a.py")
                && is_test_path("pkg/sub/test_x.py")
                && is_test_path("src/a.test.ts")
        );
        assert!(
            !is_test_path("src/contest/latest.py") && !is_test_path("django/db/models/query.py")
        );
    }
}
