//! The session protocol: a host steps a run and answers its effects, in process and over stdio.

use hk_harness::session::{drive, Session};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// A model reply that calls one tool.
fn call(id: &str, name: &str, input: Value) -> Value {
    json!({ "result": { "message": { "role": "assistant", "parts": [{ "type": "tool_call", "id": id, "name": name, "input": input }] }, "stop": "tool_use", "usage": { "input_tokens": 50, "output_tokens": 10 }, "model": "" } })
}

fn data_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("orders.csv"), "id,customer,amount,status\n1,ana,10.5,paid\n2,ben,4,paid\n3,ana,7,refunded\n4,cy,20,paid\n").unwrap();
    dir
}

fn spec(root: &Path) -> Value {
    json!({
        "protocol": "hk-harness/1",
        "harness": "analyze",
        "root": root,
        "task": "What is the total amount of paid orders?",
        "model": { "ref": "openai-compatible:vllm/small-model", "host": true },
        "run_id": "s1",
        "host": {
            "tools": [{ "name": "fx_rate", "description": "The exchange rate to EUR.", "input_schema": { "type": "object", "properties": { "currency": { "type": "string" } }, "required": ["currency"] }, "read_only": true }],
            "checks": [{ "id": "answer.mentions_currency", "hard": false }],
            "providers": ["Business rules"],
            "land": true
        }
    })
}

#[test]
fn a_host_supplies_the_model_tools_checks_context_and_landing() {
    let dir = data_dir();
    let mut seen = Vec::new();
    let mut model_turn = 0;
    let result = drive(spec(dir.path()), |effect| {
        let kind = effect["kind"].as_str().unwrap().to_string();
        seen.push(kind.clone());
        match kind.as_str() {
            "provide" => json!("Amounts are in USD. Refunded orders do not count."),
            "model" => {
                model_turn += 1;
                let req = &effect["request"];
                // The kernel planned for the profile of the declared model: low temperature, a seed.
                assert_eq!(req["temperature"], json!(0.2));
                match model_turn {
                    1 => {
                        let first = req["messages"][0]["parts"][0]["text"].as_str().unwrap();
                        assert!(first.contains("Refunded orders do not count") && first.contains("Table orders (4 rows)"), "{first}");
                        assert!(req["tools"].as_array().unwrap().iter().any(|t| t["name"] == "fx_rate"));
                        call("c1", "fx_rate", json!({ "currency": "USD" }))
                    }
                    2 => call("c2", "data_sql", json!({ "query": "SELECT SUM(amount) FROM orders WHERE status = 'paid'" })),
                    3 => call("c3", "answer", json!({ "sql": "SELECT SUM(amount) FROM orders WHERE status = 'paid'", "answer": "34.5" })),
                    _ => call("c4", "answer", json!({ "sql": "SELECT SUM(amount) FROM orders WHERE status = 'paid'", "answer": "34.5 USD" })),
                }
            }
            "tool" => {
                assert_eq!(effect["name"], "fx_rate");
                json!("1 USD = 0.92 EUR")
            }
            "check" => {
                let a = effect["submission"]["answer"].as_str().unwrap();
                if a.contains("USD") { json!(true) } else { json!("Say which currency the amount is in.") }
            }
            "land" => {
                assert_eq!(effect["landed"]["answer"], "34.5 USD", "the preset's own landing ran first");
                json!({ "stored": true, "support": effect["support"] })
            }
            other => panic!("unexpected effect {other}"),
        }
    })
    .unwrap();
    assert_eq!(result["outcome"], "finished");
    assert_eq!(result["support"], "verified");
    assert_eq!(
        result["landed"],
        json!({ "stored": true, "support": "verified" })
    );
    assert_eq!(result["model"], "openai-compatible:vllm/small-model");
    assert!(result["environment"].as_str().unwrap().starts_with("data"));
    assert_eq!(
        seen.iter().filter(|k| *k == "check").count(),
        2,
        "the soft failure got one round of feedback"
    );
    assert!(dir.path().join(".harness/runs/s1/journal.jsonl").is_file());
    assert!(dir.path().join("answer.json").is_file());
}

#[test]
fn spec_and_host_errors_end_the_session_cleanly() {
    // A malformed spec is the first effect, not a crash.
    let mut s = Session::start(json!({ "harness": "solve" }));
    let e = s.next(None);
    assert_eq!(e["kind"], "error");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("invalid launch spec"),
        "{e}"
    );
    assert_eq!(s.next(None)["kind"], "error");

    // Host declarations without a host model are fine; a host model reply that is not a step result ends the run as an error.
    let dir = data_dir();
    let r = drive(spec(dir.path()), |e| match e["kind"].as_str().unwrap() {
        "model" => json!({ "nonsense": 1 }),
        "provide" => Value::Null,
        _ => Value::Null,
    })
    .unwrap();
    assert_eq!(r["outcome"], "error");
    assert!(
        r["reason"].as_str().unwrap().contains("not a step result"),
        "{r}"
    );

    // A host model error is classified: unsupported features are dropped and the run goes on.
    let dir = data_dir();
    let mut turn = 0;
    let r = drive(spec(dir.path()), |e| match e["kind"].as_str().unwrap() {
        "model" => {
            turn += 1;
            if turn == 1 {
                json!({ "error": { "kind": "unsupported", "feature": "seed", "message": "seed is not supported" } })
            } else {
                assert!(e["request"].get("seed").is_none(), "the seed is no longer sent");
                call("c", "answer", json!({ "sql": "SELECT 1", "answer": "1 USD" }))
            }
        }
        "check" => json!(true),
        _ => Value::Null,
    })
    .unwrap();
    assert_eq!(r["outcome"], "finished");
}

#[test]
fn cancel_stops_the_run_and_close_releases_the_engine() {
    let dir = data_dir();
    let mut s = Session::start(spec(dir.path()));
    let mut e = s.next(None);
    let mut models = 0;
    loop {
        let reply = match e["kind"].as_str().unwrap() {
            "done" => break,
            "error" => panic!("{e}"),
            "model" => {
                models += 1;
                if models == 2 {
                    s.cancel();
                }
                call(&format!("c{models}"), "data_tables", json!({}))
            }
            _ => Value::Null,
        };
        e = s.next(Some(reply));
    }
    assert_eq!(e["result"]["outcome"], "stopped");
    assert_eq!(e["result"]["reason"], "the run was cancelled");
    assert_eq!(models, 2);

    // Closing with an effect pending returns at once; the engine thread ends on its own.
    let dir = data_dir();
    let mut s = Session::start(spec(dir.path()));
    assert_eq!(s.next(None)["kind"], "provide");
    let started = std::time::Instant::now();
    drop(s);
    assert!(started.elapsed().as_secs() < 2);
}

#[test]
fn a_run_is_locked_against_a_second_process_and_progress_is_streamed() {
    let dir = data_dir();
    let mut sp = spec(dir.path());
    sp["progress"] = json!(true);
    sp["run_id"] = json!("locked");
    let mut first = Session::start(sp.clone());
    let e = first.next(None);
    assert_eq!(
        e["kind"], "event",
        "progress: the first journal event comes to the host"
    );
    assert_eq!(e["event"]["type"], "run.started");
    // The same run in a second session while the first holds it.
    let mut second = Session::start(sp);
    let e2 = second.next(None);
    assert_eq!(e2["kind"], "error");
    assert!(
        e2["message"].as_str().unwrap().contains("already running"),
        "{e2}"
    );
}

// ---------------------------------------------------------------------------------------------
// The same protocol over stdio, from another process.

struct Server {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    out: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start() -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_harnesskit"))
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            stdin,
            out,
            next_id: 1,
        }
    }
    fn send(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        )
        .unwrap();
        id
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
    }
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        let r = self.read();
        assert_eq!(r["id"], id);
        r
    }
}

#[test]
fn the_stdio_server_runs_concurrent_sessions_and_exits_when_stdin_closes() {
    let mut srv = Server::start();
    let init = srv.call("initialize", json!({ "client": "test" }));
    assert_eq!(init["result"]["protocol"], "hk-harness/1");
    assert!(init["result"]["presets"]
        .as_array()
        .unwrap()
        .contains(&json!("analyze")));

    let bad = {
        writeln!(srv.stdin, "not json").unwrap();
        srv.read()
    };
    assert_eq!(bad["error"]["code"], -32700);

    // Two runs side by side: answer their effects interleaved.
    let (a, b) = (data_dir(), data_dir());
    let mut spec_a = spec(a.path());
    spec_a["run_id"] = json!("a");
    let mut spec_b = spec(b.path());
    spec_b["run_id"] = json!("b");
    let ra = srv.call("session.start", spec_a);
    let rb = srv.call("session.start", spec_b);
    let (sa, sb) = (
        ra["result"]["session"].as_u64().unwrap(),
        rb["result"]["session"].as_u64().unwrap(),
    );
    assert_ne!(sa, sb);
    let mut pending = vec![
        (sa, ra["result"]["effect"].clone()),
        (sb, rb["result"]["effect"].clone()),
    ];
    let mut results = Vec::new();
    let mut turns = std::collections::HashMap::new();
    while let Some((sid, effect)) = pending.pop() {
        let reply = match effect["kind"].as_str().unwrap() {
            "done" => {
                results.push(effect["result"].clone());
                continue;
            }
            "error" => panic!("{effect}"),
            "model" => {
                let t = turns.entry(sid).or_insert(0);
                *t += 1;
                if *t == 1 {
                    call(
                        "c1",
                        "data_sql",
                        json!({ "query": "SELECT SUM(amount) AS total FROM orders WHERE status = 'paid'" }),
                    )
                } else {
                    call(
                        "c2",
                        "answer",
                        json!({ "sql": "SELECT SUM(amount) AS total FROM orders WHERE status = 'paid'", "answer": "34.5 USD" }),
                    )
                }
            }
            "check" => json!(true),
            "land" => Value::Null,
            _ => Value::Null,
        };
        let r = srv.call("session.next", json!({ "session": sid, "reply": reply }));
        pending.insert(0, (sid, r["result"]["effect"].clone()));
    }
    assert_eq!(results.len(), 2);
    assert!(results
        .iter()
        .all(|r| r["outcome"] == "finished" && r["support"] == "verified"));
    let ended = srv.call("session.next", json!({ "session": sa, "reply": null }));
    assert_eq!(ended["error"]["code"], -32004);

    // Closing stdin ends the server, even with a session waiting on the host.
    let c = data_dir();
    srv.call("session.start", spec(c.path()));
    drop(srv.stdin);
    let status = srv.child.wait().unwrap();
    assert!(status.success());
}
