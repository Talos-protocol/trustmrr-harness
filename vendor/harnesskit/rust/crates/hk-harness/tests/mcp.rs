//! `hk-harness mcp`: the harness for an agent with its own loop, driven the way Codex and Claude Code drive it.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

struct Agent {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Agent {
    fn start(args: &[&str]) -> Agent {
        Agent::start_with(args, &[])
    }
    fn start_with(args: &[&str], env: &[(&str, &str)]) -> Agent {
        let mut child = Command::new(env!("CARGO_BIN_EXE_harnesskit"))
            .arg("mcp")
            .args(args)
            .envs(env.iter().copied())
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
        let init = a.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "codex", "version": "test" } }));
        assert_eq!(init["result"]["serverInfo"]["name"], "harnesskit");
        assert!(init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("hk_start"));
        writeln!(
            a.stdin.as_mut().unwrap(),
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
        )
        .unwrap();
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
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], self.id);
        v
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

fn git_init(root: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git")
            .args(&args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
}

fn result_of(root: &Path, run: &str) -> Value {
    serde_json::from_str(
        &fs::read_to_string(root.join(".harness/runs").join(run).join("result.json")).unwrap(),
    )
    .unwrap()
}

#[test]
fn an_agent_solves_a_task_through_the_harness() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    fs::write(r.join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
    fs::write(r.join("test_cart.py"), "import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total([(2, 3)]), 6)\n").unwrap();
    git_init(r);
    let task = r.join("task.txt");
    fs::write(
        &task,
        "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
    )
    .unwrap();
    let mut a = Agent::start(&[
        "--harness",
        "solve",
        "--root",
        r.to_str().unwrap(),
        "--task-file",
        task.to_str().unwrap(),
        "--run-id",
        "m1",
    ]);
    let tools = a.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names[0], "hk_start");
    assert!(
        names.contains(&"fs_edit")
            && names.contains(&"shell")
            && names.contains(&"submit")
            && !names.contains(&"note"),
        "{names:?}"
    );
    // Every tool says what it does, so a host can decide what runs without asking.
    let all = tools["result"]["tools"].as_array().unwrap().clone();
    let ann = |n: &str| all.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
    assert_eq!(ann("fs_view")["readOnlyHint"], true);
    assert_eq!(ann("fs_edit")["readOnlyHint"], false);
    assert_eq!(ann("fs_edit")["destructiveHint"], false);
    assert_eq!(ann("shell")["destructiveHint"], true);
    assert_eq!(ann("submit")["destructiveHint"], false);
    assert_eq!(ann("hk_start")["destructiveHint"], false);
    assert!(all
        .iter()
        .all(|t| t["annotations"]["openWorldHint"] == false));

    let (brief, err) = a.call("hk_start", json!({}));
    assert!(!err);
    assert!(
        brief.contains("def total(items)")
            && brief.contains("Before your change 1 fail")
            && brief.contains("call `submit`"),
        "{brief}"
    );

    // Submitting with nothing changed is caught by an objective check.
    let (fb, err) = a.call("submit", json!({ "summary": "done" }));
    assert!(
        err && fb.contains("No file in the workspace was changed")
            && fb.contains("attempt(s) left"),
        "{fb}"
    );
    // The agent edits with its own tool (outside the harness); the checks look at the workspace, not at whose tool did it.
    fs::write(r.join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price * qty\n    return s\n").unwrap();
    let (out, err) = a.call(
        "shell",
        json!({ "command": "python3 -m unittest -q 2>&1 | tail -1" }),
    );
    assert!(!err && out.contains("OK"), "{out}");
    let (ok, err) = a.call("submit", json!({ "summary": "Multiply by quantity." }));
    assert!(
        !err && ok.starts_with("Accepted (support: verified)"),
        "{ok}"
    );
    a.end();

    let res = result_of(r, "m1");
    assert_eq!(res["outcome"], "finished");
    assert_eq!(res["support"], "verified");
    assert!(r.join(".harness/runs/m1/case.json").is_file());
    let journal = fs::read_to_string(r.join(".harness/runs/m1/journal.jsonl")).unwrap();
    assert!(journal.contains("\"driver\":\"external\"") && journal.contains("\"agent\":\"codex\""));
    assert_eq!(
        journal.matches("\"verify.result\"").count(),
        4,
        "one failed attempt (stops at the hard failure), then three passing checks"
    );
}

#[test]
fn an_agent_that_never_reports_still_leaves_a_result() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    fs::create_dir_all(r.join("shop")).unwrap();
    fs::write(
        r.join("shop/invoice.py"),
        "class Invoice:\n    def refund(self, amount):\n        return amount - self.discount\n",
    )
    .unwrap();
    fs::write(r.join("shop/catalog.py"), "def items():\n    return []\n").unwrap();
    git_init(r);
    let mut a = Agent::start(&[
        "--harness",
        "locate",
        "--root",
        r.to_str().unwrap(),
        "--run-id",
        "m2",
    ]);
    let (brief, _) = a.call(
        "hk_start",
        json!({ "task": "Invoice.refund subtracts the discount twice." }),
    );
    assert!(brief.contains("1. shop/invoice.py"), "{brief}");
    let (out, err) = a.call(
        "fs_edit",
        json!({ "path": "shop/invoice.py", "old": "a", "new": "b" }),
    );
    assert!(
        err && out.contains("There is no tool named `fs_edit`"),
        "locate is read-only: {out}"
    );
    a.end();
    let loc: Value =
        serde_json::from_str(&fs::read_to_string(r.join("localization.json")).unwrap()).unwrap();
    assert_eq!(loc["files"][0], "shop/invoice.py");
    assert_eq!(result_of(r, "m2")["support"], "unverified");
}

#[test]
fn an_answer_is_checked_and_landed_for_the_grader() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    fs::create_dir_all(r.join(".harnesskit")).unwrap();
    fs::write(r.join(".harnesskit/corpus.json"), json!([
        { "url": "u/1", "title": "Vasilopita", "text": "Vasilopita is a New Year's Day bread in Greece." },
        { "url": "u/2", "title": "Greece", "text": "Greece is a country in Europe. Its capital is Athens." }
    ]).to_string()).unwrap();
    let mut a = Agent::start(&[
        "--harness",
        "answer",
        "--root",
        r.to_str().unwrap(),
        "--run-id",
        "m3",
    ]);
    let (brief, _) = a.call(
        "hk_start",
        json!({ "task": "What is the capital of the country of Vasilopita?" }),
    );
    assert!(brief.contains("[P2] Greece"), "{brief}");
    let (fb, err) = a.call(
        "answer",
        json!({ "steps": [], "answer": "Not stated in the passages." }),
    );
    assert!(err && fb.contains("That is not an answer"), "{fb}");
    let (ok, err) = a.call("answer", json!({ "steps": [{ "fact": "country", "passage": "P1", "answer": "Greece" }, { "fact": "capital", "passage": "P2", "answer": "Athens" }], "answer": "athens [P2]" }));
    assert!(!err && ok.starts_with("Accepted"), "{ok}");
    // After acceptance the run is over.
    let (done, _) = a.call("search", json!({ "query": "Athens" }));
    assert!(done.contains("finished"));
    a.end();
    assert_eq!(
        fs::read_to_string(r.join("ANSWER.txt")).unwrap(),
        "Athens\n"
    );
}

#[test]
fn a_slow_suite_is_baselined_in_the_background_and_still_judges_the_change() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    fs::write(r.join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
    fs::write(r.join("test_cart.py"), "import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total([(2, 3)]), 6)\n").unwrap();
    git_init(r);
    let task = r.join("task.txt");
    fs::write(
        &task,
        "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
    )
    .unwrap();
    // Every suite counts as slow here: the baseline goes to the background at once.
    let mut a = Agent::start_with(
        &[
            "--harness",
            "solve",
            "--root",
            r.to_str().unwrap(),
            "--task-file",
            task.to_str().unwrap(),
            "--run-id",
            "bg1",
        ],
        &[("HK_BASELINE_QUICK_S", "0")],
    );
    let (brief, _) = a.call("hk_start", json!({}));
    assert!(brief.contains("in the background"), "{brief}");
    let (out, err) = a.call("fs_edit", json!({ "path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n" }));
    assert!(!err, "{out}");
    let (out, _) = a.call("submit", json!({ "summary": "Multiply by quantity." }));
    assert!(out.starts_with("Accepted (support: verified)"), "{out}");
    a.end();
    let journal = fs::read_to_string(r.join(".harness/runs/bg1/journal.jsonl")).unwrap();
    assert!(
        journal.contains("1 failing before, 0 now"),
        "the background baseline judged the change"
    );
    let wt = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(r)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&wt.stdout).lines().count(),
        1,
        "the snapshot is gone"
    );
}
