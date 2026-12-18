//! Reader for the earlier file format (`memory.base` plus `memory.log`, hk-memory before SQLite),
//! used once to import such a store into the database. Read-only: it never writes, truncates or
//! repairs the old files.
//!
//! Layout: `memory.base` is a framed (magic, format, SHA-256) bincode snapshot of every item with
//! its log position, chain hash and generation; `memory.log` is an append-only record log (see
//! `hk_core::log`) whose generation matches the base's and whose records continue it.

use crate::error::{Error, Result};
use crate::model::{Item, Record};
use hk_core::{frame, log};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAGIC: &[u8; 8] = b"HKMEM\0\0\x01";
const FORMAT_VERSION: u32 = 1;
/// Base snapshot file name of the earlier format.
pub const BASE_FILE: &str = "memory.base";
/// Log file name of the earlier format.
pub const LOG_FILE: &str = "memory.log";

/// The base snapshot's payload.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Base {
    pub engine_version: String,
    pub generation: u64,
    /// Last sequence number folded into `items`.
    pub seq: u64,
    /// Chain hash after `seq`.
    pub head: String,
    pub items: Vec<Item>,
}

fn store_err(path: &Path, reason: impl Into<String>) -> Error {
    Error::Store {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// The base and the log records that continue it (complete, in sequence; reading stops at the
/// first record that is torn, unreadable or out of sequence). `Ok(None)` when there is no base.
pub(crate) fn load(dir: &Path) -> Result<Option<(Base, Vec<Record>)>> {
    let base_path = dir.join(BASE_FILE);
    let bytes = match std::fs::read(&base_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("read", &base_path, e)),
    };
    let payload =
        frame::decode(&bytes, MAGIC, FORMAT_VERSION).map_err(|r| store_err(&base_path, r))?;
    let base: Base =
        bincode::deserialize(payload).map_err(|e| store_err(&base_path, format!("decode: {e}")))?;
    let log_path = dir.join(LOG_FILE);
    let mut records = Vec::new();
    if let Some(c) = log::read(&log_path).map_err(|e| store_err(&log_path, e.to_string()))? {
        if c.generation == base.generation && c.format == FORMAT_VERSION {
            let mut expected = base.seq + 1;
            for raw in &c.records {
                match bincode::deserialize::<Record>(raw) {
                    Ok(r) if r.seq == expected => {
                        expected += 1;
                        records.push(r);
                    }
                    _ => break,
                }
            }
        }
    }
    Ok(Some((base, records)))
}

/// Write a store in the earlier format (for tests of the import).
#[cfg(test)]
pub(crate) fn write_legacy(dir: &Path, base: &Base, records: &[Record]) -> Result<()> {
    let payload = bincode::serialize(base).map_err(|e| store_err(dir, e.to_string()))?;
    frame::write_atomic(
        &dir.join(BASE_FILE),
        &frame::encode(MAGIC, FORMAT_VERSION, &payload),
    )
    .map_err(|e| Error::io("write", dir, e))?;
    let mut w = log::LogWriter::create(&dir.join(LOG_FILE), FORMAT_VERSION, base.generation)
        .map_err(|e| Error::io("create", dir, e))?;
    let encoded: Vec<Vec<u8>> = records
        .iter()
        .map(|r| bincode::serialize(r).expect("records serialize"))
        .collect();
    w.append(&encoded)
        .map_err(|e| Error::io("append", dir, e))?;
    Ok(())
}
