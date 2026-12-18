//! # hk-evidence: the evidence engine (design doc 24)
//!
//! Text context management for agents that answer from documents: research, triage of
//! written reports, any task whose answer is spread over several sources. It is the text
//! counterpart of the code context engine and, like it, calls no model.
//!
//! - **[`Corpus`]**: documents are split into passages; passages are linked to the entities
//!   they mention and to their neighbours in the same document; a document's title is an
//!   entity of all its passages. Adding is idempotent by URL.
//! - **Hybrid multi-hop search** ([`Corpus::search`]): BM25 over passages, fused (reciprocal
//!   rank) with personalized PageRank over the passage–entity graph, seeded by the entities the
//!   query names, the entities *carried* from earlier hops (a resolved sub-question's answer),
//!   the passages already read, and the best lexical hits. A later hop's passage rarely shares
//!   words with the question; it shares an entity with what was found before (HippoRAG,
//!   Gutiérrez et al., 2024/2025).
//! - **Bridges** ([`Corpus::bridges`]): unread passages that share an entity with a passage, ranked
//!   by how rare the shared entity is: the next hop, found from the evidence instead of the query.
//! - **[`Register`]**: the requirement register (ExecutionRAG, 2026). The question is broken into
//!   sub-questions; one is active; a sub-question is resolved only with evidence that exists and
//!   was read, retired only with a reason and evidence, and never silently reopened. The answer
//!   is due when nothing is open. It is a pure state machine ([`Register::apply`]): the caller
//!   keeps the state, so a journaled harness replays it exactly.
//! - **Context pack** ([`Corpus::pack`]): what the model should see now, within a token budget:
//!   the register, the evidence for the active sub-question, and the best unread candidates for it.
//!
//! Deterministic: passage ids (`<url>#<n>`) do not depend on the order documents were added in,
//! and the same documents added in the same order always rank the same way (ties break on
//! passage id).

mod corpus;
mod error;
mod register;

pub use corpus::{Corpus, CorpusStats, DocInput, Hit, HitRanks, Pack, Passage, SearchOptions};
pub use error::{Error, Result};
pub use register::{Item, ItemStatus, Next, Op, Register};
