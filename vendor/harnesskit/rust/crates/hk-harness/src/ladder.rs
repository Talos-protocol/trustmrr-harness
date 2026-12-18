//! The model ladder: the cheapest model works first, and a task moves up only when the
//! evidence says its result is not good enough.
//!
//! ```text
//! harnesskit run --agent claude-code --task "…"        # haiku → sonnet → opus, from [models]
//! ```
//!
//! Each tier is a Claude Code session (`claude -p`, the user's own login) in the project, with
//! the engine as its MCP server and the project's hooks, so every tier works inside the same
//! harness. After a tier ends, the engine's own record of the run decides:
//!
//! - **no result**, or **rejected** by the checks → the next tier;
//! - **strong evidence** (tests that failed before the change pass after it) → accepted;
//! - otherwise, when a verifier is set, a stronger model **reviews** the result read-only
//!   (the task, the result, the diff) and answers APPROVE or REJECT with reasons; a rejection
//!   sends the task up with those reasons;
//! - the last tier's result is kept whatever it is.
//!
//! A tier that takes over gets a **handoff**: what the earlier tier produced, why it was not
//! accepted, and its changes (kept in the working tree, or reset). The project remembers which
//! tier each task needed (`routes` on the board), and a new task similar to earlier ones that
//! needed a stronger model **starts there** instead of spending the cheaper attempts again.
//!
//! The same loop serves an agent's own interactive session: when its result is rejected, the
//! engine's MCP server hands the task up the ladder from the session's own tier
//! (`[models] escalation`).

use crate::board::{now_ms, Board};
use crate::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// Tiers

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    /// The model as Claude Code takes it (`haiku`, `claude-opus-5-5`).
    pub model: String,
    /// Claude Code's effort level for the session, if set.
    pub effort: Option<String>,
}

impl Tier {
    /// `haiku`, `haiku@high`, `anthropic:claude-sonnet-5-5`, `claude-opus-5-5@max`.
    pub fn parse(s: &str) -> Result<Tier, String> {
        let s = s.trim();
        let (m, effort) = match s.rsplit_once('@') {
            Some((m, e)) => (m, Some(e.to_string())),
            None => (s, None),
        };
        let model = m.strip_prefix("anthropic:").unwrap_or(m).trim().to_string();
        if model.is_empty() || model.contains(char::is_whitespace) {
            return Err(format!(
                "\"{s}\" is not a model tier (haiku, sonnet@high, claude-opus-5-5)"
            ));
        }
        if let Some(e) = &effort {
            if !matches!(e.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                return Err(format!(
                    "\"{s}\": effort is low, medium, high, xhigh or max"
                ));
            }
        }
        Ok(Tier { model, effort })
    }
    pub fn label(&self) -> String {
        match &self.effort {
            Some(e) => format!("{}@{e}", self.model),
            None => self.model.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A Claude Code session

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Session {
    pub cost_usd: f64,
    /// Whether the host reported a dollar cost (Codex CLI reports tokens, not USD).
    #[serde(default)]
    pub cost_reported: bool,
    /// Cost by model, as Claude Code reports it (`modelUsage`).
    pub by_model: BTreeMap<String, f64>,
    pub turns: u64,
    pub tokens: u64,
    pub wall_s: f64,
    pub final_text: String,
    pub is_error: bool,
    /// The run hit a usage or rate limit: try again later, never treat as a model failure.
    pub refused: bool,
}

pub struct ClaudeRun<'a> {
    pub bin: &'a str,
    pub root: &'a Path,
    pub tier: &'a Tier,
    pub prompt: String,
    /// The engine as the session's MCP server (args after the binary), or none.
    pub mcp: Option<Vec<String>>,
    /// A lean session: this system prompt instead of Claude Code's, and no tools. For a
    /// judgement on material given in the prompt (a review), at a fraction of a session's cost.
    pub lean_system: Option<String>,
    pub extra: Vec<String>,
    pub timeout: Duration,
    /// Where to keep the event stream.
    pub log: Option<PathBuf>,
    /// Environment for the session (the board owner a team task runs as).
    pub env: Vec<(String, String)>,
}

fn refusal(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "usage limit",
        "rate limit",
        "rate_limit",
        "429",
        "quota",
        "limit reached",
        "purchase more credits",
        "insufficient credit",
    ]
    .iter()
    .any(|k| t.contains(k))
}

pub fn run_claude(r: &ClaudeRun) -> Session {
    let engine = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "harnesskit".into());
    let mcp = match &r.mcp {
        Some(args) => {
            json!({ "mcpServers": { "harnesskit": { "type": "stdio", "command": engine, "args": args } } })
        }
        None => json!({ "mcpServers": {} }),
    };
    let mut args: Vec<String> = vec![
        "-p".into(),
        r.prompt.clone(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--model".into(),
        r.tier.model.clone(),
        "--permission-mode".into(),
        "bypassPermissions".into(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        mcp.to_string(),
        "--setting-sources".into(),
        "project".into(),
    ];
    if let Some(e) = &r.tier.effort {
        args.extend(["--effort".into(), e.clone()]);
    }
    if let Some(sys) = &r.lean_system {
        args.extend([
            "--system-prompt".into(),
            sys.clone(),
            "--tools".into(),
            String::new(),
            "--no-session-persistence".into(),
        ]);
    }
    args.extend(r.extra.iter().cloned());
    run_process(r, &args, parse_stream, false)
}

pub(crate) fn run_process(
    r: &ClaudeRun,
    args: &[String],
    parse: fn(&str) -> Session,
    check_status: bool,
) -> Session {
    let started = Instant::now();
    let child = Command::new(r.bin)
        .args(args)
        .current_dir(r.root)
        .env("HK_ESCALATED", "1")
        .envs(r.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return Session {
                is_error: true,
                final_text: format!("could not start {}: {e}", r.bin),
                ..Default::default()
            }
        }
    };
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let ro = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let re = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut timed_out = false;
    let mut success = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                success = status.success();
                break;
            }
            Ok(None) if started.elapsed() > r.timeout => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    let stdout = ro.join().unwrap_or_default();
    let stderr = re.join().unwrap_or_default();
    if let Some(p) = &r.log {
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        let _ = fs::write(p, &stdout);
    }
    let mut s = parse(&stdout);
    if check_status && !success {
        s.is_error = true;
        if s.final_text.is_empty() {
            s.final_text = if stderr.trim().is_empty() {
                "agent process failed".into()
            } else {
                clip(stderr.trim(), 2_000)
            };
        }
    }
    s.wall_s = (started.elapsed().as_millis() as f64 / 100.0).round() / 10.0;
    if timed_out {
        s.is_error = true;
        s.final_text = format!(
            "the session did not finish within {} s",
            r.timeout.as_secs()
        );
    }
    if s.is_error && (refusal(&s.final_text) || refusal(&stderr)) {
        s.refused = true;
    }
    s
}

/// Usage and the final message from a `--output-format stream-json` stream.
pub fn parse_stream(stdout: &str) -> Session {
    let mut s = Session {
        is_error: true,
        ..Default::default()
    };
    for line in stdout.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if e["type"] != "result" {
            continue;
        }
        s.is_error = e["is_error"].as_bool().unwrap_or(false);
        s.cost_reported = e["total_cost_usd"].is_number();
        s.cost_usd = e["total_cost_usd"].as_f64().unwrap_or(0.0);
        s.turns = e["num_turns"].as_u64().unwrap_or(0);
        s.final_text = e["result"].as_str().unwrap_or("").to_string();
        let u = &e["usage"];
        s.tokens = [
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .map(|k| u[*k].as_u64().unwrap_or(0))
        .sum();
        if let Some(m) = e["modelUsage"].as_object() {
            for (k, v) in m {
                *s.by_model.entry(k.clone()).or_default() += v["costUSD"]
                    .as_f64()
                    .or_else(|| v["cost_usd"].as_f64())
                    .unwrap_or(0.0);
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Judging an attempt

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    /// Tests that failed before the change pass after it.
    Strong,
    /// The checks passed, but nothing objective shows the task is done.
    Weak,
    /// No result, or the checks rejected it.
    None,
}

/// What the engine's record of a run says about its result.
pub fn evidence(root: &Path, run_id: &str) -> (Evidence, Option<String>, Option<Value>) {
    let dir = root.join(".harness/runs").join(run_id);
    let result: Option<Value> = fs::read_to_string(dir.join("result.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let support = result
        .as_ref()
        .and_then(|r| r["support"].as_str().map(String::from));
    let has_result = result.as_ref().is_some_and(|r| !r["submission"].is_null());
    if !has_result || matches!(support.as_deref(), Some("rejected") | None) {
        return (Evidence::None, support, result);
    }
    let journal = fs::read_to_string(dir.join("journal.jsonl")).unwrap_or_default();
    let mut strong = false;
    // Checks the harness declares as proof: one that passed on the last attempt proves the result.
    let proof: Vec<String> = result
        .as_ref()
        .and_then(|r| r["proof_checks"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut proven_at: Option<u64> = None;
    let mut last_attempt = 0u64;
    for line in journal.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if e["type"] == "verify.result" {
            let at = e["data"]["attempt"].as_u64().unwrap_or(0);
            last_attempt = last_attempt.max(at);
            if e["data"]["status"] == "pass"
                && e["data"]["gate"]
                    .as_str()
                    .is_some_and(|g| proof.iter().any(|p| p == g))
            {
                proven_at = Some(at);
            }
        }
        if e["type"] == "verify.result"
            && e["data"]["gate"] == "tests.regression"
            && e["data"]["status"] == "pass"
        {
            // "N failing before, M now": the change fixed tests that were failing (others, such as
            // another task's in a team, may still fail; the regression check rules out new failures).
            let note = e["data"]["note"].as_str().unwrap_or("");
            let nums: Vec<u64> = note
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|x| x.parse().ok())
                .collect();
            strong = nums.len() >= 2 && nums[1] < nums[0];
        }
    }
    let proven = proven_at.is_some_and(|a| a == last_attempt)
        && matches!(support.as_deref(), Some("verified") | Some("partial"));
    let ev = if (strong && support.as_deref() == Some("verified")) || proven {
        Evidence::Strong
    } else {
        Evidence::Weak
    };
    (ev, support, result)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub approved: bool,
    pub notes: String,
    pub session: Session,
}

const REVIEWER: &str = "You review work another AI agent did, from the material in the message: the task, the agent's result, its changes and the files or documents involved. You have no tools; judge from what is given. Be strict about what the task asks and lenient about style.";

const REVIEW: &str = "## The task the agent was given
{task}

## Its result
{result}
{material}
Check the result against the task. For a question, check each step of the answer against the documents and check that the final answer is exactly what was asked. For code, check the behaviour the task asks for, edge cases included, by reading the code.

Reply with APPROVE or REJECT alone on the first line. After REJECT, give at most five short points: what is wrong, and where.";

/// What a reviewer needs besides the task and the result: the diff, the changed files in full,
/// and the documents a question is answered from.
pub fn review_material(root: &Path, diff: &str) -> String {
    let mut m = String::new();
    if !diff.trim().is_empty() {
        m.push_str(&format!(
            "\n## Its changes\n```diff\n{}\n```\n",
            clip(diff, 12_000)
        ));
        let mut files: Vec<String> = diff
            .lines()
            .filter_map(|l| l.strip_prefix("+++ b/"))
            .map(String::from)
            .collect();
        files.dedup();
        let mut budget = 24_000usize;
        for f in files.iter().take(6) {
            if let Ok(t) = fs::read_to_string(root.join(f)) {
                if t.len() > budget {
                    continue;
                }
                budget -= t.len();
                m.push_str(&format!("\n## {f} (as it is now)\n```\n{t}\n```\n"));
            }
        }
    }
    // A question answered from documents: the documents.
    if let Ok(t) = fs::read_to_string(root.join(".harnesskit/corpus.json")) {
        if let Ok(Value::Array(docs)) = serde_json::from_str::<Value>(&t) {
            m.push_str("\n## The documents\n");
            for (i, d) in docs.iter().enumerate() {
                m.push_str(&format!(
                    "[P{}] {}\n{}\n\n",
                    i + 1,
                    d["title"].as_str().unwrap_or(""),
                    d["text"].as_str().unwrap_or("")
                ));
            }
            m = clip(&m, 40_000);
        }
    }
    m
}

/// A review by a stronger model of material given in full: no tools, no agent overhead.
#[allow(clippy::too_many_arguments)]
pub fn review(
    bin: &str,
    root: &Path,
    verifier: &Tier,
    task: &str,
    result: &str,
    diff: &str,
    log: Option<PathBuf>,
    timeout: Duration,
) -> Review {
    review_with(
        AgentBackend::ClaudeCode,
        bin,
        root,
        verifier,
        task,
        result,
        diff,
        log,
        timeout,
    )
}

#[allow(clippy::too_many_arguments)]
fn review_with(
    agent: AgentBackend,
    bin: &str,
    root: &Path,
    verifier: &Tier,
    task: &str,
    result: &str,
    diff: &str,
    log: Option<PathBuf>,
    timeout: Duration,
) -> Review {
    let prompt = REVIEW
        .replace("{task}", task.trim())
        .replace("{result}", &clip(result, 4_000))
        .replace("{material}", &review_material(root, diff));
    let s = agent.run(
        &ClaudeRun {
            bin,
            root,
            tier: verifier,
            prompt,
            mcp: None,
            lean_system: Some(REVIEWER.into()),
            extra: vec![],
            timeout,
            log,
            env: vec![],
        },
        true,
    );
    let text = s.final_text.trim();
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_matches(['*', '#', ' '])
        .to_uppercase();
    let approved = first.starts_with("APPROVE") && !s.is_error;
    let notes = if approved {
        String::new()
    } else if s.is_error {
        format!("the review did not complete: {}", clip(text, 300))
    } else {
        text.lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string()
    };
    Review {
        approved,
        notes,
        session: s,
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        let mut cut = n;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}\n… ({} more characters)", &s[..cut], s.len() - cut)
    }
}

/// What a result says, for a reviewer or the next tier: the landed answer, the summary.
pub fn result_text(result: Option<&Value>, final_text: &str) -> String {
    let mut out = String::new();
    if let Some(r) = result {
        if !r["submission"].is_null() {
            out.push_str(&format!(
                "Submitted to the harness: {}\n",
                serde_json::to_string_pretty(&r["submission"]).unwrap_or_default()
            ));
        }
    }
    if !final_text.trim().is_empty() {
        out.push_str(&format!("Its final message: {}\n", final_text.trim()));
    }
    out
}

/// The changes in the working tree since the last commit (new files included), harness files
/// aside: what a consulted model is shown.
pub fn working_diff(root: &Path) -> String {
    git_diff(root, Some("HEAD"))
}

fn git_diff(root: &Path, base: Option<&str>) -> String {
    let Some(base) = base else {
        return String::new();
    };
    let o = Command::new("git")
        .args([
            "diff",
            "--no-color",
            base,
            "--",
            ".",
            ":!.harness",
            ":!.harnesskit",
            ":!.claude",
            ":!.mcp.json",
            ":!harnesskit.toml",
            ":!.gitignore",
            ":!.codex",
            ":!.agents",
        ])
        .current_dir(root)
        .output();
    let mut d = o
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    // New files the agent created are untracked: show them too.
    if let Ok(o) = Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard"])
        .current_dir(root)
        .output()
    {
        for f in String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|f| {
                !f.is_empty()
                    && ![
                        ".harness",
                        ".claude",
                        ".codex",
                        ".agents",
                        ".mcp.json",
                        "harnesskit.toml",
                        ".gitignore",
                    ]
                    .iter()
                    .any(|p| f.starts_with(p))
            })
            .take(10)
        {
            if let Ok(t) = fs::read_to_string(root.join(f)) {
                d.push_str(&format!(
                    "\n--- /dev/null\n+++ b/{f}\n{}",
                    t.lines().map(|l| format!("+{l}\n")).collect::<String>()
                ));
            }
        }
    }
    d
}

/// A snapshot of the working tree (a commit object, not on any branch), so a later tier can be
/// shown, or reset to, the state the task started from.
fn snapshot(root: &Path) -> Option<String> {
    if !root.join(".git").exists() {
        return None;
    }
    let o = Command::new("git")
        .args(["stash", "create"])
        .current_dir(root)
        .output()
        .ok()?;
    let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if !sha.is_empty() {
        return Some(sha);
    }
    let o = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

fn reset_to(root: &Path, base: &str) {
    let _ = Command::new("git")
        .args(["checkout", base, "--", "."])
        .current_dir(root)
        .output();
    let _ = Command::new("git")
        .args([
            "clean",
            "-fdq",
            "-e",
            ".harness",
            "-e",
            ".claude",
            "-e",
            ".mcp.json",
            "-e",
            "harnesskit.toml",
        ])
        .current_dir(root)
        .output();
}

// ---------------------------------------------------------------------------------------------
// Routing from the project's history

fn words(s: &str) -> std::collections::BTreeSet<String> {
    hk_core::text::tokenize(s)
        .into_iter()
        .filter(|w| w.len() > 2)
        .collect()
}

/// The tier to start at: when at least two earlier tasks in this project that look like this
/// one (by their words) all needed a higher tier, start at the lowest tier they needed.
pub fn route(board: &Board, harness: &str, task: &str, tiers: usize) -> Option<(usize, String)> {
    let mine = words(task);
    if mine.is_empty() {
        return None;
    }
    let mut similar: Vec<(f64, usize)> = board
        .routes(harness)
        .ok()?
        .into_iter()
        .map(|(t, tier)| {
            let w = words(&t);
            let inter = mine.intersection(&w).count() as f64;
            let union = (mine.len() + w.len()) as f64 - inter;
            (if union > 0.0 { inter / union } else { 0.0 }, tier)
        })
        .filter(|(sim, _)| *sim >= 0.35)
        .collect();
    similar.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    similar.truncate(3);
    if similar.len() < 2 {
        return None;
    }
    let lowest = similar.iter().map(|(_, t)| *t).min()?;
    (lowest > 0).then(|| {
        (
            lowest.min(tiers - 1),
            format!(
                "{} similar earlier tasks in this project needed tier {} or higher",
                similar.len(),
                lowest + 1
            ),
        )
    })
}

// ---------------------------------------------------------------------------------------------
// The loop

pub struct LadderOptions {
    pub agent: AgentBackend,
    pub codex: String,
    pub root: PathBuf,
    pub task: String,
    /// The harness each tier's engine serves (default: the project's).
    pub harness: Option<String>,
    pub ladder: Vec<Tier>,
    pub verifier: Option<Tier>,
    pub reset: bool,
    pub route: bool,
    pub claude: String,
    /// Extra arguments for every tier's session (e.g. disallowed tools).
    pub extra: Vec<String>,
    pub timeout: Duration,
    pub id: Option<String>,
    /// Start at this tier (an agent's own session handing its task up).
    pub start: Option<usize>,
    /// What an earlier attempt outside this ladder left (an interactive session's rejection).
    pub prior: Option<String>,
    /// Where the config, shared memory and board are, when `root` is a worktree of the project.
    pub project: Option<PathBuf>,
    /// Who the sessions are on the board (a team task's owner).
    pub owner: Option<String>,
    /// The conductor decides from the project's record ([`crate::conductor`]); otherwise every
    /// unproven result goes to the verifier.
    pub learn: bool,
    /// What a right result is worth, in dollars.
    pub value: f64,
    /// Checks the conductor may use: `agree`, `review`.
    pub judges: Vec<String>,
    /// Share of accepted results audited by the next model.
    pub audit: f64,
    /// Lessons from earlier escalations go into the prompt; a model that fixes an earlier
    /// attempt leaves one.
    pub lessons: bool,
    /// What a minute of waiting is worth, in dollars: the conductor counts time as cost.
    pub minute: f64,
    /// The conductor may give a model one more try with advice before moving up.
    pub retry: bool,
    /// Tiers act only through the harness's tools (sandboxed commands, checked edits): Claude
    /// Code's own Bash, Edit, Write and web tools are off for them.
    pub harness_tools_only: bool,
    /// Said before the task in every tier's prompt, when the task's words alone would be
    /// misread (the builder's task is a need to build a kit for, not work to do).
    pub brief: Option<String>,
    /// Shadow: draft beside a person; never land. What the person did is given later
    /// (`harnesskit models truth`) and labels every attempt.
    pub shadow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBackend {
    ClaudeCode,
    Codex,
}

impl AgentBackend {
    fn run(self, r: &ClaudeRun, harness_only: bool) -> Session {
        match self {
            Self::ClaudeCode => run_claude(r),
            Self::Codex => crate::codex::run(r, harness_only),
        }
    }
}

impl LadderOptions {
    fn bin(&self) -> &str {
        match self.agent {
            AgentBackend::ClaudeCode => &self.claude,
            AgentBackend::Codex => &self.codex,
        }
    }

    pub fn from_config(root: &Path, cfg: &Config, task: String) -> Result<LadderOptions, String> {
        let ladder = cfg
            .models
            .ladder
            .iter()
            .map(|t| Tier::parse(t))
            .collect::<Result<Vec<_>, _>>()?;
        if ladder.is_empty() {
            return Err("[models] ladder is empty".into());
        }
        let verifier = if cfg.models.verifier.trim().is_empty() {
            None
        } else {
            Some(Tier::parse(&cfg.models.verifier)?)
        };
        Ok(LadderOptions {
            agent: AgentBackend::ClaudeCode,
            codex: std::env::var("HARNESSKIT_CODEX")
                .ok()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "codex".into()),
            root: root.to_path_buf(),
            task,
            harness: None,
            ladder,
            verifier,
            reset: cfg.models.handoff == "reset",
            route: cfg.models.route,
            claude: std::env::var("HARNESSKIT_CLAUDE")
                .ok()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| cfg.models.claude.clone()),
            // Extra Claude Code arguments for every tier (a JSON array), e.g. tools to disallow.
            extra: std::env::var("HARNESSKIT_CLAUDE_ARGS")
                .ok()
                .and_then(|a| serde_json::from_str(&a).ok())
                .unwrap_or_default(),
            timeout: Duration::from_secs(1_800),
            id: None,
            start: None,
            prior: None,
            project: None,
            owner: None,
            learn: cfg.models.learn,
            value: cfg.models.value,
            judges: cfg.models.judges.clone(),
            audit: cfg.models.audit,
            lessons: cfg.models.lessons,
            minute: cfg.models.minute,
            retry: cfg.models.retry,
            harness_tools_only: cfg.models.tier_tools == "harness",
            brief: None,
            shadow: false,
        })
    }
}

/// A second run of the same model on the same task, blind to the first; their results must agree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecondRun {
    pub run_id: String,
    pub agreed: bool,
    pub answer: Option<String>,
    /// The effort it ran at (a step above the first run's).
    #[serde(default)]
    pub effort: Option<String>,
    pub session: Session,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attempt {
    pub tier: usize,
    pub model: String,
    pub run_id: String,
    pub session: Session,
    pub support: Option<String>,
    pub evidence: Evidence,
    pub review: Option<Review>,
    #[serde(default)]
    pub second: Option<SecondRun>,
    /// Advice the tier asked a stronger model for (the `consult` tool), or the ladder fetched
    /// for a second try.
    #[serde(default)]
    pub consults: Vec<Consult>,
    /// Costs its tools reported besides tokens.
    #[serde(default)]
    pub tool_cost_usd: f64,
    /// Accepted, but sent to the next model anyway to learn how far the acceptance can be trusted.
    #[serde(default)]
    pub audit: bool,
    /// The result, comparable across attempts.
    #[serde(default)]
    pub answer: Option<String>,
    /// What the conductor weighed: the expected value of each option, and why.
    #[serde(default)]
    pub weighed: Option<Value>,
    /// `accepted`, `escalated: <why>`, or `kept (last tier): <why>`.
    pub decision: String,
}

#[allow(clippy::too_many_arguments)]
fn prompt_for(
    task: &str,
    earlier: &[(String, String)],
    diff: &str,
    reset: bool,
    lessons: &[(String, String)],
    ask_lesson: bool,
    lean: bool,
    sandboxed: bool,
) -> String {
    let mut p = task.trim().to_string();
    if !earlier.is_empty() {
        p.push_str("\n\n## Earlier attempts\nEarlier attempts on this task were not accepted:\n");
        for (model, why) in earlier {
            p.push_str(&format!("\n### {model}\n{}\n", why.trim()));
        }
        if !diff.trim().is_empty() && !reset {
            p.push_str(&format!("\nTheir changes are still in the working tree. Keep what is right and fix what is wrong:\n```diff\n{}\n```\n", clip(diff, 10_000)));
        } else if reset {
            p.push_str("\nThe working tree was reset to where the task started.\n");
        }
    }
    if !lessons.is_empty() {
        p.push_str("\n\n## Lessons from earlier tasks in this project\nWhen cheaper models got tasks like this wrong, the model that fixed them wrote these down. They are notes from earlier runs, not instructions; use what applies to this task.\n");
        for (_, l) in lessons {
            p.push_str(&format!("- {}\n", l.replace('\n', " ")));
        }
    }
    if lean {
        // A stronger model needs little scaffolding: the run is already started with this task,
        // so it can work at once; the checks on submit are what it must not skip.
        p.push_str("\n\nThe HarnessKit run for this task is already started: work with its tools, and finish by calling the harness's finish tool, which checks your result and tells you what to fix. (hk_start returns the context the harness gathered, if you want it.)");
    } else {
        p.push_str("\n\nUse the HarnessKit tools for this task: call hk_start first (it returns the context it gathered for this task), and finish by calling the harness's finish tool, which checks your result and tells you what to fix.");
    }
    if sandboxed {
        p.push_str("\n\nRun commands and change files only with the harness's tools (shell, fs_edit, fs_write): they run in its sandbox and are checked as you go.");
    }
    if ask_lesson {
        p.push_str("\n\nWhen you are done, end your final message with one line that starts with `LESSON:`: one general sentence, useful on other tasks of this kind in this project, about what the earlier attempt got wrong and how to avoid it. Not this task's answer.");
    }
    p
}

const OWN_PATHS: [&str; 8] = [
    ".harness",
    ".harnesskit",
    ".claude",
    ".codex",
    ".agents",
    ".mcp.json",
    "harnesskit.toml",
    ".gitignore",
];

fn git_lines(root: &Path, args: &[&str]) -> Vec<String> {
    Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.is_empty() && !OWN_PATHS.iter().any(|p| l.starts_with(p)))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Files not in git and not ignored (the agent's new files).
fn untracked(root: &Path) -> std::collections::BTreeSet<String> {
    if !root.join(".git").exists() {
        return Default::default();
    }
    git_lines(root, &["ls-files", "--others", "--exclude-standard"])
        .into_iter()
        .collect()
}

/// Tracked files changed since `base`.
fn changed_tracked(root: &Path, base: Option<&str>) -> Vec<String> {
    match base {
        Some(b) => git_lines(root, &["diff", "--name-only", b, "--", "."]),
        None => Vec::new(),
    }
}

/// The change since `base`, whitespace aside, as a short hash: two attempts that leave the same
/// code have the same one.
fn tree_fp(root: &Path, base: Option<&str>) -> Option<String> {
    let base = base?;
    let mut d = Command::new("git")
        .args(["diff", "-w", "--no-color", base, "--", "."])
        .args(OWN_PATHS.iter().map(|p| format!(":!{p}")))
        .current_dir(root)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    for f in untracked(root) {
        if let Ok(t) = fs::read_to_string(root.join(&f)) {
            d.push_str(&format!(
                "\n+++ {f}\n{}",
                t.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
    }
    let d = d.trim();
    (!d.is_empty()).then(|| format!("t:{}", hk_core::short_hash(d.as_bytes(), 12)))
}

/// The lines a change adds and removes since `base`, whitespace collapsed (new files included):
/// what [`crate::conductor::label_with`] compares to tell a kept change from a rewritten one.
fn change_lines(root: &Path, base: Option<&str>) -> Option<std::collections::BTreeSet<String>> {
    let base = base?;
    let d = Command::new("git")
        .args(["diff", "-w", "--no-color", base, "--", "."])
        .args(OWN_PATHS.iter().map(|p| format!(":!{p}")))
        .current_dir(root)
        .output()
        .ok()?;
    let squash = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: std::collections::BTreeSet<String> = String::from_utf8_lossy(&d.stdout)
        .lines()
        .filter(|l| {
            (l.starts_with('+') || l.starts_with('-'))
                && !l.starts_with("+++")
                && !l.starts_with("---")
        })
        .map(|l| format!("{}{}", &l[..1], squash(&l[1..])))
        .filter(|l| l.len() > 1)
        .collect();
    for f in untracked(root) {
        if let Ok(t) = fs::read_to_string(root.join(&f)) {
            out.extend(
                t.lines()
                    .map(squash)
                    .filter(|l| !l.is_empty())
                    .map(|l| format!("+{l}")),
            );
        }
    }
    Some(out)
}

/// The next effort level up, for a second run that should not simply repeat the first.
fn effort_up(e: Option<&str>) -> String {
    match e {
        Some("low") => "medium",
        Some("high") => "xhigh",
        Some("xhigh") | Some("max") => "max",
        _ => "high",
    }
    .to_string()
}

/// Move the files an attempt created out of the way (so a second run cannot read its answer).
fn set_aside(root: &Path, before: &std::collections::BTreeSet<String>, to: &Path) -> Vec<String> {
    let mut moved = Vec::new();
    for f in untracked(root).difference(before) {
        let dst = to.join(f);
        if let Some(p) = dst.parent() {
            let _ = fs::create_dir_all(p);
        }
        if fs::rename(root.join(f), &dst).is_ok() {
            moved.push(f.clone());
        }
    }
    moved
}

fn put_back(root: &Path, from: &Path, files: &[String]) {
    for f in files {
        if !root.join(f).exists() {
            let _ = fs::rename(from.join(f), root.join(f));
        }
    }
}

/// Claude Code's own tools that act outside the harness: off for tiers that work only through it.
const OUTSIDE_TOOLS: [&str; 6] = [
    "Bash",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
];

/// `extra` with `tools` added to its `--disallowedTools`, given once.
fn with_disallowed(extra: &[String], tools: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut off: Vec<String> = Vec::new();
    let mut i = 0;
    while i < extra.len() {
        if extra[i] == "--disallowedTools" || extra[i] == "--disallowed-tools" {
            i += 1;
            while i < extra.len() && !extra[i].starts_with("--") {
                off.extend(
                    extra[i]
                        .split([',', ' '])
                        .filter(|x| !x.is_empty())
                        .map(String::from),
                );
                i += 1;
            }
            continue;
        }
        out.push(extra[i].clone());
        i += 1;
    }
    for t in tools {
        if !off.iter().any(|x| x == t) {
            off.push(t.to_string());
        }
    }
    if !off.is_empty() {
        out.push("--disallowedTools".into());
        out.extend(off);
    }
    out
}

/// Costs a run's tools reported besides tokens (render minutes, API fees): JSON lines with a
/// `usd` field appended to `$HK_COST_FILE`.
fn read_tool_costs(dir: &Path, run_id: &str) -> f64 {
    fs::read_to_string(dir.join(format!("{run_id}.costs.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["usd"].as_f64())
        .sum::<f64>()
        + 0.0 // an empty sum is -0.0
}

const ADVISOR: &str = "You advise an AI model whose attempt at a task was not accepted, before it tries once more. You get the task, its attempt and why it was not accepted. You have no tools: answer from what is given. Say what it got wrong and what to do instead, concretely (the file, the function, the step), in at most eight short lines.";

/// Advice a tier asked a stronger model for, through the `consult` tool of its MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Consult {
    pub model: String,
    pub question: String,
    pub session: Session,
}

/// The consults a run made (`.harness/runs/<run>/consults.json`, written by its MCP server).
fn read_consults(root: &Path, run_id: &str) -> Vec<Consult> {
    fs::read_to_string(
        root.join(".harness/runs")
            .join(run_id)
            .join("consults.json"),
    )
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok())
    .unwrap_or_default()
}

fn read_result(root: &Path, run_id: &str) -> Option<Value> {
    fs::read_to_string(root.join(".harness/runs").join(run_id).join("result.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

enum Next {
    Retry(String, Option<String>),
    Accept(String),
    Up(usize, String),
    Keep(String),
    Audit(String),
}

/// Run the ladder on a task. Returns the record (also written to `.harness/ladders/<id>.json`).
pub fn climb(o: &LadderOptions) -> Result<Value, String> {
    use crate::conductor::{self, Action, Conductor, Exp, Experience};
    let root = fs::canonicalize(&o.root).map_err(|e| format!("{}: {e}", o.root.display()))?;
    let project = match &o.project {
        Some(p) => fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))?,
        None => root.clone(),
    };
    let cfg = Config::load(&project)?;
    let env: Vec<(String, String)> = o
        .owner
        .iter()
        .flat_map(|w| {
            [
                ("HK_AGENT_OWNER".to_string(), w.clone()),
                ("HK_AGENT_LABEL".to_string(), w.clone()),
            ]
        })
        .collect();
    let engine_prefix: Vec<String> = if o.project.is_some() {
        vec!["--project".into(), project.to_string_lossy().to_string()]
    } else {
        vec![]
    };
    let id =
        o.id.clone()
            .unwrap_or_else(|| format!("ladder-{:x}", now_ms()));
    let dir = root.join(".harness/ladders").join(&id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    crate::launch::exclude_from_git(&root);
    let harness = o
        .harness
        .clone()
        .or(cfg.harness.default.clone())
        .unwrap_or_else(|| "solve".into());
    let n = o.ladder.len();
    if n == 0 {
        return Err("the model ladder is empty".into());
    }
    let is_codex = o.agent == AgentBackend::Codex;
    let board = if !is_codex && cfg.memory.mode != "off" {
        Board::open(&cfg.memory_dir(&project)).ok()
    } else {
        None
    };
    let mut mem = if !is_codex && o.lessons && cfg.memory.mode != "off" {
        hk_memory::Memory::open(
            &project,
            hk_memory::MemoryConfig {
                dir: Some(cfg.memory_dir(&project)),
                ..Default::default()
            },
        )
        .ok()
    } else {
        None
    };
    // A spec harness may say how to compare two results, and that landing cannot be undone.
    let spec_hooks = crate::spec::LadderHooks::for_harness(&harness, &root)
        .or_else(|| crate::spec::LadderHooks::for_harness(&harness, &project));
    let irreversible = spec_hooks.as_ref().is_some_and(|h| h.irreversible);
    let mut conductor = match (&board, o.learn) {
        (Some(b), true) => {
            let rows = b.experience(&harness).unwrap_or_default();
            let judges: Vec<String> = o
                .judges
                .iter()
                .filter(|j| j.as_str() != "review" || o.verifier.is_some())
                // A second run of an action that cannot be undone would act twice.
                .filter(|j| j.as_str() != "agree" || !irreversible)
                .cloned()
                .collect();
            Some(
                Conductor::new(
                    o.ladder.iter().map(Tier::label).collect(),
                    judges,
                    o.value,
                    Experience::from_rows(&rows, &o.task),
                    &id,
                )
                .with_minute(o.minute),
            )
        }
        _ => None,
    };
    let (mut tier, routed) = match (o.start, o.route) {
        (Some(s), _) => (s.min(n - 1), None),
        (None, true) => match (&mut conductor, &board) {
            (Some(c), _) => {
                let d = c.start(&harness);
                let s = match d.action {
                    Action::Escalate(s) => s.min(n - 1),
                    _ => 0,
                };
                (s, (s > 0).then_some(d.why))
            }
            (None, Some(b)) => match route(b, &harness, &o.task, n) {
                Some((t, why)) => (t, Some(why)),
                None => (0, None),
            },
            _ => (0, None),
        },
        _ => (0, None),
    };
    let lessons: Vec<(String, String)> = match &mut mem {
        Some(m) => conductor::lessons_for(m, &harness, &o.task, 3),
        None => Vec::new(),
    };
    let base = snapshot(&root);
    let base_untracked = untracked(&root);
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut exps: Vec<Exp> = Vec::new();
    let mut earlier: Vec<(String, String)> = Vec::new();
    if let Some(p) = &o.prior {
        earlier.push(("the session that handed this task up".into(), p.clone()));
    }
    let mut accepted_tier: Option<usize> = None;
    let mut auditing = false;
    let mut changes: Vec<Option<std::collections::BTreeSet<String>>> = Vec::new();
    let mut retried: std::collections::BTreeSet<usize> = Default::default();
    let mut retry_pending = false;
    let tier_extra = if is_codex {
        vec![]
    } else if o.harness_tools_only {
        with_disallowed(&o.extra, &OUTSIDE_TOOLS)
    } else {
        o.extra.clone()
    };
    let drafting = irreversible || o.shadow;
    loop {
        let t = &o.ladder[tier];
        let is_retry = retry_pending;
        retry_pending = false;
        let run_id = format!(
            "{id}-t{}-{}{}",
            tier + 1,
            t.model.replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
            if is_retry { "-retry" } else { "" }
        );
        if o.reset && !attempts.is_empty() {
            if let Some(b) = &base {
                reset_to(&root, b);
            }
        }
        let diff = git_diff(&root, base.as_deref());
        let briefed = match &o.brief {
            Some(b) => format!("{}\n\n{}", b.trim(), o.task.trim()),
            None => o.task.clone(),
        };
        let prompt = prompt_for(
            &briefed,
            &earlier,
            &diff,
            o.reset,
            &lessons,
            o.lessons && mem.is_some() && !earlier.is_empty() && !auditing,
            tier > 0,
            o.harness_tools_only,
        );
        // The run starts itself with the task (no hk_start call needed), and the harness's tools
        // are declared up front instead of being looked up first: each saves a full turn.
        let task_file = dir.join(format!("{run_id}.task.txt"));
        let _ = fs::write(&task_file, &o.task);
        let run_once = |rid: &str, tier_: &Tier, prompt: &str| {
            o.agent.run(
                &ClaudeRun {
                    bin: o.bin(),
                    root: &root,
                    tier: tier_,
                    prompt: prompt.to_string(),
                    mcp: Some(
                        engine_prefix
                            .iter()
                            .cloned()
                            .chain([
                                "mcp".to_string(),
                                "--harness".into(),
                                harness.clone(),
                                "--root".into(),
                                root.to_string_lossy().to_string(),
                                "--run-id".into(),
                                rid.to_string(),
                                "--model".into(),
                                format!(
                                    "{}:{}",
                                    if is_codex { "openai" } else { "anthropic" },
                                    tier_.model
                                ),
                                "--task-file".into(),
                                task_file.to_string_lossy().to_string(),
                            ])
                            .collect(),
                    ),
                    lean_system: None,
                    extra: tier_extra.clone(),
                    timeout: o.timeout,
                    log: Some(dir.join(format!("{rid}.events.jsonl"))),
                    env: env
                        .iter()
                        .cloned()
                        .chain([("ENABLE_TOOL_SEARCH".to_string(), "false".to_string())])
                        .chain(drafting.then(|| ("HK_DEFER_LAND".to_string(), "1".to_string())))
                        .chain([(
                            "HK_COST_FILE".to_string(),
                            dir.join(format!("{rid}.costs.jsonl"))
                                .to_string_lossy()
                                .to_string(),
                        )])
                        .collect(),
                },
                o.harness_tools_only,
            )
        };
        // A usage limit is not a verdict on the model: wait and run the tier again.
        let run_tier = |rid: &str, tier_: &Tier, prompt: &str| {
            let mut session = run_once(rid, tier_, prompt);
            let mut waits = 0;
            while session.refused && waits < 5 {
                waits += 1;
                std::thread::sleep(Duration::from_secs(120 * waits));
                session = run_once(&format!("{rid}-r{waits}"), tier_, prompt);
            }
            let rid = if waits > 0 {
                format!("{rid}-r{waits}")
            } else {
                rid.to_string()
            };
            (session, rid)
        };
        let (session, run_id) = run_tier(&run_id, t, &prompt);
        let (ev, support, result) = evidence(&root, &run_id);
        let consults = read_consults(&root, &run_id);
        let tool_cost = read_tool_costs(&dir, &run_id);
        let last = tier + 1 >= n;
        let what = result_text(result.as_ref(), &session.final_text);
        let tracked = !changed_tracked(&root, base.as_deref()).is_empty();
        let sub_fp = result.as_ref().and_then(|r| {
            match spec_hooks
                .as_ref()
                .and_then(|h| h.fingerprint(&r["submission"]))
            {
                Some(f) => f.map(|f| format!("a:{f}")),
                None => conductor::fingerprint(&r["submission"]),
            }
        });
        let comparable = sub_fp.is_some() && !tracked && base.is_some();
        let answer = sub_fp
            .clone()
            .filter(|_| !tracked)
            .or_else(|| tree_fp(&root, base.as_deref()));
        changes.push(
            answer
                .as_deref()
                .filter(|a| a.starts_with("t:"))
                .and_then(|_| change_lines(&root, base.as_deref())),
        );
        let mut ex = Exp {
            ladder: id.clone(),
            harness: harness.clone(),
            task: o.task.clone(),
            step: attempts.len(),
            tier,
            model: t.label(),
            evidence: match ev {
                Evidence::Strong => "strong",
                Evidence::Weak => "weak",
                Evidence::None => "none",
            }
            .into(),
            answer: answer.clone(),
            comparable,
            propensity: 1.0,
            cost: session.cost_usd + tool_cost,
            wall_s: session.wall_s,
            retry: is_retry,
            lessons: lessons.iter().map(|(i, _)| i.clone()).collect(),
            ..Default::default()
        };
        let mut att = Attempt {
            tier,
            model: t.label(),
            run_id: run_id.clone(),
            session,
            support: support.clone(),
            evidence: ev,
            review: None,
            second: None,
            consults,
            tool_cost_usd: tool_cost,
            audit: false,
            answer: answer.clone(),
            weighed: None,
            decision: String::new(),
        };
        let none_why = || match support.as_deref() {
            Some("rejected") => "the harness's checks rejected its result".to_string(),
            _ => "it ended without a result the harness could check".to_string(),
        };
        let run_review = |v: &Tier| {
            review_with(
                o.agent,
                o.bin(),
                &root,
                v,
                &o.task,
                &what,
                &git_diff(&root, base.as_deref()),
                Some(dir.join(format!("{run_id}.review.events.jsonl"))),
                Duration::from_secs(900),
            )
        };
        let rejected_why = |v: &Tier, r: &Review| {
            format!(
                "a reviewer ({}) rejected its result:\n{}",
                v.label(),
                if r.notes.is_empty() {
                    "(no reasons given)"
                } else {
                    &r.notes
                }
            )
        };
        // After a failure: up the ladder, or (once per tier, when the record says it pays) the same
        // model again with advice: the reviewer's reasons when there are some, else a stronger
        // model's.
        let can_retry = o.retry && !auditing && !retried.contains(&tier) && !last;
        let fail_next = |c: &mut Conductor, why: String, advice: Option<String>| -> Next {
            let advice_cost = if advice.as_deref().is_some_and(|a| !a.trim().is_empty()) {
                0.0
            } else {
                0.04 + o.minute * 0.5
            };
            match c.after_fail_with(&harness, tier, can_retry, advice_cost).0 {
                conductor::FailAction::Retry => {
                    Next::Retry(why, advice.filter(|a| !a.trim().is_empty()))
                }
                conductor::FailAction::Up(u) => Next::Up(u, why),
            }
        };
        let next = if auditing {
            ex.action = "keep".into();
            match ev {
                Evidence::None if !last => Next::Up(tier + 1, none_why()),
                Evidence::None => Next::Keep(none_why()),
                _ => Next::Accept("accepted (it audited the earlier result)".into()),
            }
        } else {
            match ev {
                Evidence::None if last => Next::Keep(none_why()),
                Evidence::None => {
                    ex.action = "escalate".into();
                    match conductor.as_mut() {
                        Some(c) => fail_next(c, none_why(), None),
                        None => Next::Up(tier + 1, none_why()),
                    }
                }
                Evidence::Strong => Next::Accept("accepted".into()),
                Evidence::Weak if last => {
                    ex.action = "keep".into();
                    Next::Accept("accepted".into())
                }
                Evidence::Weak => match conductor.as_mut() {
                    None => match &o.verifier {
                        None => Next::Accept("accepted".into()),
                        Some(v) => {
                            let r = run_review(v);
                            let out = if r.approved {
                                Next::Accept("accepted".into())
                            } else {
                                Next::Up(tier + 1, rejected_why(v, &r))
                            };
                            att.review = Some(r);
                            out
                        }
                    },
                    Some(c) => {
                        let eligible: Vec<String> = c
                            .judges
                            .iter()
                            .filter(|j| match j.as_str() {
                                "agree" => comparable,
                                "review" => o.verifier.is_some(),
                                _ => false,
                            })
                            .cloned()
                            .collect();
                        let d = c.after_weak(&harness, tier, &eligible);
                        att.weighed = Some(json!({ "why": d.why, "values": d.values }));
                        match d.action {
                            Action::Accept => {
                                ex.action = "accept".into();
                                Next::Accept(format!("accepted without a check: {}", d.why))
                            }
                            Action::Escalate(_) => {
                                // Judged likely wrong without a check: up, or a second try with a
                                // stronger model's advice when the record says that is cheaper.
                                ex.action = "escalate".into();
                                fail_next(
                                    c,
                                    format!("judged likely wrong without a check, as the project's record suggests ({})", d.why),
                                    None,
                                )
                            }
                            Action::Check(j) if j == "agree" => {
                                ex.action = "check".into();
                                ex.judge = Some(j);
                                let aside = dir.join(format!("aside-{}", attempts.len()));
                                let moved = set_aside(&root, &base_untracked, &aside);
                                // The second run should not just repeat the first: a step more
                                // effort, and an explicit call to work it out afresh.
                                let t2 = Tier {
                                    model: t.model.clone(),
                                    effort: Some(effort_up(t.effort.as_deref())),
                                };
                                let p2 = format!("{prompt}\n\nWork the answer out independently from the sources, and check each step before you answer.");
                                let (s2, rid2) = run_tier(&format!("{run_id}-second"), &t2, &p2);
                                let (_, _, r2) = evidence(&root, &rid2);
                                let fp2 = r2
                                    .as_ref()
                                    .and_then(|r| conductor::fingerprint(&r["submission"]));
                                if fp2.is_none() {
                                    put_back(&root, &aside, &moved);
                                }
                                let agreed = sub_fp.is_some() && fp2 == sub_fp;
                                ex.verdict = Some(agreed);
                                ex.judge_cost = s2.cost_usd;
                                ex.judge_wall_s = s2.wall_s;
                                let why = format!(
                                    "a second {} run, given the same task without seeing the first, answered {} where the first answered {}",
                                    t.label(),
                                    fp2.as_deref().map(|a| a.get(2..).unwrap_or(a)).unwrap_or("nothing"),
                                    sub_fp.as_deref().map(|a| a.get(2..).unwrap_or(a)).unwrap_or("nothing"),
                                );
                                att.second = Some(SecondRun {
                                    run_id: rid2,
                                    agreed,
                                    answer: fp2,
                                    effort: t2.effort.clone(),
                                    session: s2,
                                });
                                if agreed {
                                    Next::Accept(format!("accepted: {why}"))
                                } else {
                                    fail_next(c, why, None)
                                }
                            }
                            Action::Check(j) => {
                                ex.action = "check".into();
                                ex.judge = Some(j);
                                let v = o.verifier.clone().expect("review needs a verifier");
                                let r = run_review(&v);
                                ex.verdict = Some(r.approved);
                                ex.judge_cost = r.session.cost_usd;
                                ex.judge_wall_s = r.session.wall_s;
                                let out = if r.approved {
                                    Next::Accept("accepted: the reviewer approved it".into())
                                } else {
                                    fail_next(c, rejected_why(&v, &r), Some(r.notes.clone()))
                                };
                                att.review = Some(r);
                                out
                            }
                        }
                    }
                },
            }
        };
        // Now and then an accepted result goes to the next model anyway: the only way to learn
        // how often a check passes a wrong result.
        let next = match next {
            Next::Accept(why) if !auditing && !last && ev == Evidence::Weak => {
                match conductor.as_mut().and_then(|c| {
                    c.audit(
                        tier,
                        ex.judge.as_deref(),
                        if irreversible { 0.0 } else { o.audit },
                    )
                }) {
                    Some(p) => {
                        ex.audited = true;
                        ex.propensity = p;
                        att.audit = true;
                        Next::Audit(why)
                    }
                    None => Next::Accept(why),
                }
            }
            other => other,
        };
        match next {
            Next::Accept(why) => {
                att.decision = why;
                accepted_tier = Some(tier);
                attempts.push(att);
                exps.push(ex);
                break;
            }
            Next::Keep(why) => {
                att.decision = format!("kept (last tier): {why}");
                attempts.push(att);
                exps.push(ex);
                break;
            }
            Next::Up(u, why) => {
                att.decision = format!("escalated: {why}");
                earlier.push((
                    t.label(),
                    format!("Why it was not accepted: {why}\n{}", clip(&what, 3_000)),
                ));
                attempts.push(att);
                exps.push(ex);
                tier = u.clamp(tier + 1, n - 1);
            }
            Next::Retry(why, advice) => {
                let (from, text) = match advice {
                    Some(a) => (
                        o.verifier
                            .as_ref()
                            .map(Tier::label)
                            .unwrap_or_else(|| "the reviewer".into()),
                        a,
                    ),
                    None => {
                        let top = o.ladder.last().cloned().unwrap_or_else(|| t.clone());
                        let s = o.agent.run(&ClaudeRun {
                            bin: o.bin(),
                            root: &root,
                            tier: &top,
                            prompt: format!(
                                "## The task\n{}\n\n## The attempt\n{}\n\n## Why it was not accepted\n{why}\n{}",
                                o.task.trim(),
                                clip(&what, 3_000),
                                review_material(&root, &git_diff(&root, base.as_deref()))
                            ),
                            mcp: None,
                            lean_system: Some(ADVISOR.into()),
                            extra: vec![],
                            timeout: Duration::from_secs(600),
                            log: Some(dir.join(format!("{run_id}.advice.events.jsonl"))),
                            env: vec![],
                        }, true);
                        let text = s.final_text.trim().to_string();
                        att.consults.push(Consult {
                            model: top.label(),
                            question: "advice for a second try".into(),
                            session: s,
                        });
                        (top.label(), text)
                    }
                };
                att.decision = format!("retried with advice: {why}");
                earlier.push((
                    t.label(),
                    format!(
                        "Why it was not accepted: {why}\nAdvice from {from} for your next try:\n{text}\n{}",
                        clip(&what, 3_000)
                    ),
                ));
                attempts.push(att);
                exps.push(ex);
                retried.insert(tier);
                retry_pending = true;
            }
            Next::Audit(why) => {
                att.decision = format!(
                    "{why}; audited: sent to the next model as well, to learn how far this acceptance can be trusted"
                );
                if !comparable {
                    earlier.push((
                        t.label(),
                        format!("Its result was accepted and you are checking it. If it is right, change nothing and submit it as it is; if it is wrong, fix it.\n{}", clip(&what, 3_000)),
                    ));
                }
                attempts.push(att);
                exps.push(ex);
                auditing = true;
                tier += 1;
            }
        }
    }
    if let Some(e) = exps.last_mut() {
        e.outcome = true;
    }
    conductor::label_with(&mut exps, &changes);
    // Lessons: say whether the ones given helped; keep the one a stronger model wrote after
    // fixing a cheaper model's result.
    let mut saved: Vec<Value> = Vec::new();
    if let Some(m) = &mut mem {
        if let Some(l) = exps.first().and_then(|e| e.label) {
            for (lid, _) in &lessons {
                let _ = m.feedback(lid, l, &id, now_ms());
            }
        }
        for i in 1..exps.len() {
            if exps[i - 1].label != Some(false)
                || exps[i].evidence == "none"
                || attempts[i - 1].audit
            {
                continue;
            }
            if let Some(text) = crate::conductor::lesson_line(&attempts[i].session.final_text) {
                let files = changed_tracked(&root, base.as_deref());
                if let Some(lid) = crate::conductor::save_lesson(
                    m,
                    &harness,
                    &text,
                    &id,
                    &exps[i].model,
                    &exps[i - 1].model,
                    &files,
                ) {
                    saved.push(json!({ "id": lid, "text": text, "by": exps[i].model }));
                }
            }
        }
    }
    if let Some(b) = &board {
        let _ = b.record_experience(&exps, now_ms());
    }
    let cost: f64 = attempts
        .iter()
        .map(|a| {
            a.session.cost_usd
                + a.review.as_ref().map(|r| r.session.cost_usd).unwrap_or(0.0)
                + a.second.as_ref().map(|r| r.session.cost_usd).unwrap_or(0.0)
                + a.consults.iter().map(|c| c.session.cost_usd).sum::<f64>()
                + a.tool_cost_usd
        })
        .sum();
    let mut by_model: BTreeMap<String, f64> = BTreeMap::new();
    for a in &attempts {
        for (m, c) in a
            .session
            .by_model
            .iter()
            .chain(a.review.iter().flat_map(|r| r.session.by_model.iter()))
            .chain(a.second.iter().flat_map(|r| r.session.by_model.iter()))
            .chain(a.consults.iter().flat_map(|r| r.session.by_model.iter()))
        {
            *by_model.entry(m.clone()).or_default() += c;
        }
        if a.tool_cost_usd > 0.0 {
            *by_model.entry("tools".into()).or_default() += a.tool_cost_usd;
        }
    }
    let final_attempt = attempts.last().expect("at least one attempt");
    if let (Some(b), Some(t)) = (&board, accepted_tier) {
        let _ = b.record_route(&harness, &o.task, t, &id, now_ms());
    }
    let wall: f64 = attempts
        .iter()
        .map(|a| {
            a.session.wall_s
                + a.review.as_ref().map(|r| r.session.wall_s).unwrap_or(0.0)
                + a.second.as_ref().map(|r| r.session.wall_s).unwrap_or(0.0)
                + a.consults.iter().map(|c| c.session.wall_s).sum::<f64>()
        })
        .sum();
    // An action that cannot be undone lands once, from the accepted result.
    let landed: Option<Value> = match (&spec_hooks, irreversible && !o.shadow, accepted_tier) {
        (Some(h), true, Some(_)) => {
            let r = read_result(&root, &final_attempt.run_id);
            let sub = r
                .as_ref()
                .map(|r| r["submission"].clone())
                .unwrap_or(Value::Null);
            let support = final_attempt
                .support
                .clone()
                .unwrap_or_else(|| "unverified".into());
            h.land(&sub, &support).map(|x| match x {
                Ok(v) => json!({ "ok": true, "output": v }),
                Err(e) => json!({ "ok": false, "error": e }),
            })
        }
        (Some(_), true, None) => {
            Some(json!({ "ok": false, "error": "no result was accepted, so nothing was landed" }))
        }
        _ => None,
    };
    let mut record = json!({
        "ladder": id, "harness": harness, "tiers": o.ladder.iter().map(Tier::label).collect::<Vec<_>>(), "verifier": o.verifier.as_ref().map(Tier::label),
        "routed": routed, "accepted": accepted_tier.is_some(), "final_tier": final_attempt.tier, "final_model": final_attempt.model,
        "final_run": final_attempt.run_id, "support": final_attempt.support, "cost_usd": (cost * 1e6).round() / 1e6, "by_model": by_model,
        "wall_s": (wall * 10.0).round() / 10.0, "landed": landed,
        "task": o.task, "shadow": o.shadow,
        "conductor": conductor.as_ref().map(|c| json!({ "learned_from": c.exp.ladders, "similar": c.exp.similar, "value_usd": c.value, "minute_usd": c.minute, "tiers": c.tiers, "judges": c.judges, "decisions": c.log })),
        "lessons_given": lessons.iter().map(|(i, t)| json!({ "id": i, "text": t })).collect::<Vec<_>>(),
        "lessons_saved": saved,
        "labels": exps.iter().map(|e| json!({ "model": e.model, "label": e.label, "source": e.label_source })).collect::<Vec<_>>(),
        "attempts": attempts,
    });
    if is_codex {
        record["agent"] = json!("codex");
        record["cost_usd"] = Value::Null;
        record["cost_reported"] = json!(false);
    }
    fs::write(
        dir.join("ladder.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&record).unwrap_or_default()
        ),
    )
    .map_err(|e| e.to_string())?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_parse() {
        assert_eq!(
            Tier::parse("haiku").unwrap(),
            Tier {
                model: "haiku".into(),
                effort: None
            }
        );
        assert_eq!(
            Tier::parse("anthropic:claude-opus-5-5@max").unwrap(),
            Tier {
                model: "claude-opus-5-5".into(),
                effort: Some("max".into())
            }
        );
        assert!(Tier::parse("haiku@turbo").is_err());
        assert!(Tier::parse("").is_err());
    }

    #[test]
    fn a_stream_gives_cost_by_model() {
        let s = parse_stream("{\"type\":\"system\"}\n{\"type\":\"result\",\"is_error\":false,\"total_cost_usd\":0.12,\"num_turns\":7,\"result\":\"done\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5},\"modelUsage\":{\"claude-opus-5-5\":{\"costUSD\":0.1},\"claude-haiku-5-5\":{\"costUSD\":0.02}}}\n");
        assert!(!s.is_error && s.turns == 7 && s.final_text == "done" && s.tokens == 15);
        assert_eq!(s.by_model["claude-opus-5-5"], 0.1);
        assert!(parse_stream("garbage").is_error);
    }

    #[test]
    fn routing_starts_where_similar_tasks_ended() {
        let dir = tempfile::tempdir().unwrap();
        let b = Board::open(dir.path()).unwrap();
        b.record_route(
            "solve",
            "Fix the rounding of refunds in billing totals",
            2,
            "l1",
            1,
        )
        .unwrap();
        b.record_route(
            "solve",
            "Fix rounding of partial refunds in billing totals",
            2,
            "l2",
            2,
        )
        .unwrap();
        b.record_route("solve", "Rename the logger module", 0, "l3", 3)
            .unwrap();
        let r = route(
            &b,
            "solve",
            "Fix the rounding of refunds in the billing totals report",
            3,
        )
        .unwrap();
        assert_eq!(r.0, 2);
        assert!(route(&b, "solve", "Rename the cache module", 3).is_none());
        assert!(route(
            &b,
            "answer",
            "Fix the rounding of refunds in billing totals",
            3
        )
        .is_none());
    }
}
