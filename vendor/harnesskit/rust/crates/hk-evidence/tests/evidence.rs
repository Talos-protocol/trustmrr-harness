//! The evidence engine on a real three-hop question (MuSiQue 3hop1__106042_64399_53006, fixture
//! al_aqsa.json): "What is the great mosque constructed at the site of the old temple in the city
//! originating christianity in Rome, Egypt, Judea and the country for Vasilopita?" Gold: Al-Aqsa
//! Mosque. Hops: Vasilopita → Greece (p18); Christianity spread from Jerusalem (p5); the mosque on
//! the old temple site in Jerusalem (p17). "Jerusalem" is not in the question.

use hk_evidence::{Corpus, DocInput, ItemStatus, Op, Register, SearchOptions};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    question: String,
    docs: Vec<DocInput>,
}

fn corpus() -> (Corpus, String) {
    let f: Fixture = serde_json::from_str(include_str!("al_aqsa.json")).unwrap();
    let mut c = Corpus::new();
    let (d, p) = c.add(&f.docs).unwrap();
    assert_eq!(d, 20);
    assert!(p >= 20);
    (c, f.question)
}

fn rank(c: &Corpus, o: SearchOptions, url: &str) -> Option<usize> {
    c.search(&o)
        .unwrap()
        .iter()
        .position(|h| h.url == url)
        .map(|i| i + 1)
}

fn q(query: &str) -> SearchOptions {
    SearchOptions {
        query: query.into(),
        k: 20,
        ..Default::default()
    }
}

#[test]
fn the_whole_question_buries_the_answer_and_the_carried_bridge_entity_finds_it() {
    let (c, question) = corpus();
    let whole = rank(&c, q(&question), "p17").unwrap_or(99);
    assert!(
        whole > 1,
        "the question's own words favour the decoys (rank {whole})"
    );
    // Hop 3 with hop 2's answer carried: first.
    let hop3 = SearchOptions {
        carry: vec!["Jerusalem".into()],
        ..q("great mosque constructed at the site of the old temple")
    };
    assert_eq!(rank(&c, hop3, "p17"), Some(1));
    // Hops 1 and 2 find their own paragraphs. As in a run, hop 1's paragraph is read by then, and the
    // search asks for unread passages (the carried "Greece" would otherwise lead back to it).
    assert_eq!(rank(&c, q("Vasilopita country"), "p18"), Some(1));
    let mut c = c;
    c.read(&["p18".into()]).unwrap();
    let hop2 = SearchOptions {
        carry: vec!["Greece".into()],
        unread_only: true,
        ..q("city where Christianity originated in Rome, Egypt, Judea")
    };
    assert!(rank(&c, hop2, "p5").unwrap() <= 3);
}

#[test]
fn the_graph_walk_from_what_was_read_lifts_the_next_hop_without_the_bridge_word() {
    let (mut c, _) = corpus();
    let query = "great mosque constructed at the site of the old temple";
    let before = rank(&c, q(query), "p17").unwrap_or(99);
    c.read(&["p5".into()]).unwrap();
    let seeded = SearchOptions {
        seeds: vec!["p5".into()],
        ..q(query)
    };
    let after = rank(&c, seeded, "p17").unwrap();
    assert!(after <= before, "seeding the walk with the read hop-2 paragraph does not push the answer down ({before} → {after})");
    // Bridges from p5: unread passages sharing its entities. Alone, p5 names many things (Jesus,
    // Greek, Christian, Jerusalem); focused on the hop-3 sub-question, Al-Aqsa (shared: "jerusalem") is first.
    let all = c.bridges(&["p5".into()], None, 20).unwrap();
    assert!(all
        .iter()
        .any(|h| h.url == "p17" && h.entities.contains(&"jerusalem".to_string())));
    assert!(all.iter().all(|h| !h.read && h.url != "p5"));
    // Focused on the hop-3 sub-question, Al-Aqsa rises into the top 3 (a monastery that also shares
    // Christian and Jerusalem with p5 is a fair decoy; with the hop-2 answer carried, search ranks
    // Al-Aqsa first, see the test above).
    let unfocused = all.iter().position(|h| h.url == "p17").unwrap();
    let focused = c.bridges(&["p5".into()], Some(query), 5).unwrap();
    let f = focused
        .iter()
        .position(|h| h.url == "p17")
        .expect("in the focused top 5");
    assert!(f < unfocused && f < 3, "unfocused {unfocused}, focused {f}");
}

#[test]
fn read_marks_passages_and_unread_only_leaves_them_out() {
    let (mut c, _) = corpus();
    let read = c.read(&["p18".into()]).unwrap();
    assert!(read.iter().all(|p| p.read && p.url == "p18"));
    let hits = c
        .search(&SearchOptions {
            unread_only: true,
            ..q("Vasilopita country")
        })
        .unwrap();
    assert!(hits.iter().all(|h| h.url != "p18"));
    assert!(c.read(&["nope".into()]).is_err());
}

#[test]
fn adding_is_idempotent_and_rankings_are_deterministic() {
    let (mut c, question) = corpus();
    let f: Fixture = serde_json::from_str(include_str!("al_aqsa.json")).unwrap();
    assert_eq!(c.add(&f.docs).unwrap(), (0, 0));
    let (d, _) = corpus();
    assert_eq!(
        c.search(&q(&question)).unwrap(),
        d.search(&q(&question)).unwrap()
    );
}

#[test]
fn the_register_enforces_evidence_carries_answers_and_packs_the_context() {
    let (mut c, question) = corpus();
    let ok = |c: &Corpus| {
        let snapshot: Vec<(String, bool)> = (0..20)
            .flat_map(|i| (0..3).map(move |o| format!("p{i}#{o}")))
            .filter_map(|id| c.is_read(&id).map(|r| (id, r)))
            .collect();
        move |id: &str| match snapshot.iter().find(|(x, _)| x == id) {
            None => Some("no such passage".to_string()),
            Some((_, false)) => Some("not read yet".to_string()),
            Some(_) => None,
        }
    };
    let mut r = Register::new(&question);
    for op in [
        Op::Add {
            id: None,
            text: "Which country is Vasilopita from?".into(),
            depends_on: vec![],
        },
        Op::Add {
            id: None,
            text: "From which city did Christianity spread to Rome, Egypt, Judea and this country?"
                .into(),
            depends_on: vec!["R1".into()],
        },
        Op::Add {
            id: None,
            text: "Which great mosque was built on the site of the old temple in that city?".into(),
            depends_on: vec!["R2".into()],
        },
    ] {
        r = r.apply(&op, &ok(&c)).unwrap();
    }
    assert_eq!(r.next().item.unwrap().id, "R1");
    // R2 cannot start before R1; R1 cannot be resolved on unread or unknown evidence.
    assert!(r.apply(&Op::Activate { id: "R2".into() }, &ok(&c)).is_err());
    let unread = r.apply(
        &Op::Resolve {
            id: "R1".into(),
            answer: "Greece".into(),
            evidence: vec!["p18#0".into()],
        },
        &ok(&c),
    );
    assert!(unread.unwrap_err().to_string().contains("not read yet"));
    assert!(r
        .apply(
            &Op::Resolve {
                id: "R1".into(),
                answer: "Greece".into(),
                evidence: vec![]
            },
            &ok(&c)
        )
        .is_err());
    c.read(&["p18".into()]).unwrap();
    r = r
        .apply(
            &Op::Resolve {
                id: "R1".into(),
                answer: "Greece".into(),
                evidence: vec!["p18#0".into()],
            },
            &ok(&c),
        )
        .unwrap();
    // R2's search carries R1's answer.
    let n = r.next();
    assert_eq!(
        (n.item.as_ref().unwrap().id.as_str(), n.carry.clone()),
        ("R2", vec!["Greece".to_string()])
    );
    c.read(&["p5".into()]).unwrap();
    r = r
        .apply(
            &Op::Resolve {
                id: "R2".into(),
                answer: "Jerusalem".into(),
                evidence: vec!["p5#0".into()],
            },
            &ok(&c),
        )
        .unwrap();
    let n = r.next();
    assert_eq!(n.carry, vec!["Jerusalem".to_string()]);
    // The pack for R3 shows the register and puts Al-Aqsa first among the unread candidates.
    let pack = c.pack(&r, 1500).unwrap();
    assert!(
        pack.text.contains("[x] R1") && pack.text.contains("→ Jerusalem"),
        "{}",
        pack.text
    );
    assert!(
        pack.candidates[0].starts_with("p17#"),
        "{:?}\n{}",
        pack.candidates,
        pack.text
    );
    assert!(pack.tokens <= 1500);
    // Not done until R3 is resolved; then the answer is due.
    assert_eq!(r.next().status, "work");
    c.read(&["p17".into()]).unwrap();
    r = r
        .apply(
            &Op::Resolve {
                id: "R3".into(),
                answer: "Al-Aqsa Mosque".into(),
                evidence: vec!["p17#0".into()],
            },
            &ok(&c),
        )
        .unwrap();
    assert_eq!(r.next().status, "answer");
    assert_eq!(r.open(), 0);
    // Reopening R2 reopens R3, which was built on it, and keeps the old answers as notes.
    r = r
        .apply(
            &Op::Reopen {
                id: "R2".into(),
                reason: "wrong city".into(),
            },
            &ok(&c),
        )
        .unwrap();
    let r3 = r.items.iter().find(|i| i.id == "R3").unwrap();
    assert_eq!(r3.status, ItemStatus::Pending);
    assert!(r3.notes[0].contains("Al-Aqsa Mosque"));
    assert_eq!(r.next().item.unwrap().id, "R2");
    // Retiring needs a reason and evidence.
    assert!(r
        .apply(
            &Op::Retire {
                id: "R3".into(),
                reason: " ".into(),
                evidence: vec!["p17#0".into()]
            },
            &ok(&c)
        )
        .is_err());
}
