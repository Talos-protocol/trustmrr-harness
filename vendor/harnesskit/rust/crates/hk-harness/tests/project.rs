//! A project's life, through the `harnesskit` binary: init, runs with skills and hooks, replay,
//! two agents sharing memory and the board in host mode, and a team that merges its work.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_harnesskit");

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(r, "cart.py", "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n");
    write(r, "tax.py", "def with_tax(x):\n    return x\n");
    write(r, "test_cart.py", "import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total([(2, 3)]), 6)\n");
    write(r, "test_tax.py", "import unittest\nfrom tax import with_tax\n\n\nclass T(unittest.TestCase):\n    def test_tax(self):\n        self.assertEqual(with_tax(100), 120)\n");
    git(r, &["init", "-q"]);
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "init"]);
    dir
}

fn script(dir: &Path, name: &str, turns: Value) -> String {
    let p = dir.join(name);
    fs::write(&p, turns.to_string()).unwrap();
    format!("scripted:{}", p.display())
}

fn hk(root: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN)
        .args(args)
        .current_dir(root)
        .env_remove("HARNESSKIT_LAUNCHER")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

const FIX_CART: &str =
    "total() ignores the quantity: total([(2, 3)]) returns 2 and should return 6. Fix it.";

#[test]
fn a_project_from_init_to_a_replayed_run() {
    let dir = repo();
    let r = dir.path();
    let scripts = tempfile::tempdir().unwrap();
    let model = script(
        scripts.path(),
        "fix.json",
        json!([
            {"call": {"name": "fs_edit", "input": {"path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n"}}},
            {"call": {"name": "submit", "input": {"summary": "Multiply by quantity."}}}
        ]),
    );
    let (ok, out, err) = hk(
        r,
        &[
            "init",
            "--agent",
            "claude-code",
            "--agent",
            "codex",
            "--model",
            &model,
        ],
    );
    assert!(ok, "{out}{err}");
    assert!(
        out.contains(".mcp.json") && out.contains(".codex/config.toml"),
        "{out}"
    );
    let cfg = fs::read_to_string(r.join("harnesskit.toml")).unwrap();
    assert!(
        cfg.contains(&model) && cfg.contains("installed = [\"claude-code\", \"codex\"]"),
        "{cfg}"
    );
    // A project skill, picked for a matching task.
    write(r, ".harness/skills/cart-totals/SKILL.md", "---\nname: cart-totals\ndescription: Fixing cart total and quantity bugs. Use when a cart total is wrong.\n---\nA total is the sum of price times quantity.\n");
    let (ok, out, err) = hk(r, &["skills", "lint"]);
    assert!(ok, "{out}{err}");

    let (ok, out, err) = hk(
        r,
        &["run", "--task", FIX_CART, "--run-id", "fix-1", "--trace"],
    );
    assert!(ok, "{err}");
    let res: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(res["support"], "verified", "{res}");
    assert_eq!(res["skills"], json!(["cart-totals"]));
    let first = fs::read_to_string(r.join(".harness/runs/fix-1/requests/step-000.json")).unwrap();
    assert!(
        first.contains("Skill: cart-totals") && first.contains("price times quantity"),
        "the skill is in the first message"
    );
    assert!(r.join(".harness/runs/fix-1/launch.json").is_file());
    let status = git(r, &["status", "--porcelain"]);
    assert!(
        !status.contains(".harness/runs") && !status.contains(".harness/memory"),
        "{status}"
    );
    assert!(
        status.contains(".harness/skills/") || status.contains(".harness/"),
        "skills are for git: {status}"
    );

    let (ok, out, _) = hk(r, &["runs"]);
    assert!(
        ok && out.contains("fix-1") && out.contains("verified"),
        "{out}"
    );
    // Replay from the journal: same result, no model (the script is gone).
    fs::remove_file(scripts.path().join("fix.json")).unwrap();
    let (ok, out, err) = hk(r, &["runs", "replay", "fix-1"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("\"same_result\": true"), "{out}");
    let (ok, out, _) = hk(r, &["skills", "report"]);
    assert!(
        ok && out
            .lines()
            .any(|l| l.starts_with("cart-totals") && l.contains(" 1 ")),
        "{out}"
    );

    // The agents' own tools get the same policy.
    let payload = json!({ "hook_event_name": "PreToolUse", "cwd": r, "tool_name": "Write", "tool_input": { "file_path": r.join("harnesskit.toml") } }).to_string();
    let mut c = Command::new(BIN)
        .args(["hook", "--host", "claude-code", "--event", "pre-tool"])
        .current_dir(r)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"permissionDecision\":\"deny\""));

    let (_, out, _) = hk(r, &["doctor"]);
    assert!(
        out.contains("Claude Code") && out.contains("shared memory") && out.contains("1 skill(s)"),
        "{out}"
    );
    let (ok, _, _) = hk(r, &["uninstall"]);
    assert!(ok && !r.join(".mcp.json").exists());
}

struct Agent {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Agent {
    fn start(root: &Path, owner: &str, run_id: &str) -> Agent {
        let mut child = Command::new(BIN)
            .args(["mcp", "--harness", "solve", "--root"])
            .arg(root)
            .args(["--run-id", run_id])
            .env("HK_AGENT_OWNER", owner)
            .env("HK_AGENT_LABEL", owner.split('@').next().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut a = Agent {
            child,
            stdin,
            out,
            id: 0,
        };
        a.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": owner.split('@').next().unwrap(), "version": "t" } }));
        a
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.stdin.as_mut().unwrap(),
            "{}",
            json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params })
        )
        .unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn call(&mut self, name: &str, args: Value) -> (String, bool) {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }));
        let text = r["result"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
        (text, r["result"]["isError"].as_bool().unwrap())
    }
    fn end(mut self) {
        drop(self.stdin.take());
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn two_agents_share_memory_and_the_board_in_host_mode() {
    let dir = repo();
    let r = dir.path();
    // This project chose claims that block (the default only warns).
    write(
        r,
        "harnesskit.toml",
        "[harness]\ndefault = \"solve\"\n[policy]\nclaims = \"block\"\n",
    );
    let mut claude = Agent::start(r, "claude@100", "claude-1");
    let names: Vec<String> = claude.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for t in [
        "hk_start",
        "memory_search",
        "memory_note",
        "memory_feedback",
        "board_claim",
        "board_post",
        "board_read",
        "fs_edit",
        "submit",
    ] {
        assert!(names.iter().any(|n| n == t), "{t} in {names:?}");
    }
    let (brief, _) = claude.call("hk_start", json!({ "task": FIX_CART }));
    assert!(brief.contains("def total(items)"), "{brief}");
    let (out, err) = claude.call("memory_note", json!({ "text": "The cart tests run with `python3 -m unittest`; there is no pytest here.", "kind": "procedure" }));
    assert!(!err && out.contains("proposed"), "{out}");
    claude.call(
        "board_post",
        json!({ "kind": "finding", "text": "total() ignores qty; fixing it in cart.py." }),
    );
    let (out, err) = claude.call("fs_edit", json!({ "path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n" }));
    assert!(!err, "{out}");

    // Codex starts in the same project while Claude is still working.
    let mut codex = Agent::start(r, "codex@200", "codex-1");
    let (brief, _) = codex.call("hk_start", json!({ "task": "Add tax to the cart total." }));
    assert!(
        brief.contains("file:cart.py")
            && brief.contains("claude")
            && brief.contains("total() ignores qty"),
        "{brief}"
    );
    let (out, err) = codex.call(
        "fs_edit",
        json!({ "path": "cart.py", "old": "    return s\n", "new": "    return s * 1.2\n" }),
    );
    assert!(err && out.contains("another agent (claude"), "{out}");
    let (out, err) = codex.call(
        "fs_edit",
        json!({ "path": "tax.py", "old": "    return x\n", "new": "    return x * 1.2\n" }),
    );
    assert!(!err, "{out}");
    // Codex learns the same thing independently: the note is confirmed.
    let (out, _) = codex.call("memory_note", json!({ "text": "The cart tests run with `python3 -m unittest`; there is no pytest here.", "kind": "procedure" }));
    assert!(out.contains("makes it active"), "{out}");
    let (ok, _) = claude.call("submit", json!({ "summary": "Multiply by quantity." }));
    assert!(ok.starts_with("Accepted"), "{ok}");

    // Claude's result is accepted: its hold is gone at once, while its session is still open.
    let (out, err) = codex.call("fs_edit", json!({ "path": "cart.py", "old": "    return s\n", "new": "    return s\n\n\ndef count(items):\n    return len(items)\n" }));
    assert!(!err, "{out}");
    claude.end();
    codex.end();

    // A third session gets the confirmed note, with who learned it.
    let mut next = Agent::start(r, "cursor@300", "cursor-1");
    let (brief, _) = next.call(
        "hk_start",
        json!({ "task": "How do the cart tests run? Make total() round to cents." }),
    );
    assert!(
        brief.contains("python3 -m unittest") && brief.contains("2 runs"),
        "{brief}"
    );
    let (out, _) = next.call("memory_search", json!({ "query": "cart tests" }));
    assert!(out.contains("by claude"), "{out}");
    next.end();
    let (ok, out, _) = hk(r, &["memory", "list"]);
    assert!(ok && out.contains("[active]"), "{out}");
}

#[test]
fn a_team_runs_tasks_in_worktrees_and_merges_them_with_the_check() {
    let dir = repo();
    let r = dir.path();
    let scripts = tempfile::tempdir().unwrap();
    let cart = script(
        scripts.path(),
        "cart.json",
        json!([
            {"call": {"name": "fs_edit", "input": {"path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n"}}},
            {"call": {"name": "submit", "input": {"summary": "qty"}}}
        ]),
    );
    let tax = script(
        scripts.path(),
        "tax.json",
        json!([
            {"call": {"name": "fs_edit", "input": {"path": "tax.py", "old": "    return x\n", "new": "    return round(x * 1.2, 2)\n"}}},
            {"call": {"name": "submit", "input": {"summary": "20% tax"}}}
        ]),
    );
    let plan = json!({ "goal": "Make cart totals right.", "tasks": [
        { "id": "cart", "title": "Quantity in totals", "task": "total() must multiply price by quantity.", "files": ["cart.py"], "model": cart },
        { "id": "tax", "title": "Tax", "task": "with_tax() must add 20% tax.", "files": ["tax.py"], "model": tax }
    ]});
    write(scripts.path(), "plan.json", &plan.to_string());
    let (ok, out, err) = hk(
        r,
        &[
            "team",
            "--plan",
            &scripts.path().join("plan.json").to_string_lossy(),
            "--model",
            "scripted:/nonexistent",
            "--check",
            "python3 -m unittest -q",
        ],
    );
    assert!(ok, "{out}\n{err}");
    let rep: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rep["merged"], 2, "{rep}");
    assert!(fs::read_to_string(r.join("cart.py"))
        .unwrap()
        .contains("price * qty"));
    assert!(fs::read_to_string(r.join("tax.py"))
        .unwrap()
        .contains("1.2"));
    let log = git(r, &["log", "--oneline"]);
    assert_eq!(
        log.lines().filter(|l| l.contains("Merge")).count(),
        2,
        "{log}"
    );
    assert!(
        git(r, &["branch", "--list", "hk/*"]).is_empty(),
        "merged branches are removed"
    );
    assert!(
        git(r, &["status", "--porcelain"]).is_empty(),
        "{}",
        git(r, &["status", "--porcelain"])
    );
    // Nothing is held after the team.
    let (_, out, _) = hk(r, &["board"]);
    assert!(out.contains("Claims:\n  none"), "{out}");
}
