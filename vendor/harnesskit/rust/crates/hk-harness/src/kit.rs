//! `harnesskit kit`: try a kit (a harness spec) out before anyone depends on it.
//!
//! `kit check <spec>` answers four questions, without a model and without acting on the world:
//!
//! 1. **Does it load?** The spec parses, builds, and every script it names exists.
//! 2. **Do its parts do what they claim?** `tests.json`, next to the spec, holds samples: for each
//!    check a result it must pass and one it must fail, for each tool a call and what comes back.
//! 3. **Does a whole run work?** A scripted model plays a task through the kit, and the run must
//!    end the way the sample says (`verified`, `rejected`, …).
//! 4. **Why is it built this way?** (`--traced`) Every decision in `requirements.json` names where
//!    it came from: an answer in `interview.json`, a file in the project, or the words of the need.
//!
//! Every sample runs in a fresh copy of the kit's fixture folder, with `HK_DRY_RUN=1` set, and a
//! run's landing step is held back unless the sample asks for it. A kit whose landing cannot be
//! undone is never landed here unless its script looks at `HK_DRY_RUN`.
//!
//! `kit new <name>` writes a small working kit to start from.

use crate::exec::run_argv;
use crate::presets::PresetOptions;
use crate::sandbox::SandboxMode;
use crate::spec::{self, HarnessSpec};
use hk_kernel::model::ToolSpec;
use hk_kernel::tool::coerce_arguments;
use hk_kernel::verify::Verdict;
use hk_kernel::ModelProfile;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const TESTS_FILE: &str = "tests.json";
pub const REQUIREMENTS_FILE: &str = "requirements.json";
pub const INTERVIEW_FILE: &str = "interview.json";

// ---------------------------------------------------------------------------------------------
// The files beside a spec

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Tests {
    /// A folder, relative to the spec, copied fresh for every sample: the world the kit works on.
    /// Default: an empty folder.
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub checks: Vec<CheckCase>,
    #[serde(default)]
    pub tools: Vec<ToolCase>,
    #[serde(default)]
    pub runs: Vec<RunCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckCase {
    pub check: String,
    #[serde(default)]
    pub name: Option<String>,
    pub submission: Value,
    /// `pass`, `fail` or `inconclusive`.
    pub expect: String,
    /// For a failing sample: words the feedback must contain.
    #[serde(default)]
    pub feedback_contains: Option<String>,
    /// Files written into the workspace copy for this sample (path → text, or JSON).
    #[serde(default)]
    pub files: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCase {
    pub tool: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub input: Value,
    /// `ok` or `error`.
    #[serde(default = "ok")]
    pub expect: String,
    #[serde(default)]
    pub output_contains: Option<String>,
    #[serde(default)]
    pub files: BTreeMap<String, Value>,
}

fn ok() -> String {
    "ok".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCase {
    #[serde(default)]
    pub name: Option<String>,
    pub task: String,
    /// A scripted model file, relative to the spec.
    #[serde(default)]
    pub model: Option<String>,
    /// Or the scripted turns inline.
    #[serde(default)]
    pub script: Option<Value>,
    #[serde(default)]
    pub expect: RunExpect,
    /// Run the landing step too (default: held back).
    #[serde(default)]
    pub land: bool,
    #[serde(default)]
    pub files: BTreeMap<String, Value>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RunExpect {
    /// `finished`, `exhausted`, …
    #[serde(default)]
    pub outcome: Option<String>,
    /// `verified`, `partial`, `unverified` or `rejected`.
    #[serde(default)]
    pub support: Option<String>,
    /// Words the landing step's record must contain.
    #[serde(default)]
    pub landed_contains: Option<String>,
}

/// What the person asked for and every answer they gave while the kit was designed.
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Interview {
    #[serde(default)]
    pub need: String,
    #[serde(default)]
    pub questions: Vec<Question>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Question {
    pub id: String,
    pub question: String,
    /// What in the kit depends on the answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// None: asked, not answered yet.
    #[serde(default)]
    pub answer: Option<String>,
    /// How the answer arrived: `terminal`, `agent` (an agent asked in its chat) or `file`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

impl Interview {
    pub fn load(path: &Path) -> Result<Interview, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        fs::write(
            path,
            format!(
                "{}\n",
                serde_json::to_string_pretty(self).unwrap_or_default()
            ),
        )
        .map_err(|e| format!("{}: {e}", path.display()))
    }
    pub fn answered(&self, id: &str) -> Option<&str> {
        self.questions
            .iter()
            .find(|q| q.id == id)
            .and_then(|q| q.answer.as_deref())
            .filter(|a| !a.trim().is_empty())
    }
    pub fn open(&self) -> Vec<&Question> {
        self.questions
            .iter()
            .filter(|q| q.answer.as_deref().is_none_or(|a| a.trim().is_empty()))
            .collect()
    }
}

/// An answer that settles nothing: the person does not know, or passed.
pub fn is_non_answer(a: &str) -> bool {
    let t = a.trim().trim_end_matches(['.', '!']).to_lowercase();
    matches!(
        t.as_str(),
        "?" | "skip"
            | "unknown"
            | "idk"
            | "i don't know"
            | "i dont know"
            | "don't know"
            | "dont know"
            | "not sure"
            | "no idea"
            | "you decide"
            | "up to you"
            | "whatever"
            | "any"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Requirements {
    #[serde(default)]
    need: String,
    #[serde(default)]
    decisions: Vec<Decision>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    decision: String,
    /// Where in the kit it shows (`checks.policy`, `land`, `tools.order_lookup`).
    #[serde(default, rename = "where")]
    _where: Option<String>,
    /// `answer:<question id>`, `file:<path in the project>` or `need`.
    source: String,
    /// For `need`: the words of the need that say it.
    #[serde(default)]
    quote: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// The report

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Note,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub level: Level,
    pub area: String,
    pub text: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub kit: String,
    pub spec: String,
    pub lines: Vec<Line>,
}

impl Report {
    fn push(&mut self, level: Level, area: &str, text: impl Into<String>) {
        self.lines.push(Line {
            level,
            area: area.into(),
            text: text.into(),
        });
    }
    fn ok(&mut self, area: &str, text: impl Into<String>) {
        self.push(Level::Ok, area, text)
    }
    fn note(&mut self, area: &str, text: impl Into<String>) {
        self.push(Level::Note, area, text)
    }
    fn fail(&mut self, area: &str, text: impl Into<String>) {
        self.push(Level::Fail, area, text)
    }
    /// Something a finished kit has: a failure under `--strict`, a warning otherwise.
    fn need(&mut self, strict: bool, area: &str, text: impl Into<String>) {
        self.push(if strict { Level::Fail } else { Level::Warn }, area, text)
    }
    pub fn count(&self, level: Level) -> usize {
        self.lines.iter().filter(|l| l.level == level).count()
    }
    pub fn passed(&self) -> bool {
        self.count(Level::Fail) == 0
    }
    pub fn problems(&self) -> Vec<String> {
        self.lines
            .iter()
            .filter(|l| l.level == Level::Fail)
            .map(|l| format!("[{}] {}", l.area, l.text))
            .collect()
    }
    pub fn render(&self) -> String {
        let mut out = format!("Kit {} ({})\n", self.kit, self.spec);
        for l in &self.lines {
            let tag = match l.level {
                Level::Ok => "ok  ",
                Level::Note => "note",
                Level::Warn => "warn",
                Level::Fail => "FAIL",
            };
            out.push_str(&format!("  {tag}  {:<12} {}\n", l.area, l.text));
        }
        let (f, w) = (self.count(Level::Fail), self.count(Level::Warn));
        out.push_str(&match (f, w) {
            (0, 0) => "The kit works.\n".to_string(),
            (0, w) => format!(
                "The kit works, with {w} thing{} missing (a failure with --strict).\n",
                if w == 1 { "" } else { "s" }
            ),
            (f, _) => format!("{f} problem{} to fix.\n", if f == 1 { "" } else { "s" }),
        });
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Scratch folders

static SCRATCH: AtomicU64 = AtomicU64::new(0);

/// A temporary folder, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Result<Scratch, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "hk-{tag}-{}-{nanos}-{}",
            std::process::id(),
            SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scratch(fs::canonicalize(&dir).unwrap_or(dir)))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
    "runs",
    "memory",
    "worktrees",
    "ladders",
];

fn copy_tree(from: &Path, to: &Path, depth: usize) -> Result<(), String> {
    if depth > 12 {
        return Ok(());
    }
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let (src, dst) = (entry.path(), to.join(&name));
        if kind.is_dir() {
            if SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
                continue;
            }
            copy_tree(&src, &dst, depth + 1)?;
        } else if kind.is_file() {
            fs::copy(&src, &dst).map_err(|e| format!("{}: {e}", src.display()))?;
        }
    }
    Ok(())
}

/// A fresh world for one sample: the fixture folder's copy plus the sample's own files.
fn world(
    spec_dir: &Path,
    fixture: Option<&str>,
    files: &BTreeMap<String, Value>,
) -> Result<Scratch, String> {
    let s = Scratch::new("kit")?;
    if let Some(rel) = fixture {
        let src = spec_dir.join(rel);
        if !src.is_dir() {
            return Err(format!(
                "tests.json names the workspace \"{rel}\", which is not a folder beside the spec"
            ));
        }
        copy_tree(&src, &s.0, 0)?;
    }
    for (path, content) in files {
        if Path::new(path).is_absolute() || path.split('/').any(|p| p == "..") {
            return Err(format!(
                "a sample file must be a path inside the workspace, not \"{path}\""
            ));
        }
        let target = s.0.join(path);
        if let Some(d) = target.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let text = match content {
            Value::String(t) => t.clone(),
            other => format!(
                "{}\n",
                serde_json::to_string_pretty(other).unwrap_or_default()
            ),
        };
        fs::write(&target, text).map_err(|e| format!("{}: {e}", target.display()))?;
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------
// kit check

#[derive(Debug, Clone, Default)]
pub struct CheckOptions {
    pub spec: PathBuf,
    /// The project: where `file:` sources in requirements.json are looked up.
    pub project: PathBuf,
    /// Missing samples are failures, not warnings.
    pub strict: bool,
    /// requirements.json must exist and every decision must name its source.
    pub traced: bool,
    /// The interview the decisions cite. Default: interview.json beside the spec.
    pub interview: Option<PathBuf>,
    /// Skip the scripted runs.
    pub no_runs: bool,
}

/// The script files a command names under `$HK_SPEC_DIR`.
fn scripts_of(command: &str) -> Vec<String> {
    let re =
        regex::Regex::new(r#"\$\{?HK_SPEC_DIR\}?/([A-Za-z0-9_.\-/]+)"#).expect("a valid regex");
    re.captures_iter(command)
        .map(|c| c[1].trim_end_matches(['.', '/']).to_string())
        .collect()
}

fn case_name(name: &Option<String>, n: usize) -> String {
    name.clone().unwrap_or_else(|| format!("sample {}", n + 1))
}

fn squash(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn short(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max {
        format!("{}…", one.chars().take(max).collect::<String>())
    } else {
        one
    }
}

pub fn check(o: &CheckOptions) -> Report {
    let mut r = Report {
        spec: o.spec.display().to_string(),
        ..Default::default()
    };
    let spec_path = match fs::canonicalize(&o.spec) {
        Ok(p) if p.is_file() => p,
        _ => {
            r.kit = "?".into();
            r.fail("spec", format!("{} is not a file", o.spec.display()));
            return r;
        }
    };
    let spec_dir = spec_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let s = match spec::load(&spec_path) {
        Ok(s) => s,
        Err(e) => {
            r.kit = "?".into();
            r.fail("spec", e);
            return r;
        }
    };
    r.kit = s.name.clone();

    // The samples, before anything is built: the fixture folder is the world the spec builds on.
    let tests_path = spec_dir.join(TESTS_FILE);
    let tests = if tests_path.is_file() {
        match fs::read_to_string(&tests_path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Tests>(&t).map_err(|e| e.to_string()))
        {
            Ok(t) => Some(t),
            Err(e) => {
                r.fail("tests", format!("{TESTS_FILE}: {e}"));
                None
            }
        }
    } else {
        r.need(
            o.strict,
            "tests",
            format!("no {TESTS_FILE} beside the spec: nothing shows that the checks and tools do what they claim"),
        );
        None
    };
    let fixture = tests.as_ref().and_then(|t| t.workspace.clone());

    // 1. It builds.
    let built = world(&spec_dir, fixture.as_deref(), &BTreeMap::new()).and_then(|w| {
        let again = spec::load(&spec_path)?;
        spec::build(
            again,
            &spec_path,
            &w.0,
            &ModelProfile::for_model("anthropic:claude-opus-5-5"),
            &PresetOptions {
                sandbox: SandboxMode::None,
                ..Default::default()
            },
        )
        .map(|h| h.finish.map(|f| (f.name, f.schema)))
    });
    let finish = match built {
        Ok(f) => {
            r.ok("spec", "loads and builds");
            f
        }
        Err(e) => {
            r.fail("spec", e);
            return r;
        }
    };

    lint(&s, &spec_dir, finish.is_some(), o.strict, &mut r);

    // 2. Its parts.
    spec::set_dry_run(true);
    if let Some(t) = &tests {
        check_cases(&s, &spec_dir, t, finish.as_ref(), o.strict, &mut r);
        tool_cases(&s, &spec_dir, t, o.strict, &mut r);
        if !o.no_runs {
            run_cases(&s, &spec_path, &spec_dir, t, o.strict, &mut r);
        }
    }
    spec::set_dry_run(false);

    // 4. Why it is built this way.
    let req_path = spec_dir.join(REQUIREMENTS_FILE);
    if req_path.is_file() || o.traced {
        trace(&req_path, &spec_dir, o, &mut r);
    }
    r
}

fn lint(s: &HarnessSpec, spec_dir: &Path, has_finish: bool, strict: bool, r: &mut Report) {
    let extends = s.extends.is_some();
    let mut seen = BTreeSet::new();
    for t in &s.tools {
        if !seen.insert(t.name.clone()) {
            r.fail("spec", format!("two tools are named `{}`", t.name));
        }
        if t.input_schema.get("type").and_then(Value::as_str) != Some("object") {
            r.fail(
                "spec",
                format!(
                    "tool `{}`: input_schema must be a JSON Schema with \"type\": \"object\"",
                    t.name
                ),
            );
        }
        if t.description.trim().len() < 12 {
            r.need(
                strict,
                "spec",
                format!(
                    "tool `{}` has almost no description: the model picks tools by what they say",
                    t.name
                ),
            );
        }
    }
    if let Some(f) = &s.finish {
        if seen.contains(&f.name) {
            r.fail(
                "spec",
                format!("the finish tool and a tool are both named `{}`", f.name),
            );
        }
        if f.schema.get("type").and_then(Value::as_str) != Some("object") {
            r.fail(
                "spec",
                "finish.schema must be a JSON Schema with \"type\": \"object\"",
            );
        }
    }
    if !has_finish {
        r.note("spec", "no finish tool: a run ends when the model answers in plain text, and checks get {\"answer\": …}");
    }
    let mut ids = BTreeSet::new();
    for c in &s.checks {
        if !ids.insert(c.id.clone()) {
            r.fail("spec", format!("two checks have the id `{}`", c.id));
        }
        if c.proof && !c.hard {
            r.need(strict, "spec", format!("check `{}` is marked proof but is soft: a result it fails is still accepted. A check that proves a result should also be hard", c.id));
        }
    }
    if !extends {
        for a in &s.advisory {
            let id = a.split(':').next().unwrap_or(a);
            if !ids.contains(id) {
                r.fail(
                    "spec",
                    format!("advisory names `{a}`, but there is no check `{id}`"),
                );
            }
        }
        if s.checks.is_empty() {
            r.need(strict, "spec", "no checks: nothing tells a right result from a wrong one, so every result ends unverified");
        }
    }
    let mut commands: Vec<(String, &str)> = Vec::new();
    for t in &s.tools {
        commands.push((format!("tool `{}`", t.name), &t.command));
    }
    for c in &s.checks {
        commands.push((format!("check `{}`", c.id), &c.command));
    }
    if let Some(l) = &s.land {
        commands.push(("land".into(), &l.command));
    }
    if let Some(f) = &s.fingerprint {
        commands.push(("fingerprint".into(), f));
    }
    for (what, command) in &commands {
        if command.trim().is_empty() {
            r.fail("spec", format!("{what}: the command is empty"));
        }
        for script in scripts_of(command) {
            if !spec_dir.join(&script).is_file() {
                r.fail(
                    "spec",
                    format!("{what} runs $HK_SPEC_DIR/{script}, which does not exist"),
                );
            }
        }
    }
    match (&s.land, s.irreversible) {
        (None, true) => r.fail(
            "spec",
            "irreversible is set, but there is no land step for it to guard",
        ),
        (Some(_), false) => r.note("spec", "the landing step is treated as repeatable. If it sends, pays, posts or deletes, set \"irreversible\": true"),
        (Some(l), true) if !honors_dry_run(&l.command, spec_dir) => r.need(strict, "spec", "landing cannot be undone, and its script never looks at HK_DRY_RUN: make it skip the real action when HK_DRY_RUN=1, so the kit can be tried safely"),
        _ => {}
    }
    if s.budgets.max_steps == Some(0) || s.budgets.max_attempts == Some(0) {
        r.fail(
            "spec",
            "budgets.max_steps and max_attempts must be at least 1",
        );
    }
}

/// Whether a landing command, or a script it names, looks at `HK_DRY_RUN`.
fn honors_dry_run(command: &str, spec_dir: &Path) -> bool {
    command.contains("HK_DRY_RUN")
        || scripts_of(command)
            .iter()
            .any(|s| fs::read_to_string(spec_dir.join(s)).is_ok_and(|t| t.contains("HK_DRY_RUN")))
}

fn check_cases(
    s: &HarnessSpec,
    spec_dir: &Path,
    t: &Tests,
    finish: Option<&(String, Value)>,
    strict: bool,
    r: &mut Report,
) {
    let mut passes: BTreeSet<&str> = BTreeSet::new();
    let mut fails: BTreeSet<&str> = BTreeSet::new();
    for (n, case) in t.checks.iter().enumerate() {
        let name = format!("{} · {}", case.check, case_name(&case.name, n));
        let Some(c) = s.checks.iter().find(|c| c.id == case.check) else {
            r.fail(
                "check",
                format!("{name}: the spec has no check `{}`", case.check),
            );
            continue;
        };
        if !matches!(case.expect.as_str(), "pass" | "fail" | "inconclusive") {
            r.fail(
                "check",
                format!(
                    "{name}: expect must be pass, fail or inconclusive, not \"{}\"",
                    case.expect
                ),
            );
            continue;
        }
        // A passing sample is a result the kit could really produce: it fits the result's schema.
        if let (Some((fname, schema)), "pass") = (finish, case.expect.as_str()) {
            let tool = ToolSpec {
                name: fname.clone(),
                description: String::new(),
                input_schema: schema.clone(),
            };
            if let Err(e) = coerce_arguments(&tool, &case.submission) {
                r.fail(
                    "check",
                    format!(
                        "{name}: the sample is not a result the kit can produce: {}",
                        short(&e, 240)
                    ),
                );
                continue;
            }
        }
        let w = match world(spec_dir, t.workspace.as_deref(), &case.files) {
            Ok(w) => w,
            Err(e) => {
                r.fail("check", format!("{name}: {e}"));
                continue;
            }
        };
        let verdict = spec::check_verdict(&w.0, spec_dir, c, &case.submission);
        let (got, detail) = match &verdict {
            Verdict::Pass { note } => ("pass", note.clone()),
            Verdict::Fail { feedback, .. } => ("fail", feedback.clone()),
            Verdict::Inconclusive { detail, .. } => ("inconclusive", detail.clone()),
        };
        if got != case.expect {
            r.fail(
                "check",
                format!(
                    "{name}: expected {}, got {got}{}",
                    case.expect,
                    if detail.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", short(&detail, 200))
                    }
                ),
            );
            continue;
        }
        if let Some(words) = &case.feedback_contains {
            if !squash(&detail).contains(&squash(words)) {
                r.fail(
                    "check",
                    format!(
                        "{name}: the feedback does not say \"{words}\". It says: {}",
                        short(&detail, 200)
                    ),
                );
                continue;
            }
        }
        if got == "fail" && detail.trim() == format!("The check `{}` failed.", c.id) {
            r.need(strict, "check", format!("{name}: the check fails without saying why. Print the reason on stdout: it is all the model gets to fix its result"));
            continue;
        }
        match got {
            "pass" => {
                passes.insert(&c.id);
            }
            "fail" => {
                fails.insert(&c.id);
            }
            _ => {}
        }
        r.ok("check", format!("{name}: {got}"));
        if let (Some(fp), "pass") = (&s.fingerprint, got) {
            if let Err(e) = spec::fingerprint_output(&w.0, spec_dir, fp, &case.submission) {
                r.fail("fingerprint", format!("{name}: {e}"));
            }
        }
    }
    for c in &s.checks {
        if !passes.contains(c.id.as_str()) {
            r.need(
                strict,
                "check",
                format!(
                    "{}: no sample it passes. Add a right result to {TESTS_FILE}",
                    c.id
                ),
            );
        }
        if !fails.contains(c.id.as_str()) {
            r.need(strict, "check", format!("{}: no sample it fails. Add a wrong result to {TESTS_FILE}: a check that never fails checks nothing", c.id));
        }
    }
}

fn tool_cases(s: &HarnessSpec, spec_dir: &Path, t: &Tests, strict: bool, r: &mut Report) {
    let mut tried: BTreeSet<&str> = BTreeSet::new();
    for (n, case) in t.tools.iter().enumerate() {
        let name = format!("{} · {}", case.tool, case_name(&case.name, n));
        let Some(tool) = s.tools.iter().find(|x| x.name == case.tool) else {
            r.fail(
                "tool",
                format!("{name}: the spec has no tool `{}`", case.tool),
            );
            continue;
        };
        if !matches!(case.expect.as_str(), "ok" | "error") {
            r.fail(
                "tool",
                format!(
                    "{name}: expect must be ok or error, not \"{}\"",
                    case.expect
                ),
            );
            continue;
        }
        let input = if case.input.is_null() {
            json!({})
        } else {
            case.input.clone()
        };
        let spec_ = ToolSpec {
            name: tool.name.clone(),
            description: String::new(),
            input_schema: tool.input_schema.clone(),
        };
        let input = match coerce_arguments(&spec_, &input) {
            Ok(v) => v,
            Err(e) => {
                r.fail("tool", format!("{name}: {}", short(&e, 240)));
                continue;
            }
        };
        let w = match world(spec_dir, t.workspace.as_deref(), &case.files) {
            Ok(w) => w,
            Err(e) => {
                r.fail("tool", format!("{name}: {e}"));
                continue;
            }
        };
        let out = spec::tool_output(&w.0, spec_dir, tool, &input);
        let got = if out.is_error { "error" } else { "ok" };
        let text = out.text();
        if got != case.expect {
            r.fail(
                "tool",
                format!(
                    "{name}: expected {}, got {got} ({})",
                    case.expect,
                    short(&text, 200)
                ),
            );
            continue;
        }
        if let Some(words) = &case.output_contains {
            if !squash(&text).contains(&squash(words)) {
                r.fail(
                    "tool",
                    format!(
                        "{name}: the output does not contain \"{words}\". It is: {}",
                        short(&text, 200)
                    ),
                );
                continue;
            }
        }
        tried.insert(&tool.name);
        r.ok("tool", format!("{name}: {got}"));
    }
    for tool in &s.tools {
        if !tried.contains(tool.name.as_str()) {
            r.need(
                strict,
                "tool",
                format!("{}: no sample calls it. Add one to {TESTS_FILE}", tool.name),
            );
        }
    }
}

fn run_cases(
    s: &HarnessSpec,
    spec_path: &Path,
    spec_dir: &Path,
    t: &Tests,
    strict: bool,
    r: &mut Report,
) {
    if t.runs.is_empty() {
        r.need(
            strict,
            "run",
            format!(
                "no scripted run in {TESTS_FILE}: nothing shows a whole task going through the kit"
            ),
        );
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            r.fail("run", format!("cannot find the harnesskit program: {e}"));
            return;
        }
    };
    let safe_to_land = !s.irreversible
        || s.land
            .as_ref()
            .is_some_and(|l| honors_dry_run(&l.command, spec_dir));
    let mut landed_once = false;
    for (n, case) in t.runs.iter().enumerate() {
        let name = case_name(&case.name, n);
        if case.land && !safe_to_land {
            r.fail("run", format!("{name}: not run. Landing cannot be undone and its script never looks at HK_DRY_RUN, so trying it would act on the world"));
            continue;
        }
        let w = match world(spec_dir, t.workspace.as_deref(), &case.files) {
            Ok(w) => w,
            Err(e) => {
                r.fail("run", format!("{name}: {e}"));
                continue;
            }
        };
        let side = match Scratch::new("kit-run") {
            Ok(s) => s,
            Err(e) => {
                r.fail("run", format!("{name}: {e}"));
                continue;
            }
        };
        let model = match (&case.model, &case.script) {
            (Some(m), None) => {
                let p = spec_dir.join(m);
                if !p.is_file() {
                    r.fail(
                        "run",
                        format!("{name}: the scripted model {m} is not beside the spec"),
                    );
                    continue;
                }
                p
            }
            (None, Some(turns)) => {
                let p = side.0.join("script.json");
                let _ = fs::write(&p, turns.to_string());
                p
            }
            _ => {
                r.fail("run", format!("{name}: give either `model` (a scripted model file) or `script` (its turns), not both or neither"));
                continue;
            }
        };
        let argv: Vec<String> = [
            exe.to_string_lossy().as_ref(),
            "--project",
            &w.0.to_string_lossy(),
            "run",
            "--harness",
            &spec_path.to_string_lossy(),
            "--model",
            &format!("scripted:{}", model.display()),
            "--workspace",
            &w.0.to_string_lossy(),
            "--task",
            &case.task,
            "--memory",
            "off",
            "--no-hooks",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        let mut env = vec![("HK_DRY_RUN", "1")];
        if !case.land {
            env.push(("HK_DEFER_LAND", "1"));
        }
        let res = run_argv(&w.0, &argv, "", 300, &env);
        let out: Value = match serde_json::from_str(res.stdout.trim()) {
            Ok(v) => v,
            Err(_) => {
                r.fail(
                    "run",
                    format!(
                        "{name}: the run did not finish: {}",
                        short(&res.combined(), 300)
                    ),
                );
                continue;
            }
        };
        let got_outcome = out["outcome"].as_str().unwrap_or("").to_string();
        let got_support = out["support"].as_str().unwrap_or("none").to_string();
        let mut wrong = Vec::new();
        if let Some(want) = &case.expect.outcome {
            if *want != got_outcome {
                wrong.push(format!("outcome {got_outcome}, expected {want}"));
            }
        }
        if let Some(want) = &case.expect.support {
            if *want != got_support {
                wrong.push(format!("support {got_support}, expected {want}"));
            }
        }
        if let Some(words) = &case.expect.landed_contains {
            if !case.land {
                wrong.push("landed_contains needs \"land\": true on the sample".into());
            } else if !squash(&out["landed"].to_string()).contains(&squash(words)) {
                wrong.push(format!(
                    "the landing record does not contain \"{words}\": {}",
                    short(&out["landed"].to_string(), 160)
                ));
            }
        }
        if case.expect.outcome.is_none() && case.expect.support.is_none() {
            wrong.push("the sample expects nothing: say how the run should end, e.g. \"expect\": {\"support\": \"verified\"}".into());
        }
        if wrong.is_empty() {
            landed_once |= case.land;
            r.ok(
                "run",
                format!(
                    "{name}: {got_outcome}, {got_support}, {} steps{}",
                    out["steps"],
                    if case.land { ", landed (dry run)" } else { "" }
                ),
            );
        } else {
            let reason = out["reason"].as_str().unwrap_or("");
            r.fail(
                "run",
                format!(
                    "{name}: {}{}",
                    wrong.join("; "),
                    if reason.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", short(reason, 200))
                    }
                ),
            );
        }
    }
    if s.land.is_some() && !landed_once && safe_to_land {
        r.need(strict, "run", "the landing step is never tried: add \"land\": true to a run sample (it runs with HK_DRY_RUN=1)");
    }
}

fn trace(req_path: &Path, spec_dir: &Path, o: &CheckOptions, r: &mut Report) {
    let req: Requirements = match fs::read_to_string(req_path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
    {
        Ok(q) => q,
        Err(e) => {
            r.fail("why", format!("{REQUIREMENTS_FILE}: {e}"));
            return;
        }
    };
    let interview_path = o
        .interview
        .clone()
        .unwrap_or_else(|| spec_dir.join(INTERVIEW_FILE));
    let interview = if interview_path.is_file() {
        match Interview::load(&interview_path) {
            Ok(i) => Some(i),
            Err(e) => {
                r.fail("why", e);
                return;
            }
        }
    } else {
        None
    };
    let need = if req.need.trim().is_empty() {
        interview
            .as_ref()
            .map(|i| i.need.clone())
            .unwrap_or_default()
    } else {
        req.need.clone()
    };
    if req.decisions.is_empty() {
        r.fail(
            "why",
            format!("{REQUIREMENTS_FILE} lists no decisions: write down each choice the kit makes and where it came from"),
        );
        return;
    }
    let mut used = BTreeSet::new();
    let mut bad = 0;
    for d in &req.decisions {
        let what = short(&d.decision, 70);
        let problem = if let Some(id) = d.source.strip_prefix("answer:") {
            let id = id.trim();
            used.insert(id.to_string());
            match &interview {
                None => Some(format!("it cites answer `{id}`, but there is no {INTERVIEW_FILE}")),
                Some(i) => match i.answered(id) {
                    None => Some(format!("it cites answer `{id}`, which nobody gave")),
                    Some(a) if is_non_answer(a) => Some(format!("it cites answer `{id}`, but that answer is \"{a}\": it settles nothing. Propose a concrete default and ask the person to confirm it")),
                    Some(_) => None,
                },
            }
        } else if let Some(path) = d.source.strip_prefix("file:") {
            let path = path.trim();
            let found = [&o.project, spec_dir]
                .iter()
                .any(|base| base.join(path).exists());
            (!found).then(|| format!("it cites the file {path}, which is not in the project"))
        } else if d.source.trim() == "need" {
            match &d.quote {
                None => Some(
                    "a decision taken from the need quotes the words that say it (`quote`)"
                        .to_string(),
                ),
                Some(q) if squash(q).len() < 4 || !squash(&need).contains(&squash(q)) => {
                    Some(format!(
                        "it quotes \"{}\", which the need does not say",
                        short(q, 80)
                    ))
                }
                Some(_) => None,
            }
        } else {
            Some(format!(
                "its source is \"{}\". A source is answer:<question id>, file:<path> or need",
                short(&d.source, 60)
            ))
        };
        if let Some(p) = problem {
            bad += 1;
            r.fail("why", format!("\"{what}\": {p}"));
        }
    }
    if let Some(i) = &interview {
        for q in i.open() {
            bad += 1;
            r.fail(
                "why",
                format!(
                    "question `{}` was asked and never answered: {}",
                    q.id,
                    short(&q.question, 100)
                ),
            );
        }
        let unused: Vec<&str> = i
            .questions
            .iter()
            .filter(|q| q.answer.is_some() && !used.contains(&q.id))
            .map(|q| q.id.as_str())
            .collect();
        if !unused.is_empty() {
            r.note(
                "why",
                format!("answers no decision cites: {}", unused.join(", ")),
            );
        }
    }
    if bad == 0 {
        r.ok(
            "why",
            format!("{} decisions, each with its source", req.decisions.len()),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// kit new

/// Write a small working kit to `<dir>/<name>/`. Returns the spec's path.
pub fn scaffold(dir: &Path, name: &str, lang: &str) -> Result<PathBuf, String> {
    let slug = name.trim();
    if slug.is_empty()
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "a kit's name is letters, digits, - and _ (got \"{name}\")"
        ));
    }
    let (ext, runner) = match lang {
        "python" | "py" => ("py", "python3"),
        "node" | "js" | "javascript" => ("mjs", "node"),
        other => return Err(format!("--lang {other}: python or node")),
    };
    let kit = dir.join(slug);
    if kit.exists() {
        return Err(format!("{} already exists", kit.display()));
    }
    fs::create_dir_all(&kit).map_err(|e| format!("{}: {e}", kit.display()))?;
    let cmd = |file: &str| format!("{runner} \"$HK_SPEC_DIR/{file}.{ext}\"");
    let spec = json!({
        "name": slug,
        "instructions": "Describe the job here: what the agent is, what a task looks like, and the steps to do it well.",
        "environment": { "kind": "none" },
        "finish": { "name": "result", "description": "Your result.",
            "schema": { "type": "object", "required": ["answer"], "additionalProperties": false,
                "properties": { "answer": { "type": "string", "minLength": 1 } } } },
        "checks": [ { "id": "not_a_placeholder", "hard": true, "command": cmd("check") } ],
        "land": { "command": cmd("land") },
        "budgets": { "max_steps": 12 }
    });
    let (check, land) = if ext == "py" {
        (
            "import json, sys\n\n# A check gets the result as JSON on stdin.\n# exit 0: pass.  exit 1: fail, with the reason on stdout.  exit 2: could not run.\nresult = json.load(sys.stdin)\nif result[\"answer\"].strip().lower() in (\"todo\", \"tbd\", \"n/a\"):\n    print(\"The answer is a placeholder. Give the real answer.\")\n    sys.exit(1)\n",
            "import json, os, sys\n\n# land gets {\"submission\": …, \"support\": \"verified\" | …} on stdin.\n# What it prints (JSON) is recorded with the run.\nlanded = json.load(sys.stdin)\nif os.environ.get(\"HK_DRY_RUN\") == \"1\":\n    print(json.dumps({\"dry_run\": True}))\n    sys.exit(0)\nwith open(\"result.txt\", \"w\") as f:\n    f.write(landed[\"submission\"][\"answer\"] + \"\\n\")\nprint(json.dumps({\"written\": \"result.txt\"}))\n",
        )
    } else {
        (
            "import { readFileSync } from \"node:fs\";\n\n// A check gets the result as JSON on stdin.\n// exit 0: pass.  exit 1: fail, with the reason on stdout.  exit 2: could not run.\nconst result = JSON.parse(readFileSync(0, \"utf8\"));\nif ([\"todo\", \"tbd\", \"n/a\"].includes(result.answer.trim().toLowerCase())) {\n  console.log(\"The answer is a placeholder. Give the real answer.\");\n  process.exit(1);\n}\n",
            "import { readFileSync, writeFileSync } from \"node:fs\";\n\n// land gets {\"submission\": …, \"support\": \"verified\" | …} on stdin.\n// What it prints (JSON) is recorded with the run.\nconst landed = JSON.parse(readFileSync(0, \"utf8\"));\nif (process.env.HK_DRY_RUN === \"1\") {\n  console.log(JSON.stringify({ dry_run: true }));\n  process.exit(0);\n}\nwriteFileSync(\"result.txt\", landed.submission.answer + \"\\n\");\nconsole.log(JSON.stringify({ written: \"result.txt\" }));\n",
        )
    };
    let tests = json!({
        "checks": [
            { "check": "not_a_placeholder", "name": "a real answer", "submission": { "answer": "42" }, "expect": "pass" },
            { "check": "not_a_placeholder", "name": "a placeholder", "submission": { "answer": "TODO" }, "expect": "fail", "feedback_contains": "placeholder" }
        ],
        "runs": [
            { "name": "a placeholder is refused, then corrected", "task": "What is six times seven?",
              "script": [ { "call": { "name": "result", "input": { "answer": "TODO" } } },
                          { "call": { "name": "result", "input": { "answer": "42" } } } ],
              "expect": { "outcome": "finished", "support": "verified" }, "land": true }
        ]
    });
    let readme = format!(
        "# {slug}\n\nA HarnessKit kit. Edit `kit.json` and the scripts, then prove it still works:\n\n```bash\nharnesskit kit check {path}/kit.json\n```\n\nRun it:\n\n```bash\nharnesskit run --harness {path}/kit.json --agent claude-code --task \"…\"\n```\n\n| File | What it is |\n|---|---|\n| `kit.json` | The spec: instructions, tools, the result's shape, checks, landing. |\n| `check.{ext}` | A check. Reads the result on stdin; exit 0 passes, exit 1 fails with the reason on stdout. |\n| `land.{ext}` | Where an accepted result goes. Does nothing real when `HK_DRY_RUN=1`. |\n| `tests.json` | Samples `kit check` plays: results each check must pass and fail, and a scripted run. |\n",
        path = kit.display()
    );
    let pretty = |v: &Value| format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default());
    for (file, text) in [
        ("kit.json".to_string(), pretty(&spec)),
        (format!("check.{ext}"), check.to_string()),
        (format!("land.{ext}"), land.to_string()),
        (TESTS_FILE.to_string(), pretty(&tests)),
        ("README.md".to_string(), readme),
    ] {
        fs::write(kit.join(&file), text).map_err(|e| format!("{file}: {e}"))?;
    }
    Ok(kit.join("kit.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_scripts_a_command_names() {
        assert_eq!(
            scripts_of("python3 \"$HK_SPEC_DIR/policy.py\" --strict"),
            vec!["policy.py"]
        );
        assert_eq!(
            scripts_of("node ${HK_SPEC_DIR}/bin/send.mjs && echo done"),
            vec!["bin/send.mjs"]
        );
        assert!(scripts_of("echo hi").is_empty());
    }

    #[test]
    fn a_non_answer_settles_nothing() {
        for a in ["?", "I don't know.", "skip", "Up to you", " not sure "] {
            assert!(is_non_answer(a), "{a}");
        }
        for a in ["30 days", "no", "yes", "Any order over $50"] {
            assert!(!is_non_answer(a), "{a}");
        }
    }
}
