//! The run journal: an append-only JSONL log with positional replay.
//!
//! Everything a run does is an event. Side effects (model calls, tool calls, checks) are
//! activities: on a resumed run an activity that already completed returns its recorded
//! result instead of running again, so a crashed run continues where it stopped and a
//! finished run can be replayed without a model. Events use the `harnesskit/0.1` envelope, so
//! the existing trajectory tools read these journals unchanged.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SPEC_VERSION: &str = "harnesskit/0.1";

#[derive(Debug, Clone, PartialEq)]
pub enum RunError {
    /// The code emitted something other than what the journal recorded at this position.
    Nondeterminism(String),
    /// The activity itself failed (recorded, and replayed as a failure).
    Activity(String),
    Io(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Nondeterminism(m) => write!(f, "replay mismatch: {m}"),
            RunError::Activity(m) => write!(f, "{m}"),
            RunError::Io(m) => write!(f, "journal i/o: {m}"),
        }
    }
}
impl std::error::Error for RunError {}

pub trait JournalStore {
    fn load(&self) -> Vec<Value>;
    fn append(&self, event: &Value) -> Result<(), String>;
}

/// A journal file, one JSON event per line. A torn last line (a crash mid-write) is dropped on load.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: impl AsRef<Path>) -> FileStore {
        FileStore {
            path: path.as_ref().to_path_buf(),
        }
    }
}

impl JournalStore for FileStore {
    fn load(&self) -> Vec<Value> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut good_bytes = 0usize;
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                good_bytes += line.len();
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(v) if line.ends_with('\n') => {
                    out.push(v);
                    good_bytes += line.len();
                }
                _ => break,
            }
        }
        if good_bytes < text.len() {
            // Cut the torn tail so the next append starts on a clean line.
            let _ = fs::write(&self.path, &text.as_bytes()[..good_bytes]);
        }
        out
    }

    fn append(&self, event: &Value) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| e.to_string())?;
        let mut line = serde_json::to_string(event).map_err(|e| e.to_string())?;
        line.push('\n');
        f.write_all(line.as_bytes()).map_err(|e| e.to_string())
    }
}

/// An in-memory journal for tests and one-shot runs.
#[derive(Default)]
pub struct MemStore {
    events: RefCell<Vec<Value>>,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    pub fn from_events(events: Vec<Value>) -> MemStore {
        MemStore {
            events: RefCell::new(events),
        }
    }
    pub fn events(&self) -> Vec<Value> {
        self.events.borrow().clone()
    }
}

impl JournalStore for MemStore {
    fn load(&self) -> Vec<Value> {
        self.events.borrow().clone()
    }
    fn append(&self, event: &Value) -> Result<(), String> {
        self.events.borrow_mut().push(event.clone());
        Ok(())
    }
}

impl<T: JournalStore + ?Sized> JournalStore for std::rc::Rc<T> {
    fn load(&self) -> Vec<Value> {
        (**self).load()
    }
    fn append(&self, event: &Value) -> Result<(), String> {
        (**self).append(event)
    }
}

pub struct Journal {
    pub run_id: String,
    store: Box<dyn JournalStore>,
    recorded: Vec<Value>,
    cursor: usize,
    next_seq: usize,
    activity_index: usize,
}

impl Journal {
    pub fn open(store: Box<dyn JournalStore>, run_id: &str) -> Journal {
        let recorded = store.load();
        let n = recorded.len();
        Journal {
            run_id: run_id.to_string(),
            store,
            recorded,
            cursor: 0,
            next_seq: n,
            activity_index: 0,
        }
    }

    pub fn in_memory(run_id: &str) -> Journal {
        Journal::open(Box::new(MemStore::new()), run_id)
    }

    /// True while events are still being read back from an earlier process.
    pub fn replaying(&self) -> bool {
        self.cursor < self.recorded.len()
    }

    /// True when this process resumed a journal that already had events.
    pub fn resumed(&self) -> bool {
        !self.recorded.is_empty()
    }

    pub fn emit(&mut self, kind: &str, data: Value) -> Result<(), RunError> {
        if self.cursor < self.recorded.len() {
            let rec = &self.recorded[self.cursor];
            if rec["type"] != kind || rec["data"] != data {
                return Err(RunError::Nondeterminism(format!(
                    "at seq {} the journal has {} {} and the code emitted {} {}",
                    rec["seq"],
                    rec["type"],
                    clip(&rec["data"].to_string(), 300),
                    kind,
                    clip(&data.to_string(), 300)
                )));
            }
            self.cursor += 1;
            return Ok(());
        }
        let event = json!({ "v": SPEC_VERSION, "run_id": self.run_id, "seq": self.next_seq, "ts": now_rfc3339(), "type": kind, "data": data });
        self.next_seq += 1;
        self.store.append(&event).map_err(RunError::Io)
    }

    /// Run a side effect once with respect to the journal. `input` identifies the call (its
    /// hash is recorded); `f` runs only when the journal has no result for this position.
    pub fn activity<T, F>(&mut self, name: &str, input: &Value, f: F) -> Result<T, RunError>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Result<T, String>,
    {
        let key = format!("{}:{}", self.run_id, self.activity_index);
        self.activity_index += 1;
        self.emit(
            "activity.started",
            json!({ "name": name, "key": key, "input_hash": hash_value(input) }),
        )?;
        if self.cursor < self.recorded.len() {
            let rec = self.recorded[self.cursor].clone();
            if rec["data"]["key"] == key.as_str() {
                if rec["type"] == "activity.completed" {
                    self.cursor += 1;
                    return serde_json::from_value(rec["data"]["result"].clone()).map_err(|e| {
                        RunError::Nondeterminism(format!(
                            "recorded result of {name} ({key}) no longer parses: {e}"
                        ))
                    });
                }
                if rec["type"] == "activity.failed" {
                    self.cursor += 1;
                    return Err(RunError::Activity(
                        rec["data"]["error"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    ));
                }
            }
            return Err(RunError::Nondeterminism(format!(
                "expected the completion of {name} ({key}) at seq {}, found {}",
                rec["seq"], rec["type"]
            )));
        }
        match f() {
            Ok(result) => {
                let v = serde_json::to_value(&result).map_err(|e| RunError::Io(e.to_string()))?;
                self.emit("activity.completed", json!({ "key": key, "result": v }))?;
                Ok(result)
            }
            Err(msg) => {
                self.emit("activity.failed", json!({ "key": key, "error": msg }))?;
                Err(RunError::Activity(msg))
            }
        }
    }
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// `sha256:<hex>` of a JSON value (object keys are sorted by serde_json's map).
pub fn hash_value(v: &Value) -> String {
    let mut h = Sha256::new();
    h.update(v.to_string().as_bytes());
    format!("sha256:{:x}", h.finalize())
}

/// A short stable hash for fingerprints.
pub fn short_hash(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())[..16].to_string()
}

/// The current UTC time as RFC 3339 with milliseconds.
pub fn now_rfc3339() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let ms = d.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn activity_runs_once_and_replays() {
        let store = Rc::new(MemStore::new());
        let mut calls = 0;
        {
            let mut j = Journal::open(Box::new(store.clone()), "r1");
            j.emit("run.started", json!({"a": 1})).unwrap();
            let v: u32 = j
                .activity("add", &json!({"x": 1}), || {
                    calls += 1;
                    Ok(41 + 1)
                })
                .unwrap();
            assert_eq!(v, 42);
        }
        let mut j = Journal::open(Box::new(store.clone()), "r1");
        assert!(j.resumed());
        j.emit("run.started", json!({"a": 1})).unwrap();
        let v: u32 = j
            .activity("add", &json!({"x": 1}), || {
                calls += 1;
                Ok(0)
            })
            .unwrap();
        assert_eq!(v, 42);
        assert_eq!(calls, 1);
        assert!(!j.replaying());
    }

    #[test]
    fn replay_detects_divergence() {
        let store = Rc::new(MemStore::new());
        Journal::open(Box::new(store.clone()), "r")
            .emit("a", json!({"n": 1}))
            .unwrap();
        let mut j = Journal::open(Box::new(store), "r");
        assert!(matches!(
            j.emit("a", json!({"n": 2})),
            Err(RunError::Nondeterminism(_))
        ));
    }

    #[test]
    fn failed_activity_is_replayed_as_failure() {
        let store = Rc::new(MemStore::new());
        let r: Result<u32, _> =
            Journal::open(Box::new(store.clone()), "r")
                .activity("x", &json!(null), || Err("boom".into()));
        assert_eq!(r, Err(RunError::Activity("boom".into())));
        let r: Result<u32, _> =
            Journal::open(Box::new(store), "r").activity("x", &json!(null), || Ok(1));
        assert_eq!(r, Err(RunError::Activity("boom".into())));
    }

    #[test]
    fn torn_tail_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("journal.jsonl");
        fs::write(
            &p,
            "{\"type\":\"a\",\"data\":{},\"seq\":0}\n{\"type\":\"b\",\"da",
        )
        .unwrap();
        let s = FileStore::new(&p);
        assert_eq!(s.load().len(), 1);
        s.append(&json!({"type": "c"})).unwrap();
        assert_eq!(s.load().len(), 2);
    }

    #[test]
    fn timestamp_shape() {
        let t = now_rfc3339();
        assert_eq!(t.len(), 24);
        assert!(t.ends_with('Z') && t.starts_with("20"));
    }
}
