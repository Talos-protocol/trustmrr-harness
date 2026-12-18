//! Process-level tests: the real `hk-engine` binary over stdio and on the command line.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_hk-engine");

fn workspace() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("app")).unwrap();
    fs::write(d.path().join("app/__init__.py"), "").unwrap();
    fs::write(
        d.path().join("app/billing.py"),
        "class Invoice:\n    def total(self):\n        return sum(self.lines)\n\n\ndef send_invoice(inv):\n    return inv.total()\n",
    )
    .unwrap();
    d
}

/// Send requests one at a time over a live process and collect the responses.
fn converse(root: &Path, mode: &str, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(BIN)
        .args([
            mode,
            "--root",
            root.to_str().unwrap(),
            "--no-persist",
            "--refresh-interval-ms",
            "0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut replies = Vec::new();
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        if r.get("id").is_some() {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            replies.push(serde_json::from_str(&line).unwrap());
        }
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "daemon exited with {status}");
    replies
}

#[test]
fn json_rpc_session_over_stdio() {
    let d = workspace();
    let r =
        |id: u64, m: &str, p: Value| json!({"jsonrpc": "2.0", "id": id, "method": m, "params": p});
    let out = converse(
        d.path(),
        "serve",
        &[
            r(1, "initialize", json!({})),
            r(
                2,
                "code.locate",
                json!({"query": "invoice total is wrong when sending"}),
            ),
            r(
                3,
                "code.expand",
                json!({"id": "app/billing.py::Invoice.total", "direction": "in", "edges": ["calls"]}),
            ),
            r(4, "shutdown", Value::Null),
        ],
    );
    assert_eq!(out[0]["result"]["protocol"], "hk-engine/1");
    assert_eq!(out[1]["result"]["files"][0]["path"], "app/billing.py");
    assert_eq!(
        out[2]["result"]["hits"][0]["unit"]["qualname"],
        "send_invoice"
    );
    assert!(out[3]["result"].is_null());
}

#[test]
fn edits_between_requests_are_seen() {
    let d = workspace();
    let mut child = Command::new(BIN)
        .args([
            "serve",
            "--root",
            d.path().to_str().unwrap(),
            "--no-persist",
            "--refresh-interval-ms",
            "0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |v: Value| -> Value {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
    let before = ask(
        json!({"jsonrpc": "2.0", "id": 2, "method": "code.symbol", "params": {"name": "refund"}}),
    );
    assert_eq!(before["result"]["units"].as_array().unwrap().len(), 0);
    fs::write(
        d.path().join("app/refunds.py"),
        "def refund(inv):\n    return -inv.total()\n",
    )
    .unwrap();
    let after = ask(
        json!({"jsonrpc": "2.0", "id": 3, "method": "code.symbol", "params": {"name": "refund"}}),
    );
    assert_eq!(after["result"]["units"][0]["id"], "app/refunds.py::refund");
    assert_ne!(
        before["result"]["index_hash"],
        after["result"]["index_hash"]
    );
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn mcp_session_over_stdio() {
    let d = workspace();
    let out = converse(
        d.path(),
        "mcp",
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "code_symbol", "arguments": {"name": "Invoice.total"}}}),
        ],
    );
    assert_eq!(out[0]["result"]["serverInfo"]["name"], "hk-engine");
    assert_eq!(out[1]["result"]["isError"], false);
    assert!(out[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("app/billing.py::Invoice.total"));
}

#[test]
fn command_line() {
    let d = workspace();
    let root = d.path().to_str().unwrap();
    let run = |args: &[&str]| {
        let o = Command::new(BIN)
            .args(args)
            .args(["--root", root])
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8(o.stdout).unwrap(),
            String::from_utf8(o.stderr).unwrap(),
        )
    };
    let (ok, out, _) = run(&["index"]);
    assert!(ok);
    let stats: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(stats["files"], 2);
    assert!(d.path().join(".harness/index/context.base").exists());
    assert!(d.path().join(".harness/index/context.log").exists());
    let (ok, out, _) = run(&["index"]);
    assert!(ok);
    let again: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(again["last_refresh"]["from_snapshot"], true);
    assert_eq!(again["index_hash"], stats["index_hash"]);

    let (ok, out, _) = run(&["locate", "--query", "send invoice"]);
    assert!(ok);
    let loc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(loc["units"][0]["qualname"], "send_invoice");
    let (ok, out, _) = run(&["map", "--query", "invoice", "--budget-tokens", "200"]);
    assert!(ok && out.starts_with("app/billing.py\n"));
    let (ok, out, _) = run(&["slice", "app/billing.py::Invoice", "--form", "skeleton"]);
    assert!(ok);
    assert_eq!(out, "1: class Invoice\n    2: def total(self)\n");
    let (ok, _, err) = run(&["slice", "app/billing.py::Nope"]);
    assert!(!ok && err.contains("unknown unit id"));
    let (ok, _, err) = run(&["locate"]);
    assert!(!ok && err.contains("--query"));

    // Memory from the command line: nothing yet, then what a session wrote.
    let (ok, out, _) = run(&["memory", "stats"]);
    assert!(ok);
    let st: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(st["items"], 0);
    let out = converse_persist(
        d.path(),
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "memory.remember", "params": {"draft": {"kind": "procedure", "text": "Run the invoice tests with pytest -k invoice.", "provenance": {"run_id": "r1", "source": "human"}}}}),
        ],
    );
    assert_eq!(out[1]["result"]["results"][0]["status"], "added");
    let (ok, out, _) = run(&["memory", "search", "--query", "how to run invoice tests"]);
    assert!(ok);
    let found: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        found["hits"][0]["text"],
        "Run the invoice tests with pytest -k invoice."
    );
    let (ok, out, _) = run(&[
        "pack",
        "--query",
        "invoice total tests",
        "--budget-tokens",
        "400",
    ]);
    assert!(
        ok && out.contains("Relevant code") && out.contains("pytest -k invoice"),
        "{out}"
    );
    let (ok, out, _) = run(&["memory", "list"]);
    assert!(ok && out.contains("pytest"));
}

/// Like `converse` but with persistence on, so later commands see what the session wrote.
fn converse_persist(root: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(BIN)
        .args(["serve", "--root", root.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut replies = Vec::new();
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        replies.push(serde_json::from_str(&line).unwrap());
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    replies
}

#[test]
fn a_writer_killed_mid_batch_leaves_all_or_nothing() {
    let d = workspace();
    let root = d.path().to_str().unwrap();
    let drafts: Vec<Value> = (0..3000)
        .map(|i| json!({"kind": "message", "text": format!("message number {i} about invoices"), "session": format!("s{}", i % 50), "provenance": {"run_id": "bulk", "source": "import"}}))
        .collect();
    for round in 0..5 {
        let mut child = Command::new(BIN)
            .args(["serve", "--root", root])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})
        )
        .unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "memory.remember", "params": {"drafts": drafts, "now": format!("2026-12-0{}T00:00:00Z", round + 1)}})).unwrap();
        stdin.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5 + 7 * round as u64));
        let _ = child.kill();
        let _ = child.wait();

        let out = Command::new(BIN)
            .args(["memory", "stats", "--root", root])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let st: Value = serde_json::from_slice(&out.stdout).unwrap();
        let items = st["items"].as_u64().unwrap();
        assert!(
            items == 0 || items == 3000,
            "round {round}: {items} items: a batch is written whole or not at all"
        );
        assert_eq!(
            st["store"]["ops"].as_u64().unwrap_or(0),
            st["snapshot"]["seq"].as_u64().unwrap()
        );
    }
}

#[test]
fn evidence_over_json_rpc() {
    let d = workspace();
    let r =
        |id: u64, m: &str, p: Value| json!({"jsonrpc": "2.0", "id": id, "method": m, "params": p});
    let docs = json!([
        {"url": "u/ktrp", "title": "KTRP (AM)", "text": "KTRP (1450 AM) is a radio station licensed to serve the community of Notus, Idaho, United States."},
        {"url": "u/notus", "title": "Notus, Idaho", "text": "Notus is a small rural city in Canyon County, Idaho, United States. The population was 531 at the 2010 census."},
        {"url": "u/minsk", "title": "Minsk Region", "text": "Minsk Region is one of the regions of Belarus. Its administrative center is Minsk."}
    ]);
    let reg = json!({"question": "What administrative entity includes the place KTRP is licensed to?", "items": []});
    let out = converse(
        d.path(),
        "serve",
        &[
            r(1, "initialize", json!({})),
            r(2, "evidence.add", json!({"collection": "q1", "docs": docs})),
            r(
                3,
                "evidence.search",
                json!({"collection": "q1", "query": "KTRP licensed community", "k": 2}),
            ),
            r(
                4,
                "evidence.register",
                json!({"register": reg, "op": {"op": "add", "text": "Where is KTRP licensed?"}}),
            ),
            r(
                5,
                "evidence.register",
                json!({"register": {"question": "q", "items": [{"id": "R1", "text": "Where is KTRP licensed?", "status": "pending"}]}, "collection": "q1", "op": {"op": "resolve", "id": "R1", "answer": "Notus, Idaho", "evidence": ["u/ktrp#0"]}}),
            ),
            r(
                6,
                "evidence.read",
                json!({"collection": "q1", "refs": ["u/ktrp"]}),
            ),
            r(
                7,
                "evidence.register",
                json!({"register": {"question": "q", "items": [{"id": "R1", "text": "Where is KTRP licensed?", "status": "pending"}, {"id": "R2", "text": "Which county includes it?", "status": "pending", "depends_on": ["R1"]}]}, "collection": "q1", "op": {"op": "resolve", "id": "R1", "answer": "Notus, Idaho", "evidence": ["u/ktrp#0"]}}),
            ),
            r(
                8,
                "evidence.search",
                json!({"collection": "q1", "query": "Which county includes it?", "carry": ["Notus, Idaho"], "unread_only": true, "k": 1}),
            ),
            r(9, "evidence.stats", json!({"collection": "q1"})),
            r(
                10,
                "evidence.search",
                json!({"collection": "nope", "query": "x"}),
            ),
            r(11, "shutdown", Value::Null),
        ],
    );
    assert_eq!(out[1]["result"]["added"], 3);
    assert_eq!(out[2]["result"]["hits"][0]["url"], "u/ktrp");
    assert_eq!(out[3]["result"]["next"]["item"]["id"], "R1");
    // Citing a passage before reading it breaks the register's rules.
    assert_eq!(out[4]["error"]["code"], -32007);
    assert!(out[4]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not read yet"));
    assert_eq!(out[5]["result"]["passages"][0]["read"], true);
    // R2 is next and carries R1's answer; its search finds the Notus paragraph.
    assert_eq!(out[6]["result"]["next"]["item"]["id"], "R2");
    assert_eq!(out[6]["result"]["next"]["carry"][0], "Notus, Idaho");
    assert_eq!(out[7]["result"]["hits"][0]["url"], "u/notus");
    assert_eq!(out[8]["result"]["documents"], 3);
    assert_eq!(out[9]["error"]["code"], -32006);
}
