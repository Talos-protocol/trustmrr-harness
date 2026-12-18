//! The operations every front end (JSON-RPC, MCP, command line) exposes, with parameter
//! validation, lazy opening and the freshness policy.
//!
//! The code engine and the memory engine open on first use, so a workspace that only uses
//! memory never walks its files. Before each code query the index is refreshed if
//! `refresh_interval` has passed since the last refresh, so answers track the files on disk
//! without a stat walk per call. Memory uses the code index to fill in anchor hashes and to flag
//! memories whose code changed; it opens the code engine only when it has anchors to check.

use crate::protocol::{code, RpcError};
use hk_context::{
    Direction, EdgeKind, Engine, EngineConfig, LocateOptions, SliceForm, ENGINE_VERSION,
};
use hk_evidence::{Corpus, DocInput, Op, Register};
use hk_memory::{
    CodeIndex, Draft, ForgetSelector, ListQuery, Memory, MemoryConfig, SearchOptions,
    TimelineQuery, MEMORY_VERSION,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Protocol name and version, returned by `initialize`.
pub const PROTOCOL: &str = "hk-engine/1";

/// Methods [`Service::call`] answers.
pub const METHODS: &[&str] = &[
    "stats",
    "context.pack",
    "code.refresh",
    "code.stats",
    "code.locate",
    "code.symbol",
    "code.expand",
    "code.slice",
    "code.map",
    "code.outline",
    "code.units_at",
    "memory.remember",
    "memory.search",
    "memory.pack",
    "memory.get",
    "memory.timeline",
    "memory.list",
    "memory.feedback",
    "memory.review",
    "memory.forget",
    "memory.consolidate",
    "memory.compact",
    "memory.stats",
    "evidence.add",
    "evidence.search",
    "evidence.read",
    "evidence.bridges",
    "evidence.register",
    "evidence.pack",
    "evidence.stats",
    "evidence.drop",
];

/// How the service opens and refreshes its engines.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Workspace root.
    pub root: PathBuf,
    /// Persist the code index and memory under `<root>/.harness/`.
    pub persist: bool,
    /// Parser threads (None: all cores).
    pub threads: Option<usize>,
    /// Largest file indexed.
    pub max_file_bytes: u64,
    /// Minimum time between automatic refreshes (zero: refresh before every query).
    pub refresh_interval: Duration,
}

impl Settings {
    fn engine_config(&self) -> EngineConfig {
        EngineConfig {
            max_file_bytes: self.max_file_bytes,
            persist: self.persist,
            threads: self.threads,
            ..EngineConfig::default()
        }
    }

    fn memory_config(&self) -> MemoryConfig {
        MemoryConfig {
            persist: self.persist,
            gate: hk_memory::GateConfig::default().with_env_secrets(std::env::vars()),
            ..MemoryConfig::default()
        }
    }
}

/// The code engine as the memory engine sees it. Files the code index does not cover (a schema,
/// a config file, documentation) are hashed from disk, so memories can anchor to any file.
pub struct CodeAdapter<'a>(pub &'a Engine);

impl CodeIndex for CodeAdapter<'_> {
    fn unit_hash(&self, unit: &str) -> Option<String> {
        self.0.unit_hash(unit)
    }
    fn file_hash(&self, path: &str) -> Option<String> {
        self.0.file_hash(path).or_else(|| {
            use sha2::{Digest, Sha256};
            if path.split('/').any(|p| p == "..") {
                return None;
            }
            let bytes = std::fs::read(self.0.root().join(path)).ok()?;
            Some(
                Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            )
        })
    }
    fn relocate(&self, unit: &str) -> Option<String> {
        self.0.relocate(unit)
    }
    fn version(&self) -> String {
        self.0.index_hash().to_string()
    }
    fn resolve_unit(&self, path: &str, name: &str) -> Option<String> {
        let exact = format!("{path}::{name}");
        if self.0.unit_hash(&exact).is_some() {
            return Some(exact);
        }
        let last = name.rsplit(['.', ':']).next().unwrap_or(name);
        let hits: Vec<String> = self
            .0
            .symbol(last, 50)
            .into_iter()
            .filter(|h| {
                h.path == path && (h.qualname == name || h.qualname.ends_with(&format!(".{name}")))
            })
            .map(|h| h.id)
            .collect();
        (hits.len() == 1).then(|| hits[0].clone())
    }
}

/// Both engines plus their freshness bookkeeping.
pub struct Service {
    /// Current settings.
    pub settings: Settings,
    engine: Option<Engine>,
    last_refresh: Option<Instant>,
    memory: Option<Memory>,
    /// Evidence collections by name: in memory for the life of the daemon (a run re-adds its
    /// documents on resume; adding is idempotent).
    evidence: std::collections::BTreeMap<String, Corpus>,
}

fn ev_err(e: hk_evidence::Error) -> RpcError {
    let c = match &e {
        hk_evidence::Error::UnknownPassage(_) => code::UNKNOWN_PASSAGE,
        hk_evidence::Error::Register(_) => code::REGISTER_RULE,
        hk_evidence::Error::Invalid(_) => code::INVALID_PARAMS,
    };
    RpcError::new(c, e.to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvAddParams {
    collection: String,
    docs: Vec<DocInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvSearchParams {
    collection: String,
    query: String,
    #[serde(default)]
    carry: Vec<String>,
    #[serde(default)]
    seeds: Vec<String>,
    #[serde(default)]
    k: usize,
    #[serde(default)]
    unread_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvRefsParams {
    collection: String,
    refs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvBridgesParams {
    collection: String,
    from: Vec<String>,
    #[serde(default)]
    focus: Option<String>,
    #[serde(default)]
    k: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvRegisterParams {
    register: Register,
    #[serde(default)]
    op: Option<Op>,
    /// With a collection, evidence must exist there and have been read.
    #[serde(default)]
    collection: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvPackParams {
    collection: String,
    register: Register,
    #[serde(default)]
    budget_tokens: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvCollectionParams {
    #[serde(default)]
    collection: Option<String>,
}

fn params<T: DeserializeOwned>(v: Value) -> Result<T, RpcError> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| RpcError::params(e.to_string()))
}

fn check(cond: bool, msg: &str) -> Result<(), RpcError> {
    if cond {
        Ok(())
    } else {
        Err(RpcError::params(msg))
    }
}

fn mem_err(e: hk_memory::Error) -> RpcError {
    let c = match &e {
        hk_memory::Error::UnknownItem(_) => code::UNKNOWN_ITEM,
        hk_memory::Error::InvalidArgument(_) => code::INVALID_PARAMS,
        _ => code::ENGINE_ERROR,
    };
    RpcError::new(c, e.to_string())
}

fn to_value(v: impl serde::Serialize) -> Value {
    serde_json::to_value(v).expect("engine results serialize")
}

fn now_of(now: &Option<String>) -> Result<i64, RpcError> {
    match now {
        Some(s) => hk_core::time::parse(s).map_err(RpcError::params),
        None => Ok(hk_core::time::now_ms()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocateParams {
    query: String,
    #[serde(default = "d20")]
    max_files: usize,
    #[serde(default = "d30")]
    max_units: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SymbolParams {
    name: String,
    #[serde(default = "d20")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpandParams {
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    edges: Vec<EdgeKind>,
    #[serde(default)]
    direction: Direction,
    #[serde(default = "d1")]
    hops: u32,
    #[serde(default = "d50")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SliceParams {
    id: String,
    #[serde(default = "body")]
    form: SliceForm,
    #[serde(default)]
    max_tokens: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapParams {
    query: String,
    #[serde(default = "d1000")]
    budget_tokens: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnitsAtParams {
    path: String,
    /// 1-based inclusive line ranges.
    ranges: Vec<(u32, u32)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RememberParams {
    #[serde(default)]
    drafts: Vec<Draft>,
    #[serde(default)]
    draft: Option<Draft>,
    #[serde(default)]
    now: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryPackParams {
    #[serde(flatten)]
    search: SearchOptions,
    #[serde(default = "d1000")]
    budget_tokens: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    ids: Vec<String>,
    #[serde(default)]
    as_of: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedbackParams {
    id: String,
    helpful: bool,
    run_id: String,
    #[serde(default)]
    now: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewParams {
    id: String,
    accept: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    now: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetParams {
    #[serde(flatten)]
    selector: ForgetSelector,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    now: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct NowParams {
    #[serde(default)]
    now: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextPackParams {
    task: String,
    #[serde(default = "d1500")]
    budget_tokens: usize,
    /// Share of the budget for code (the rest is memory). Default 0.6.
    #[serde(default = "d06")]
    code_share: f64,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    now: Option<String>,
    #[serde(default)]
    as_of: Option<u64>,
}

fn d1() -> u32 {
    1
}
fn d20() -> usize {
    20
}
fn d30() -> usize {
    30
}
fn d50() -> usize {
    50
}
fn d1000() -> usize {
    1000
}
fn d1500() -> usize {
    1500
}
fn d06() -> f64 {
    0.6
}
fn body() -> SliceForm {
    SliceForm::Body
}

impl Service {
    /// A service that opens its engines on first use.
    pub fn new(settings: Settings) -> Service {
        Service {
            settings,
            engine: None,
            last_refresh: None,
            memory: None,
            evidence: std::collections::BTreeMap::new(),
        }
    }

    /// Drop both engines (after a caught panic their state is not trusted); the next call
    /// reopens them from disk.
    pub fn reset(&mut self) {
        self.engine = None;
        self.memory = None;
        self.last_refresh = None;
    }

    /// Open the code engine if needed; returns its stats.
    pub fn open_code(&mut self) -> Result<Value, RpcError> {
        if self.engine.is_none() {
            let e = Engine::open(&self.settings.root, self.settings.engine_config())?;
            self.engine = Some(e);
            self.last_refresh = Some(Instant::now());
        }
        Ok(to_value(
            self.engine.as_ref().expect("opened above").stats(),
        ))
    }

    /// Open the memory engine if needed (or catch up with other processes' writes); returns its
    /// stats.
    pub fn open_memory(&mut self) -> Result<Value, RpcError> {
        self.ensure_memory()?;
        Ok(to_value(
            self.memory.as_ref().expect("opened above").stats(),
        ))
    }

    /// Open memory, or catch up with other processes' writes (another harness, the CLI may share
    /// this store). Cheap: one indexed read when nothing changed.
    fn ensure_memory(&mut self) -> Result<(), RpcError> {
        if let Some(m) = self.memory.as_mut() {
            m.sync().map_err(mem_err)?;
            return Ok(());
        }
        let root = &self.settings.root;
        if !root.is_dir() {
            return Err(RpcError::params(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        self.memory = Some(Memory::open(root, self.settings.memory_config()).map_err(mem_err)?);
        Ok(())
    }

    /// The code engine, opened and refreshed according to the freshness policy.
    fn fresh(&mut self) -> Result<&Engine, RpcError> {
        let due = self
            .last_refresh
            .is_none_or(|t| t.elapsed() >= self.settings.refresh_interval);
        match self.engine.as_mut() {
            None => {
                self.open_code()?;
            }
            Some(engine) if due => {
                engine.refresh()?;
                self.last_refresh = Some(Instant::now());
            }
            Some(_) => {}
        }
        Ok(self.engine.as_ref().expect("opened above"))
    }

    /// Open memory, and (when `need_code`) bring the code index up to date, then hand both out.
    fn both(&mut self, need_code: bool) -> Result<(&mut Memory, Option<&Engine>), RpcError> {
        self.ensure_memory()?;
        if need_code {
            self.fresh()?;
        }
        let code = if need_code {
            self.engine.as_ref()
        } else {
            None
        };
        Ok((self.memory.as_mut().expect("opened above"), code))
    }

    fn memory_has_anchors(&mut self) -> Result<bool, RpcError> {
        self.ensure_memory()?;
        Ok(self.memory.as_ref().expect("opened").has_anchors())
    }

    /// Run one operation by name. Unknown names are `None` so front ends can add their own.
    pub fn call(&mut self, method: &str, p: Value) -> Option<Result<Value, RpcError>> {
        Some(match method {
            "stats" => self.stats(),
            "context.pack" => self.context_pack(p),
            "code.refresh" => self.refresh(),
            "code.stats" => self.fresh().map(|e| to_value(e.stats())),
            "code.locate" => self.locate(p),
            "code.symbol" => self.symbol(p),
            "code.expand" => self.expand(p),
            "code.slice" => self.slice(p),
            "code.map" => self.map(p),
            "code.outline" => self.outline(p),
            "code.units_at" => self.units_at(p),
            "memory.remember" => self.remember(p),
            "memory.search" => self.memory_search(p),
            "memory.pack" => self.memory_pack(p),
            "memory.get" => self.memory_get(p),
            "memory.timeline" => self.memory_timeline(p),
            "memory.list" => self.memory_list(p),
            "memory.feedback" => self.memory_feedback(p),
            "memory.review" => self.memory_review(p),
            "memory.forget" => self.memory_forget(p),
            "memory.consolidate" => self.memory_consolidate(p),
            "memory.compact" => self.memory_compact(),
            "memory.stats" => self.open_memory(),
            "evidence.add" => self.ev_add(p),
            "evidence.search" => self.ev_search(p),
            "evidence.read" => self.ev_read(p),
            "evidence.bridges" => self.ev_bridges(p),
            "evidence.register" => self.ev_register(p),
            "evidence.pack" => self.ev_pack(p),
            "evidence.stats" => self.ev_stats(p),
            "evidence.drop" => self.ev_drop(p),
            _ => return None,
        })
    }

    fn corpus(&self, name: &str) -> Result<&Corpus, RpcError> {
        self.evidence.get(name).ok_or_else(|| {
            RpcError::new(
                code::UNKNOWN_PASSAGE,
                format!("no evidence collection {name}; add documents first"),
            )
        })
    }

    fn ev_add(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvAddParams = params(p)?;
        check(
            !p.collection.trim().is_empty(),
            "collection must not be empty",
        )?;
        check(p.docs.len() <= 10_000, "at most 10000 documents per call")?;
        let c = self.evidence.entry(p.collection).or_default();
        let (docs, passages) = c.add(&p.docs).map_err(ev_err)?;
        Ok(json!({ "added": docs, "passages": passages, "stats": c.stats() }))
    }

    fn ev_search(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvSearchParams = params(p)?;
        check(p.k <= 200, "k must be at most 200")?;
        let o = hk_evidence::SearchOptions {
            query: p.query,
            carry: p.carry,
            seeds: p.seeds,
            k: p.k,
            unread_only: p.unread_only,
        };
        Ok(json!({ "hits": self.corpus(&p.collection)?.search(&o).map_err(ev_err)? }))
    }

    fn ev_read(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvRefsParams = params(p)?;
        self.corpus(&p.collection)?;
        let c = self.evidence.get_mut(&p.collection).expect("checked");
        Ok(json!({ "passages": c.read(&p.refs).map_err(ev_err)? }))
    }

    fn ev_bridges(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvBridgesParams = params(p)?;
        check(p.k <= 200, "k must be at most 200")?;
        Ok(
            json!({ "hits": self.corpus(&p.collection)?.bridges(&p.from, p.focus.as_deref(), p.k).map_err(ev_err)? }),
        )
    }

    fn ev_register(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvRegisterParams = params(p)?;
        let reg = match &p.op {
            None => p.register,
            Some(op) => match &p.collection {
                Some(name) => {
                    let c = self.corpus(name)?;
                    let ok = |id: &str| match c.is_read(id) {
                        None => Some("no such passage in the collection".to_string()),
                        Some(false) => Some("not read yet; read it before citing it".to_string()),
                        Some(true) => None,
                    };
                    p.register.apply(op, &ok).map_err(ev_err)?
                }
                None => p.register.apply(op, &|_| None).map_err(ev_err)?,
            },
        };
        let next = reg.next();
        Ok(json!({ "register": reg, "next": next }))
    }

    fn ev_pack(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvPackParams = params(p)?;
        let budget = p.budget_tokens.unwrap_or(2000);
        check(
            (200..=100_000).contains(&budget),
            "budget_tokens must be between 200 and 100000",
        )?;
        Ok(to_value(
            self.corpus(&p.collection)?
                .pack(&p.register, budget)
                .map_err(ev_err)?,
        ))
    }

    fn ev_stats(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvCollectionParams = params(p)?;
        match p.collection {
            Some(name) => Ok(to_value(self.corpus(&name)?.stats())),
            None => Ok(
                json!({ "collections": self.evidence.iter().map(|(k, c)| (k.clone(), c.stats())).collect::<std::collections::BTreeMap<_, _>>() }),
            ),
        }
    }

    fn ev_drop(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: EvCollectionParams = params(p)?;
        let name = p
            .collection
            .ok_or_else(|| RpcError::params("collection is required"))?;
        Ok(json!({ "dropped": self.evidence.remove(&name).is_some() }))
    }

    fn stats(&mut self) -> Result<Value, RpcError> {
        let code = self.fresh().map(|e| to_value(e.stats()))?;
        let memory = self.open_memory()?;
        Ok(
            json!({ "engine_version": ENGINE_VERSION, "memory_version": MEMORY_VERSION, "code": code, "memory": memory }),
        )
    }

    fn refresh(&mut self) -> Result<Value, RpcError> {
        if self.engine.is_none() {
            self.open_code()?;
            return Ok(to_value(
                &self.engine.as_ref().expect("opened").stats().last_refresh,
            ));
        }
        let r = self.engine.as_mut().expect("checked").refresh()?;
        self.last_refresh = Some(Instant::now());
        Ok(to_value(r))
    }

    fn locate(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: LocateParams = params(p)?;
        check(
            p.max_files <= 500 && p.max_units <= 1000,
            "max_files must be at most 500 and max_units at most 1000",
        )?;
        let e = self.fresh()?;
        Ok(to_value(e.locate(
            &p.query,
            &LocateOptions {
                max_files: p.max_files,
                max_units: p.max_units,
            },
        )))
    }

    fn symbol(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: SymbolParams = params(p)?;
        check(!p.name.trim().is_empty(), "name must not be empty")?;
        check(p.limit <= 500, "limit must be at most 500")?;
        let e = self.fresh()?;
        Ok(
            json!({ "engine_version": ENGINE_VERSION, "index_hash": e.index_hash(), "units": e.symbol(&p.name, p.limit) }),
        )
    }

    fn expand(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: ExpandParams = params(p)?;
        let mut ids = p.ids;
        ids.extend(p.id);
        check(!ids.is_empty(), "give id or ids")?;
        check(ids.len() <= 100, "at most 100 ids")?;
        check(p.limit <= 1000, "limit must be at most 1000")?;
        let e = self.fresh()?;
        let hits = e.expand(&ids, &p.edges, p.direction, p.hops, p.limit)?;
        Ok(json!({ "engine_version": ENGINE_VERSION, "index_hash": e.index_hash(), "hits": hits }))
    }

    fn slice(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: SliceParams = params(p)?;
        check(
            p.max_tokens.is_none_or(|t| t > 0),
            "max_tokens must be positive",
        )?;
        let e = self.fresh()?;
        let r = e.slice(&p.id, p.form, p.max_tokens)?;
        let mut v = to_value(r);
        v["engine_version"] = json!(ENGINE_VERSION);
        v["index_hash"] = json!(e.index_hash());
        Ok(v)
    }

    fn map(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: MapParams = params(p)?;
        check(
            (1..=100_000).contains(&p.budget_tokens),
            "budget_tokens must be between 1 and 100000",
        )?;
        let e = self.fresh()?;
        Ok(to_value(e.map(&p.query, p.budget_tokens)))
    }

    fn outline(&mut self, p: Value) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OutlineParams {
            #[serde(default = "d1500")]
            budget_tokens: usize,
        }
        let p: OutlineParams = params(p)?;
        check(
            (1..=100_000).contains(&p.budget_tokens),
            "budget_tokens must be between 1 and 100000",
        )?;
        let e = self.fresh()?;
        Ok(to_value(e.outline(p.budget_tokens)))
    }

    fn units_at(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: UnitsAtParams = params(p)?;
        check(
            !p.ranges.is_empty() && p.ranges.len() <= 1000,
            "give 1 to 1000 line ranges",
        )?;
        check(
            p.ranges.iter().all(|r| r.0 >= 1 && r.1 >= 1),
            "lines are 1-based",
        )?;
        let e = self.fresh()?;
        let units = e.units_at(&p.path, &p.ranges)?;
        Ok(
            json!({ "engine_version": ENGINE_VERSION, "index_hash": e.index_hash(), "units": units }),
        )
    }

    fn remember(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: RememberParams = params(p)?;
        let mut drafts = p.drafts;
        drafts.extend(p.draft);
        check(!drafts.is_empty(), "give draft or drafts")?;
        check(drafts.len() <= 10_000, "at most 10000 drafts per call")?;
        let now = now_of(&p.now)?;
        // Anchors without a hash get one from the code index.
        let need_code = drafts
            .iter()
            .any(|d| d.anchors.iter().any(|a| a.hash.is_none()));
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        let r = m
            .remember(drafts, code.as_ref().map(|c| c as &dyn CodeIndex), now)
            .map_err(mem_err)?;
        Ok(to_value(r))
    }

    fn memory_search(&mut self, p: Value) -> Result<Value, RpcError> {
        let opts: SearchOptions = params(p)?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        let r = m
            .search(&opts, code.as_ref().map(|c| c as &dyn CodeIndex))
            .map_err(mem_err)?;
        Ok(to_value(&*r))
    }

    fn memory_pack(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: MemoryPackParams = params(p)?;
        check(
            (1..=100_000).contains(&p.budget_tokens),
            "budget_tokens must be between 1 and 100000",
        )?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        let r = m
            .pack(
                &p.search,
                p.budget_tokens,
                code.as_ref().map(|c| c as &dyn CodeIndex),
            )
            .map_err(mem_err)?;
        Ok(to_value(r))
    }

    fn memory_get(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: GetParams = params(p)?;
        check(
            !p.ids.is_empty() && p.ids.len() <= 1000,
            "give 1 to 1000 ids",
        )?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        let items = m
            .get_at(&p.ids, code.as_ref().map(|c| c as &dyn CodeIndex), p.as_of)
            .map_err(mem_err)?;
        Ok(json!({ "snapshot": m.snapshot(), "items": items }))
    }

    fn memory_timeline(&mut self, p: Value) -> Result<Value, RpcError> {
        let q: TimelineQuery = params(p)?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        Ok(to_value(
            m.timeline(&q, code.as_ref().map(|c| c as &dyn CodeIndex))
                .map_err(mem_err)?,
        ))
    }

    fn memory_list(&mut self, p: Value) -> Result<Value, RpcError> {
        let q: ListQuery = params(p)?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        let items = m
            .list(&q, code.as_ref().map(|c| c as &dyn CodeIndex))
            .map_err(mem_err)?;
        Ok(json!({ "snapshot": m.snapshot(), "items": items }))
    }

    fn memory_feedback(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: FeedbackParams = params(p)?;
        let now = now_of(&p.now)?;
        let (m, _) = self.both(false)?;
        Ok(json!({ "snapshot": m.feedback(&p.id, p.helpful, &p.run_id, now).map_err(mem_err)? }))
    }

    fn memory_review(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: ReviewParams = params(p)?;
        let now = now_of(&p.now)?;
        let (m, _) = self.both(false)?;
        Ok(json!({ "snapshot": m.review(&p.id, p.accept, &p.reason, now).map_err(mem_err)? }))
    }

    fn memory_forget(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: ForgetParams = params(p)?;
        let now = now_of(&p.now)?;
        let (m, _) = self.both(false)?;
        Ok(to_value(
            m.forget(&p.selector, &p.reason, now).map_err(mem_err)?,
        ))
    }

    fn memory_consolidate(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: NowParams = params(p)?;
        let now = now_of(&p.now)?;
        let need_code = self.memory_has_anchors()?;
        let (m, e) = self.both(need_code)?;
        let code = e.map(CodeAdapter);
        Ok(to_value(
            m.consolidate(now, code.as_ref().map(|c| c as &dyn CodeIndex))
                .map_err(mem_err)?,
        ))
    }

    fn memory_compact(&mut self) -> Result<Value, RpcError> {
        let (m, _) = self.both(false)?;
        m.compact().map_err(mem_err)?;
        Ok(to_value(m.stats()))
    }

    /// Code and memory for a task in one block: a ranked code map, then the memories about the
    /// task and about the code the map found, within one token budget.
    fn context_pack(&mut self, p: Value) -> Result<Value, RpcError> {
        let p: ContextPackParams = params(p)?;
        check(
            (100..=200_000).contains(&p.budget_tokens),
            "budget_tokens must be between 100 and 200000",
        )?;
        check(
            (0.0..=1.0).contains(&p.code_share),
            "code_share must be between 0 and 1",
        )?;
        check(!p.task.trim().is_empty(), "task must not be empty")?;
        let code_budget = ((p.budget_tokens as f64) * p.code_share) as usize;
        let e = self.fresh()?;
        let map = e.map(&p.task, code_budget.max(1));
        let mut anchors: Vec<String> = map.units.iter().take(20).cloned().collect();
        let mut paths: Vec<String> = anchors
            .iter()
            .filter_map(|u| u.split_once("::").map(|(p, _)| p.to_string()))
            .collect();
        paths.dedup();
        anchors.extend(paths);
        let code_text = if code_budget == 0 {
            String::new()
        } else {
            map.text.clone()
        };
        let code_tokens = hk_core::text::estimate_tokens(&code_text);
        let mem_budget = p.budget_tokens.saturating_sub(code_tokens).max(1);
        let opts = SearchOptions {
            query: p.task.clone(),
            scopes: p.scopes,
            anchors,
            k: 50,
            now: p.now,
            as_of: p.as_of,
            ..SearchOptions::default()
        };
        let (m, e) = self.both(true)?;
        let code = e.map(CodeAdapter);
        let mem = m
            .pack(
                &opts,
                mem_budget,
                code.as_ref().map(|c| c as &dyn CodeIndex),
            )
            .map_err(mem_err)?;
        let mut text = String::new();
        if !code_text.is_empty() {
            text.push_str("Relevant code (ranked; `line: signature`):\n");
            text.push_str(&code_text);
        }
        if !mem.text.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&mem.text);
        }
        Ok(json!({
            "tokens": hk_core::text::estimate_tokens(&text),
            "text": text,
            "code": map,
            "memory": mem,
        }))
    }
}

impl From<hk_context::Error> for RpcError {
    fn from(e: hk_context::Error) -> Self {
        let c = match &e {
            hk_context::Error::UnknownUnit(_) => code::UNKNOWN_UNIT,
            hk_context::Error::InvalidArgument(_) | hk_context::Error::NotADirectory(_) => {
                code::INVALID_PARAMS
            }
            _ => code::ENGINE_ERROR,
        };
        RpcError::new(c, e.to_string())
    }
}
