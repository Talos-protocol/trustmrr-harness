//! HarnessKit engine core.
//!
//! The building blocks the context engine (`hk-context`) and the memory engine (`hk-memory`)
//! share, so both rank, persist and cache the same way:
//!
//! - [`text`]: the identifier-aware tokenizer, a light stemmer and string interning;
//! - [`bm25`]: BM25 over interned terms, as a static index and as an incremental, partitioned
//!   index that supports appends and deletes;
//! - [`ppr`]: a weighted graph in compressed sparse rows and personalized PageRank by local push;
//! - [`log`]: an append-only record log with per-record checksums and torn-tail recovery;
//! - [`frame`]: checksummed snapshot framing and atomic file replacement;
//! - [`lru`]: a bounded least-recently-used cache with hit and miss counters;
//! - [`time`]: timestamp parsing and formatting without a calendar dependency;
//! - [`profile`]: opt-in phase timing.
//!
//! Everything here is deterministic: the same inputs give the same outputs, bit for bit, on
//! every platform and thread count.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bm25;
pub mod entities;
pub mod frame;
pub mod log;
pub mod lru;
pub mod ppr;
pub mod profile;
pub mod text;
pub mod time;

/// Lowercase hex of the first `n` bytes of the SHA-256 of `data`.
pub fn short_hash(data: &[u8], n: usize) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    d[..n.min(32)].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn short_hash_is_stable() {
        assert_eq!(super::short_hash(b"abc", 4), "ba7816bf");
        assert_eq!(super::short_hash(b"abc", 99).len(), 64);
    }
}
