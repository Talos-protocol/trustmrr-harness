//! HarnessKit memory engine.
//!
//! Memory is knowledge that must outlive a context window, a run or a project: facts, events,
//! preferences, procedures, run episodes, reviewed notes and raw conversation turns (design doc
//! 13; this crate is described in design doc 21). The engine:
//!
//! - **calls no model.** Agents and people propose memories; the engine gates, links,
//!   deduplicates and reconciles them the same way every time. Search is lexical plus graph plus
//!   code anchors plus time, fused by reciprocal rank;
//! - **keeps two times.** Each item records when it was true (`valid_from`, `valid_to`) and when it
//!   was recorded. A newer value in the same slot (`scope` + `key`) supersedes the older one,
//!   which stays in history and in timelines;
//! - **keeps provenance and status.** Every item names the runs that wrote it; writes pass a
//!   gate (secrets, injection, size, provenance); untrusted text is quarantined; agent notes wait
//!   for review or a second independent run; procedures collect helpful and harmful feedback;
//! - **knows about code.** Items anchor to code units or files by hash; when the code changes the
//!   item is flagged stale, and when a unit moves unchanged the anchor follows it;
//! - **is reproducible.** State is a fold of an append-only log with a chain hash, so every
//!   answer names the log position it was computed on, and a run can read memory as of the
//!   position it started at (`as_of`);
//! - **is durable in SQLite.** `.harness/memory/memory.db` is the source of truth on disk: the
//!   change log and every item, one transaction per write, WAL mode, safe for several processes
//!   at once; the engine's indexes live in memory and are rebuilt from it. Forgetting scrubs the
//!   text from the database and its log.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod api;
mod db;
/// Entity extraction lives in hk-core, shared with the evidence engine.
pub use hk_core::entities;
pub mod error;
pub mod gate;
mod memory;
pub mod model;
mod search;
mod state;
mod store;
pub mod timeq;

pub use api::*;
pub use error::{Error, Result};
pub use gate::GateConfig;
pub use memory::{Memory, MemoryConfig};
pub use model::{Anchor, Draft, Item, Kind, Provenance, Source, Status};

/// Engine version, recorded in base snapshots and stats.
pub const MEMORY_VERSION: &str = env!("CARGO_PKG_VERSION");
