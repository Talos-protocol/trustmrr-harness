//! The loop, end to end, with a scripted model and a toy environment.

use hk_kernel::adapters::scripted::Scripted;
use hk_kernel::control::{RuleController, RuleOptions};
use hk_kernel::harness::FnProvider;
use hk_kernel::journal::{Journal, MemStore};
use hk_kernel::verify::FnCheck;
use hk_kernel::*;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A key-value store: `get` and `put`.
#[derive(Default)]
struct Store {
    data: Rc<RefCell<BTreeMap<String, String>>>,
}

impl ToolSet for Store {
    fn defs(&self) -> Vec<ToolDef> {
        vec![
            ToolDef::new("store_get", "Read a key.", json!({"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false})).read_only(),
            ToolDef::new("store_put", "Write a key.", json!({"type":"object","properties":{"key":{"type":"string"},"value":{"type":"string"}},"required":["key","value"],"additionalProperties":false})),
        ]
    }
    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        let key = input["key"].as_str().unwrap_or_default().to_string();
        match name {
            "store_get" => match self.data.borrow().get(&key) {
                Some(v) => ToolOutput::ok(v.clone()),
                None => ToolOutput::err(format!("No such key: {key}")),
            },
            _ => {
                self.data.borrow_mut().insert(
                    key.clone(),
                    input["value"].as_str().unwrap_or_default().to_string(),
                );
                ToolOutput::ok(format!("Wrote {key}."))
            }
        }
    }
    fn touch(&self, name: &str, input: &Value) -> Option<Touch> {
        let key = input["key"].as_str()?.to_string();
        Some(if name == "store_get" {
            Touch::Read(key)
        } else {
            Touch::Write(key)
        })
    }
}

impl Environment for Store {
    fn name(&self) -> String {
        "store".into()
    }
    fn observe(&mut self) -> String {
        format!(
            "Keys: {}",
            self.data
                .borrow()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn finish_spec() -> FinishSpec {
    FinishSpec::new(
        "submit",
        "Submit the answer.",
        json!({"type":"object","properties":{"answer":{"type":"string","minLength":1}},"required":["answer"],"additionalProperties":false}),
    )
}

fn harness(data: &[(&str, &str)]) -> (Harness, Rc<RefCell<BTreeMap<String, String>>>) {
    let store = Store::default();
    for (k, v) in data {
        store.data.borrow_mut().insert(k.to_string(), v.to_string());
    }
    let handle = store.data.clone();
    (
        Harness::new("toy", "You answer questions from a key-value store.")
            .env(store)
            .finish(finish_spec()),
        handle,
    )
}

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

fn go(h: &mut Harness, m: &Models, store: Rc<MemStore>) -> RunResult {
    let mut j = Journal::open(Box::new(store), "run-1");
    run(
        h,
        m,
        "What is the capital stored under `fr`?",
        &mut j,
        &RunOptions::default(),
    )
    .unwrap()
}

fn last_user_text(req: &StepRequest) -> String {
    req.messages
        .last()
        .map(|m| hk_kernel::message::parts_text(&m.parts))
        .unwrap_or_default()
}

#[test]
fn happy_path_lands_the_result_and_replays_without_a_model() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    let landed: Rc<RefCell<Option<Value>>> = Rc::default();
    let l = landed.clone();
    h.land = Some(Box::new(move |v, s| {
        *l.borrow_mut() = Some(v.clone());
        Ok(json!({"support": s.as_str()}))
    }));
    h.providers.push(Box::new(FnProvider::new("hint", |_, _| {
        Some("The key `fr` looks relevant.".into())
    })));
    let (m, s) = models(
        Scripted::new()
            .call("store_get", json!({"key": "fr"}))
            .call("submit", json!({"answer": "Paris"})),
    );
    let store = Rc::new(MemStore::new());
    let r = go(&mut h, &m, store.clone());
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.support, Some(Support::Verified));
    assert_eq!(r.submission, Some(json!({"answer": "Paris"})));
    assert_eq!(landed.borrow().clone(), Some(json!({"answer": "Paris"})));
    assert_eq!(r.landed, Some(json!({"support": "verified"})));
    let first = hk_kernel::message::parts_text(&s.requests.borrow()[0].messages[0].parts);
    assert!(
        first.contains("capital stored under")
            && first.contains("Keys: fr")
            && first.contains("The key `fr` looks relevant."),
        "{first}"
    );
    assert!(s.requests.borrow()[0].system[0]
        .text
        .contains("Finish only by calling `submit`"));
    assert_eq!(s.requests.borrow()[0].temperature, Some(0.2));
    let types: Vec<String> = store
        .events()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(types.first().unwrap(), "run.started");
    assert_eq!(types.last().unwrap(), "run.finished");
    assert!(
        types.iter().any(|t| t == "model.response") && types.iter().any(|t| t == "tool.result")
    );

    // Replay: same journal, a model that would give a different answer. The recorded run wins.
    let (mut h2, _) = harness(&[("fr", "Paris")]);
    h2.providers.push(Box::new(FnProvider::new("hint", |_, _| {
        Some("unused on replay".into())
    })));
    h2.land = Some(Box::new(|_, _| {
        panic!("a replay does not land the result again")
    }));
    let (m2, s2) = models(Scripted::new().say("should never be asked"));
    let r2 = go(&mut h2, &m2, store.clone());
    assert_eq!(r2.outcome, Outcome::Finished);
    assert_eq!(r2.submission, r.submission);
    assert_eq!(
        s2.requests.borrow().len(),
        0,
        "a replay makes no model call"
    );
    assert_eq!(
        store.events().len(),
        types.len(),
        "a replay appends nothing"
    );

    // Resuming with a different harness definition is detected, not silently mixed.
    let (mut h3, _) = harness(&[("fr", "Paris")]);
    let (m3, _) = models(Scripted::new());
    let mut j = Journal::open(Box::new(store), "run-1");
    assert!(matches!(
        run(
            &mut h3,
            &m3,
            "What is the capital stored under `fr`?",
            &mut j,
            &RunOptions::default()
        ),
        Err(hk_kernel::journal::RunError::Nondeterminism(_))
    ));
}

#[test]
fn weak_model_calls_are_made_usable() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    let script = Scripted::new()
        // A near-miss tool name, an alias-free but wrongly typed argument object sent as a string.
        .call("store-get", json!("{\"key\": \"fr\"}"))
        // A missing argument: the error says what to send.
        .call("store_put", json!({"key": "x"}))
        // A call written as text instead of made.
        .say("<tool_call>\n{\"name\": \"store_get\", \"arguments\": {\"key\": \"fr\"}}\n</tool_call>")
        // A reply with no call at all, then the finish.
        .say("The answer is Paris.")
        .call("submit", json!({"answer": "Paris"}));
    let (m, s) = models(script);
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Finished);
    let reqs = s.requests.borrow();
    let after_typo = last_user_text(&reqs[1]);
    assert!(
        after_typo.contains("ran as `store_get`") && after_typo.contains("Paris"),
        "{after_typo}"
    );
    let after_missing = last_user_text(&reqs[2]);
    assert!(
        after_missing.contains("missing `value`")
            && after_missing.contains("store_put(key: string, value: string)"),
        "{after_missing}"
    );
    assert!(
        last_user_text(&reqs[3]).contains("Paris"),
        "the text call ran"
    );
    assert!(last_user_text(&reqs[4]).contains("call `submit` now"));
}

#[test]
fn a_repeated_call_is_blocked_and_the_run_is_told_to_change() {
    let (mut h, _) = harness(&[]);
    let mut script = Scripted::new();
    for _ in 0..3 {
        script = script.call("store_get", json!({"key": "missing"}));
    }
    let (m, s) = models(script.call("submit", json!({"answer": "unknown"})));
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Finished);
    let reqs = s.requests.borrow();
    let blocked = last_user_text(&reqs[3]);
    assert!(
        blocked.contains("Not run: this is the same call 3 times in a row"),
        "{blocked}"
    );
    // Three failures in a row also trip the stuck rule, and the next step samples hotter.
    assert!(blocked.contains("not making progress"));
    assert_eq!(reqs[3].temperature, Some(0.8));
}

#[test]
fn hard_failures_retry_soft_failures_do_not_block() {
    let (h, data) = harness(&[("fr", "Paris")]);
    let d = data.clone();
    let mut h = h
        .check(FnCheck::new("answer.in_store", move |sub| {
            let a = sub["answer"].as_str().unwrap_or_default();
            if d.borrow().values().any(|v| v == a) {
                Verdict::pass()
            } else {
                Verdict::hard(
                    "not_in_store",
                    format!("\"{a}\" is not a value in the store."),
                )
            }
        }))
        .check(FnCheck::new("answer.style", |sub| {
            if sub["answer"].as_str().unwrap_or_default().ends_with('.') {
                Verdict::soft("trailing_period", "Drop the trailing period.")
            } else {
                Verdict::pass()
            }
        }));
    let script = Scripted::new()
        .call("submit", json!({"answer": "Lyon"}))
        .call("submit", json!({"answer": "Paris"}));
    let (m, s) = models(script);
    let store = Rc::new(MemStore::new());
    let r = go(&mut h, &m, store.clone());
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.support, Some(Support::Verified));
    assert!(
        last_user_text(&s.requests.borrow()[1]).contains("\"Lyon\" is not a value in the store.")
    );
    let verdicts: Vec<(String, bool)> = store
        .events()
        .iter()
        .filter(|e| e["type"] == "verify.result")
        .map(|e| {
            (
                e["data"]["gate"].as_str().unwrap().to_string(),
                e["data"]["pass"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        verdicts,
        vec![
            ("answer.in_store".into(), false),
            ("answer.in_store".into(), true),
            ("answer.style".into(), true)
        ]
    );

    // A soft failure gets one round of feedback, then the result is accepted as unverified.
    let (h, _) = harness(&[]);
    let mut h = h.check(FnCheck::new("answer.style", |_| {
        Verdict::soft("style", "Not quite.")
    }));
    let (m, _) = models(
        Scripted::new()
            .call("submit", json!({"answer": "a"}))
            .call("submit", json!({"answer": "b"})),
    );
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.support, Some(Support::Unverified));
    assert_eq!(r.submission, Some(json!({"answer": "b"})));

    // An advisory check never blocks at all.
    let (h, _) = harness(&[]);
    let mut h = h.check(FnCheck::new("answer.style", |_| {
        Verdict::hard("style", "No.")
    }));
    h.advisory.push("answer.style:style".into());
    let (m, _) = models(Scripted::new().call("submit", json!({"answer": "a"})));
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(
        (r.outcome, r.support),
        (Outcome::Finished, Some(Support::Partial))
    );
}

#[test]
fn a_run_never_ends_empty_handed() {
    // Attempts run out on a hard check: the last submission is still reported, flagged.
    let (h, _) = harness(&[]);
    let mut h = h.check(FnCheck::new("never", |_| Verdict::hard("no", "Wrong.")));
    h.budgets.max_attempts = 2;
    let (m, _) = models(
        Scripted::new()
            .call("submit", json!({"answer": "a"}))
            .call("submit", json!({"answer": "b"})),
    );
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Exhausted);
    assert_eq!(r.support, Some(Support::Rejected));
    assert_eq!(r.submission, Some(json!({"answer": "b"})));

    // Steps run out: one forced step with only the finish tool, chosen by name.
    let (mut h, _) = harness(&[("fr", "Paris")]);
    h.budgets.max_steps = 2;
    let script = Scripted::new()
        .call("store_get", json!({"key": "fr"}))
        .call("store_get", json!({"key": "de"}))
        .call("submit", json!({"answer": "Paris"}));
    let (m, s) = models(script);
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Exhausted);
    assert_eq!(r.submission, Some(json!({"answer": "Paris"})));
    assert_eq!(r.support, Some(Support::Unverified));
    let reqs = s.requests.borrow();
    assert_eq!(reqs[2].tool_choice, ToolChoice::Tool("submit".into()));
    assert_eq!(reqs[2].tools.len(), 1);
    assert!(last_user_text(&reqs[2]).contains("No steps are left"));

    // The model never finishes: code supplies a result.
    let (mut h, _) = harness(&[]);
    h.budgets.max_steps = 1;
    h.fallback = Some(Box::new(|| Some(json!({"answer": "best guess"}))));
    let (m, _) = models(Scripted::new().say("hmm").say("still thinking").say("no"));
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.submission, Some(json!({"answer": "best guess"})));
    assert_eq!(r.support, Some(Support::Unverified));
}

#[test]
fn the_advisor_is_consulted_when_stuck_and_reviews_before_acceptance() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    h.controller = Box::new(RuleController::new(RuleOptions {
        review: true,
        plan: true,
        ..Default::default()
    }));
    let script = Scripted::new()
        .call("store_get", json!({"key": "a"}))
        .call("store_get", json!({"key": "b"}))
        .call("store_get", json!({"key": "c"}))
        .call("store_get", json!({"key": "fr"}))
        .call("submit", json!({"answer": "paris"}))
        .call("submit", json!({"answer": "Paris"}));
    let (mut m, s) = models(script);
    let advisor = Rc::new(
        Scripted::new()
            .say("Start with the key the task names.")
            .say("Read the key `fr`; the others do not exist.")
            .say("The stored value is capitalised: submit \"Paris\"."),
    );
    m.advisor = Some(ModelHandle {
        model: "scripted:advisor".into(),
        adapter: Box::new(advisor.clone()),
        profile: ModelProfile::for_model("anthropic:claude-opus-5-5"),
    });
    let store = Rc::new(MemStore::new());
    let r = go(&mut h, &m, store.clone());
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.consults, 3);
    assert_eq!(r.submission, Some(json!({"answer": "Paris"})));
    let reqs = s.requests.borrow();
    assert!(hk_kernel::message::parts_text(&reqs[0].messages[0].parts)
        .contains("Start with the key the task names."));
    assert!(
        last_user_text(&reqs[3]).contains("Read the key `fr`"),
        "stuck advice reaches the model"
    );
    assert!(
        last_user_text(&reqs[5]).contains("submit \"Paris\""),
        "the review comes back as feedback"
    );
    // The advisor saw a digest, not the transcript.
    let stuck = hk_kernel::message::parts_text(&advisor.requests.borrow()[1].messages[0].parts);
    assert!(
        stuck.contains("store_get(key=c) → error: No such key: c")
            && stuck.contains("The agent is stuck"),
        "{stuck}"
    );
    assert!(advisor.requests.borrow()[1].tools.is_empty());
    // Advisor usage is counted and journaled under its own model.
    assert!(r.usage_by_model.contains_key("scripted:test"));
    assert_eq!(
        store
            .events()
            .iter()
            .filter(|e| e["type"] == "model.response" && e["data"]["phase"] == "advisor")
            .count(),
        3
    );
}

#[test]
fn endpoint_limits_degrade_instead_of_failing() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    let script = Scripted::new()
        .fail(ModelError::ContextOverflow(
            "maximum context length is 2000".into(),
        ))
        .say("thinking")
        .say("still no call")
        .fail(ModelError::Unsupported {
            feature: "tool_choice".into(),
            message: "tool_choice not supported".into(),
        })
        .call("submit", json!({"answer": "Paris"}));
    let (m, s) = models(script);
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Finished);
    let reqs = s.requests.borrow();
    assert_eq!(
        reqs[3].tool_choice,
        ToolChoice::Required,
        "two replies without a call force one"
    );
    assert_eq!(
        reqs[4].tool_choice,
        ToolChoice::Auto,
        "and the endpoint that rejects that is not asked again"
    );
}

#[test]
fn working_state_rides_at_the_tail_and_never_enters_history() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    let script = Scripted::new()
        .call("note", json!({"text": "fr holds the capital"}))
        .call("store_put", json!({"key": "seen", "value": "1"}))
        .call("submit", json!({"answer": "Paris"}));
    let (m, s) = models(script);
    go(&mut h, &m, Rc::new(MemStore::new()));
    let reqs = s.requests.borrow();
    assert!(last_user_text(&reqs[1]).contains("1. fr holds the capital"));
    let tail = last_user_text(&reqs[2]);
    assert!(tail.contains("1. fr holds the capital") && tail.contains("Changed so far: seen"));
    // The tail of step 1 is not in step 2's earlier messages: the prefix stays stable.
    let earlier = &reqs[2].messages[..reqs[2].messages.len() - 1];
    assert!(!earlier
        .iter()
        .any(|m| hk_kernel::message::parts_text(&m.parts).contains("Working state")));
    assert_eq!(&reqs[2].messages[..2], &reqs[1].messages[..2]);
}

#[test]
fn a_harness_without_a_finish_tool_ends_on_the_answer() {
    let mut h = Harness::new("qa", "Answer briefly.").check(FnCheck::new("short", |s| {
        if s["text"].as_str().unwrap_or_default().len() > 20 {
            Verdict::hard("too_long", "Answer in under 20 characters.")
        } else {
            Verdict::pass()
        }
    }));
    let (m, s) = models(
        Scripted::new()
            .say("It is, as far as anyone can tell, Paris.")
            .say("Paris"),
    );
    let r = go(&mut h, &m, Rc::new(MemStore::new()));
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.submission, Some(json!({"text": "Paris"})));
    assert!(last_user_text(&s.requests.borrow()[1]).contains("under 20 characters"));
}

#[test]
fn every_call_gets_a_result_even_two_submissions_in_one_step() {
    let (mut h, _) = harness(&[("fr", "Paris")]);
    let script = Scripted::new().calls(vec![
        ("store_get", json!({"key": "fr"})),
        ("submit", json!({"answer": "Paris"})),
        ("submit", json!({"answer": "Lyon"})),
    ]);
    let (m, _) = models(script);
    let store = Rc::new(MemStore::new());
    let r = go(&mut h, &m, store.clone());
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.submission, Some(json!({"answer": "Paris"})));
    let events = store.events();
    let calls = events.iter().filter(|e| e["type"] == "tool.call").count();
    let results = events.iter().filter(|e| e["type"] == "tool.result").count();
    assert_eq!((calls, results), (3, 3));
}

#[test]
fn hooks_deny_rewrite_redact_and_gate_the_submission_and_replay() {
    use hk_kernel::hooks::{Event, FnHook, HookResult};
    let build = || {
        let (h, data) = harness(&[("fr", "Paris"), ("token", "sk-secret-123")]);
        let h = h
            // Policy: no writes to keys starting with `cfg`.
            .hook(
                FnHook::new("protect-cfg", &[Event::BeforeTool], |_, p| {
                    Ok(
                        if p["input"]["key"].as_str().unwrap_or("").starts_with("cfg") {
                            HookResult::deny("Configuration keys are protected.")
                        } else {
                            HookResult::allow()
                        },
                    )
                })
                .tools(&["store_put"]),
            )
            // Redaction of secrets in what the model sees.
            .hook(FnHook::new("redact", &[Event::AfterTool], |_, p| {
                let out = p["output"].as_str().unwrap_or("");
                Ok(if out.contains("sk-") {
                    HookResult {
                        output: Some("[redacted secret]".into()),
                        ..Default::default()
                    }
                } else {
                    HookResult::allow()
                })
            }))
            // A house rule on the result: answers are capitalised.
            .hook(FnHook::new(
                "house-style",
                &[Event::BeforeSubmit],
                |_, p| {
                    let a = p["submission"]["answer"].as_str().unwrap_or("");
                    Ok(if a.chars().next().is_some_and(|c| c.is_lowercase()) {
                        HookResult::deny("Capitalise the answer.")
                    } else {
                        HookResult::allow()
                    })
                },
            ))
            .hook(FnHook::new("brief", &[Event::RunStart], |_, _| {
                Ok(HookResult::context(
                    "Team convention: answer with the stored value only.",
                ))
            }));
        (h, data)
    };
    let script = || {
        Scripted::new()
            .call("store_put", json!({"key": "cfg.mode", "value": "x"}))
            .call("store_get", json!({"key": "token"}))
            .call("submit", json!({"answer": "paris"}))
            .call("submit", json!({"answer": "Paris"}))
    };
    let (mut h, data) = build();
    let (m, s) = models(script());
    let store = Rc::new(MemStore::new());
    let r = go(&mut h, &m, store.clone());
    assert_eq!(r.outcome, Outcome::Finished);
    assert_eq!(r.submission, Some(json!({"answer": "Paris"})));
    assert!(
        !data.borrow().contains_key("cfg.mode"),
        "the denied write did not run"
    );
    let reqs = s.requests.borrow();
    let first = hk_kernel::message::parts_text(&reqs[0].messages[0].parts);
    assert!(first.contains("Team convention"), "{first}");
    let seen: Vec<String> = reqs.iter().map(last_user_text).collect();
    assert!(
        seen[1].contains("Configuration keys are protected."),
        "{}",
        seen[1]
    );
    assert!(
        seen[2].contains("[redacted secret]") && !seen[2].contains("sk-secret"),
        "{}",
        seen[2]
    );
    assert!(seen[3].contains("Capitalise the answer."), "{}", seen[3]);
    drop(reqs);
    let events = store.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "verify.result")
            .count(),
        0,
        "no checks on this harness"
    );
    assert!(events
        .iter()
        .any(|e| e["type"] == "hook.decision" && e["data"]["hook"] == "protect-cfg"));

    // Replay from the journal: the same result with no model and no hook calls.
    let (mut h2, _) = harness(&[]);
    for id in ["protect-cfg", "redact", "house-style", "brief"] {
        let ev = match id {
            "protect-cfg" => Event::BeforeTool,
            "redact" => Event::AfterTool,
            "house-style" => Event::BeforeSubmit,
            _ => Event::RunStart,
        };
        let mut hk = FnHook::new(id, &[ev], |_, _| -> Result<HookResult, String> {
            panic!("a replay calls no hook")
        });
        if id == "protect-cfg" {
            hk = hk.tools(&["store_put"]);
        }
        h2 = h2.hook(hk);
    }
    let (m2, _) = models(Scripted::new());
    let r2 = go(&mut h2, &m2, Rc::new(MemStore::from_events(events)));
    assert_eq!(r2.submission, Some(json!({"answer": "Paris"})));
}
