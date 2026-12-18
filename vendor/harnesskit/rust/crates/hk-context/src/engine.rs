//! The engine: opening a workspace, keeping its index fresh, and the derived structures queries
//! run on.

use crate::error::{Error, Result};
use crate::graph::{Graph, WeightedEdge};
use crate::index::Bm25;
use crate::model::{unit_id, EdgeKind, UnitKind};
use crate::parse::{ParsedFile, Registry};
use crate::source::{self, SourceFile};
use crate::store::{self, Body, Delta, FileRec, Store, UnitRec};
use crate::text::{for_each_term, Interner};
use crate::ENGINE_VERSION;
use hk_core::lru::{CacheStats, Lru};
use rayon::prelude::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Most unit ids listed in [`RefreshReport::changed_units`].
const MAX_CHANGED_UNITS: usize = 500;

/// How the engine indexes a workspace.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Files larger than this are skipped (and reported). Default 2 MiB.
    pub max_file_bytes: u64,
    /// Save the index under `index_dir` after each refresh that changed it. Default true.
    pub persist: bool,
    /// Where the snapshot lives. Default `<root>/.harness/index`.
    pub index_dir: Option<PathBuf>,
    /// Follow symbolic links while walking. Default false.
    pub follow_links: bool,
    /// Worker threads for parsing. Default: all cores.
    pub threads: Option<usize>,
    /// Rankings kept in the read cache (one per distinct query). Default 128.
    pub rank_cache_entries: usize,
    /// Bytes of source text kept in the read cache for `slice`. Default 64 MiB.
    pub source_cache_bytes: usize,
    /// The log is compacted into a new base once it exceeds half the base and at least this
    /// many bytes. Default 4 MiB.
    pub compact_log_bytes: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            max_file_bytes: 2 * 1024 * 1024,
            persist: true,
            index_dir: None,
            follow_links: false,
            threads: None,
            rank_cache_entries: 128,
            source_cache_bytes: 64 * 1024 * 1024,
            compact_log_bytes: 4 * 1024 * 1024,
        }
    }
}

/// What a refresh did.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct RefreshReport {
    /// Files in the index after the refresh.
    pub files: usize,
    /// Files new since the last refresh.
    pub added: usize,
    /// Files whose content changed (re-parsed).
    pub changed: usize,
    /// Files that disappeared.
    pub removed: usize,
    /// Files whose metadata changed but content did not (not re-parsed).
    pub touched: usize,
    /// Files skipped because they exceed `max_file_bytes`.
    pub too_large: usize,
    /// Files that could not be read this time (kept out of the index; retried next refresh).
    pub unreadable: usize,
    /// Indexed files whose parse met syntax errors (their valid parts are indexed).
    pub syntax_errors: usize,
    /// True when the index changed and derived structures were rebuilt.
    pub rebuilt: bool,
    /// True when the index was loaded from a snapshot during this open.
    pub from_snapshot: bool,
    /// Why a snapshot was not used, if one existed but was rejected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_rejected: Option<String>,
    /// Log records replayed on open.
    pub log_replayed: usize,
    /// Why log replay stopped early on open (a torn tail, a foreign log), if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_problem: Option<String>,
    /// Ids of units added, changed or removed by this refresh (not reported on open), at most
    /// 500.
    pub changed_units: Vec<String>,
    /// True when more units changed than `changed_units` lists.
    pub changed_units_truncated: bool,
    /// True when this refresh compacted the log into a new base snapshot.
    pub compacted: bool,
    /// Bytes appended to the log by this refresh.
    pub appended_bytes: u64,
    /// Milliseconds: walking and stat.
    pub walk_ms: f64,
    /// Milliseconds: reading, hashing and parsing changed files.
    pub parse_ms: f64,
    /// Milliseconds: building indexes and the graph.
    pub build_ms: f64,
    /// Milliseconds: writing the snapshot.
    pub persist_ms: f64,
    /// Milliseconds in total.
    pub total_ms: f64,
}

/// Size and shape of the index.
#[derive(Debug, Clone, Serialize)]
pub struct Stats {
    /// Engine version.
    pub engine_version: &'static str,
    /// Hash of the indexed content (changes whenever any indexed file changes).
    pub index_hash: String,
    /// Workspace root.
    pub root: String,
    /// Indexed files.
    pub files: usize,
    /// Units by kind.
    pub units: BTreeMap<String, usize>,
    /// Typed edges by kind.
    pub edges: BTreeMap<String, usize>,
    /// Distinct search terms.
    pub terms: usize,
    /// Registered languages.
    pub languages: Vec<&'static str>,
    /// Base snapshot file, when persistence is on.
    pub snapshot: Option<String>,
    /// On-disk state, when persistence is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<StoreReport>,
    /// Read caches.
    pub cache: CacheReport,
    /// The last refresh.
    pub last_refresh: RefreshReport,
}

/// On-disk state of the index.
#[derive(Debug, Clone, Serialize)]
pub struct StoreReport {
    /// Generation of the base snapshot (bumped by each compaction).
    pub generation: u64,
    /// Size of the base snapshot.
    pub base_bytes: u64,
    /// Size of the append-only log.
    pub log_bytes: u64,
}

/// Read cache counters.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CacheReport {
    /// Rankings by query (cleared when the index changes).
    pub rank: CacheStats,
    /// Source text read by `slice`.
    pub source: CacheStats,
}

/// Source text of one file as last read, with the metadata it was read at.
#[derive(Debug)]
pub(crate) struct SourceText {
    pub size: u64,
    pub mtime_ns: u128,
    pub hash: [u8; 32],
    pub text: String,
}

/// The engine's read caches.
pub(crate) struct Caches {
    pub rank: Lru<String, Arc<crate::query::Ranked>>,
    pub source: Lru<String, Arc<SourceText>>,
}

/// Position of a unit: (file index, unit index within the file).
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnitRef {
    pub file: u32,
    pub local: u32,
}

/// Structures derived from the records, rebuilt after every change.
#[derive(Default)]
pub(crate) struct Built {
    pub units: Vec<UnitRef>,
    pub unit_ids: Vec<String>,
    pub id_index: HashMap<String, u32>,
    /// First global unit index of each file (its module unit).
    pub file_first: Vec<u32>,
    pub file_index: HashMap<String, u32>,
    pub file_is_test: Vec<bool>,
    pub unit_bm25: Bm25,
    pub file_bm25: Bm25,
    /// Definitions by last name segment (name id → global units, ascending).
    pub defs_by_name: HashMap<u32, Vec<u32>>,
    /// Units by qualname (exact, case-sensitive).
    pub by_qualname: HashMap<String, Vec<u32>>,
    pub graph: Graph,
    pub index_hash: String,
}

/// The context engine over one workspace. Not internally synchronized: wrap it in a lock to
/// share it between threads (queries take `&self`, refresh takes `&mut self`).
pub struct Engine {
    pub(crate) root: PathBuf,
    pub(crate) config: EngineConfig,
    pub(crate) registry: Registry,
    pub(crate) terms: Interner,
    pub(crate) names: Interner,
    pub(crate) files: Vec<FileRec>,
    pub(crate) built: Built,
    pub(crate) caches: Mutex<Caches>,
    store: Option<Store>,
    pool: rayon::ThreadPool,
    last: RefreshReport,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("root", &self.root)
            .field("files", &self.files.len())
            .field("units", &self.built.units.len())
            .finish()
    }
}

fn ms(t: Instant) -> f64 {
    (t.elapsed().as_secs_f64() * 1e5).round() / 100.0
}

/// A parsed file with its terms and names deduplicated into file-local tables, computed in
/// parallel so the sequential interning step only sees each distinct string of a file once.
struct Prepared {
    units: Vec<PreparedUnit>,
    vocab: Vec<String>,
    names: Vec<String>,
    file_terms: Vec<(u32, u32)>,
    imports: Vec<crate::parse::Import>,
    had_errors: bool,
}

struct PreparedUnit {
    kind: UnitKind,
    qualname: String,
    parent: Option<u32>,
    span: crate::model::Span,
    signature: String,
    doc: String,
    hash: u64,
    terms: Vec<(u32, u32)>,
    calls: Vec<u32>,
    bases: Vec<u32>,
}

fn local_id(table: &mut HashMap<String, u32>, list: &mut Vec<String>, s: String) -> u32 {
    if let Some(&i) = table.get(&s) {
        return i;
    }
    let i = list.len() as u32;
    table.insert(s.clone(), i);
    list.push(s);
    i
}

/// First 8 bytes of the SHA-256 of `bytes`, as a number.
pub(crate) fn hash64(bytes: &[u8]) -> u64 {
    let d = Sha256::digest(bytes);
    u64::from_le_bytes(d[..8].try_into().expect("8 bytes"))
}

fn prepare(path: &str, parsed: ParsedFile, source: &[u8]) -> Prepared {
    let mut vocab = parsed.vocab;
    let mut extra: Vec<String> = Vec::new();
    let mut names = Vec::new();
    let mut nt: HashMap<String, u32> = HashMap::new();
    let mut file_counts: BTreeMap<u32, u32> = BTreeMap::new();
    let units;
    {
        // The file-level terms (path words, defined names) are already in the parser's table;
        // anything that is not is appended after it.
        let index: HashMap<&str, u32> = vocab
            .iter()
            .enumerate()
            .map(|(i, s)| (s.as_str(), i as u32))
            .collect();
        let base = vocab.len() as u32;
        let mut extra_ids: HashMap<String, u32> = HashMap::new();
        let mut id_of = |t: &str| -> u32 {
            if let Some(&i) = index.get(t) {
                return i;
            }
            if let Some(&i) = extra_ids.get(t) {
                return i;
            }
            let i = base + extra.len() as u32;
            extra.push(t.to_owned());
            extra_ids.insert(t.to_owned(), i);
            i
        };
        let stem = path
            .rsplit_once('.')
            .map_or(path, |(s, _)| s)
            .replace('/', " ");
        for_each_term(&stem, |t| *file_counts.entry(id_of(t)).or_insert(0) += 2);
        units = parsed
            .units
            .into_iter()
            .map(|u| {
                if u.kind != UnitKind::Module {
                    let last = u.qualname.rsplit('.').next().unwrap_or("").to_string();
                    for_each_term(&last, |t| *file_counts.entry(id_of(t)).or_insert(0) += 1);
                    // The unit's own name must be in the name table for call and base resolution.
                    local_id(&mut nt, &mut names, last);
                }
                let calls = u
                    .calls
                    .into_iter()
                    .map(|c| local_id(&mut nt, &mut names, c))
                    .collect();
                let bases = u
                    .bases
                    .into_iter()
                    .map(|b| local_id(&mut nt, &mut names, b))
                    .collect();
                let (a, z) = (u.span.start_byte as usize, u.span.end_byte as usize);
                let hash = hash64(source.get(a.min(z)..z.min(source.len())).unwrap_or(&[]));
                PreparedUnit {
                    kind: u.kind,
                    qualname: u.qualname,
                    parent: u.parent,
                    span: u.span,
                    signature: u.signature,
                    doc: u.doc,
                    hash,
                    terms: u.terms,
                    calls,
                    bases,
                }
            })
            .collect::<Vec<_>>();
    }
    vocab.extend(extra);
    Prepared {
        units,
        vocab,
        names,
        file_terms: file_counts.into_iter().collect(),
        imports: parsed.imports,
        had_errors: parsed.had_errors,
    }
}

impl Engine {
    /// Open a workspace with the default languages: load the snapshot if it is valid, then
    /// bring the index up to date with the files on disk.
    pub fn open(root: impl AsRef<Path>, config: EngineConfig) -> Result<Engine> {
        Engine::open_with(root, config, Registry::default())
    }

    /// Open with an explicit set of language parsers.
    pub fn open_with(
        root: impl AsRef<Path>,
        config: EngineConfig,
        registry: Registry,
    ) -> Result<Engine> {
        let t0 = Instant::now();
        let root = root.as_ref();
        if !root.is_dir() {
            return Err(Error::NotADirectory(root.to_path_buf()));
        }
        let root = root
            .canonicalize()
            .map_err(|e| Error::io("resolve", root, e))?;
        let mut builder =
            rayon::ThreadPoolBuilder::new().thread_name(|i| format!("hk-context-{i}"));
        if let Some(n) = config.threads {
            builder = builder.num_threads(n.max(1));
        }
        let pool = builder
            .build()
            .map_err(|e| Error::InvalidArgument(format!("thread pool: {e}")))?;
        let caches = Mutex::new(Caches {
            rank: Lru::new(config.rank_cache_entries, usize::MAX),
            source: Lru::new(4096, config.source_cache_bytes),
        });
        let mut engine = Engine {
            root,
            config,
            registry,
            terms: Interner::default(),
            names: Interner::default(),
            files: Vec::new(),
            built: Built::default(),
            caches,
            store: None,
            pool,
            last: RefreshReport::default(),
        };
        let mut from_snapshot = false;
        let mut rejected = None;
        let (mut replayed, mut log_problem) = (0, None);
        if let Some(dir) = engine.index_dir() {
            // Another process may be writing the same index: load under its lock (a torn tail is
            // truncated on load, which must not race an append).
            let _guard = if Store::base_path(&dir).exists() {
                hk_core::log::lock_dir(&dir).ok()
            } else {
                None
            };
            match Store::load(&dir, ENGINE_VERSION, &engine.parser_ids()) {
                Ok(Some((st, body, info))) => {
                    engine.terms = body.terms;
                    engine.names = body.names;
                    engine.files = body.files;
                    engine.store = Some(st);
                    from_snapshot = true;
                    replayed = info.replayed;
                    log_problem = info.log_problem;
                }
                Ok(None) => {}
                Err(e) => rejected = Some(e.to_string()),
            }
        }
        let mut report = engine.refresh_inner(true, from_snapshot)?;
        report.from_snapshot = from_snapshot;
        report.snapshot_rejected = rejected;
        report.log_replayed = replayed;
        report.log_problem = log_problem;
        report.total_ms = ms(t0);
        engine.last = report.clone();
        Ok(engine)
    }

    /// Bring the index up to date with the files on disk. Only new or changed files are read
    /// and parsed; derived structures are rebuilt only if something changed.
    pub fn refresh(&mut self) -> Result<RefreshReport> {
        let t0 = Instant::now();
        let mut r = self.refresh_inner(false, false)?;
        r.total_ms = ms(t0);
        self.last = r.clone();
        Ok(r)
    }

    /// The workspace root (canonical).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Hash of the indexed content; equal hashes mean equal answers for equal queries.
    pub fn index_hash(&self) -> &str {
        &self.built.index_hash
    }

    /// The directory holding the index, when persistence is on.
    pub fn index_dir(&self) -> Option<PathBuf> {
        self.config.persist.then(|| {
            self.config
                .index_dir
                .clone()
                .unwrap_or_else(|| self.root.join(".harness").join("index"))
        })
    }

    /// The base snapshot file, when persistence is on.
    pub fn snapshot_path(&self) -> Option<PathBuf> {
        self.index_dir().map(|d| Store::base_path(&d))
    }

    /// Read cache counters.
    pub fn cache_report(&self) -> CacheReport {
        let c = self.caches.lock().unwrap_or_else(|p| p.into_inner());
        CacheReport {
            rank: c.rank.stats(),
            source: c.source.stats(),
        }
    }

    fn parser_ids(&self) -> Vec<String> {
        self.registry.ids().into_iter().map(String::from).collect()
    }

    /// Size and shape of the index.
    pub fn stats(&self) -> Stats {
        let mut units = BTreeMap::new();
        for f in &self.files {
            for u in &f.units {
                *units.entry(u.kind.as_str().to_string()).or_insert(0) += 1;
            }
        }
        let edges = self
            .built
            .graph
            .counts_by_kind()
            .iter()
            .map(|(k, n)| (k.as_str().to_string(), *n))
            .collect();
        Stats {
            engine_version: ENGINE_VERSION,
            index_hash: self.built.index_hash.clone(),
            root: self.root.display().to_string(),
            files: self.files.len(),
            units,
            edges,
            terms: self.terms.len(),
            languages: self.registry.ids(),
            snapshot: self.snapshot_path().map(|p| p.display().to_string()),
            store: self.store.as_ref().map(|s| StoreReport {
                generation: s.generation(),
                base_bytes: s.base_bytes(),
                log_bytes: s.log_bytes(),
            }),
            cache: self.cache_report(),
            last_refresh: self.last.clone(),
        }
    }

    fn refresh_inner(&mut self, first: bool, loaded: bool) -> Result<RefreshReport> {
        let mut rep = RefreshReport::default();
        let t = Instant::now();
        let registry = &self.registry;
        let (found, too_large) = source::walk(
            &self.root,
            &|p| registry.for_path(p).is_some(),
            self.config.max_file_bytes,
            self.config.follow_links,
        )?;
        rep.too_large = too_large.len();
        rep.walk_ms = ms(t);

        let t = Instant::now();
        let mut prof = crate::profile::Timer::start("refresh");
        let old: HashMap<String, usize> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.clone(), i))
            .collect();
        enum Plan {
            Keep(usize),
            Check(usize),
            New,
        }
        let plans: Vec<(&SourceFile, Plan)> = found
            .iter()
            .map(|sf| match old.get(sf.rel.as_str()) {
                Some(&i)
                    if self.files[i].size == sf.size
                        && self.files[i].mtime_ns == sf.mtime_ns
                        && sf.mtime_ns != 0 =>
                {
                    (sf, Plan::Keep(i))
                }
                Some(&i) => (sf, Plan::Check(i)),
                None => (sf, Plan::New),
            })
            .collect();

        // Read, hash and (if the content changed) parse, in parallel.
        enum Outcome {
            Keep(usize),
            Touch(usize, u64, u128),
            Parsed(Box<(Prepared, [u8; 32], u64, u128, &'static str)>, bool),
            Unreadable,
        }
        let files = &self.files;
        let outcomes: Vec<Outcome> = self.pool.install(|| {
            plans
                .par_iter()
                .map(|(sf, plan)| {
                    if let Plan::Keep(i) = plan {
                        return Outcome::Keep(*i);
                    }
                    let Ok(bytes) = std::fs::read(&sf.abs) else {
                        return Outcome::Unreadable;
                    };
                    let hash: [u8; 32] = Sha256::digest(&bytes).into();
                    if let Plan::Check(i) = plan {
                        if files[*i].hash == hash {
                            return Outcome::Touch(*i, bytes.len() as u64, sf.mtime_ns);
                        }
                    }
                    let parser = registry
                        .for_path(&sf.rel)
                        .expect("walk only yields files with a parser");
                    match parser.parse(&sf.rel, &bytes) {
                        Ok(parsed) => Outcome::Parsed(
                            Box::new((
                                prepare(&sf.rel, parsed, &bytes),
                                hash,
                                bytes.len() as u64,
                                sf.mtime_ns,
                                parser.id(),
                            )),
                            matches!(plan, Plan::Check(_)),
                        ),
                        Err(_) => Outcome::Unreadable,
                    }
                })
                .collect()
        });

        prof.lap("read_hash_parse");
        let mut next: Vec<FileRec> = Vec::with_capacity(found.len());
        let mut changed_any = false;
        let mut delta = Delta::default();
        let mut changed_units: Vec<String> = Vec::new();
        for (outcome, (sf, _)) in outcomes.into_iter().zip(&plans) {
            match outcome {
                Outcome::Keep(i) => next.push(self.files[i].clone()),
                Outcome::Touch(i, size, mtime) => {
                    let mut f = self.files[i].clone();
                    f.size = size;
                    f.mtime_ns = mtime;
                    rep.touched += 1;
                    delta.touch.push((f.path.clone(), size, mtime));
                    next.push(f);
                }
                Outcome::Parsed(b, existed) => {
                    let (prep, hash, size, mtime, lang) = *b;
                    if existed {
                        rep.changed += 1;
                    } else {
                        rep.added += 1;
                    }
                    changed_any = true;
                    let rec = self.record(&sf.rel, lang, size, mtime, hash, prep);
                    if !first {
                        let old = old.get(sf.rel.as_str()).map(|&i| &self.files[i]);
                        unit_changes(old, Some(&rec), &mut changed_units);
                    }
                    delta.upsert.push(rec.clone());
                    next.push(rec);
                }
                Outcome::Unreadable => rep.unreadable += 1,
            }
        }
        let present: std::collections::HashSet<&str> =
            next.iter().map(|f| f.path.as_str()).collect();
        for f in &self.files {
            if !present.contains(f.path.as_str()) {
                rep.removed += 1;
                delta.remove.push(f.path.clone());
                if !first {
                    unit_changes(Some(f), None, &mut changed_units);
                }
            }
        }
        changed_any |= rep.removed > 0;
        changed_units.sort();
        changed_units.dedup();
        rep.changed_units_truncated = changed_units.len() > MAX_CHANGED_UNITS;
        changed_units.truncate(MAX_CHANGED_UNITS);
        rep.changed_units = changed_units;
        prof.lap("intern");
        rep.parse_ms = ms(t);
        drop(old);
        self.files = next;
        rep.files = self.files.len();
        rep.syntax_errors = self.files.iter().filter(|f| f.had_errors).count();

        if changed_any || first {
            let t = Instant::now();
            self.built = self.build();
            rep.build_ms = ms(t);
            rep.rebuilt = true;
        }
        if self.config.persist {
            let t = Instant::now();
            // A store that cannot be written (read-only checkout, full disk) costs the next
            // start a re-parse; it must not fail the refresh.
            match self.persist(delta, first && !loaded) {
                Ok((appended, compacted)) => {
                    rep.appended_bytes = appended;
                    rep.compacted = compacted;
                }
                Err(e) => {
                    self.store = None;
                    rep.log_problem = Some(format!("could not persist the index: {e}"));
                }
            }
            if rep.compacted {
                // Compaction renumbers terms and names: rebuild what depends on the ids.
                self.built = self.build();
                rep.rebuilt = true;
            }
            rep.persist_ms = ms(t);
        }
        Ok(rep)
    }

    /// Write what this refresh changed: append `delta` to the log, or write a new base when
    /// there is no store yet, when `fresh` (first open without a usable snapshot) or when the log
    /// has grown past its compaction threshold. Returns (bytes appended, compacted).
    fn persist(&mut self, mut delta: Delta, fresh: bool) -> Result<(u64, bool)> {
        let dir = self.index_dir().expect("persist is on");
        let min = self.config.compact_log_bytes;
        // Writers on one index directory (several engine processes) are serialized by its lock.
        // If another process wrote since this one last did, its records are not in this delta's
        // base: write a full base instead of appending.
        let _guard = if dir.exists() || !self.files.is_empty() {
            Some(hk_core::log::lock_dir(&dir).map_err(|e| Error::io("lock", &dir, e))?)
        } else {
            None
        };
        let disk = self.store.as_ref().and_then(|s| s.on_disk());
        let moved = self
            .store
            .as_ref()
            .is_some_and(|s| disk != Some((s.generation(), s.log_bytes())));
        if moved {
            let newest = disk
                .map_or(0, |d| d.0)
                .max(self.store.as_ref().map_or(0, |s| s.generation()));
            if let Some(st) = self.store.as_mut() {
                st.set_generation(newest);
            }
        }
        let compact = fresh || moved || self.store.as_ref().is_none_or(|s| s.needs_compaction(min));
        if compact {
            if self.files.is_empty() && self.store.is_none() && !dir.exists() {
                return Ok((0, false));
            }
            let mut body = Body {
                engine_version: ENGINE_VERSION.to_string(),
                parsers: self.parser_ids(),
                generation: 0,
                terms: std::mem::take(&mut self.terms),
                names: std::mem::take(&mut self.names),
                files: std::mem::take(&mut self.files),
            };
            store::collect_garbage(&mut body);
            let previous = self.store.as_ref().map(|s| s.generation());
            let result = Store::write_base(&dir, &mut body, previous);
            self.terms = body.terms;
            self.names = body.names;
            self.files = body.files;
            self.store = Some(result?);
            return Ok((0, true));
        }
        let st = self.store.as_mut().expect("checked above");
        delta.terms_from = st.terms_len as u32;
        delta.terms = self.terms.strings_from(st.terms_len).to_vec();
        delta.names_from = st.names_len as u32;
        delta.names = self.names.strings_from(st.names_len).to_vec();
        if delta.is_empty() {
            return Ok((0, false));
        }
        let before = st.log_bytes();
        st.append(&delta)?;
        Ok((st.log_bytes() - before, false))
    }

    /// Map a prepared file's local term and name ids to the engine's interners. Sequential (the
    /// interners are shared) but touches each distinct term of the file once.
    fn record(
        &mut self,
        path: &str,
        language: &str,
        size: u64,
        mtime_ns: u128,
        hash: [u8; 32],
        prep: Prepared,
    ) -> FileRec {
        let term_ids: Vec<u32> = prep.vocab.iter().map(|s| self.terms.intern(s)).collect();
        let name_ids: Vec<u32> = prep.names.iter().map(|s| self.names.intern(s)).collect();
        let remap = |pairs: &[(u32, u32)]| -> Vec<(u32, u32)> {
            let mut v: Vec<(u32, u32)> = pairs
                .iter()
                .map(|&(l, c)| (term_ids[l as usize], c))
                .collect();
            v.sort_unstable();
            v
        };
        let units = prep
            .units
            .into_iter()
            .map(|u| {
                let mut calls: Vec<u32> = u.calls.iter().map(|&l| name_ids[l as usize]).collect();
                calls.sort_unstable();
                calls.dedup();
                UnitRec {
                    kind: u.kind,
                    qualname: u.qualname,
                    parent: u.parent,
                    span: u.span,
                    signature: u.signature,
                    doc: u.doc,
                    hash: u.hash,
                    terms: remap(&u.terms),
                    calls,
                    bases: u.bases.iter().map(|&l| name_ids[l as usize]).collect(),
                }
            })
            .collect();
        FileRec {
            file_terms: remap(&prep.file_terms),
            path: path.to_string(),
            language: language.to_string(),
            size,
            mtime_ns,
            hash,
            had_errors: prep.had_errors,
            units,
            imports: prep.imports,
        }
    }

    /// Rebuild every derived structure from the records. Deterministic in the records' content.
    fn build(&mut self) -> Built {
        let mut prof = crate::profile::Timer::start("build");
        self.caches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .rank
            .clear();
        let mut b = Built::default();
        // Unit ids are the bulk of the string work; build them in parallel, in file order.
        let ids_per_file: Vec<Vec<String>> = self.pool.install(|| {
            self.files
                .par_iter()
                .map(|f| {
                    f.units
                        .iter()
                        .map(|u| unit_id(&f.path, &u.qualname))
                        .collect()
                })
                .collect()
        });
        let mut ids = ids_per_file.into_iter().flatten();
        let total: usize = self.files.iter().map(|f| f.units.len()).sum();
        b.units.reserve(total);
        b.unit_ids.reserve(total);
        b.id_index.reserve(total);
        // Units in path order (files are sorted), then source order.
        for (fi, f) in self.files.iter().enumerate() {
            b.file_first.push(b.units.len() as u32);
            b.file_index.insert(f.path.clone(), fi as u32);
            let parser = self.registry.by_id(&f.language);
            b.file_is_test
                .push(parser.is_some_and(|p| p.is_test_path(&f.path)));
            for (li, u) in f.units.iter().enumerate() {
                let g = b.units.len() as u32;
                let id = ids.next().expect("one id per unit");
                b.id_index.insert(id.clone(), g);
                b.unit_ids.push(id);
                b.by_qualname.entry(u.qualname.clone()).or_default().push(g);
                if u.kind != UnitKind::Module {
                    if let Some(name) = u
                        .qualname
                        .rsplit('.')
                        .next()
                        .and_then(|n| self.names.get(n))
                    {
                        b.defs_by_name.entry(name).or_default().push(g);
                    }
                }
                b.units.push(UnitRef {
                    file: fi as u32,
                    local: li as u32,
                });
            }
        }

        // Lexical index over units.
        let vocab_before = self.terms.len();
        prof.lap("units");
        b.unit_bm25 = Bm25::build(
            self.files
                .iter()
                .flat_map(|f| f.units.iter().map(|u| u.terms.as_slice())),
            vocab_before,
        );

        // File-level index: path words twice, plus the words of every name the file defines.
        b.file_bm25 = Bm25::build(
            self.files.iter().map(|f| f.file_terms.as_slice()),
            self.terms.len(),
        );
        prof.lap("bm25");

        let edges = self.edges(&b);
        prof.lap("edges");
        b.graph = Graph::build(b.units.len(), edges);
        prof.lap("graph");

        let mut h = Sha256::new();
        h.update(ENGINE_VERSION.as_bytes());
        for f in &self.files {
            h.update(f.path.as_bytes());
            h.update([0]);
            h.update(f.hash);
        }
        b.index_hash = format!("{:x}", h.finalize())[..16].to_string();
        b
    }

    /// Every typed edge, file by file in parallel; the result is in file order, so it does not
    /// depend on scheduling.
    fn edges(&self, b: &Built) -> Vec<WeightedEdge> {
        let exists = |p: &str| b.file_index.contains_key(p);
        let per_file: Vec<Vec<WeightedEdge>> = self.pool.install(|| {
            self.files
                .par_iter()
                .enumerate()
                .map(|(fi, f)| {
                    let mut edges: Vec<WeightedEdge> = Vec::new();
                    let first = b.file_first[fi];
                    for (li, u) in f.units.iter().enumerate() {
                        let g = first + li as u32;
                        if let Some(p) = u.parent {
                            edges.push((
                                first + p,
                                g,
                                EdgeKind::Contains,
                                EdgeKind::Contains.base_weight(),
                            ));
                        }
                        // Calls resolve by name; very common names (more than 8 definitions)
                        // carry too little signal to link.
                        for c in &u.calls {
                            if let Some(targets) = b.defs_by_name.get(c) {
                                if !targets.is_empty() && targets.len() <= 8 {
                                    let w = EdgeKind::Calls.base_weight() / targets.len() as f64;
                                    edges.extend(
                                        targets.iter().map(|&t| (g, t, EdgeKind::Calls, w)),
                                    );
                                }
                            }
                        }
                        for base in &u.bases {
                            if let Some(targets) = b.defs_by_name.get(base) {
                                let classes = targets
                                    .iter()
                                    .copied()
                                    .filter(|&t| self.unit(b, t).kind == UnitKind::Class)
                                    .take(8);
                                edges.extend(classes.map(|t| {
                                    (g, t, EdgeKind::Inherits, EdgeKind::Inherits.base_weight())
                                }));
                            }
                        }
                    }
                    if let Some(parser) = self.registry.by_id(&f.language) {
                        for imp in &f.imports {
                            for target in parser.resolve_import(&f.path, imp, &exists) {
                                let ti = b.file_index[&target];
                                edges.push((
                                    first,
                                    b.file_first[ti as usize],
                                    EdgeKind::Imports,
                                    EdgeKind::Imports.base_weight(),
                                ));
                            }
                        }
                    }
                    edges
                })
                .collect()
        });
        per_file.concat()
    }

    pub(crate) fn unit<'a>(&'a self, b: &Built, g: u32) -> &'a UnitRec {
        let r = b.units[g as usize];
        &self.files[r.file as usize].units[r.local as usize]
    }

    pub(crate) fn file_of(&self, g: u32) -> &FileRec {
        &self.files[self.built.units[g as usize].file as usize]
    }
}

/// Ids of units that differ between two versions of a file (added, removed, or whose content
/// hash changed), appended to `out`.
fn unit_changes(old: Option<&FileRec>, new: Option<&FileRec>, out: &mut Vec<String>) {
    fn map(f: Option<&FileRec>) -> HashMap<&str, u64> {
        f.map(|f| {
            f.units
                .iter()
                .map(|u| (u.qualname.as_str(), u.hash))
                .collect()
        })
        .unwrap_or_default()
    }
    let (a, b) = (map(old), map(new));
    let path = new.or(old).map(|f| f.path.as_str()).unwrap_or("");
    for (q, h) in &b {
        if a.get(q) != Some(h) {
            out.push(unit_id(path, q));
        }
    }
    for q in a.keys() {
        if !b.contains_key(q) {
            out.push(unit_id(path, q));
        }
    }
}
