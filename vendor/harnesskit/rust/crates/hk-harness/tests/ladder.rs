//! The model ladder, end to end, with a scripted stand-in for Claude Code: it starts the
//! engine's MCP server from `--mcp-config` the way Claude Code does, makes the edits its plan
//! gives for its model, submits, and prints a stream-json result with a cost. As a reviewer
//! (edits disallowed) it answers with the verdict its plan gives.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_harnesskit");

const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
args = sys.argv[1:]
def opt(name):
    return args[args.index(name) + 1] if name in args else None
prompt, model = opt("-p"), opt("--model")
plan = json.load(open(os.environ["FAKE_PLAN"]))
with open(os.environ["FAKE_LOG"], "a") as f:
    f.write(json.dumps({"model": model, "effort": opt("--effort"), "review": "--system-prompt" in args, "prompt": prompt, "tool_search": os.environ.get("ENABLE_TOOL_SEARCH"), "defer_land": os.environ.get("HK_DEFER_LAND"), "mcp": opt("--mcp-config"), "disallowed": (lambda i: [a for a in args[i + 1:] if not a.startswith("--")][:8] if i >= 0 else [])(args.index("--disallowedTools") if "--disallowedTools" in args else -1)}) + "\n")
def result(text, cost):
    print(json.dumps({"type": "result", "is_error": False, "total_cost_usd": cost, "num_turns": 3, "result": text,
                      "usage": {"input_tokens": 100, "output_tokens": 10}, "modelUsage": {model: {"costUSD": cost}}}))
if "--system-prompt" in args:  # a lean review: no tools
    rv = plan["review"].get(model, "APPROVE")
    if isinstance(rv, list):  # per task: the first whose marker is in the prompt
        rv = next((x["verdict"] for x in rv if x["when"] in prompt), "APPROVE")
    result(rv, 0.02)
    sys.exit(0)
mine = plan["work"][model]
if isinstance(mine, list):  # several tasks for one model: the first whose marker is in the prompt
    mine = next(m for m in mine if m["when"] in prompt)
if "seq" in mine:  # successive runs of one model: the next plan each time
    k = sum(1 for l in open(os.environ["FAKE_LOG"]) if (lambda j: j["model"] == model and not j["review"])(json.loads(l))) - 1
    mine = mine["seq"][min(k, len(mine["seq"]) - 1)]
cfg = json.loads(opt("--mcp-config"))["mcpServers"]["harnesskit"]
srv = subprocess.Popen([cfg["command"], *cfg["args"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
n = 0
def call(method, params):
    global n
    n += 1
    srv.stdin.write(json.dumps({"jsonrpc": "2.0", "id": n, "method": method, "params": params}) + "\n"); srv.stdin.flush()
    return json.loads(srv.stdout.readline())
call("initialize", {"protocolVersion": "2025-06-18", "clientInfo": {"name": "claude-code"}})
call("tools/call", {"name": "hk_start", "arguments": {"task": prompt}})
if "consult" in mine:
    r = call("tools/call", {"name": "consult", "arguments": {"question": mine["consult"]}})
    with open(os.environ["FAKE_LOG"], "a") as f:
        f.write(json.dumps({"consult_reply": "".join(c.get("text", "") for c in r["result"]["content"])}) + "\n")
for name, a in mine.get("calls", []):
    call("tools/call", {"name": name, "arguments": a})
for path, old, new in mine.get("edits", []):
    call("tools/call", {"name": "fs_edit", "arguments": {"path": path, "old": old, "new": new}})
out = ""
finish = mine.get("finish", {"name": "submit", "args": {"summary": mine.get("summary", "done")}})
for _ in range(mine.get("submits", 1)):
    r = call("tools/call", {"name": finish["name"], "arguments": finish["args"]})
    out = "".join(c.get("text", "") for c in r["result"]["content"])
srv.stdin.close(); srv.wait()
result(out + mine.get("final", ""), mine["cost"])
"#;

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    fs::write(r.join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
    fs::write(r.join("test_cart.py"), "import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total([(2, 3)]), 6)\n").unwrap();
    fs::write(r.join("harnesskit.toml"), "[harness]\ndefault = \"solve\"\n[models]\nladder = [\"haiku\", \"sonnet\", \"opus\"]\nverifier = \"sonnet\"\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=t@e",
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
            .current_dir(r)
            .status()
            .unwrap()
            .success());
    }
    dir
}

struct Fake {
    _dir: tempfile::TempDir,
    bin: String,
    plan: String,
    log: String,
}

fn fake(plan: Value) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("claude");
    fs::write(&bin, FAKE).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let p = dir.path().join("plan.json");
    fs::write(&p, plan.to_string()).unwrap();
    let log = dir.path().join("log.jsonl");
    Fake {
        bin: bin.to_string_lossy().into(),
        plan: p.to_string_lossy().into(),
        log: log.to_string_lossy().into(),
        _dir: dir,
    }
}

fn calls(f: &Fake) -> Vec<Value> {
    fs::read_to_string(&f.log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn climb(root: &Path, f: &Fake, extra: &[&str]) -> Value {
    let out = Command::new(BIN)
        .args([
            "run",
            "--agent",
            "claude-code",
            "--task",
            "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
        ])
        .args(extra)
        .current_dir(root)
        .env("HARNESSKIT_CLAUDE", &f.bin)
        .env("FAKE_PLAN", &f.plan)
        .env("FAKE_LOG", &f.log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

const WRONG: [&str; 3] = [
    "cart.py",
    "        s += price\n",
    "        s += price + qty\n",
];
const RIGHT: [&str; 3] = [
    "cart.py",
    "        s += price\n",
    "        s += price * qty\n",
];

#[test]
fn ladder_report_bundle_preserves_json_and_does_not_overwrite() {
    let dir = repo();
    let f = fake(json!({
        "work": {"haiku": {"edits": [RIGHT], "summary": "multiply", "cost": 0.01}},
        "review": {}
    }));
    let bundle = dir.path().join("report");
    let bundle_str = bundle.to_str().unwrap();
    let r = climb(dir.path(), &f, &["--report-dir", bundle_str]);
    assert_eq!(r["accepted"], true);
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(bundle.join("result.json")).unwrap())
            .unwrap(),
        r
    );
    let report = fs::read_to_string(bundle.join("report.md")).unwrap();
    assert!(report.contains("| Accepted | true |"));
    assert!(report.contains("## Ladder attempts"));
    assert!(fs::read_to_string(bundle.join("README.md"))
        .unwrap()
        .contains("[result.json](result.json)"));
    let previous = calls(&f).len();
    let second = Command::new(BIN)
        .args([
            "run",
            "--agent",
            "claude-code",
            "--task",
            "again",
            "--report-dir",
            bundle_str,
        ])
        .current_dir(dir.path())
        .env("HARNESSKIT_CLAUDE", &f.bin)
        .env("FAKE_PLAN", &f.plan)
        .env("FAKE_LOG", &f.log)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert_eq!(
        calls(&f).len(),
        previous,
        "must reject existing bundle before launching a model"
    );
    assert_eq!(
        fs::read_to_string(bundle.join("report.md")).unwrap(),
        report
    );
}

#[test]
fn a_wrong_cheap_attempt_is_caught_and_a_stronger_model_finishes_with_a_handoff() {
    let dir = repo();
    let f = fake(json!({
        "work": {
            "haiku": { "edits": [WRONG], "submits": 2, "cost": 0.01, "summary": "added qty" },
            "sonnet": { "edits": [["cart.py", "        s += price + qty\n", "        s += price * qty\n"]], "cost": 0.08, "summary": "multiply" }
        },
        "review": { "sonnet": "REJECT\n- total([(2, 3)]) returns 5, not 6: it adds the quantity instead of multiplying" }
    }));
    let r = climb(dir.path(), &f, &[]);
    assert_eq!(r["accepted"], true, "{r:#}");
    assert_eq!(r["final_model"], "sonnet");
    let a = r["attempts"].as_array().unwrap();
    assert_eq!(a.len(), 2);
    assert!(
        a[0]["decision"]
            .as_str()
            .unwrap()
            .starts_with("escalated: a reviewer (sonnet) rejected"),
        "{}",
        a[0]["decision"]
    );
    assert_eq!(
        a[1]["evidence"], "strong",
        "the failing test now passes: no review needed"
    );
    assert!(a[1]["review"].is_null());
    assert!(
        (r["cost_usd"].as_f64().unwrap() - 0.11).abs() < 1e-9,
        "haiku + review + sonnet: {}",
        r["cost_usd"]
    );
    // Sonnet was told what Haiku did and why it was rejected, with Haiku's diff.
    let c = calls(&f);
    let sonnet = c
        .iter()
        .find(|x| x["model"] == "sonnet" && x["review"] == false)
        .unwrap()["prompt"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        sonnet.contains("Earlier attempts")
            && sonnet.contains("returns 5, not 6")
            && sonnet.contains("+        s += price + qty"),
        "{sonnet}"
    );
    // A stronger tier is told the run is already started; the cheapest is told to call hk_start.
    // Every tier gets the harness's tools up front and the task as a file for the server.
    assert!(sonnet.contains("already started"), "{sonnet}");
    let haiku = c.iter().find(|x| x["model"] == "haiku").unwrap();
    assert!(haiku["prompt"]
        .as_str()
        .unwrap()
        .contains("call hk_start first"));
    assert!(
        c.iter()
            .filter(|x| x["review"] == false)
            .all(|x| x["tool_search"] == "false"
                && x["mcp"].as_str().unwrap().contains("--task-file")),
        "{c:#?}"
    );
    // The review was given the changed file in full.
    let review = c.iter().find(|x| x["review"] == true).unwrap()["prompt"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        review.contains("## cart.py (as it is now)") && review.contains("s += price + qty"),
        "{review}"
    );
    assert!(fs::read_to_string(dir.path().join("cart.py"))
        .unwrap()
        .contains("price * qty"));
    // The project remembers that a task like this needed the second tier.
    assert!(dir.path().join(".harness/memory/board.db").is_file());
}

#[test]
fn a_cheap_attempt_with_strong_evidence_is_accepted_without_a_review() {
    let dir = repo();
    let f = fake(json!({ "work": { "haiku": { "edits": [RIGHT], "cost": 0.01 } }, "review": {} }));
    let r = climb(dir.path(), &f, &[]);
    assert_eq!(
        (r["accepted"].as_bool(), r["final_model"].as_str()),
        (Some(true), Some("haiku"))
    );
    assert_eq!(
        calls(&f).len(),
        1,
        "one Haiku session, no review, no escalation"
    );
}

#[test]
fn similar_tasks_that_needed_a_stronger_model_start_there() {
    let dir = repo();
    let plan = json!({
        "work": { "haiku": { "edits": [WRONG], "submits": 2, "cost": 0.03 }, "opus": { "edits": [["cart.py", "        s += price + qty\n", "        s += price * qty\n"]], "cost": 0.15 } },
        "review": { "sonnet": "REJECT\n- wrong" }
    });
    let f = fake(plan);
    // Three earlier tasks like this one: Haiku's change was wrong, Opus's passed the tests.
    for _ in 0..3 {
        fs::write(dir.path().join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
        let r = climb(dir.path(), &f, &["--ladder", "haiku,opus", "--no-route"]);
        assert_eq!(r["final_model"], "opus");
    }
    fs::write(dir.path().join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
    let before = calls(&f).len();
    let r = climb(dir.path(), &f, &["--ladder", "haiku,opus"]);
    assert!(
        r["routed"]
            .as_str()
            .unwrap_or("")
            .contains("started at opus"),
        "{r:#}"
    );
    assert_eq!(r["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(
        calls(&f)[before]["model"],
        "opus",
        "no Haiku attempt this time"
    );
}

#[test]
fn an_agents_own_session_hands_a_rejected_task_up_the_ladder() {
    let dir = repo();
    let r = dir.path();
    let f = fake(json!({ "work": { "sonnet": { "edits": [RIGHT], "cost": 0.08 } }, "review": {} }));
    let mut child = Command::new(BIN)
        .args(["mcp", "--root"])
        .arg(r)
        .args([
            "--run-id",
            "session-1",
            "--model",
            "anthropic:claude-haiku-5-5",
        ])
        .env("HARNESSKIT_CLAUDE", &f.bin)
        .env("FAKE_PLAN", &f.plan)
        .env("FAKE_LOG", &f.log)
        .env_remove("HK_ESCALATED")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut id = 0;
    let mut call = |method: &str, params: Value| -> Value {
        id += 1;
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        )
        .unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    call(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "clientInfo": { "name": "claude-code" } }),
    );
    let tools = call("tools/list", json!({}));
    assert!(tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "escalate"));
    call(
        "tools/call",
        json!({ "name": "hk_start", "arguments": { "task": "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it." } }),
    );
    // The session gives up without changing anything: every submission is rejected.
    let mut last = String::new();
    for _ in 0..4 {
        let r = call(
            "tools/call",
            json!({ "name": "submit", "arguments": { "summary": "done" } }),
        );
        last = r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
    }
    assert!(
        last.contains("Handed up the model ladder (sonnet): sonnet finished the task"),
        "{last}"
    );
    assert!(fs::read_to_string(r.join("cart.py"))
        .unwrap()
        .contains("price * qty"));
    assert!(r.join(".harness/runs/session-1/escalation.json").is_file());
    assert_eq!(
        calls(&f).iter().filter(|c| c["model"] == "haiku").count(),
        0,
        "the session itself was the haiku tier"
    );
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn a_team_in_claude_code_opus_plans_haiku_works_and_what_haiku_gets_wrong_goes_up() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("tax.py"), "def with_tax(x):\n    return x\n").unwrap();
    fs::write(r.join("test_tax.py"), "import unittest\nfrom tax import with_tax\n\n\nclass T(unittest.TestCase):\n    def test_tax(self):\n        self.assertEqual(with_tax(100), 120)\n        self.assertEqual(with_tax(50), 60)\n").unwrap();
    for args in [
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=t@e",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            "tax",
        ],
    ] {
        assert!(Command::new("git")
            .args(&args)
            .current_dir(r)
            .status()
            .unwrap()
            .success());
    }
    let plan = json!({ "goal": "Make totals right.", "tasks": [
        { "id": "cart", "title": "Quantity", "task": "total() must multiply price by quantity (MARK-CART).", "files": ["cart.py"] },
        { "id": "tax", "title": "Tax", "task": "with_tax() must add 20% tax (MARK-TAX).", "files": ["tax.py"] }
    ]});
    let f = fake(json!({
        "work": {
            "opus": { "finish": { "name": "plan", "args": plan }, "cost": 0.15 },
            "haiku": [
                { "when": "MARK-CART", "edits": [RIGHT], "cost": 0.01 },
                { "when": "MARK-TAX", "edits": [["tax.py", "    return x\n", "    return x + 20\n"]], "submits": 2, "cost": 0.01 }
            ],
            "sonnet": [ { "when": "MARK-TAX", "edits": [["tax.py", "    return x + 20\n", "    return x * 1.2\n"]], "cost": 0.08 } ]
        },
        "review": { "sonnet": [ { "when": "MARK-TAX", "verdict": "REJECT\n- adds a flat 20 instead of 20%" } ] }
    }));
    let out = Command::new(BIN)
        .args([
            "team",
            "--agent",
            "claude-code",
            "--task",
            "Make totals right.",
            "--check",
            "python3 -m unittest -q",
        ])
        .current_dir(r)
        .env("HARNESSKIT_CLAUDE", &f.bin)
        .env("FAKE_PLAN", &f.plan)
        .env("FAKE_LOG", &f.log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["merged"], 2, "{rep:#}");
    assert!(fs::read_to_string(r.join("tax.py"))
        .unwrap()
        .contains("x * 1.2"));
    assert!(fs::read_to_string(r.join("cart.py"))
        .unwrap()
        .contains("price * qty"));
    let models: Vec<String> = calls(&f)
        .iter()
        .filter(|c| c["review"] == false)
        .map(|c| c["model"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        models.iter().filter(|m| *m == "opus").count(),
        1,
        "Opus only plans: {models:?}"
    );
    assert_eq!(
        models.iter().filter(|m| *m == "haiku").count(),
        2,
        "Haiku takes both tasks: {models:?}"
    );
    assert_eq!(
        models.iter().filter(|m| *m == "sonnet").count(),
        1,
        "only the task Haiku got wrong goes up: {models:?}"
    );
}

fn run_ladder(root: &Path, f: &Fake, task: &str, extra: &[&str]) -> Value {
    let out = Command::new(BIN)
        .args(["run", "--agent", "claude-code", "--task", task])
        .args(extra)
        .current_dir(root)
        .env("HARNESSKIT_CLAUDE", &f.bin)
        .env("FAKE_PLAN", &f.plan)
        .env("FAKE_LOG", &f.log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn report(files: &[&str]) -> Value {
    json!({ "name": "report", "args": { "files": files, "reason": "the bug is here" } })
}

const LOCATE_TASK: &str = "Report the file to change: total() ignores the quantity (ISSUE-7).";

#[test]
fn a_second_cheap_run_must_agree_before_an_answer_is_accepted() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("money.py"), "def fmt(x):\n    return str(x)\n").unwrap();
    // Two Haiku runs that disagree: the task goes up, with both answers.
    let f = fake(json!({
        "work": {
            "haiku": { "seq": [ { "finish": report(&["money.py"]), "cost": 0.01 }, { "finish": report(&["cart.py"]), "cost": 0.01 } ] },
            "sonnet": { "finish": report(&["cart.py"]), "cost": 0.08 }
        },
        "review": {}
    }));
    let l = run_ladder(
        r,
        &f,
        LOCATE_TASK,
        &[
            "--harness",
            "locate",
            "--ladder",
            "haiku,sonnet",
            "--judges",
            "agree",
            "--audit",
            "0",
        ],
    );
    let a = l["attempts"].as_array().unwrap();
    assert_eq!(a.len(), 2, "{l:#}");
    assert_eq!(a[0]["second"]["agreed"], false, "{l:#}");
    let why = a[0]["decision"].as_str().unwrap();
    assert!(
        why.contains("second haiku run") && why.contains("cart.py") && why.contains("money.py"),
        "{why}"
    );
    assert_eq!(l["final_model"], "sonnet");
    assert_eq!(
        l["labels"][0]["label"], false,
        "Sonnet changed Haiku's answer: {l:#}"
    );
    let c = calls(&f);
    let sonnet = c.iter().find(|x| x["model"] == "sonnet").unwrap()["prompt"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        sonnet.contains("money.py") && sonnet.contains("LESSON:"),
        "the handoff shows both answers and asks for a lesson: {sonnet}"
    );
    // The second Haiku run differs from the first: a step more effort, told to work it out afresh.
    let haikus: Vec<&Value> = c.iter().filter(|x| x["model"] == "haiku").collect();
    assert_eq!(
        (haikus[0]["effort"].as_str(), haikus[1]["effort"].as_str()),
        (None, Some("high"))
    );
    assert!(haikus[1]["prompt"]
        .as_str()
        .unwrap()
        .contains("independently"));
    // The second run did not find the first run's answer file in the tree.
    let ladder_dir = r
        .join(".harness/ladders")
        .join(l["ladder"].as_str().unwrap());
    assert!(ladder_dir.join("aside-0/localization.json").is_file());

    // Two runs that agree (in a project with no record yet): accepted at Haiku, nothing else.
    let dir = repo();
    let r = dir.path();
    let f = fake(json!({
        "work": { "haiku": { "finish": report(&["cart.py"]), "cost": 0.01 } },
        "review": {}
    }));
    let l = run_ladder(
        r,
        &f,
        LOCATE_TASK,
        &[
            "--harness",
            "locate",
            "--ladder",
            "haiku,sonnet",
            "--judges",
            "agree",
            "--audit",
            "0",
        ],
    );
    assert_eq!(
        (l["final_model"].as_str(), l["accepted"].as_bool()),
        (Some("haiku"), Some(true)),
        "{l:#}"
    );
    assert_eq!(l["attempts"][0]["second"]["agreed"], true);
    assert_eq!(calls(&f).len(), 2, "two Haiku runs and nothing else");
    assert!((l["cost_usd"].as_f64().unwrap() - 0.02).abs() < 1e-9);
}

#[test]
fn the_conductor_stops_paying_for_a_review_that_keeps_rejecting_right_answers() {
    use hk_harness::conductor::Exp;
    let dir = repo();
    let r = dir.path();
    // The project's record: on eight earlier localization tasks Haiku was right every time; the
    // reviewer rejected half of those right answers (Sonnet then named the same file).
    let b = hk_harness::board::Board::open(&r.join(".harness/memory")).unwrap();
    let mut rows = Vec::new();
    for i in 0..8 {
        let rejected = i % 2 == 1;
        let base = Exp {
            ladder: format!("old-{i}"),
            harness: "locate".into(),
            task: format!("Report the file to change for issue {i}"),
            model: "haiku".into(),
            evidence: "weak".into(),
            judge: Some("review".into()),
            verdict: Some(!rejected),
            action: "check".into(),
            audited: !rejected,
            propensity: 0.5,
            answer: Some(format!("f:file{i}.py")),
            comparable: true,
            label: Some(true),
            cost: 0.01,
            judge_cost: 0.03,
            ..Default::default()
        };
        rows.push(base.clone());
        rows.push(Exp {
            step: 1,
            tier: 1,
            model: "sonnet".into(),
            judge: None,
            verdict: None,
            action: "keep".into(),
            audited: false,
            propensity: 1.0,
            label: None,
            cost: 0.08,
            judge_cost: 0.0,
            outcome: true,
            ..base
        });
    }
    b.record_experience(&rows, 1).unwrap();
    let f = fake(
        json!({ "work": { "haiku": { "finish": report(&["cart.py"]), "cost": 0.01 } }, "review": { "sonnet": "REJECT\n- not sure" } }),
    );
    let l = run_ladder(
        r,
        &f,
        LOCATE_TASK,
        &[
            "--harness",
            "locate",
            "--ladder",
            "haiku,sonnet",
            "--audit",
            "0",
            "--run-id",
            "fixed-seed",
        ],
    );
    assert_eq!(l["final_model"], "haiku", "{l:#}");
    assert!(
        calls(&f).iter().all(|c| c["review"] == false),
        "no review: {:#}",
        l["attempts"][0]["weighed"]
    );
    let w = &l["attempts"][0]["weighed"]["values"];
    assert!(
        w["check:review"].as_f64().unwrap() < w["accept"].as_f64().unwrap(),
        "{w:#}"
    );
    assert_eq!(l["conductor"]["learned_from"], 8);
    // What it learned, as a person sees it.
    let out = Command::new(BIN)
        .args(["models", "--json"])
        .current_dir(r)
        .output()
        .unwrap();
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    let review = rep[0]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "review")
        .unwrap()
        .clone();
    assert!(
        review["passes_right"].as_f64().unwrap() < 0.75,
        "{review:#}"
    );
}

#[test]
fn a_stronger_model_that_fixes_a_cheaper_ones_result_leaves_a_lesson_for_the_next_task() {
    let dir = repo();
    let r = dir.path();
    let f = fake(json!({
        "work": {
            "haiku": { "edits": [WRONG], "submits": 2, "cost": 0.01 },
            "sonnet": { "edits": [["cart.py", "        s += price + qty\n", "        s += price * qty\n"]], "cost": 0.08,
                        "final": "\nLESSON: A line total is price times quantity; check totals against an example with a quantity above one." }
        },
        "review": { "sonnet": "REJECT\n- adds the quantity" }
    }));
    let task = "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.";
    let l = run_ladder(r, &f, task, &["--ladder", "haiku,sonnet"]);
    assert_eq!(l["lessons_saved"].as_array().unwrap().len(), 1, "{l:#}");
    // The next task like it: Haiku is given the lesson.
    fs::write(r.join("cart.py"), "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n").unwrap();
    let before = calls(&f).len();
    let l = run_ladder(r, &f, task, &["--ladder", "haiku,sonnet"]);
    assert_eq!(l["lessons_given"].as_array().unwrap().len(), 1, "{l:#}");
    let haiku = calls(&f)[before]["prompt"].as_str().unwrap().to_string();
    assert!(
        haiku.contains("Lessons from earlier tasks") && haiku.contains("price times quantity"),
        "{haiku}"
    );
    // A person's verdict is part of the record.
    let out = Command::new(BIN)
        .args(["models", "rate", l["ladder"].as_str().unwrap(), "right"])
        .current_dir(r)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit_all(root: &Path, msg: &str) {
    for args in [
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=t@e",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            msg,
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

#[test]
fn a_check_the_spec_marks_as_proof_is_accepted_without_a_review() {
    let dir = repo();
    let r = dir.path();
    // No test suite here: what proves the result is the spec's own check.
    fs::remove_file(r.join("test_cart.py")).unwrap();
    fs::write(
        r.join("proofed.json"),
        json!({
            "name": "proofed",
            "extends": "solve",
            "checks": [{ "id": "total-right", "proof": true, "hard": true,
                         "command": "python3 -c \"import sys; sys.path.insert(0, '.'); from cart import total; sys.exit(0 if total([(2, 3)]) == 6 else 1)\"" }]
        })
        .to_string(),
    )
    .unwrap();
    commit_all(r, "spec");
    let f = fake(
        json!({ "work": { "haiku": { "edits": [RIGHT], "cost": 0.01 } }, "review": { "sonnet": "REJECT\n- should not be asked" } }),
    );
    let l = run_ladder(
        r,
        &f,
        "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
        &["--harness", "proofed.json", "--ladder", "haiku,sonnet"],
    );
    assert_eq!(l["attempts"][0]["evidence"], "strong", "{l:#}");
    assert_eq!(
        (l["final_model"].as_str(), l["accepted"].as_bool()),
        (Some("haiku"), Some(true))
    );
    assert_eq!(calls(&f).len(), 1, "one Haiku session, no review");
}

#[test]
fn an_action_that_cannot_be_undone_is_drafted_by_every_tier_and_landed_once() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("money.py"), "def fmt(x):\n    return str(x)\n").unwrap();
    fs::write(
        r.join("reply.json"),
        json!({
            "name": "reply",
            "extends": "locate",
            "irreversible": true,
            "land": { "command": "python3 -c \"import json, sys; d = json.load(sys.stdin); open('sent.txt', 'a').write(d['submission']['files'][0] + '\\n'); print(json.dumps({'sent': True}))\"" }
        })
        .to_string(),
    )
    .unwrap();
    commit_all(r, "spec");
    let f = fake(json!({
        "work": {
            "haiku": { "finish": report(&["money.py"]), "cost": 0.01 },
            "sonnet": { "finish": report(&["cart.py"]), "cost": 0.08 }
        },
        "review": { "sonnet": [ { "when": "money.py", "verdict": "REJECT\n- the bug is in cart.py" } ] }
    }));
    let l = run_ladder(
        r,
        &f,
        LOCATE_TASK,
        &["--harness", "reply.json", "--ladder", "haiku,sonnet"],
    );
    assert_eq!(l["final_model"], "sonnet", "{l:#}");
    // Sent once, with the accepted answer; Haiku's rejected draft never went out.
    assert_eq!(fs::read_to_string(r.join("sent.txt")).unwrap(), "cart.py\n");
    assert_eq!(l["landed"]["ok"], true, "{l:#}");
    let c = calls(&f);
    let work: Vec<&Value> = c
        .iter()
        .filter(|x| x["review"] == false && !x["model"].is_null())
        .collect();
    assert!(
        work.iter().all(|x| x["defer_land"] == "1"),
        "tiers work in draft: {c:#?}"
    );
    assert_eq!(
        work.iter().filter(|x| x["model"] == "haiku").count(),
        1,
        "no second Haiku run on an action that cannot be undone"
    );
}

#[test]
fn a_cheap_model_can_ask_a_stronger_one_for_advice_and_keep_the_task() {
    let dir = repo();
    let f = fake(json!({
        "work": { "haiku": { "consult": "Should the quantity multiply the price?", "edits": [RIGHT], "cost": 0.01 } },
        "review": { "opus": "Yes: multiply price by quantity in the loop of total()." }
    }));
    let l = run_ladder(
        dir.path(),
        &f,
        "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
        &[],
    );
    assert_eq!(l["final_model"], "haiku", "{l:#}");
    let consults = l["attempts"][0]["consults"].as_array().unwrap();
    assert_eq!(consults.len(), 1);
    assert_eq!(consults[0]["model"], "opus");
    assert!(
        (l["cost_usd"].as_f64().unwrap() - 0.03).abs() < 1e-9,
        "Haiku plus the consult: {}",
        l["cost_usd"]
    );
    let reply = calls(&f)
        .into_iter()
        .find_map(|x| x["consult_reply"].as_str().map(String::from))
        .unwrap();
    assert!(
        reply.contains("Advice from opus") && reply.contains("multiply price by quantity"),
        "{reply}"
    );
}

#[test]
fn a_cheap_model_gets_a_second_try_with_advice_when_the_record_says_it_pays() {
    use hk_harness::conductor::Exp;
    let dir = repo();
    let r = dir.path();
    // The record: on eight earlier code tasks, Haiku's first change was wrong but its second try,
    // with advice, passed the tests.
    let b = hk_harness::board::Board::open(&r.join(".harness/memory")).unwrap();
    let mut rows = Vec::new();
    for i in 0..8 {
        let first = Exp {
            ladder: format!("old-{i}"),
            harness: "solve".into(),
            task: format!("Fix bug {i} in the parser module"),
            model: "haiku".into(),
            evidence: "weak".into(),
            judge: Some("review".into()),
            verdict: Some(false),
            action: "check".into(),
            propensity: 1.0,
            answer: Some(format!("t:first{i}")),
            label: Some(false),
            cost: 0.01,
            judge_cost: 0.03,
            ..Default::default()
        };
        let second = Exp {
            step: 1,
            evidence: "strong".into(),
            judge: None,
            verdict: None,
            action: String::new(),
            retry: true,
            answer: Some(format!("t:second{i}")),
            label: Some(true),
            outcome: true,
            judge_cost: 0.0,
            ..first.clone()
        };
        rows.push(first);
        rows.push(second);
    }
    b.record_experience(&rows, 1).unwrap();
    let f = fake(json!({
        "work": { "haiku": { "seq": [
            { "edits": [WRONG], "submits": 2, "cost": 0.01 },
            { "edits": [["cart.py", "        s += price + qty\n", "        s += price * qty\n"]], "cost": 0.01 }
        ] } },
        "review": { "sonnet": "REJECT\n- total([(2, 3)]) returns 5, not 6: multiply, do not add" }
    }));
    let task = "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.";
    let l = run_ladder(
        r,
        &f,
        task,
        &[
            "--ladder",
            "haiku,sonnet",
            "--run-id",
            "retry-1",
            "--audit",
            "0",
        ],
    );
    let a = l["attempts"].as_array().unwrap();
    assert_eq!(a.len(), 2, "{l:#}");
    assert!(
        a[0]["decision"]
            .as_str()
            .unwrap()
            .starts_with("retried with advice"),
        "{}",
        a[0]["decision"]
    );
    assert!(a[1]["run_id"].as_str().unwrap().ends_with("-retry"));
    assert_eq!(
        (l["final_model"].as_str(), l["accepted"].as_bool()),
        (Some("haiku"), Some(true))
    );
    assert_eq!(
        l["labels"][0]["label"], false,
        "the second try rewrote the first: {l:#}"
    );
    let c = calls(&f);
    let haikus: Vec<&Value> = c.iter().filter(|x| x["model"] == "haiku").collect();
    let p2 = haikus[1]["prompt"].as_str().unwrap();
    assert!(
        p2.contains("Advice from sonnet") && p2.contains("multiply, do not add"),
        "{p2}"
    );
    assert!(
        c.iter()
            .all(|x| x["model"] != "sonnet" || x["review"] == true),
        "Sonnet only advised, never worked: {c:#?}"
    );
    // Tiers act only through the harness's tools.
    let d = haikus[0]["disallowed"].as_array().unwrap();
    assert!(
        ["Bash", "Edit", "Write"]
            .iter()
            .all(|t| d.iter().any(|x| x == t)),
        "{d:?}"
    );
    assert!(haikus[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("only with the harness's tools"));
    // The brief's size is part of each run's record.
    let res: Value = serde_json::from_str(
        &fs::read_to_string(
            r.join(".harness/runs")
                .join(a[0]["run_id"].as_str().unwrap())
                .join("result.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(res["brief_chars"].as_u64().unwrap() > 100, "{res:#}");
    // The decisions follow from the record: replayed with the same record and seed, they agree.
    let out = Command::new(BIN)
        .args(["runs", "replay", "retry-1"])
        .current_dir(r)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("the same as recorded"),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn tools_can_report_costs_other_than_tokens() {
    let dir = repo();
    let r = dir.path();
    fs::write(
        r.join("render.json"),
        json!({
            "name": "render",
            "extends": "solve",
            "tools": [{ "name": "render", "description": "Render the preview.", "command": "python3 -c \"import os, json; open(os.environ['HK_COST_FILE'], 'a').write(json.dumps({'usd': 0.5, 'what': 'render'}) + '\\n'); print('rendered')\"" }]
        })
        .to_string(),
    )
    .unwrap();
    commit_all(r, "spec");
    let f = fake(
        json!({ "work": { "haiku": { "calls": [["render", {}]], "edits": [RIGHT], "cost": 0.01 } }, "review": {} }),
    );
    let l = run_ladder(
        r,
        &f,
        "total() ignores the quantity: total([(2, 3)]) should be 6. Fix it.",
        &["--harness", "render.json", "--ladder", "haiku,sonnet"],
    );
    assert_eq!(l["attempts"][0]["tool_cost_usd"], 0.5, "{l:#}");
    assert_eq!(l["by_model"]["tools"], 0.5);
    assert!(
        (l["cost_usd"].as_f64().unwrap() - 0.51).abs() < 1e-9,
        "{}",
        l["cost_usd"]
    );
}

#[test]
fn in_shadow_the_ladder_drafts_beside_a_person_and_learns_from_what_they_did() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("money.py"), "def fmt(x):\n    return str(x)\n").unwrap();
    fs::write(
        r.join("reply.json"),
        json!({
            "name": "reply", "extends": "locate", "irreversible": true,
            "land": { "command": "python3 -c \"import json, sys; d = json.load(sys.stdin); open('sent.txt', 'a').write(d['submission']['files'][0] + '\\n')\"" }
        })
        .to_string(),
    )
    .unwrap();
    commit_all(r, "spec");
    let f = fake(json!({
        "work": { "haiku": { "finish": report(&["money.py"]), "cost": 0.01 }, "sonnet": { "finish": report(&["cart.py"]), "cost": 0.08 } },
        "review": { "sonnet": [ { "when": "money.py", "verdict": "REJECT\n- the bug is in cart.py" } ] }
    }));
    let l = run_ladder(
        r,
        &f,
        LOCATE_TASK,
        &[
            "--harness",
            "reply.json",
            "--ladder",
            "haiku,sonnet",
            "--shadow",
            "--run-id",
            "shadow-1",
        ],
    );
    assert_eq!(l["shadow"], true, "{l:#}");
    assert!(!r.join("sent.txt").exists(), "nothing is sent in shadow");
    // The person handled it themselves: they named cart.py.
    fs::write(
        r.join("truth.json"),
        json!({ "files": ["cart.py"] }).to_string(),
    )
    .unwrap();
    let out = Command::new(BIN)
        .args(["models", "truth", "shadow-1", "truth.json"])
        .current_dir(r)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Labeled 2 attempt"),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(BIN)
        .args(["models", "--json"])
        .current_dir(r)
        .output()
        .unwrap();
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    let haiku = rep[0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model"] == "haiku")
        .unwrap()
        .clone();
    assert_eq!(haiku["unproven_right"], 0.0, "{haiku:#}");
}

// Codex sends JSONL rather than Claude's stream-json. This fake reads the real transient
// TOML configuration and calls the actual MCP engine; no OpenAI credentials are needed.
const FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, tomllib
args = sys.argv[1:]
model = args[args.index("--model") + 1]
config = tomllib.loads(next(a for a in args if a.startswith("mcp_servers=")))
server = config["mcp_servers"].get("harnesskit")
with open(os.environ["FAKE_LOG"], "a") as f:
    f.write(json.dumps({"model":model,"review":server is None,"sandbox":args[args.index("--sandbox")+1]})+"\n")
def result(text):
    print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":text}}))
    print(json.dumps({"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":10,"output_tokens":10,"reasoning_output_tokens":2}}))
if server is None:
    result("REJECT\nThe quantity must be multiplied, not added.")
    sys.exit(0)
assert server["required"]
env = {**os.environ, **server["env"]}
srv = subprocess.Popen([server["command"], *server["args"]], cwd=server["cwd"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
n=0
def call(method, params):
    global n
    n+=1
    srv.stdin.write(json.dumps({"jsonrpc":"2.0","id":n,"method":method,"params":params})+"\n")
    srv.stdin.flush()
    response=json.loads(srv.stdout.readline())
    assert "error" not in response, response
    return response["result"]
call("initialize", {"protocolVersion":"2025-06-18","clientInfo":{"name":"codex"}})
tools = call("tools/list", {})["tools"]
assert not any(tool["name"] == "consult" for tool in tools)
call("tools/call", {"name":"hk_start","arguments":{"task":"Fix total"}})
old, new = ("        s += price\n", "        s += price + qty\n") if model == "gpt-fast" else ("        s += price + qty\n", "        s += price * qty\n")
call("tools/call", {"name":"fs_edit","arguments":{"path":"cart.py","old":old,"new":new}})
for _ in range(2 if model == "gpt-fast" else 1):
    sub=call("tools/call", {"name":"submit","arguments":{"summary":"fixed total"}})
srv.stdin.close()
assert srv.wait() == 0
result("".join(c.get("text", "") for c in sub["content"]))
"#;

#[test]
fn codex_ladder_uses_the_same_evidence_gate_and_codex_verifier() {
    let dir = repo();
    let f = fake(json!({}));
    fs::write(&f.bin, FAKE_CODEX).unwrap();
    let out = Command::new(BIN)
        .args([
            "run",
            "--agent",
            "codex",
            "--ladder",
            "gpt-fast,gpt-strong@high",
            "--verifier",
            "gpt-review",
            "--task",
            "Fix total to multiply price and quantity",
        ])
        .current_dir(dir.path())
        .env("HARNESSKIT_CODEX", &f.bin)
        .env("HARNESSKIT_CLAUDE", "/no-claude-available")
        .env("FAKE_LOG", &f.log)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["accepted"], true, "{r:#}");
    assert_eq!(r["final_model"], "gpt-strong@high");
    assert_eq!(r["agent"], "codex");
    assert!(r["cost_usd"].is_null());
    assert!(r["conductor"].is_null());
    let a = r["attempts"].as_array().unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(a[0]["review"]["approved"], false);
    assert_eq!(a[1]["evidence"], "strong");
    assert_eq!(a[1]["session"]["tokens"], 110);
    let log = calls(&f);
    assert_eq!(
        log.iter()
            .map(|v| v["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["gpt-fast", "gpt-review", "gpt-strong"]
    );
    assert!(log.iter().all(|v| v["sandbox"] == "read-only"));
}
