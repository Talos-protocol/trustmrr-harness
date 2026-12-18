//! Persisted index state: a checksummed base snapshot plus an append-only log of changes.
//!
//! The base (`context.base`) holds every file's parse output (units, term counts, call and base
//! names, imports, per-unit content hashes) keyed by path, size, modification time and content
//! hash, plus the term and name tables. Each refresh that changes something appends one
//! [`Delta`] record to the log (`context.log`): the strings added to the tables, the files added
//! or re-parsed, the files removed and the files whose metadata changed. A refresh therefore
//! writes only what changed, flushed to disk before it returns, instead of rewriting the index.
//!
//! When the log grows past half the base (at least 4 MiB) the store compacts: it drops strings
//! no file uses any more, writes a new base with the next generation atomically, then starts a
//! new log with that generation. A crash between the two steps leaves a log whose generation is
//! older than the base's; it is ignored because the base already contains it. A torn record at
//! the end of the log (a crash mid-append) is dropped and truncated on open.
//!
//! Derived structures (BM25 postings, symbol tables, the graph) are rebuilt on open; they are
//! fast to compute and keeping them out of the files keeps the format small.

use crate::error::{Error, Result};
use crate::model::{Span, UnitKind};
use crate::parse::Import;
use crate::text::Interner;
use hk_core::{frame, log};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"HKCTX\0\0\x02";
/// Bump when the payload layout or the parse output changes meaning.
pub const FORMAT_VERSION: u32 = 2;
/// Base snapshot file name inside the index directory.
pub const BASE_FILE: &str = "context.base";
/// Log file name inside the index directory.
pub const LOG_FILE: &str = "context.log";
/// Files of earlier formats, removed when a new base is written.
const LEGACY_FILES: &[&str] = &["context-v1.bin"];
/// The log is compacted when it exceeds this share of the base (and a configured minimum).
const COMPACT_RATIO: f64 = 0.5;

/// One indexed file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct FileRec {
    pub path: String,
    pub language: String,
    pub size: u64,
    pub mtime_ns: u128,
    pub hash: [u8; 32],
    pub had_errors: bool,
    pub units: Vec<UnitRec>,
    pub imports: Vec<Import>,
    /// Terms of the file-level index (path words twice, defined names once), sorted by term id.
    pub file_terms: Vec<(u32, u32)>,
}

/// One unit of a file, with interned terms and names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct UnitRec {
    pub kind: UnitKind,
    pub qualname: String,
    pub parent: Option<u32>,
    pub span: Span,
    pub signature: String,
    pub doc: String,
    /// First 8 bytes of the SHA-256 of the unit's source bytes.
    pub hash: u64,
    /// (term id, count), sorted by term id.
    pub terms: Vec<(u32, u32)>,
    /// Name ids of callees, sorted, unique.
    pub calls: Vec<u32>,
    /// Name ids of base classes.
    pub bases: Vec<u32>,
}

/// The base snapshot's payload, and the folded state after replaying the log.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Body {
    pub engine_version: String,
    pub parsers: Vec<String>,
    pub generation: u64,
    pub terms: Interner,
    pub names: Interner,
    pub files: Vec<FileRec>,
}

/// One log record: what a refresh changed.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Delta {
    /// Number of terms before this delta; `terms` continues from there.
    pub terms_from: u32,
    pub terms: Vec<String>,
    pub names_from: u32,
    pub names: Vec<String>,
    /// Files added or re-parsed.
    pub upsert: Vec<FileRec>,
    /// Paths removed.
    pub remove: Vec<String>,
    /// Paths whose size and modification time changed but not their content.
    pub touch: Vec<(String, u64, u128)>,
}

impl Delta {
    pub(crate) fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.names.is_empty()
            && self.upsert.is_empty()
            && self.remove.is_empty()
            && self.touch.is_empty()
    }
}

/// An open store: where it lives and the log being appended to.
#[derive(Debug)]
pub(crate) struct Store {
    dir: PathBuf,
    log: log::LogWriter,
    generation: u64,
    base_bytes: u64,
    /// Interner lengths already on disk (base plus log).
    pub terms_len: usize,
    pub names_len: usize,
}

fn snapshot_err(path: &Path, reason: impl Into<String>) -> Error {
    Error::Snapshot {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Apply a delta to a body. Fails (changing nothing) when the delta does not continue the body's
/// tables, which means the log does not belong to this base.
fn apply(body: &mut Body, d: Delta) -> std::result::Result<(), String> {
    if d.terms_from as usize != body.terms.len() || d.names_from as usize != body.names.len() {
        return Err("log does not continue the snapshot".into());
    }
    if d.terms.iter().any(|s| body.terms.get(s).is_some())
        || d.names.iter().any(|s| body.names.get(s).is_some())
    {
        return Err("log repeats known strings".into());
    }
    body.terms.extend_new(&d.terms);
    body.names.extend_new(&d.names);
    let mut by_path: BTreeMap<String, FileRec> = std::mem::take(&mut body.files)
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();
    for p in d.remove {
        by_path.remove(&p);
    }
    for f in d.upsert {
        by_path.insert(f.path.clone(), f);
    }
    for (p, size, mtime) in d.touch {
        if let Some(f) = by_path.get_mut(&p) {
            f.size = size;
            f.mtime_ns = mtime;
        }
    }
    body.files = by_path.into_values().collect();
    Ok(())
}

impl Store {
    pub(crate) fn base_path(dir: &Path) -> PathBuf {
        dir.join(BASE_FILE)
    }

    /// Load the base and replay the log. `Ok(None)` when there is no base yet.
    pub(crate) fn load(
        dir: &Path,
        engine_version: &str,
        parsers: &[String],
    ) -> Result<Option<(Store, Body, LoadInfo)>> {
        let base = Self::base_path(dir);
        let bytes = match std::fs::read(&base) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("read", &base, e)),
        };
        let payload =
            frame::decode(&bytes, MAGIC, FORMAT_VERSION).map_err(|r| snapshot_err(&base, r))?;
        let mut body: Body = bincode::deserialize(payload)
            .map_err(|e| snapshot_err(&base, format!("decode: {e}")))?;
        if body.engine_version != engine_version {
            return Err(snapshot_err(
                &base,
                format!(
                    "written by engine {}, this is {engine_version}",
                    body.engine_version
                ),
            ));
        }
        if body.parsers != parsers {
            return Err(snapshot_err(
                &base,
                format!("parsers {:?}, now {:?}", body.parsers, parsers),
            ));
        }
        body.terms.rebuild();
        body.names.rebuild();
        let mut info = LoadInfo::default();
        let log_path = dir.join(LOG_FILE);
        let contents = log::read(&log_path).ok().flatten();
        let log = match contents {
            Some(c) if c.generation == body.generation && c.format == FORMAT_VERSION => {
                let mut valid = log::HEADER;
                let mut offset = log::HEADER;
                for rec in &c.records {
                    offset += 8 + rec.len() as u64;
                    let applied = bincode::deserialize::<Delta>(rec)
                        .map_err(|e| e.to_string())
                        .and_then(|d| apply(&mut body, d));
                    match applied {
                        Ok(()) => {
                            valid = offset;
                            info.replayed += 1;
                        }
                        Err(reason) => {
                            info.log_problem = Some(reason);
                            break;
                        }
                    }
                }
                if c.torn && info.log_problem.is_none() {
                    info.log_problem = Some("torn record at the end of the log (dropped)".into());
                }
                log::LogWriter::open(&log_path, valid)
                    .map_err(|e| Error::io("open", &log_path, e))?
            }
            _ => log::LogWriter::create(&log_path, FORMAT_VERSION, body.generation)
                .map_err(|e| Error::io("create", &log_path, e))?,
        };
        let store = Store {
            dir: dir.to_path_buf(),
            generation: body.generation,
            base_bytes: bytes.len() as u64,
            terms_len: body.terms.len(),
            names_len: body.names.len(),
            log,
        };
        Ok(Some((store, body, info)))
    }

    /// Write `body` as a new base (generation after `previous`) and start an empty log.
    pub(crate) fn write_base(dir: &Path, body: &mut Body, previous: Option<u64>) -> Result<Store> {
        body.generation = previous.map_or(1, |g| g + 1);
        let payload =
            bincode::serialize(&*body).map_err(|e| snapshot_err(dir, format!("encode: {e}")))?;
        let bytes = frame::encode(MAGIC, FORMAT_VERSION, &payload);
        let base = Self::base_path(dir);
        frame::write_atomic(&base, &bytes).map_err(|e| Error::io("write", &base, e))?;
        let log_path = dir.join(LOG_FILE);
        let log = log::LogWriter::create(&log_path, FORMAT_VERSION, body.generation)
            .map_err(|e| Error::io("create", &log_path, e))?;
        for legacy in LEGACY_FILES {
            let _ = std::fs::remove_file(dir.join(legacy));
        }
        Ok(Store {
            dir: dir.to_path_buf(),
            generation: body.generation,
            base_bytes: bytes.len() as u64,
            terms_len: body.terms.len(),
            names_len: body.names.len(),
            log,
        })
    }

    /// Append one delta and flush it.
    pub(crate) fn append(&mut self, delta: &Delta) -> Result<()> {
        let rec = bincode::serialize(delta)
            .map_err(|e| snapshot_err(&self.dir, format!("encode: {e}")))?;
        let path = self.log.path().to_path_buf();
        self.log
            .append(&[rec])
            .map_err(|e| Error::io("append", &path, e))?;
        self.terms_len += delta.terms.len();
        self.names_len += delta.names.len();
        Ok(())
    }

    /// True when the log is large enough that the next change should compact instead.
    pub(crate) fn needs_compaction(&self, min_bytes: u64) -> bool {
        let limit = ((self.base_bytes as f64 * COMPACT_RATIO) as u64).max(min_bytes);
        self.log.len() > limit
    }

    /// (generation, length) of the log on disk, as another process may have left it.
    pub(crate) fn on_disk(&self) -> Option<(u64, u64)> {
        log::read_from(&self.dir.join(LOG_FILE), u64::MAX)
            .ok()
            .flatten()
            .map(|t| (t.generation, t.file_len))
    }

    /// Treat the store as being at `generation` (so the next base supersedes another writer's).
    pub(crate) fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn log_bytes(&self) -> u64 {
        self.log.len()
    }

    pub(crate) fn base_bytes(&self) -> u64 {
        self.base_bytes
    }
}

/// What replaying the log found.
#[derive(Debug, Default)]
pub(crate) struct LoadInfo {
    /// Records applied.
    pub replayed: usize,
    /// Why replay stopped early, if it did.
    pub log_problem: Option<String>,
}

/// Drop strings no file references and renumber ids densely in first-use order (files in path
/// order, units in source order). Used before writing a new base.
pub(crate) fn collect_garbage(body: &mut Body) {
    let mut term_map: Vec<u32> = vec![u32::MAX; body.terms.len()];
    let mut name_map: Vec<u32> = vec![u32::MAX; body.names.len()];
    let mut terms: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut tid = |old: u32, terms: &mut Vec<String>, src: &Interner| -> u32 {
        let o = old as usize;
        if term_map[o] == u32::MAX {
            term_map[o] = terms.len() as u32;
            terms.push(src.resolve(old).to_string());
        }
        term_map[o]
    };
    let mut nid = |old: u32, names: &mut Vec<String>, src: &Interner| -> u32 {
        let o = old as usize;
        if name_map[o] == u32::MAX {
            name_map[o] = names.len() as u32;
            names.push(src.resolve(old).to_string());
        }
        name_map[o]
    };
    for f in &mut body.files {
        for u in &mut f.units {
            for t in &mut u.terms {
                t.0 = tid(t.0, &mut terms, &body.terms);
            }
            u.terms.sort_unstable();
            for c in &mut u.calls {
                *c = nid(*c, &mut names, &body.names);
            }
            u.calls.sort_unstable();
            for b in &mut u.bases {
                *b = nid(*b, &mut names, &body.names);
            }
        }
        for t in &mut f.file_terms {
            t.0 = tid(t.0, &mut terms, &body.terms);
        }
        f.file_terms.sort_unstable();
    }
    // Definition names must stay resolvable for call and base linking.
    for f in &body.files {
        for u in &f.units {
            if u.kind != UnitKind::Module {
                if let Some(last) = u.qualname.rsplit('.').next() {
                    if let Some(old) = body.names.get(last) {
                        nid(old, &mut names, &body.names);
                    }
                }
            }
        }
    }
    body.terms = Interner::from_strings(terms);
    body.names = Interner::from_strings(names);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, terms: &mut Interner, names: &mut Interner, word: &str) -> FileRec {
        let t = terms.intern(word);
        let n = names.intern("update");
        FileRec {
            path: path.into(),
            language: "python".into(),
            size: 3,
            mtime_ns: 7,
            hash: [9; 32],
            had_errors: false,
            units: vec![UnitRec {
                kind: UnitKind::Module,
                qualname: "<module>".into(),
                parent: None,
                span: Span {
                    start_line: 1,
                    end_line: 1,
                    start_byte: 0,
                    end_byte: 3,
                },
                signature: path.into(),
                doc: String::new(),
                hash: 1,
                terms: vec![(t, 2)],
                calls: vec![n],
                bases: vec![],
            }],
            imports: vec![],
            file_terms: vec![(t, 2)],
        }
    }

    fn body() -> Body {
        let mut b = Body {
            engine_version: "1.2.3".into(),
            parsers: vec!["python".into()],
            ..Default::default()
        };
        let f = file("a.py", &mut b.terms, &mut b.names, "query");
        b.files.push(f);
        b
    }

    #[test]
    fn base_log_replay_compaction_and_rejections() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("index");
        let parsers = vec!["python".to_string()];
        assert!(Store::load(&dir, "1.2.3", &parsers).unwrap().is_none());
        let mut b = body();
        let mut store = Store::write_base(&dir, &mut b, None).unwrap();
        assert_eq!(store.generation(), 1);

        // Two refreshes: add b.py with a new term, then remove a.py and touch b.py.
        let terms_from = b.terms.len() as u32;
        let fb = file("b.py", &mut b.terms, &mut b.names, "refund");
        let d1 = Delta {
            terms_from,
            terms: b.terms.strings_from(terms_from as usize).to_vec(),
            names_from: b.names.len() as u32,
            upsert: vec![fb.clone()],
            ..Default::default()
        };
        store.append(&d1).unwrap();
        let d2 = Delta {
            terms_from: b.terms.len() as u32,
            names_from: b.names.len() as u32,
            remove: vec!["a.py".into()],
            touch: vec![("b.py".into(), 4, 8)],
            ..Default::default()
        };
        store.append(&d2).unwrap();
        drop(store);

        let (store, loaded, info) = Store::load(&dir, "1.2.3", &parsers).unwrap().unwrap();
        assert_eq!(info.replayed, 2);
        assert!(info.log_problem.is_none());
        assert_eq!(loaded.files.len(), 1);
        assert_eq!(loaded.files[0].path, "b.py");
        assert_eq!((loaded.files[0].size, loaded.files[0].mtime_ns), (4, 8));
        assert_eq!(loaded.terms.get("refund"), Some(1));
        assert!(!store.needs_compaction(4 << 20));
        assert!(store.needs_compaction(0));

        // A torn tail is dropped and truncated.
        let log_path = dir.join(LOG_FILE);
        let mut bytes = std::fs::read(&log_path).unwrap();
        bytes.extend_from_slice(&[200, 0, 0, 0, 1]);
        std::fs::write(&log_path, &bytes).unwrap();
        let (_, again, info) = Store::load(&dir, "1.2.3", &parsers).unwrap().unwrap();
        assert_eq!(info.replayed, 2);
        assert!(info.log_problem.unwrap().contains("torn"));
        assert_eq!(again.files, loaded.files);
        assert_eq!(std::fs::read(&log_path).unwrap().len(), bytes.len() - 5);

        // Compaction drops the unused term and bumps the generation; the old log is ignored.
        let mut compacted = again;
        collect_garbage(&mut compacted);
        assert_eq!(compacted.terms.len(), 1);
        assert_eq!(compacted.files[0].units[0].terms, vec![(0, 2)]);
        let s = Store::write_base(&dir, &mut compacted, Some(store.generation())).unwrap();
        assert_eq!(s.generation(), 2);
        let (_, after, info) = Store::load(&dir, "1.2.3", &parsers).unwrap().unwrap();
        assert_eq!(info.replayed, 0);
        assert_eq!(after.files.len(), 1);
        assert_eq!(after.terms.resolve(0), "refund");

        // Version and parser checks, and a corrupt base.
        assert!(matches!(
            Store::load(&dir, "9.9.9", &parsers),
            Err(Error::Snapshot { .. })
        ));
        assert!(matches!(
            Store::load(&dir, "1.2.3", &["python".to_string(), "go".to_string()]),
            Err(Error::Snapshot { .. })
        ));
        let base = Store::base_path(&dir);
        let mut bytes = std::fs::read(&base).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&base, &bytes).unwrap();
        assert!(matches!(
            Store::load(&dir, "1.2.3", &parsers),
            Err(Error::Snapshot { reason, .. }) if reason.contains("checksum")
        ));
    }

    #[test]
    fn a_log_from_another_base_is_rejected_record_by_record() {
        let mut b = body();
        let bad = Delta {
            terms_from: 99,
            ..Default::default()
        };
        assert!(apply(&mut b, bad).is_err());
        let dup = Delta {
            terms_from: b.terms.len() as u32,
            terms: vec!["query".into()],
            names_from: b.names.len() as u32,
            ..Default::default()
        };
        assert!(apply(&mut b, dup).is_err());
        assert_eq!(b.terms.len(), 1);
    }
}
