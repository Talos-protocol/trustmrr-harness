//! Durable storage in SQLite: the source of truth for memory on disk.
//!
//! `<dir>/memory.db` holds three tables:
//!
//! - `ops`: the change log, one row per operation (`seq`, time, kind, the item it touches, the
//!   operation as JSON, and the chain hash after it). Append-only, except that forgetting scrubs the
//!   content out of the rows that carried it;
//! - `items`: the current state of every item, with its main fields as columns (for inspection and
//!   ad hoc queries) and the full item as JSON;
//! - `meta`: schema version, engine version, and the log position (`seq`) and chain hash (`head`).
//!
//! Every write is one transaction (`BEGIN IMMEDIATE`, so writers from several processes are
//! serialized by SQLite), in WAL mode with `synchronous = FULL`: a write is durable when it returns,
//! and a crash at any point leaves the previous or the new state, never a mix. `secure_delete` is on
//! and the WAL is checkpointed after a forget, so forgotten text leaves the disk.
//!
//! The engine keeps its indexes (BM25, entity graph, slots) in memory, built from `items` on open;
//! other processes' writes are picked up by reading `ops` rows past the last seen `seq`.

use crate::error::{Error, Result};
use crate::model::{Item, Op, Record, Status};
use crate::state::State;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Database file name inside the memory directory.
pub const DB_FILE: &str = "memory.db";
/// Schema version recorded in `meta`.
const SCHEMA_VERSION: &str = "1";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS ops (
    seq    INTEGER PRIMARY KEY,
    at     INTEGER NOT NULL,
    kind   TEXT    NOT NULL,
    item   TEXT    NOT NULL,
    record TEXT    NOT NULL,
    head   TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS ops_item ON ops(item);
CREATE TABLE IF NOT EXISTS items (
    id            TEXT PRIMARY KEY,
    seq           INTEGER NOT NULL,
    kind          TEXT    NOT NULL,
    scope         TEXT    NOT NULL,
    key           TEXT,
    status        TEXT    NOT NULL,
    title         TEXT,
    text          TEXT    NOT NULL,
    session       TEXT,
    valid_from    INTEGER,
    recorded_at   INTEGER NOT NULL,
    superseded_by TEXT,
    data          TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS items_scope ON items(scope, kind, status);
CREATE INDEX IF NOT EXISTS items_key ON items(scope, key);
CREATE INDEX IF NOT EXISTS items_session ON items(scope, session);
";

/// An open database.
pub(crate) struct Db {
    pub path: PathBuf,
    conn: Connection,
    /// True between `begin` and `commit`/`rollback`.
    pub in_tx: bool,
}

fn op_kind(op: &Op) -> (&'static str, &str) {
    match op {
        Op::Put(it) => ("put", it.id.as_str()),
        Op::Merge { id, .. } => ("merge", id),
        Op::Supersede { old, .. } => ("supersede", old),
        Op::Status { id, .. } => ("status", id),
        Op::Feedback { id, .. } => ("feedback", id),
        Op::Forget { id, .. } => ("forget", id),
        Op::Reanchor { id, .. } => ("reanchor", id),
    }
}

/// Ids of every item an operation changes.
fn touched(op: &Op) -> Vec<&str> {
    match op {
        Op::Supersede { old, by } => vec![old.as_str(), by.as_str()],
        other => vec![op_kind(other).1],
    }
}

impl Db {
    fn err(&self, e: impl std::fmt::Display) -> Error {
        Error::Store {
            path: self.path.clone(),
            reason: e.to_string(),
        }
    }

    /// True when a database exists in `dir`.
    pub fn exists(dir: &Path) -> bool {
        dir.join(DB_FILE).exists()
    }

    /// Open (creating when needed) the database in `dir`.
    pub fn open(dir: &Path) -> Result<Db> {
        std::fs::create_dir_all(dir).map_err(|e| Error::io("create directory", dir, e))?;
        let path = dir.join(DB_FILE);
        let conn = Connection::open(&path).map_err(|e| Error::Store {
            path: path.clone(),
            reason: e.to_string(),
        })?;
        let db = Db {
            path,
            conn,
            in_tx: false,
        };
        db.conn
            .busy_timeout(Duration::from_secs(30))
            .map_err(|e| db.err(e))?;
        db.conn
            .execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA secure_delete = ON; PRAGMA foreign_keys = ON;",
            )
            .map_err(|e| db.err(e))?;
        db.conn
            .execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA} COMMIT;"))
            .map_err(|e| db.err(e))?;
        let version: Option<String> = db
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| db.err(e))?;
        match version.as_deref() {
            None => {
                db.conn
                    .execute(
                        "INSERT OR IGNORE INTO meta(key, value) VALUES ('schema', ?1), ('seq', '0'), ('head', '')",
                        params![SCHEMA_VERSION],
                    )
                    .map_err(|e| db.err(e))?;
            }
            Some(SCHEMA_VERSION) => {}
            Some(v) => {
                return Err(db.err(format!(
                    "schema version {v}, this engine reads {SCHEMA_VERSION}"
                )))
            }
        }
        Ok(db)
    }

    fn meta(&self, key: &str) -> Result<String> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .map_err(|e| self.err(e))
    }

    /// The log position and chain hash on disk.
    pub fn position(&self) -> Result<(u64, String)> {
        let seq: u64 = self
            .meta("seq")?
            .parse()
            .map_err(|e| self.err(format!("meta seq: {e}")))?;
        Ok((seq, self.meta("head")?))
    }

    /// Every item, in creation order, with the log position and chain hash.
    pub fn load(&self) -> Result<State> {
        let (seq, head) = self.position()?;
        let mut stmt = self
            .conn
            .prepare("SELECT data FROM items ORDER BY seq, id")
            .map_err(|e| self.err(e))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| self.err(e))?;
        let mut items = Vec::new();
        for row in rows {
            let json = row.map_err(|e| self.err(e))?;
            let item: Item =
                serde_json::from_str(&json).map_err(|e| self.err(format!("item: {e}")))?;
            items.push(item);
        }
        Ok(State::from_items(items, seq, head))
    }

    /// Operations after `seq`, in order (what other processes wrote).
    pub fn ops_after(&self, seq: u64) -> Result<Vec<Record>> {
        let mut stmt = self
            .conn
            .prepare("SELECT record FROM ops WHERE seq > ?1 ORDER BY seq")
            .map_err(|e| self.err(e))?;
        let rows = stmt
            .query_map(params![seq as i64], |r| r.get::<_, String>(0))
            .map_err(|e| self.err(e))?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(|e| self.err(e))?;
            out.push(serde_json::from_str(&json).map_err(|e| self.err(format!("op: {e}")))?);
        }
        Ok(out)
    }

    /// Start a write transaction (waits for other writers).
    pub fn begin(&mut self) -> Result<()> {
        if !self.in_tx {
            self.conn
                .execute_batch("BEGIN IMMEDIATE")
                .map_err(|e| self.err(e))?;
            self.in_tx = true;
        }
        Ok(())
    }

    pub fn commit(&mut self) -> Result<()> {
        if self.in_tx {
            self.conn.execute_batch("COMMIT").map_err(|e| self.err(e))?;
            self.in_tx = false;
        }
        Ok(())
    }

    pub fn rollback(&mut self) {
        if self.in_tx {
            let _ = self.conn.execute_batch("ROLLBACK");
            self.in_tx = false;
        }
    }

    /// Write staged records (with their chain hashes) and the items they touched, inside the open
    /// transaction. `head_before` is the chain hash before the first record.
    pub fn write(&self, records: &[Record], head_before: &str, state: &State) -> Result<()> {
        let mut head = head_before.to_string();
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        {
            let mut ins = self
                .conn
                .prepare_cached("INSERT INTO ops(seq, at, kind, item, record, head) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
                .map_err(|e| self.err(e))?;
            for r in records {
                head = State::chain(&head, r);
                let (kind, item) = op_kind(&r.op);
                let json = serde_json::to_string(r).map_err(|e| self.err(e))?;
                ins.execute(params![r.seq as i64, r.at, kind, item, json, head])
                    .map_err(|e| self.err(e))?;
                ids.extend(touched(&r.op));
            }
        }
        {
            let mut up = self
                .conn
                .prepare_cached(
                    "INSERT INTO items(id, seq, kind, scope, key, status, title, text, session, valid_from, recorded_at, superseded_by, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                     ON CONFLICT(id) DO UPDATE SET seq = excluded.seq, kind = excluded.kind, scope = excluded.scope, key = excluded.key,
                       status = excluded.status, title = excluded.title, text = excluded.text, session = excluded.session,
                       valid_from = excluded.valid_from, recorded_at = excluded.recorded_at, superseded_by = excluded.superseded_by,
                       data = excluded.data",
                )
                .map_err(|e| self.err(e))?;
            for id in ids {
                let Some(i) = state.get(id) else { continue };
                let it = &state.items[i as usize];
                let json = serde_json::to_string(it).map_err(|e| self.err(e))?;
                up.execute(params![
                    it.id,
                    it.seq as i64,
                    it.kind.as_str(),
                    it.scope,
                    it.key,
                    it.status().as_str(),
                    it.title,
                    it.text,
                    it.session,
                    it.valid_from,
                    it.recorded_at,
                    it.superseded.as_ref().map(|s| s.1.clone()),
                    json
                ])
                .map_err(|e| self.err(e))?;
            }
        }
        if let Some(last) = records.last() {
            self.set_position(last.seq, &head)?;
        }
        Ok(())
    }

    fn set_position(&self, seq: u64, head: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta(key, value) VALUES ('seq', ?1), ('head', ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![seq.to_string(), head],
            )
            .map_err(|e| self.err(e))?;
        Ok(())
    }

    /// Remove forgotten content from the log rows that carried it: the item a `put` created is
    /// replaced by its blanked state, and the evidence of `merge` rows is cleared. The chain hashes
    /// stay as recorded (they no longer verify the scrubbed rows, by design).
    pub fn scrub(&self, forgotten: &[String], state: &State) -> Result<()> {
        let mut sel = self
            .conn
            .prepare("SELECT seq, record FROM ops WHERE item = ?1 AND kind IN ('put', 'merge')")
            .map_err(|e| self.err(e))?;
        let mut upd = self
            .conn
            .prepare("UPDATE ops SET record = ?2 WHERE seq = ?1")
            .map_err(|e| self.err(e))?;
        for id in forgotten {
            let Some(i) = state.get(id) else { continue };
            let blank = &state.items[i as usize];
            let rows: Vec<(i64, String)> = sel
                .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| self.err(e))?
                .collect::<std::result::Result<_, _>>()
                .map_err(|e| self.err(e))?;
            for (seq, json) in rows {
                let mut rec: Record = serde_json::from_str(&json).map_err(|e| self.err(e))?;
                match &mut rec.op {
                    Op::Put(item) => {
                        let mut b = blank.clone();
                        b.status_log.retain(|(s, _, _)| *s <= rec.seq);
                        b.status_log
                            .push((rec.seq, Status::Forgotten, String::new()));
                        b.superseded = None;
                        b.feedback.clear();
                        **item = b;
                    }
                    Op::Merge { provenance, .. } => provenance.evidence.clear(),
                    _ => {}
                }
                let new = serde_json::to_string(&rec).map_err(|e| self.err(e))?;
                upd.execute(params![seq, new]).map_err(|e| self.err(e))?;
            }
        }
        Ok(())
    }

    /// Move everything from the WAL into the database file and truncate the WAL (after a forget,
    /// so no copy of the forgotten pages remains).
    pub fn checkpoint(&self) -> Result<()> {
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(|e| self.err(e))
    }

    /// Replace the whole state (importing a store of the earlier format). Inside a transaction.
    pub fn import(&self, state: &State) -> Result<()> {
        let mut up = self
            .conn
            .prepare(
                "INSERT OR REPLACE INTO items(id, seq, kind, scope, key, status, title, text, session, valid_from, recorded_at, superseded_by, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )
            .map_err(|e| self.err(e))?;
        for it in &state.items {
            let json = serde_json::to_string(it).map_err(|e| self.err(e))?;
            up.execute(params![
                it.id,
                it.seq as i64,
                it.kind.as_str(),
                it.scope,
                it.key,
                it.status().as_str(),
                it.title,
                it.text,
                it.session,
                it.valid_from,
                it.recorded_at,
                it.superseded.as_ref().map(|s| s.1.clone()),
                json
            ])
            .map_err(|e| self.err(e))?;
        }
        self.set_position(state.seq, &state.head)
    }

    /// Sizes for stats.
    pub fn sizes(&self) -> (u64, u64, u64) {
        let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let wal = PathBuf::from(format!("{}-wal", self.path.display()));
        let ops: i64 = self
            .conn
            .query_row("SELECT count(*) FROM ops", [], |r| r.get(0))
            .unwrap_or(0);
        (len(&self.path), len(&wal), ops as u64)
    }

    /// `PRAGMA optimize` and a WAL checkpoint (housekeeping).
    pub fn optimize(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA optimize;")
            .map_err(|e| self.err(e))?;
        self.checkpoint()
    }
}
