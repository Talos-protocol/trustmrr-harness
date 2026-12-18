//! The `build` kit and `harnesskit kit check`, driven by a scripted model: the interview is
//! asked and recorded, nothing is built on a guess, and a kit is handed over only once it is
//! proven and every decision names its source.

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_harnesskit");

fn run(dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> (i32, String, String) {
    let mut child = Command::new(BIN)
        .args(args)
        .current_dir(dir)
        .env_remove("HARNESSKIT_LAUNCHER")
        .env_remove("HK_ASK")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

fn write(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const KIT: &str = ".harness/kits/titles";

/// The files of a small kit: a title must be short, and it is saved to a file.
fn kit_files(requirements: Value) -> Vec<(String, String)> {
    let spec = json!({
        "name": "titles",
        "instructions": "Write a title for the article in the task. At most 60 characters.",
        "environment": { "kind": "none" },
        "finish": { "name": "title", "schema": { "type": "object", "required": ["title"], "additionalProperties": false,
            "properties": { "title": { "type": "string", "minLength": 1 } } } },
        "checks": [ { "id": "length", "hard": true, "proof": true, "command": "sh \"$HK_SPEC_DIR/length.sh\"" } ],
        "land": { "command": "sh \"$HK_SPEC_DIR/save.sh\"" }
    });
    let tests = json!({
        "checks": [
            { "check": "length", "name": "short", "submission": { "title": "Ten ways to ship" }, "expect": "pass" },
            { "check": "length", "name": "long", "submission": { "title": "x".repeat(80) }, "expect": "fail", "feedback_contains": "60" }
        ],
        "runs": [ { "name": "a long title is refused, then fixed", "task": "An article about shipping.",
            "script": [ { "call": { "name": "title", "input": { "title": "y".repeat(90) } } },
                        { "call": { "name": "title", "input": { "title": "Shipping" } } } ],
            "expect": { "outcome": "finished", "support": "verified" }, "land": true } ]
    });
    vec![
        (format!("{KIT}/kit.json"), spec.to_string()),
        (format!("{KIT}/length.sh"), "n=$(sed 's/.*\"title\": *\"\\([^\"]*\\)\".*/\\1/' | tr -d '\\n' | wc -c)\nif [ \"$n\" -gt 60 ]; then echo \"The title has $n characters; the limit is 60.\"; exit 1; fi\n".into()),
        (format!("{KIT}/save.sh"), "if [ \"$HK_DRY_RUN\" = 1 ]; then echo '{\"dry_run\": true}'; exit 0; fi\ncat > title.json; echo '{\"saved\": \"title.json\"}'\n".into()),
        (format!("{KIT}/tests.json"), tests.to_string()),
        (format!("{KIT}/requirements.json"), requirements.to_string()),
        (format!("{KIT}/README.md"), "# titles\n\nRun: `harnesskit run --harness .harness/kits/titles/kit.json --task …`\nAfter a change: `harnesskit kit check .harness/kits/titles/kit.json`\n".into()),
    ]
}

fn traced() -> Value {
    json!({ "need": "", "decisions": [
        { "decision": "A title longer than 60 characters is refused", "where": "checks.length", "source": "answer:limit" },
        { "decision": "The kit writes titles", "source": "need", "quote": "titles for our articles" },
        { "decision": "The person approved the design", "source": "answer:design" } ] })
}

fn call(name: &str, input: Value) -> Value {
    json!({ "call": { "name": name, "input": input } })
}

fn writes(files: Vec<(String, String)>) -> Vec<Value> {
    files
        .into_iter()
        .map(|(path, content)| call("fs_write", json!({ "path": path, "content": content })))
        .collect()
}

const NEED: &str = "Write titles for our articles";

fn build(
    dir: &Path,
    script: Vec<Value>,
    stdin: &str,
    ask: &str,
    extra: &[&str],
) -> (i32, String, String) {
    write(dir, "script.json", &Value::Array(script).to_string());
    let model = format!("scripted:{}", dir.join("script.json").display());
    let mut args = vec!["build", "--model", &model, "--sandbox", "none"];
    args.extend_from_slice(extra);
    run(dir, &args, stdin, &[("HK_ASK", ask)])
}

#[test]
fn an_interview_then_a_proven_kit() {
    let dir = tempfile::tempdir().unwrap();
    let mut script = vec![
        call(
            "ask_user",
            json!({ "id": "limit", "question": "How long may a title be?", "why": "the length check", "options": ["60 characters", "80 characters"] }),
        ),
        call(
            "ask_user",
            json!({ "id": "design", "question": "I will build a kit that writes one title and refuses any over 60 characters. Build it?", "options": ["Yes, build it", "No, I want changes"] }),
        ),
    ];
    // The first requirements cite an answer nobody gave: kit_check says so, and it is fixed.
    script.extend(writes(kit_files(json!({ "decisions": [
        { "decision": "Titles are saved as JSON", "source": "answer:format" } ] }))));
    script.push(call(
        "kit_check",
        json!({ "spec": format!("{KIT}/kit.json") }),
    ));
    script.push(call(
        "fs_write",
        json!({ "path": format!("{KIT}/requirements.json"), "content": traced().to_string() }),
    ));
    script.push(call("deliver", json!({ "status": "built", "kit": format!("{KIT}/kit.json"), "summary": "A kit that writes one title per article and refuses titles over 60 characters." })));

    let (code, out, err) = build(dir.path(), script, "1\n1\n", "stdin", &[NEED, "--json"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(
        err.contains("How long may a title be?") && err.contains("1) 60 characters"),
        "{err}"
    );
    assert!(
        err.contains("Built and proven: .harness/kits/titles/kit.json"),
        "{err}"
    );
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["support"], "verified", "{out}");
    assert_eq!(result["landed"]["status"], "built");

    // The interview moved to the kit it produced, with the answers as the person gave them.
    let interview: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join(KIT).join("interview.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(interview["need"], NEED);
    assert_eq!(interview["questions"][0]["answer"], "60 characters");
    assert_eq!(interview["questions"][1]["answer"], "Yes, build it");
    assert!(!dir.path().join(".harness/build/interview.json").exists());

    // The journal shows the failed proof the model had to fix.
    let journal = std::fs::read_to_string(result["journal"].as_str().unwrap()).unwrap();
    assert!(
        journal.contains("which nobody gave"),
        "kit_check did not report the untraced decision"
    );

    // The handed-over kit proves itself standalone, and really runs.
    let spec = format!("{KIT}/kit.json");
    let (code, out, _) = run(
        dir.path(),
        &["kit", "check", &spec, "--strict", "--traced"],
        "",
        &[],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("3 decisions, each with its source") && out.contains("The kit works."),
        "{out}"
    );
    assert!(
        !dir.path().join("title.json").exists(),
        "trying the kit landed for real"
    );
}

#[test]
fn with_nobody_there_it_stops_for_answers_and_continues_with_them() {
    let dir = tempfile::tempdir().unwrap();
    let ask = vec![
        call(
            "ask_user",
            json!({ "id": "limit", "question": "How long may a title be?" }),
        ),
        call(
            "ask_user",
            json!({ "id": "design", "question": "Build a kit that refuses titles over the limit?", "options": ["Yes, build it", "No, I want changes"] }),
        ),
        call(
            "deliver",
            json!({ "status": "needs_answers", "summary": "I need the length limit and your go-ahead on the design." }),
        ),
    ];
    let (code, _, err) = build(dir.path(), ask, "", "nobody", &[NEED]);
    assert_eq!(code, 3, "{err}");
    assert!(
        err.contains("needs 2 answers") && err.contains("limit: How long may a title be?"),
        "{err}"
    );
    assert!(!dir.path().join(KIT).exists(), "it built without answers");

    // An answer for a question that was never asked is refused, not silently dropped.
    write(dir.path(), "answers.json", r#"{"colour": "blue"}"#);
    let (code, _, err) = run(
        dir.path(),
        &[
            "build",
            "--answers",
            "answers.json",
            "--model",
            "scripted:none",
        ],
        "",
        &[("HK_ASK", "nobody")],
    );
    assert_eq!(code, 2);
    assert!(
        err.contains("no question `colour`") && err.contains("limit"),
        "{err}"
    );

    // With the answers, the same need continues: the questions are not asked again.
    write(
        dir.path(),
        "answers.json",
        r#"{"limit": "60 characters", "design": "Yes, build it"}"#,
    );
    let mut script = vec![call(
        "ask_user",
        json!({ "id": "limit", "question": "How long may a title be?" }),
    )];
    script.extend(writes(kit_files(traced())));
    script.push(call("deliver", json!({ "status": "built", "kit": format!("{KIT}/kit.json"), "summary": "A kit that writes one title per article, 60 characters at most." })));
    let (code, _, err) = build(
        dir.path(),
        script,
        "",
        "nobody",
        &["--answers", "answers.json"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("2 answers recorded") && err.contains("continuing the interview"),
        "{err}"
    );
    assert!(err.contains("Built and proven"), "{err}");
}

#[test]
fn a_kit_nobody_approved_or_that_does_not_work_is_not_handed_over() {
    let dir = tempfile::tempdir().unwrap();
    // No design question, and a check with no failing sample.
    let mut files = kit_files(
        json!({ "decisions": [ { "decision": "The kit writes titles", "source": "need", "quote": "titles for our articles" } ] }),
    );
    let tests = json!({ "checks": [ { "check": "length", "submission": { "title": "ok" }, "expect": "pass" } ] });
    files
        .iter_mut()
        .find(|(p, _)| p.ends_with("tests.json"))
        .unwrap()
        .1 = tests.to_string();
    let mut script = writes(files);
    let deliver = call(
        "deliver",
        json!({ "status": "built", "kit": format!("{KIT}/kit.json"), "summary": "A kit that writes one title per article." }),
    );
    script.extend(std::iter::repeat_n(deliver, 5));
    let (code, out, err) = build(dir.path(), script, "", "nobody", &[NEED, "--json"]);
    assert_eq!(code, 1, "{err}");
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["support"], "rejected", "{out}");
    let journal = std::fs::read_to_string(result["journal"].as_str().unwrap()).unwrap();
    assert!(
        journal.contains("The person never saw the design"),
        "the unconfirmed design was not refused"
    );
    assert!(!dir.path().join(KIT).join("interview.json").exists());
    assert!(
        err.contains("stopped before a kit passed its checks"),
        "{err}"
    );

    // With the design approved, the kit itself is what stands in the way.
    let mut script = vec![call(
        "ask_user",
        json!({ "id": "design", "question": "Build it?" }),
    )];
    script.extend(std::iter::repeat_n(call("deliver", json!({ "status": "built", "kit": format!("{KIT}/kit.json"), "summary": "A kit that writes one title per article!" })), 2));
    let (code, out, _) = build(dir.path(), script, "yes\n", "stdin", &[NEED, "--json"]);
    assert_eq!(code, 1);
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["support"], "rejected");
    let journal = std::fs::read_to_string(result["journal"].as_str().unwrap()).unwrap();
    for said in ["no sample it fails", "no scripted run"] {
        assert!(journal.contains(said), "kit check did not say: {said}");
    }
}

#[test]
fn kit_check_catches_what_would_bite_later() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out, _) = run(dir.path(), &["kit", "new", "demo"], "", &[]);
    assert_eq!(code, 0);
    let spec = ".harness/kits/demo/kit.json";
    assert!(out.contains(spec), "{out}");
    if Command::new("python3").arg("--version").output().is_ok() {
        let (code, out, _) = run(dir.path(), &["kit", "check", spec, "--strict"], "", &[]);
        assert_eq!(code, 0, "{out}");
    }

    // A script that is not there, an unknown field, and a missing file are each said plainly.
    let kit = dir.path().join(".harness/kits/demo");
    std::fs::remove_file(kit.join("check.py")).unwrap();
    let (code, out, _) = run(dir.path(), &["kit", "check", spec], "", &[]);
    assert_eq!(code, 1);
    assert!(out.contains("check.py, which does not exist"), "{out}");
    write(
        dir.path(),
        ".harness/kits/demo/kit.json",
        r#"{"name": "demo", "instructions": "x", "chekcs": []}"#,
    );
    let (code, out, _) = run(dir.path(), &["kit", "check", spec], "", &[]);
    assert_eq!(code, 1);
    assert!(out.contains("unknown field `chekcs`"), "{out}");
    let (code, out, _) = run(
        dir.path(),
        &["kit", "check", "nope.json", "--json"],
        "",
        &[],
    );
    assert_eq!(code, 1);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["passed"],
        false
    );

    // Landing that cannot be undone is never tried unless its script looks at HK_DRY_RUN.
    let sent = dir.path().join("sent.log");
    write(
        dir.path(),
        "k/send.sh",
        &format!("echo sent >> '{}'; echo '{{}}'\n", sent.display()),
    );
    write(dir.path(), "k/kit.json", &json!({ "name": "k", "instructions": "Send it.",
        "finish": { "name": "done", "schema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } },
        "land": { "command": "sh \"$HK_SPEC_DIR/send.sh\"" }, "irreversible": true }).to_string());
    write(dir.path(), "k/tests.json", &json!({ "runs": [ { "task": "send", "land": true,
        "script": [ { "call": { "name": "done", "input": { "text": "hi" } } } ], "expect": { "outcome": "finished" } } ] }).to_string());
    let (code, out, _) = run(dir.path(), &["kit", "check", "k/kit.json"], "", &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not run. Landing cannot be undone"), "{out}");
    assert!(
        !sent.exists(),
        "an irreversible landing step ran during a check"
    );
}

#[test]
fn the_guide_is_in_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out, _) = run(dir.path(), &["guide"], "", &[]);
    assert_eq!(code, 0);
    assert!(
        out.contains("custom-kits") && out.contains("build-a-kit"),
        "{out}"
    );
    let (code, out, _) = run(dir.path(), &["guide", "custom-kits#every-field"], "", &[]);
    assert_eq!(code, 0);
    assert!(out.contains("irreversible"), "{out}");
    let (code, _, err) = run(dir.path(), &["guide", "nope"], "", &[]);
    assert_eq!(code, 2);
    assert!(err.contains("There is no guide page"), "{err}");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

/// The kits in the guide are real: each one passes `kit check --strict`.
#[test]
fn the_guides_example_kits_work() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("python3 is not installed: the example kits are not checked");
        return;
    }
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/examples");
    for spec in [
        "refund-kit/refund.json",
        "pr-review-kit/kit.json",
        "sales-report-kit/kit.json",
        "docs-answer-kit/kit.json",
    ] {
        let path = examples.join(spec);
        let dir = tempfile::tempdir().unwrap();
        let (code, out, err) = run(
            dir.path(),
            &["kit", "check", &path.to_string_lossy(), "--strict"],
            "",
            &[],
        );
        assert_eq!(code, 0, "{spec}:\n{out}{err}");
        assert!(out.contains("The kit works."), "{spec}:\n{out}");
    }
    // Trying a kit leaves nothing behind in it.
    for left in [
        "refund-kit/outbox.jsonl",
        "pr-review-kit/fixture/REVIEW.md",
        "sales-report-kit/data/answer.json",
    ] {
        assert!(
            !examples.join(left).exists(),
            "{left} was written by a check"
        );
    }
}
