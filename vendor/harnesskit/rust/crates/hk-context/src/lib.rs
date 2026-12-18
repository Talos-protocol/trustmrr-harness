//! HarnessKit context engine.
//!
//! The engine turns a workspace into deterministic, queryable context so an agent spends its
//! steps on judgement instead of search (design doc 20). It parses source files into **units**
//! (module, class, function, method), links them with **edges** (contains, imports, calls,
//! inherits), indexes them lexically (BM25) and by symbol, and ranks them with a code graph
//! (personalized PageRank) fused with lexical search (reciprocal-rank fusion).
//!
//! Properties the rest of HarnessKit relies on:
//! - **Deterministic.** The same file contents and the same query give the same answer, byte for
//!   byte, regardless of thread count, platform or the order files were indexed in. Every answer
//!   carries the engine version and an index hash, so journaled runs can be audited and replayed.
//! - **Incremental.** Files are re-parsed only when their content changes. The index is
//!   persisted under `.harness/index/` as a checksummed base snapshot plus an append-only log:
//!   a refresh appends what changed and flushes it, and the log is compacted into a new base
//!   when it grows (see [`store`]).
//! - **Cached reads.** Rankings are cached per query until the index changes, and source text
//!   read by `slice` is cached and revalidated by size and modification time.
//! - **Language-pluggable.** Languages implement [`parse::LanguageParser`]; everything after
//!   parsing is language-neutral. Python is the first parser.
//!
//! The daemon crate (`hk-engine`) serves this API, with the memory engine, over JSON-RPC and MCP.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod engine;
pub mod error;
pub mod graph;
pub mod model;
pub mod parse;
pub mod query;
pub mod source;
pub mod store;

pub(crate) use hk_core::bm25 as index;
pub(crate) use hk_core::profile;
pub use hk_core::text;

pub use engine::{CacheReport, Engine, EngineConfig, RefreshReport, Stats};
pub use error::{Error, Result};
pub use model::{EdgeKind, Span, UnitKind};
pub use query::{
    Direction, ExpandHit, FileHit, LocateOptions, LocateResult, MapResult, SliceForm, SliceResult,
    Sources, UnitHit,
};

/// Engine version, recorded in every answer and in snapshots.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
