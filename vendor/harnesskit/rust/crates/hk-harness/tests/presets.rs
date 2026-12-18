//! The presets end to end, on real temporary workspaces, with a scripted model.

use hk_harness::presets::{build, PresetOptions};
use hk_harness::spec;
use hk_kernel::adapters::scripted::Scripted;
use hk_kernel::journal::{Journal, MemStore};
use hk_kernel::message::parts_text;
use hk_kernel::{
    run, ModelHandle, ModelProfile, Models, Outcome, RunOptions, RunResult, StepRequest, Support,
};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

fn models(script: Scripted) -> (Models, Rc<Scripted>) {
    let s = Rc::new(script);
    (
        Models {
            main: ModelHandle {
                model: "scripted:test".into(),
                adapter: Box::new(s.clone()),
                profile: ModelProfile::default(),
            },
            advisor: None,
        },
        s,
    )
}

fn go(
    name: &str,
    root: &Path,
    task: &str,
    script: Scripted,
) -> (RunResult, Rc<Scripted>, Rc<MemStore>) {
    let (m, s) = models(script);
    let mut h = build(name, root, &m.main.profile, &PresetOptions::default()).unwrap();
    let store = Rc::new(MemStore::new());
    let mut j = Journal::open(Box::new(store.clone()), "t");
    let r = run(&mut h, &m, task, &mut j, &RunOptions::default()).unwrap();
    (r, s, store)
}

fn seen(req: &StepRequest) -> String {
    req.messages
        .last()
        .map(|m| parts_text(&m.parts))
        .unwrap_or_default()
}

fn first(req: &StepRequest) -> String {
    parts_text(&req.messages[0].parts)
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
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

fn python_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(r, "cart.py", "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n\n\ndef count(items):\n    return len(items)\n");
    write(
        r,
        "test_cart.py",
        "import unittest\nfrom cart import total, count\n\n\nclass CartTest(unittest.TestCase):\n    def test_total_uses_quantity(self):\n        self.assertEqual(total([(2, 3)]), 6)\n\n    def test_count(self):\n        self.assertEqual(count([(1, 1), (2, 2)]), 2)\n\n\nif __name__ == '__main__':\n    unittest.main()\n",
    );
    git_init(r);
    dir
}

const TASK: &str =
    "total() ignores the quantity: total([(2, 3)]) returns 2 and should return 6. Fix it.";

#[test]
fn solve_front_loads_context_forgives_the_edit_and_verifies_by_regression() {
    let dir = python_repo();
    let script = Scripted::new()
        // The edit has the wrong indentation and no surrounding lines: it still lands, re-indented.
        .call(
            "fs_edit",
            json!({"path": "cart.py", "old": "s += price", "new": "s += price * qty"}),
        )
        .call(
            "shell",
            json!({"command": "python3 -m unittest -q 2>&1 | tail -3"}),
        )
        .call(
            "submit",
            json!({"summary": "total() now multiplies price by quantity."}),
        );
    let (r, s, store) = go("solve", dir.path(), TASK, script);
    assert_eq!(r.outcome, Outcome::Finished, "{}", r.reason);
    assert_eq!(r.support, Some(Support::Verified));
    assert!(fs::read_to_string(dir.path().join("cart.py"))
        .unwrap()
        .contains("        s += price * qty\n"));
    let reqs = s.requests.borrow();
    let start = first(&reqs[0]);
    assert!(
        start.contains("cart.py") && start.contains("def total(items)"),
        "the code map is in the first message:\n{start}"
    );
    assert!(
        start.contains("Before your change 1 fail") && start.contains("test_total_uses_quantity"),
        "the baseline is in the first message:\n{start}"
    );
    assert!(
        seen(&reqs[1]).contains("Edited cart.py") && seen(&reqs[1]).contains("s += price * qty")
    );
    assert_eq!(
        r.landed.as_ref().unwrap()["solution"]["changed"],
        json!(["cart.py"])
    );
    let gates: Vec<String> = store
        .events()
        .iter()
        .filter(|e| e["type"] == "verify.result")
        .map(|e| {
            format!(
                "{}={}",
                e["data"]["gate"].as_str().unwrap(),
                e["data"]["status"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        gates,
        [
            "change.exists=pass",
            "change.parses=pass",
            "tests.regression=pass"
        ]
    );
}

#[test]
fn solve_blocks_only_on_objective_evidence() {
    let dir = python_repo();
    let script = Scripted::new()
        // Submitting with nothing changed.
        .call("submit", json!({"summary": "Done."}))
        // An edit that would not parse is refused and the file is untouched.
        .call("fs_edit", json!({"path": "cart.py", "old": "    return len(items)", "new": "    return len(items"}))
        // A change that fixes the task but breaks a test that passed before.
        .call("fs_write", json!({"path": "cart.py", "content": "def total(items):\n    return sum(p * q for p, q in items)\n\n\ndef count(items):\n    return 0\n"}))
        .call("submit", json!({"summary": "Rewrote the module."}))
        .call("fs_edit", json!({"path": "cart.py", "old": "    return 0", "new": "    return len(items)"}))
        .call("submit", json!({"summary": "total() multiplies by quantity; count() restored."}));
    let (r, s, _) = go("solve", dir.path(), TASK, script);
    assert_eq!(
        (r.outcome.clone(), r.support),
        (Outcome::Finished, Some(Support::Verified)),
        "{}",
        r.reason
    );
    let reqs = s.requests.borrow();
    assert!(seen(&reqs[1]).contains("No file in the workspace was changed"));
    let refused = seen(&reqs[2]);
    assert!(
        refused.contains("Not applied: the result would not parse"),
        "{refused}"
    );
    let regression = seen(&reqs[4]);
    assert!(
        regression.contains("passed before your change and fail now")
            && regression.contains("test_count"),
        "{regression}"
    );
    assert!(
        !regression.contains("test_total_uses_quantity"),
        "a test that failed before is not a regression"
    );
}

#[test]
fn locate_resolves_paths_fills_from_the_index_and_never_returns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(r, "shop/billing/invoice.py", "class Invoice:\n    def refund(self, amount):\n        \"\"\"Refund an invoice, applying the discount.\"\"\"\n        return amount - self.discount\n");
    write(
        r,
        "shop/billing/discount.py",
        "def apply_discount(total, percent):\n    return total * (1 - percent / 100)\n",
    );
    write(
        r,
        "shop/catalog/items.py",
        "def list_items():\n    return []\n",
    );
    write(r, "tests/test_invoice.py", "def test_refund():\n    pass\n");
    git_init(r);
    let task = "Refunds are charged twice when a discount applies: Invoice.refund subtracts the discount again.";

    let script = Scripted::new()
        .call("code_symbol", json!({"name": "Invoice.refund"}))
        // A list sent as one string, a bare file name and a path that does not exist.
        .call("report", json!({"files": "billing/invoice.py, nope/missing.py", "reason": "refund() subtracts the discount twice."}));
    let (res, s, _) = go("locate", r, task, script);
    assert_eq!(res.outcome, Outcome::Finished, "{}", res.reason);
    let start = first(&s.requests.borrow()[0]);
    assert!(start.contains("1. shop/billing/invoice.py"), "{start}");
    assert!(seen(&s.requests.borrow()[1]).contains("def refund(self, amount)"));
    let files: Value =
        serde_json::from_str(&fs::read_to_string(r.join("localization.json")).unwrap()).unwrap();
    let files: Vec<&str> = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    assert_eq!(
        files[0], "shop/billing/invoice.py",
        "the model's file is first, resolved to its real path"
    );
    assert!(
        files.len() > 1
            && !files.contains(&"nope/missing.py")
            && !files.iter().any(|f| f.starts_with("tests/")),
        "{files:?}"
    );
    assert_eq!(
        res.landed.as_ref().unwrap()["root_cause"][0]["locations"][0],
        "shop/billing/invoice.py"
    );
    // The tools cannot change anything.
    assert!(!s.requests.borrow()[0]
        .tools
        .iter()
        .any(|t| ["fs_edit", "fs_write", "shell"].contains(&t.name.as_str())));

    // A model that never reports still yields the index's ranking.
    fs::remove_file(r.join("localization.json")).unwrap();
    let (res, _, _) = go(
        "locate",
        r,
        task,
        Scripted::new()
            .say("I think it is the invoice.")
            .say("Yes.")
            .say("The invoice."),
    );
    assert_eq!(res.support, Some(Support::Unverified));
    let files: Value =
        serde_json::from_str(&fs::read_to_string(r.join("localization.json")).unwrap()).unwrap();
    assert_eq!(files["files"][0], "shop/billing/invoice.py");
}

fn corpus_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".harnesskit/corpus.json",
        r#"[
        {"url": "u/1", "title": "Vasilopita", "text": "Vasilopita is a New Year's Day bread or cake in Greece and many other areas in eastern Europe."},
        {"url": "u/2", "title": "Greece", "text": "Greece is a country in southeastern Europe. Its capital and largest city is Athens."},
        {"url": "u/3", "title": "Rosetta Stone", "text": "The Rosetta Stone is a granodiorite stele found in Egypt in 1799."},
        {"url": "u/4", "title": "Egypt", "text": "Egypt is a country in North Africa. Its capital is Cairo."}
    ]"#,
    );
    dir
}

#[test]
fn answer_shows_a_small_corpus_whole_rejects_non_answers_and_lands_a_clean_answer() {
    let dir = corpus_dir();
    let task = "What is the capital of the country where Vasilopita is a New Year's Day bread?";
    let script = Scripted::new()
        .call("answer", json!({"steps": ["Where is Vasilopita from?"], "answer": "Not specified in the passages."}))
        // The final answer is not the last step's.
        .call("answer", json!({"steps": [{"fact": "Which country has Vasilopita?", "passage": "P1", "answer": "Greece"}, {"fact": "What is its capital?", "passage": "P2", "answer": "Athens"}], "answer": "Greece"}))
        .call("answer", json!({"steps": [{"fact": "Which country has Vasilopita?", "passage": "P1", "answer": "Greece"}, {"fact": "What is its capital?", "passage": "P2", "answer": "Athens"}], "answer": "Answer: athens [P2]."}));
    let (r, s, _) = go("answer", dir.path(), task, script);
    assert_eq!(
        (r.outcome.clone(), r.support),
        (Outcome::Finished, Some(Support::Verified)),
        "{}",
        r.reason
    );
    let reqs = s.requests.borrow();
    let start = first(&reqs[0]);
    assert!(
        start.contains("All 4 passages")
            && start.contains("[P2] Greece")
            && start.contains("Cairo"),
        "{start}"
    );
    assert!(
        start.find("Vasilopita is a New Year").unwrap() < start.find("Rosetta Stone is").unwrap(),
        "relevant passages come first"
    );
    assert!(seen(&reqs[1]).contains("That is not an answer"));
    assert!(seen(&reqs[2]).contains("is not the answer of your last step"));
    assert_eq!(
        fs::read_to_string(dir.path().join("ANSWER.txt")).unwrap(),
        "Athens\n"
    );
    assert_eq!(r.landed.as_ref().unwrap()["answer"], "Athens");
}

#[test]
fn analyze_grounds_the_answer_in_a_query_that_runs() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "orders.csv", "id,customer,amount,status\n1,ana,10.5,paid\n2,ben,4,paid\n3,ana,7,refunded\n4,cy,20,paid\n");
    let task = "What is the total amount of paid orders?";
    let script = Scripted::new()
        .call("data_profile", json!({"table": "orders"}))
        .call("answer", json!({"sql": "SELECT SUM(amount) FROM order WHERE status = 'paid'", "answer": "34.5"}))
        .call("data_sql", json!({"query": "SELECT SUM(amount) AS total FROM orders WHERE status = 'paid'"}))
        .call("answer", json!({"sql": "SELECT SUM(amount) AS total FROM orders WHERE status = 'paid'", "answer": "The paid orders total 34.5."}));
    let (r, s, _) = go("analyze", dir.path(), task, script);
    assert_eq!(
        (r.outcome.clone(), r.support),
        (Outcome::Finished, Some(Support::Verified)),
        "{}",
        r.reason
    );
    let reqs = s.requests.borrow();
    assert!(
        first(&reqs[0]).contains("Table orders (4 rows)")
            && first(&reqs[0]).contains("e.g. 1 | ana | 10.5 | paid")
    );
    assert!(seen(&reqs[1]).contains("most common: paid (3), refunded (1)"));
    assert!(seen(&reqs[2]).contains("The final query does not run"));
    assert!(seen(&reqs[3]).contains("total\n34.5\n[1 row]"));
    let out: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("answer.json")).unwrap()).unwrap();
    assert_eq!(out["answer"], "The paid orders total 34.5.");
}

#[test]
fn a_spec_file_defines_a_harness_with_tools_checks_and_landing_as_commands() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "inventory.txt", "widgets 12\ngadgets 3\n");
    let spec_dir = tempfile::tempdir().unwrap();
    write(
        spec_dir.path(),
        "stock.json",
        r#"{
          "name": "stock",
          "instructions": "You answer questions about stock levels.",
          "environment": {"kind": "workspace", "read_only": true, "code_index": false},
          "tools": [{"name": "stock_level", "description": "Units in stock for an item.", "read_only": true,
                     "input_schema": {"type": "object", "properties": {"item": {"type": "string"}}, "required": ["item"]},
                     "command": "item=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"item\"])'); grep \"^$item \" inventory.txt | cut -d' ' -f2"}],
          "finish": {"name": "reply", "schema": {"type": "object", "properties": {"units": {"type": "integer"}}, "required": ["units"]}},
          "checks": [
            {"id": "units.positive", "hard": true, "kind": "negative", "command": "python3 -c 'import json,sys; u=json.load(sys.stdin)[\"units\"]; print(\"units cannot be negative\") if u < 0 else None; sys.exit(1 if u < 0 else 0)'"},
            {"id": "units.style", "command": "sh \"$HK_SPEC_DIR/never.sh\""}
          ],
          "advisory": ["units.style"],
          "land": {"command": "python3 -c 'import json,sys; d=json.load(sys.stdin); open(\"units.txt\",\"w\").write(str(d[\"submission\"][\"units\"])); print(json.dumps({\"units\": d[\"submission\"][\"units\"], \"support\": d[\"support\"]}))'"},
          "budgets": {"max_steps": 8},
          "memory": "none"
        }"#,
    );
    write(
        spec_dir.path(),
        "never.sh",
        "echo 'not to my taste'; exit 1\n",
    );
    let path = spec_dir.path().join("stock.json");
    let (m, s) = models(
        Scripted::new()
            .call("stock_level", json!({"item": "gadgets"}))
            .call("reply", json!({"units": "-3"}))
            .call("reply", json!({"units": 3})),
    );
    let mut h = spec::build(
        spec::load(&path).unwrap(),
        &path,
        root,
        &m.main.profile,
        &PresetOptions::default(),
    )
    .unwrap();
    assert_eq!(h.budgets.max_steps, 8);
    let mut j = Journal::in_memory("t");
    let r = run(
        &mut h,
        &m,
        "How many gadgets are in stock?",
        &mut j,
        &RunOptions::default(),
    )
    .unwrap();
    assert_eq!(r.outcome, Outcome::Finished, "{}", r.reason);
    // The advisory check failed and did not block; the result says so.
    assert_eq!(r.support, Some(Support::Partial));
    let reqs = s.requests.borrow();
    assert_eq!(seen(&reqs[1]).trim(), "3");
    assert!(seen(&reqs[2]).contains("units cannot be negative"));
    assert_eq!(fs::read_to_string(root.join("units.txt")).unwrap(), "3");
    assert_eq!(r.landed, Some(json!({"units": 3, "support": "partial"})));
    assert!(
        reqs[0].tools.iter().any(|t| t.name == "fs_view")
            && !reqs[0].tools.iter().any(|t| t.name == "note")
    );
    // A spec with an unknown field is rejected, not half-read.
    write(
        spec_dir.path(),
        "bad.json",
        r#"{"name": "x", "instructions": "y", "checkz": []}"#,
    );
    assert!(spec::load(&spec_dir.path().join("bad.json")).is_err());
}

#[test]
fn the_command_runs_a_preset_and_resumes_from_its_journal() {
    let dir = python_repo();
    let script = tempfile::NamedTempFile::new().unwrap();
    fs::write(
        script.path(),
        json!([
            {"call": {"name": "fs_edit", "input": {"path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n"}}},
            {"call": {"name": "submit", "input": {"summary": "Multiply by quantity."}}}
        ])
        .to_string(),
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_harnesskit");
    let run_once = || {
        Command::new(bin)
            .args(["run", "--harness", "solve", "--root"])
            .arg(dir.path())
            .args(["--task", TASK, "--run-id", "cli-1", "--model"])
            .arg(format!("scripted:{}", script.path().display()))
            .output()
            .unwrap()
    };
    let out = run_once();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["outcome"], "finished");
    assert_eq!(result["support"], "verified");
    let run_dir = dir.path().join(".harness/runs/cli-1");
    assert!(
        run_dir.join("journal.jsonl").is_file()
            && run_dir.join("case.json").is_file()
            && run_dir.join("result.json").is_file()
    );
    let lines = fs::read_to_string(run_dir.join("journal.jsonl"))
        .unwrap()
        .lines()
        .count();
    // The harness's files do not show up as changes to the repository.
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "M cart.py");
    // Running the same run id again replays the journal: same result, nothing appended.
    let again = run_once();
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let result2: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(result2["submission"], result["submission"]);
    assert_eq!(
        fs::read_to_string(run_dir.join("journal.jsonl"))
            .unwrap()
            .lines()
            .count(),
        lines
    );
}

/// Found by the engine-2 memory eval: the engine remembered a test command that never ran a test
/// in the project, as an active fact every later run was told. Now the project's own runner is
/// detected, and only a command seen to run tests is remembered.
#[test]
fn only_a_test_command_that_ran_is_remembered_and_the_projects_runner_comes_first() {
    let lesson_of = |files: &[(&str, &str)], script: Scripted| {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        for (p, t) in files {
            write(r, p, t);
        }
        if r.join("check").exists() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(r.join("check"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        git_init(r);
        let (m, _) = models(script);
        let mut h = build("solve", r, &m.main.profile, &PresetOptions::default()).unwrap();
        let mut j = Journal::open(Box::new(Rc::new(MemStore::new())), "t");
        let res = run(&mut h, &m, TASK, &mut j, &RunOptions::default()).unwrap();
        let sub = res.submission.clone().unwrap_or(json!({}));
        let lessons =
            (h.lessons.as_mut().unwrap())(&sub, res.support.unwrap_or(Support::Unverified));
        (
            res.support,
            lessons.into_iter().map(|l| l.text).collect::<Vec<_>>(),
        )
    };
    let env_tests = "import os\nif os.environ.get('CART_ENV') != 'test':\n    raise RuntimeError('cart: unconfigured environment')\n";
    let cart = "def total(items):\n    s = 0\n    for price, qty in items:\n        s += price\n    return s\n";
    let test = "import unittest\nfrom cart import total\n\n\nclass T(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total([(2, 3)]), 6)\n";
    let fix = || {
        Scripted::new().call("fs_edit", json!({"path": "cart.py", "old": "        s += price\n", "new": "        s += price * qty\n"}))
    };
    // The project's runner is found and remembered.
    let (support, lessons) = lesson_of(
        &[
            ("cart.py", cart),
            ("tests/__init__.py", env_tests),
            ("tests/test_cart.py", test),
            (
                "check",
                "#!/bin/sh\nCART_ENV=test exec python3 -m unittest discover -s tests -t . \"$@\"\n",
            ),
        ],
        fix().call("submit", json!({"summary": "qty"})),
    );
    assert_eq!(support, Some(Support::Verified));
    assert_eq!(
        lessons,
        vec!["The tests of this repository run with `./check`."]
    );
    // No runner to detect, and the generic command cannot run: nothing is remembered unless the
    // agent names a command that runs.
    let files = [
        ("cart.py", cart),
        ("tests/__init__.py", env_tests),
        ("tests/test_cart.py", test),
    ];
    let (_, lessons) = lesson_of(&files, fix().call("submit", json!({"summary": "qty"})));
    assert!(lessons.is_empty(), "{lessons:?}");
    let (support, lessons) = lesson_of(&files, fix().call("submit", json!({"summary": "qty", "test_command": "CART_ENV=test python3 -m unittest discover -s tests -t ."})));
    assert_eq!(support, Some(Support::Verified));
    assert_eq!(lessons, vec!["The tests of this repository run with `CART_ENV=test python3 -m unittest discover -s tests -t .`."]);
}
