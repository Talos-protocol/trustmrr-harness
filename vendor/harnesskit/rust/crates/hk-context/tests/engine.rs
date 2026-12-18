//! End-to-end tests of the engine over small Python workspaces.

use hk_context::{
    Direction, EdgeKind, Engine, EngineConfig, Error, LocateOptions, SliceForm, UnitKind,
};
use std::fs;
use std::path::Path;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn workspace() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(r, "shop/__init__.py", "");
    write(
        r,
        "shop/models.py",
        r#""""Data models for the shop."""
from .db import Connection


class Base:
    def save(self):
        return Connection().execute("save")


class Order(Base):
    """An order placed by a customer."""

    def total_price(self, discount=0):
        """Sum of line prices minus the discount."""
        return sum(line.price for line in self.lines) - discount

    def apply_coupon(self, code):
        return self.total_price(discount=lookup_coupon(code))


def lookup_coupon(code):
    return 10 if code == "TEN" else 0
"#,
    );
    write(
        r,
        "shop/db.py",
        "class Connection:\n    def execute(self, sql):\n        return sql\n",
    );
    write(r, "shop/views.py", "from shop.models import Order\n\n\ndef checkout(request):\n    order = Order()\n    return order.apply_coupon(request.code)\n");
    write(r, "tests/test_models.py", "from shop.models import Order\n\n\ndef test_total_price():\n    assert Order().total_price() == 0\n");
    d
}

fn cfg() -> EngineConfig {
    EngineConfig {
        threads: Some(2),
        ..EngineConfig::default()
    }
}

#[test]
fn indexes_units_and_edges() {
    let d = workspace();
    let e = Engine::open(d.path(), cfg()).unwrap();
    let s = e.stats();
    assert_eq!(s.files, 5);
    assert_eq!(s.units["class"], 3);
    assert_eq!(s.units["method"], 4);
    assert_eq!(s.units["function"], 3);
    assert!(s.edges["contains"] >= 7);
    assert!(s.edges["calls"] >= 3);
    assert_eq!(s.edges["inherits"], 1);
    assert!(s.edges["imports"] >= 3);
    assert!(!s.last_refresh.from_snapshot);
    assert_eq!(s.index_hash.len(), 16);
}

#[test]
fn locate_finds_the_code_an_issue_is_about() {
    let d = workspace();
    let e = Engine::open(d.path(), cfg()).unwrap();
    let r = e.locate(
        "Applying a coupon gives the wrong total price: `Order.total_price` ignores the discount",
        &LocateOptions::default(),
    );
    assert_eq!(r.files[0].path, "shop/models.py");
    let top: Vec<&str> = r
        .units
        .iter()
        .take(3)
        .map(|u| u.qualname.as_str())
        .collect();
    assert!(top.contains(&"Order.total_price"), "{top:?}");
    assert!(r.mentions.contains(&"total_price".to_string()));
    // The test file is ranked after the code it tests.
    let pos = |p: &str| r.files.iter().position(|f| f.path == p).unwrap();
    assert!(pos("tests/test_models.py") > pos("shop/models.py"));
    assert!(
        r.files
            .iter()
            .find(|f| f.path == "tests/test_models.py")
            .unwrap()
            .is_test
    );
}

#[test]
fn symbol_expand_slice_and_map() {
    let d = workspace();
    let e = Engine::open(d.path(), cfg()).unwrap();
    let ids = |hits: &[hk_context::UnitHit]| hits.iter().map(|h| h.id.clone()).collect::<Vec<_>>();
    assert_eq!(
        ids(&e.symbol("total_price", 10)),
        vec!["shop/models.py::Order.total_price"]
    );
    assert_eq!(
        ids(&e.symbol("Order.apply_coupon", 10)),
        vec!["shop/models.py::Order.apply_coupon"]
    );
    assert_eq!(
        ids(&e.symbol("shop.models.lookup_coupon", 10)),
        vec!["shop/models.py::lookup_coupon"]
    );
    assert_eq!(
        ids(&e.symbol("shop/db.py::Connection", 10)),
        vec!["shop/db.py::Connection"]
    );
    assert!(e.symbol("does_not_exist", 10).is_empty());

    // Callers of total_price: apply_coupon (and the test).
    let callers = e
        .expand(
            &["shop/models.py::Order.total_price".into()],
            &[EdgeKind::Calls],
            Direction::In,
            1,
            10,
        )
        .unwrap();
    let names: Vec<&str> = callers.iter().map(|h| h.unit.qualname.as_str()).collect();
    assert!(
        names.contains(&"Order.apply_coupon") && names.contains(&"test_total_price"),
        "{names:?}"
    );
    assert!(callers
        .iter()
        .all(|h| h.edge == EdgeKind::Calls && h.direction == Direction::In && h.hops == 1));
    // Order inherits from Base; Base's methods are two hops away through contains.
    let up = e
        .expand(
            &["shop/models.py::Order".into()],
            &[EdgeKind::Inherits, EdgeKind::Contains],
            Direction::Out,
            2,
            50,
        )
        .unwrap();
    assert!(up.iter().any(|h| h.unit.qualname == "Base" && h.hops == 1));
    assert!(up
        .iter()
        .any(|h| h.unit.qualname == "Base.save" && h.hops == 2));
    assert!(matches!(
        e.expand(&["nope::x".into()], &[], Direction::Both, 1, 5),
        Err(Error::UnknownUnit(_))
    ));
    assert!(matches!(
        e.expand(
            &["shop/db.py::Connection".into()],
            &[],
            Direction::Both,
            0,
            5
        ),
        Err(Error::InvalidArgument(_))
    ));

    let sig = e
        .slice(
            "shop/models.py::Order.total_price",
            SliceForm::Signature,
            None,
        )
        .unwrap();
    assert_eq!(
        sig.text,
        "def total_price(self, discount=0)\nSum of line prices minus the discount."
    );
    let body = e
        .slice("shop/models.py::Order.total_price", SliceForm::Body, None)
        .unwrap();
    assert!(
        body.text
            .starts_with("    def total_price(self, discount=0):")
            && body.text.contains("- discount")
    );
    assert_eq!((body.start_line, body.end_line), (13, 15));
    assert!(!body.stale && !body.truncated);
    let skel = e
        .slice("shop/models.py::Order", SliceForm::Skeleton, None)
        .unwrap();
    assert_eq!(skel.text, "10: class Order(Base)\n    \"An order placed by a customer.\"\n    13: def total_price(self, discount=0)\n    17: def apply_coupon(self, code)");
    let file = e
        .slice("shop/models.py::<module>", SliceForm::File, Some(10))
        .unwrap();
    assert!(file.truncated && file.tokens <= 10 && file.start_line == 1);
    let name = e
        .slice("shop/db.py::Connection.execute", SliceForm::Name, None)
        .unwrap();
    assert_eq!(name.text, "method Connection.execute (shop/db.py:2)");
    assert!(matches!(
        e.slice("shop/db.py::Nope", SliceForm::Body, None),
        Err(Error::UnknownUnit(_))
    ));

    let m = e.map("coupon discount total price", 60);
    assert!(m.tokens <= 60 && !m.units.is_empty());
    assert!(m.text.starts_with("shop/models.py\n"), "{}", m.text);
    let big = e.map("coupon discount total price", 10_000);
    assert!(!big.truncated && big.units.len() > m.units.len());
}

#[test]
fn incremental_refresh_tracks_changes() {
    let d = workspace();
    let r = d.path();
    let mut e = Engine::open(r, cfg()).unwrap();
    let h0 = e.index_hash().to_string();
    let nothing = e.refresh().unwrap();
    assert_eq!(
        (
            nothing.added,
            nothing.changed,
            nothing.removed,
            nothing.rebuilt
        ),
        (0, 0, 0, false)
    );

    write(r, "shop/db.py", "class Connection:\n    def execute(self, sql):\n        return sql\n\n    def rollback(self):\n        pass\n");
    write(
        r,
        "shop/payments.py",
        "def refund(order):\n    return order.total_price()\n",
    );
    fs::remove_file(r.join("shop/views.py")).unwrap();
    let rep = e.refresh().unwrap();
    assert_eq!(
        (rep.added, rep.changed, rep.removed, rep.rebuilt),
        (1, 1, 1, true)
    );
    assert_ne!(e.index_hash(), h0);
    assert_eq!(
        e.symbol("rollback", 5)[0].id,
        "shop/db.py::Connection.rollback"
    );
    assert!(e.symbol("checkout", 5).is_empty());
    let callers = e
        .expand(
            &["shop/models.py::Order.total_price".into()],
            &[EdgeKind::Calls],
            Direction::In,
            1,
            10,
        )
        .unwrap();
    assert!(callers.iter().any(|h| h.unit.qualname == "refund"));
}

#[test]
fn snapshot_reopen_is_identical_and_corruption_recovers() {
    let d = workspace();
    let r = d.path();
    let a = Engine::open(r, cfg()).unwrap();
    let snap = a.snapshot_path().unwrap();
    assert!(snap.starts_with(r.canonicalize().unwrap().join(".harness/index")) && snap.exists());
    let q = "coupon lookup returns wrong discount";
    let ja = serde_json::to_string(&a.locate(q, &LocateOptions::default())).unwrap();
    drop(a);

    let b = Engine::open(r, cfg()).unwrap();
    let st = b.stats();
    assert!(st.last_refresh.from_snapshot);
    assert_eq!(
        (
            st.last_refresh.added,
            st.last_refresh.changed,
            st.last_refresh.removed
        ),
        (0, 0, 0)
    );
    assert_eq!(
        serde_json::to_string(&b.locate(q, &LocateOptions::default())).unwrap(),
        ja
    );
    drop(b);

    fs::write(&snap, b"not a snapshot").unwrap();
    let c = Engine::open(r, cfg()).unwrap();
    let st = c.stats();
    assert!(!st.last_refresh.from_snapshot && st.last_refresh.snapshot_rejected.is_some());
    assert_eq!(
        serde_json::to_string(&c.locate(q, &LocateOptions::default())).unwrap(),
        ja
    );
}

#[test]
fn answers_do_not_depend_on_threads_or_history() {
    let d = workspace();
    let r = d.path();
    let q = "Order total price wrong after apply_coupon in shop.models";
    let mut history = Engine::open(
        r,
        EngineConfig {
            persist: false,
            threads: Some(1),
            ..EngineConfig::default()
        },
    )
    .unwrap();
    // Change the workspace after the first index, so this engine's interner has another history.
    write(
        r,
        "shop/extra.py",
        "def total_price_report(orders):\n    return [o.total_price() for o in orders]\n",
    );
    history.refresh().unwrap();
    let fresh = Engine::open(
        r,
        EngineConfig {
            persist: false,
            threads: Some(8),
            ..EngineConfig::default()
        },
    )
    .unwrap();
    assert_eq!(history.index_hash(), fresh.index_hash());
    let opts = LocateOptions {
        max_files: 50,
        max_units: 100,
    };
    assert_eq!(
        serde_json::to_string(&history.locate(q, &opts)).unwrap(),
        serde_json::to_string(&fresh.locate(q, &opts)).unwrap()
    );
    assert_eq!(
        serde_json::to_string(&history.map(q, 500)).unwrap(),
        serde_json::to_string(&fresh.map(q, 500)).unwrap()
    );
}

#[test]
fn robust_to_odd_files_and_options() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    write(r, "ok.py", "def fine():\n    pass\n");
    write(
        r,
        "broken.py",
        "def broken(:\n    pass\n\ndef after():\n    pass\n",
    );
    fs::write(
        r.join("latin1.py"),
        b"def caf\xe9():\n    pass\n\ndef plain():\n    return '\xff'\n",
    )
    .unwrap();
    write(r, "huge.py", &"x = 1\n".repeat(1000));
    write(r, "README.md", "# not python");
    let e = Engine::open(
        r,
        EngineConfig {
            max_file_bytes: 1000,
            persist: false,
            ..EngineConfig::default()
        },
    )
    .unwrap();
    let s = e.stats();
    assert_eq!(s.files, 3);
    assert_eq!(s.last_refresh.too_large, 1);
    assert_eq!(s.last_refresh.syntax_errors, 2);
    assert!(s.snapshot.is_none());
    assert!(!r.join(".harness").exists(), "persist=false writes nothing");
    assert_eq!(e.symbol("after", 5).len(), 1);
    assert_eq!(e.symbol("plain", 5)[0].kind, UnitKind::Function);
    // Empty and unknown-word queries return nothing rather than failing.
    assert!(e.locate("", &LocateOptions::default()).units.is_empty());
    assert!(e
        .locate("zzzz qqqq", &LocateOptions::default())
        .files
        .is_empty());
    assert!(matches!(
        Engine::open(r.join("missing"), EngineConfig::default()),
        Err(Error::NotADirectory(_))
    ));
}
