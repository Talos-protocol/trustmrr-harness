//! The append-only store, the read caches and the code-anchor lookups the memory engine uses.

use hk_context::{Engine, EngineConfig, LocateOptions, SliceForm};
use std::fs;
use std::path::Path;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

const MODELS: &str = r#"class Order:
    def total_price(self, discount=0):
        """Sum of line prices minus the discount."""
        return sum(self.lines) - discount

    def apply_coupon(self, code):
        return self.total_price(discount=lookup_coupon(code))


def lookup_coupon(code):
    return 10 if code == "TEN" else 0
"#;

fn workspace() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "shop/__init__.py", "");
    write(d.path(), "shop/models.py", MODELS);
    write(d.path(), "shop/views.py", "from shop.models import Order\n\ndef checkout(req):\n    return Order().apply_coupon(req.code)\n");
    d
}

fn cfg() -> EngineConfig {
    EngineConfig {
        threads: Some(2),
        ..EngineConfig::default()
    }
}

/// Bump a file's modification time so the next refresh looks at it even within one clock tick.
fn edit(root: &Path, rel: &str, text: &str) {
    write(root, rel, text);
    let f = fs::File::options()
        .write(true)
        .open(root.join(rel))
        .unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    f.set_modified(later).unwrap();
}

#[test]
fn refresh_appends_only_the_change_and_reopen_replays_it() {
    let d = workspace();
    let r = d.path();
    let mut e = Engine::open(r, cfg()).unwrap();
    let open = e.stats().last_refresh;
    assert!(open.compacted, "the first open writes a base snapshot");
    let base = e.snapshot_path().unwrap();
    let base_bytes = fs::read(&base).unwrap();

    edit(
        r,
        "shop/models.py",
        &MODELS.replace("return 10", "return 15"),
    );
    let rep = e.refresh().unwrap();
    assert_eq!(rep.changed, 1);
    assert!(rep.appended_bytes > 0 && !rep.compacted);
    // The module unit covers the whole file, so it changes with any edit in it.
    assert_eq!(
        rep.changed_units,
        vec![
            "shop/models.py::<module>".to_string(),
            "shop/models.py::lookup_coupon".to_string()
        ]
    );
    assert_eq!(
        fs::read(&base).unwrap(),
        base_bytes,
        "the base is not rewritten"
    );
    let after = e.refresh().unwrap();
    assert_eq!((after.appended_bytes, after.changed_units.len()), (0, 0));

    write(r, "shop/extra.py", "def helper():\n    return 1\n");
    let rep = e.refresh().unwrap();
    assert_eq!(rep.added, 1);
    assert_eq!(
        rep.changed_units,
        vec![
            "shop/extra.py::<module>".to_string(),
            "shop/extra.py::helper".to_string()
        ]
    );
    let q = "coupon lookup discount";
    let answer = serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap();
    drop(e);

    let e = Engine::open(r, cfg()).unwrap();
    let st = e.stats();
    assert!(st.last_refresh.from_snapshot);
    assert_eq!(st.last_refresh.log_replayed, 2);
    assert_eq!((st.last_refresh.added, st.last_refresh.changed), (0, 0));
    assert_eq!(
        serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap(),
        answer
    );

    // The same answer as an index built from scratch without persistence.
    let fresh = Engine::open(
        r,
        EngineConfig {
            persist: false,
            ..cfg()
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&fresh.locate(q, &LocateOptions::default())).unwrap(),
        answer
    );
}

#[test]
fn the_log_compacts_into_a_new_base() {
    let d = workspace();
    let r = d.path();
    let mut e = Engine::open(
        r,
        EngineConfig {
            compact_log_bytes: 1,
            ..cfg()
        },
    )
    .unwrap();
    let g0 = e.stats().store.unwrap().generation;
    let mut compacted = 0;
    for i in 0..6 {
        edit(
            r,
            "shop/models.py",
            &MODELS.replace("return 10", &format!("return {}", 20 + i)),
        );
        if e.refresh().unwrap().compacted {
            compacted += 1;
        }
    }
    assert!(compacted >= 1);
    let st = e.stats().store.unwrap();
    assert!(st.generation > g0);
    let q = "lookup coupon";
    let answer = serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap();
    drop(e);
    let e = Engine::open(r, cfg()).unwrap();
    assert_eq!(
        serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap(),
        answer
    );
    assert!(e
        .slice("shop/models.py::lookup_coupon", SliceForm::Body, None)
        .unwrap()
        .text
        .contains("return 25"));
}

#[test]
fn rankings_and_source_text_are_cached_and_revalidated() {
    let d = workspace();
    let r = d.path();
    let mut e = Engine::open(r, cfg()).unwrap();
    let q = "apply coupon to order";
    let a = serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap();
    let b = serde_json::to_string(&e.locate(q, &LocateOptions::default())).unwrap();
    assert_eq!(a, b);
    let _ = e.map(q, 200);
    let c = e.stats().cache;
    assert_eq!(
        (c.rank.misses, c.rank.hits),
        (1, 2),
        "locate twice and map share one ranking"
    );

    let id = "shop/models.py::lookup_coupon";
    let s1 = e.slice(id, SliceForm::Body, None).unwrap();
    let s2 = e.slice(id, SliceForm::Body, None).unwrap();
    assert_eq!(s1.text, s2.text);
    assert!(!s1.stale);
    assert_eq!(e.stats().cache.source.hits, 1);

    // Same length, new content: the cache revalidates by modification time and reports stale.
    edit(
        r,
        "shop/models.py",
        &MODELS.replace("return 10", "return 99"),
    );
    let s3 = e.slice(id, SliceForm::Body, None).unwrap();
    assert!(s3.stale && s3.text.contains("99"));
    e.refresh().unwrap();
    assert_eq!(
        e.stats().cache.rank.entries,
        0,
        "a changed index drops cached rankings"
    );
    assert!(!e.slice(id, SliceForm::Body, None).unwrap().stale);
}

#[test]
fn units_at_hashes_and_relocation() {
    let d = workspace();
    let r = d.path();
    let mut e = Engine::open(r, cfg()).unwrap();
    let ids = |v: Vec<hk_context::UnitHit>| v.into_iter().map(|h| h.id).collect::<Vec<_>>();
    assert_eq!(
        ids(e.units_at("shop/models.py", &[(3, 4)]).unwrap()),
        vec!["shop/models.py::Order.total_price"]
    );
    assert_eq!(
        ids(e.units_at("shop/models.py", &[(4, 7), (11, 11)]).unwrap()),
        vec![
            "shop/models.py::Order.total_price",
            "shop/models.py::Order.apply_coupon",
            "shop/models.py::lookup_coupon"
        ]
    );
    assert_eq!(
        ids(e.units_at("shop/models.py", &[(8, 9)]).unwrap()),
        vec!["shop/models.py::<module>"]
    );
    assert!(e.units_at("nope.py", &[(1, 1)]).is_err());

    let h1 = e.unit_hash("shop/models.py::lookup_coupon").unwrap();
    assert_eq!(h1.len(), 16);
    let total = e.unit_hash("shop/models.py::Order.total_price").unwrap();
    assert_eq!(e.symbol("lookup_coupon", 1)[0].hash, h1);
    assert_eq!(e.file_hash("shop/models.py").unwrap().len(), 64);
    assert!(e.unit_hash("shop/models.py::nope").is_none());

    // Move lookup_coupon to its own module: its old id resolves to the new one.
    let (head, tail) = MODELS.split_at(MODELS.find("def lookup_coupon").unwrap());
    edit(r, "shop/models.py", head);
    write(r, "shop/coupons.py", tail);
    e.refresh().unwrap();
    assert!(e.unit_hash("shop/models.py::lookup_coupon").is_none());
    assert_eq!(
        e.relocate("shop/models.py::lookup_coupon").as_deref(),
        Some("shop/coupons.py::lookup_coupon")
    );
    assert_eq!(
        e.unit_hash("shop/coupons.py::lookup_coupon").unwrap(),
        h1,
        "same code, same hash"
    );
    assert_eq!(
        e.unit_hash("shop/models.py::Order.total_price").unwrap(),
        total
    );
    assert!(
        e.relocate("shop/models.py::Order.total_price").is_none(),
        "still there"
    );
    assert!(e.relocate("shop/models.py::gone").is_none());
}

#[test]
fn two_engines_on_one_index_never_corrupt_it() {
    let d = workspace();
    let r = d.path();
    let mut a = Engine::open(r, cfg()).unwrap();
    let mut b = Engine::open(r, cfg()).unwrap();
    edit(
        r,
        "shop/models.py",
        &MODELS.replace("return 10", "return 11"),
    );
    assert!(a.refresh().unwrap().appended_bytes > 0);
    // b has not seen a's append: it writes a new base instead of appending after it.
    write(r, "shop/extra.py", "def helper():\n    return 1\n");
    let rb = b.refresh().unwrap();
    assert!(rb.compacted, "a concurrent writer forces a full base");
    edit(
        r,
        "shop/models.py",
        &MODELS.replace("return 10", "return 12"),
    );
    a.refresh().unwrap();
    let q = "coupon lookup helper";
    let c = Engine::open(r, cfg()).unwrap();
    assert!(c.stats().last_refresh.from_snapshot);
    let fresh = Engine::open(
        r,
        EngineConfig {
            persist: false,
            ..cfg()
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&c.locate(q, &LocateOptions::default())).unwrap(),
        serde_json::to_string(&fresh.locate(q, &LocateOptions::default())).unwrap()
    );
    assert!(c
        .slice("shop/models.py::lookup_coupon", SliceForm::Body, None)
        .unwrap()
        .text
        .contains("return 12"));
}
