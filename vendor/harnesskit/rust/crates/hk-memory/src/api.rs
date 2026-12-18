//! Request and response types of the memory engine's public API.

use crate::model::{Anchor, Kind, Source, Status};
use hk_core::lru::CacheStats;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The code a memory can be anchored to. The context engine implements it (in the daemon);
/// memory never depends on how code is indexed.
pub trait CodeIndex {
    /// Hash of a unit's source (16 hex digits), or None when the unit does not exist.
    fn unit_hash(&self, unit: &str) -> Option<String>;
    /// Hash of a file's content (64 hex digits), or None when the file is not indexed.
    fn file_hash(&self, path: &str) -> Option<String>;
    /// Where a unit that no longer exists most likely went (one unambiguous answer), or None.
    fn relocate(&self, unit: &str) -> Option<String>;
    /// A value that changes whenever the code index changes (keys the read cache).
    fn version(&self) -> String;
    /// The unit id a short name refers to within `path` (`total` or `Order.total` in
    /// `billing.py` → `billing.py::total`), when exactly one definition matches. Default: only
    /// `path::name` itself.
    fn resolve_unit(&self, path: &str, name: &str) -> Option<String> {
        let id = format!("{path}::{name}");
        self.unit_hash(&id).map(|_| id)
    }
}

/// A position in the memory log: every answer says which state it was computed on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    /// Last applied sequence number.
    pub seq: u64,
    /// Chain hash of the log up to `seq` (16 hex digits).
    pub head: String,
}

/// What happened to one draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteStatus {
    /// Stored and served.
    Added,
    /// Stored as proposed: served only on request until reviewed or confirmed by another run.
    Proposed,
    /// Stored as quarantined by the write gate: never served until reviewed.
    Quarantined,
    /// The same content was already stored; its provenance was added.
    Merged,
    /// Not stored.
    Rejected,
}

/// The outcome of one draft.
#[derive(Debug, Clone, Serialize)]
pub struct WriteResult {
    /// What happened.
    pub status: WriteStatus,
    /// The item written or merged into.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Items this one replaced (same scope and key, older).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// The item that already replaces this one (it was written with an older time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Why it was rejected, quarantined or flagged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
}

/// The answer to a write.
#[derive(Debug, Clone, Serialize)]
pub struct WriteReport {
    /// One result per draft, in order.
    pub results: Vec<WriteResult>,
    /// State after the write.
    pub snapshot: SnapshotRef,
}

fn d10() -> usize {
    10
}

/// What to search for and how.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SearchOptions {
    /// The question or task.
    pub query: String,
    /// Scopes to search (all when empty).
    pub scopes: Vec<String>,
    /// Kinds to return (all when empty).
    pub kinds: Vec<Kind>,
    /// Items to return. Default 10.
    pub k: usize,
    /// Code units (`path::qualname`) or paths the task is about: memories anchored there rank
    /// higher.
    pub anchors: Vec<String>,
    /// Only items carrying all these tags.
    pub tags: Vec<String>,
    /// Only items of this session.
    pub session: Option<String>,
    /// Include replaced values and expired items.
    pub include_history: bool,
    /// Include proposed (unreviewed) items.
    pub include_proposed: bool,
    /// Drop items whose code changed instead of ranking them last.
    pub exclude_stale: bool,
    /// Return each item's `detail`.
    pub include_detail: bool,
    /// Also rank sessions (conversations, runs) by their items.
    pub group_by_session: bool,
    /// The time the question is asked (RFC 3339); relative phrases ("last week") and expiry are
    /// judged against it. Default: now.
    pub now: Option<String>,
    /// Answer as of this log position (a run pins the position it started at).
    pub as_of: Option<u64>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            query: String::new(),
            scopes: Vec::new(),
            kinds: Vec::new(),
            k: d10(),
            anchors: Vec::new(),
            tags: Vec::new(),
            session: None,
            include_history: false,
            include_proposed: false,
            exclude_stale: false,
            include_detail: false,
            group_by_session: false,
            now: None,
            as_of: None,
        }
    }
}

/// 1-based rank of a hit in each list that contributed to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Ranks {
    /// Lexical (BM25) list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical: Option<u32>,
    /// Graph (entities, sessions, code, supersession) list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<u32>,
    /// Code-anchor list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<u32>,
    /// Time-window list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u32>,
}

/// A memory in an answer.
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    /// Item id.
    pub id: String,
    /// What it is.
    pub kind: Kind,
    /// Where it applies.
    pub scope: String,
    /// Status as of the answer's position.
    pub status: Status,
    /// Why it has that status (the gate's findings for quarantined items, a reviewer's note).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    /// Slot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The memory.
    pub text: String,
    /// Supporting text, when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Entities.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<String>,
    /// Tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// When it became true (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    /// When it stopped being true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<String>,
    /// When it was recorded.
    pub recorded_at: String,
    /// When it stops being served.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The item that replaced it, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Code it is about.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<Anchor>,
    /// True when code it is anchored to changed or disappeared since it was written.
    pub stale: bool,
    /// Anchors whose code changed or disappeared.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stale_anchors: Vec<String>,
    /// Anchored units that moved unchanged: (old id, new id).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<(String, String)>,
    /// Runs that wrote it.
    pub runs: Vec<String>,
    /// Who wrote it.
    pub sources: Vec<Source>,
    /// Every write that produced it, with its evidence.
    pub provenance: Vec<crate::model::Provenance>,
    /// True when any write of it came from untrusted text.
    pub untrusted: bool,
    /// Runs that reported it helped.
    pub helpful: u32,
    /// Runs that reported it hurt.
    pub harmful: u32,
    /// Findings the write gate recorded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    /// Fused score (only the order is meaningful).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Where the hit came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranks: Option<Ranks>,
}

/// A session ranked by its items.
#[derive(Debug, Clone, Serialize)]
pub struct SessionHit {
    /// Session id.
    pub session: String,
    /// Its scope.
    pub scope: String,
    /// Aggregated score.
    pub score: f64,
    /// Its best items, best first (at most three).
    pub items: Vec<String>,
    /// Earliest time of its items (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// The answer to a search.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    /// The state it was computed on.
    pub snapshot: SnapshotRef,
    /// Items, best first.
    pub hits: Vec<Hit>,
    /// Sessions, best first (when `group_by_session`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionHit>,
    /// Entities the query named.
    pub mentions: Vec<String>,
    /// The time window the query named, if any (RFC 3339 start and end).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<(String, String)>,
}

/// Memory packed into a prompt-ready block.
#[derive(Debug, Clone, Serialize)]
pub struct PackResult {
    /// The state it was computed on.
    pub snapshot: SnapshotRef,
    /// The block: one entry per item, fenced as recalled data.
    pub text: String,
    /// Ids included, in order.
    pub items: Vec<String>,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// True when the budget stopped the block before the ranking ran out.
    pub truncated: bool,
}

/// Which items a timeline covers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TimelineQuery {
    /// Scope (default: the configured default scope).
    pub scope: Option<String>,
    /// A slot: every value it has had.
    pub key: Option<String>,
    /// An entity: every item that mentions it.
    pub entity: Option<String>,
    /// A session: every item in it.
    pub session: Option<String>,
    /// Most entries. Default 100.
    pub limit: Option<usize>,
}

/// Items in time order.
#[derive(Debug, Clone, Serialize)]
pub struct Timeline {
    /// The state it was computed on.
    pub snapshot: SnapshotRef,
    /// Oldest first.
    pub entries: Vec<Hit>,
}

/// Which items to forget. At least one field must be set; fields combine with AND.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ForgetSelector {
    /// These items.
    pub ids: Vec<String>,
    /// Items of this scope.
    pub scope: Option<String>,
    /// Items in this slot.
    pub key: Option<String>,
    /// Items of this session.
    pub session: Option<String>,
}

/// The answer to a forget.
#[derive(Debug, Clone, Serialize)]
pub struct ForgetReport {
    /// Ids forgotten.
    pub forgotten: Vec<String>,
    /// State after.
    pub snapshot: SnapshotRef,
}

/// What consolidation did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConsolidationReport {
    /// Items whose expiry passed.
    pub expired: Vec<String>,
    /// Proposed items confirmed by independent runs or a person.
    pub promoted: Vec<String>,
    /// Proposed items never confirmed within the review window.
    pub unreviewed: Vec<String>,
    /// Procedures that hurt more often than they helped.
    pub harmful: Vec<String>,
    /// Items whose anchored code moved unchanged, re-anchored.
    pub reanchored: Vec<String>,
    /// Items whose anchored code changed (left in place, flagged on recall).
    pub stale: Vec<String>,
    /// State after.
    pub snapshot: Option<SnapshotRef>,
}

/// Filters for listing items.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ListQuery {
    /// Only this scope.
    pub scope: Option<String>,
    /// Only these kinds.
    pub kinds: Vec<Kind>,
    /// Only these statuses (default: every status but forgotten).
    pub statuses: Vec<Status>,
    /// Only items created after this sequence number.
    pub after_seq: Option<u64>,
    /// Only items carrying all these tags.
    pub tags: Vec<String>,
    /// Only items carrying at least one of these tags.
    pub any_tags: Vec<String>,
    /// `newest` (default): newest first. `feedback`: helpful minus harmful, then newest.
    pub order: Option<String>,
    /// Answer as of this log position.
    pub as_of: Option<u64>,
    /// Most items. Default 100.
    pub limit: Option<usize>,
    /// Return each item's `detail`.
    pub include_detail: bool,
}

/// On-disk state.
#[derive(Debug, Clone, Serialize)]
pub struct StoreStats {
    /// The SQLite database file.
    pub path: String,
    /// Size of the database file.
    pub db_bytes: u64,
    /// Size of its write-ahead log.
    pub wal_bytes: u64,
    /// Rows in the change log.
    pub ops: u64,
}

/// What opening found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OpenReport {
    /// True when a store was loaded.
    pub from_store: bool,
    /// True when a store of the earlier file format was imported into SQLite on this open.
    pub migrated: bool,
    /// Log records replayed.
    pub replayed: usize,
    /// Why replay stopped early, if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Milliseconds to open.
    pub ms: f64,
}

/// Size and shape of memory.
#[derive(Debug, Clone, Serialize)]
pub struct Stats {
    /// Engine version.
    pub engine_version: &'static str,
    /// Where it lives (None when not persisted).
    pub dir: Option<String>,
    /// Current position.
    pub snapshot: SnapshotRef,
    /// Items (forgotten ones included).
    pub items: usize,
    /// Items by kind (live only).
    pub by_kind: BTreeMap<String, usize>,
    /// Items by status.
    pub by_status: BTreeMap<String, usize>,
    /// Live items by scope.
    pub scopes: BTreeMap<String, usize>,
    /// On-disk state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<StoreStats>,
    /// Search cache.
    pub cache: CacheStats,
    /// Open report.
    pub opened: OpenReport,
}
