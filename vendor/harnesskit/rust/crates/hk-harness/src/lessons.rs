//! A small long-term store: lessons in a JSON file, recalled by word overlap with the task.
//! Lessons with a key fill a slot (a newer value replaces the older one).

use hk_kernel::memory::{Lesson, LongTermStore};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
struct Stored {
    text: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    /// Runs that wrote this lesson.
    #[serde(default)]
    seen: u32,
}

pub struct FileLessons {
    path: PathBuf,
}

impl FileLessons {
    /// Lessons kept at `<root>/.harness/memory/lessons.json`.
    pub fn new(root: &std::path::Path) -> FileLessons {
        FileLessons {
            path: root.join(".harness").join("memory").join("lessons.json"),
        }
    }
    fn load(&self) -> Vec<Stored> {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }
}

fn words(s: &str) -> BTreeSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.len() > 3)
        .map(String::from)
        .collect()
}

impl LongTermStore for FileLessons {
    fn recall(&mut self, query: &str, k: usize) -> Vec<String> {
        let q = words(query);
        let mut scored: Vec<(usize, u32, String)> = self
            .load()
            .into_iter()
            .map(|l| {
                // A keyed lesson is a standing fact about the workspace: always relevant.
                let overlap =
                    words(&l.text).intersection(&q).count() + if l.key.is_some() { 1 } else { 0 };
                (overlap, l.seen, l.text)
            })
            .filter(|(o, _, _)| *o > 0)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        scored.into_iter().take(k).map(|(_, _, t)| t).collect()
    }

    fn remember(&mut self, lesson: &Lesson) {
        let mut all = self.load();
        let same = all
            .iter_mut()
            .find(|l| (lesson.key.is_some() && l.key == lesson.key) || l.text == lesson.text);
        match same {
            Some(l) => {
                l.seen += if l.text == lesson.text { 1 } else { 0 };
                l.text = lesson.text.clone();
                l.tags = lesson.tags.clone();
            }
            None => all.push(Stored {
                text: lesson.text.clone(),
                key: lesson.key.clone(),
                tags: lesson.tags.clone(),
                seen: 1,
            }),
        }
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(
            &self.path,
            serde_json::to_string_pretty(&all).unwrap_or_default(),
        );
    }
}

/// Long-term memory on the memory engine (`hk-memory`, doc 21): gated, deduplicated, keyed
/// lessons with provenance, ranked by its fused search. Lessons with a key supersede the older
/// value of that slot; the history is kept.
pub struct EngineLessons {
    mem: hk_memory::Memory,
    run_id: String,
    /// Who wrote the lessons (`agent:<label>`, `model:<ref>`), kept as evidence.
    evidence: Vec<String>,
}

impl EngineLessons {
    /// The store at `<root>/.harness/memory/` (SQLite), shared with `hk-engine` and the clients.
    pub fn open(root: &std::path::Path, run_id: &str) -> Result<EngineLessons, String> {
        let mem = hk_memory::Memory::open(root, hk_memory::MemoryConfig::default())
            .map_err(|e| format!("memory engine: {e}"))?;
        Ok(EngineLessons {
            mem,
            run_id: run_id.to_string(),
            evidence: Vec::new(),
        })
    }

    /// The store in a given folder (a project's shared memory, possibly outside the workspace),
    /// writing with the agent and model as provenance.
    pub fn open_dir(
        root: &std::path::Path,
        dir: &std::path::Path,
        run_id: &str,
        agent: &str,
        model: Option<&str>,
    ) -> Result<EngineLessons, String> {
        let mem = hk_memory::Memory::open(
            root,
            hk_memory::MemoryConfig {
                dir: Some(dir.to_path_buf()),
                ..Default::default()
            },
        )
        .map_err(|e| format!("memory engine at {}: {e}", dir.display()))?;
        let mut evidence = vec![format!("agent:{agent}")];
        if let Some(m) = model {
            evidence.push(format!("model:{m}"));
        }
        Ok(EngineLessons {
            mem,
            run_id: run_id.to_string(),
            evidence,
        })
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl LongTermStore for EngineLessons {
    fn recall(&mut self, query: &str, k: usize) -> Vec<String> {
        if k == 0 {
            return Vec::new();
        }
        let _ = self.mem.sync();
        let opts = hk_memory::SearchOptions {
            query: query.to_string(),
            k,
            ..Default::default()
        };
        match self.mem.search(&opts, None) {
            Ok(r) => r.hits.iter().map(|h| h.text.clone()).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn remember(&mut self, lesson: &Lesson) {
        let draft = serde_json::json!({
            "kind": if lesson.key.is_some() { "fact" } else { "procedure" },
            "text": lesson.text,
            "key": lesson.key,
            "tags": lesson.tags,
            "session": self.run_id,
            "provenance": { "run_id": self.run_id, "source": "agent", "evidence": std::iter::once(format!("run:{}", self.run_id)).chain(self.evidence.iter().cloned()).collect::<Vec<_>>() },
        });
        if let Ok(d) = serde_json::from_value::<hk_memory::Draft>(draft) {
            let _ = self.mem.remember(vec![d], None, now_ms());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyed_lessons_replace_and_are_always_recalled() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = FileLessons::new(dir.path());
        assert!(s.recall("anything", 5).is_empty());
        s.remember(&Lesson {
            text: "Tests run with `make test`.".into(),
            key: Some("test_command".into()),
            tags: vec![],
        });
        s.remember(&Lesson {
            text: "Tests run with `pytest -q`.".into(),
            key: Some("test_command".into()),
            tags: vec![],
        });
        s.remember(&Lesson {
            text: "The billing module rounds half up.".into(),
            key: None,
            tags: vec![],
        });
        assert_eq!(
            s.recall("fix the parser", 5),
            vec!["Tests run with `pytest -q`."]
        );
        let r = s.recall("billing rounds wrongly", 5);
        assert_eq!(r[0], "The billing module rounds half up.");
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn the_memory_engine_keeps_lessons_across_opens_and_supersedes_keyed_ones() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = EngineLessons::open(dir.path(), "run-1").unwrap();
            s.remember(&Lesson {
                text: "The tests of this repository run with `make test`.".into(),
                key: Some("test_command".into()),
                tags: vec!["solve".into()],
            });
        }
        let mut s = EngineLessons::open(dir.path(), "run-2").unwrap();
        s.remember(&Lesson {
            text: "The tests of this repository run with `python3 -m pytest -q`.".into(),
            key: Some("test_command".into()),
            tags: vec!["solve".into()],
        });
        let r = s.recall("how do the tests of this repository run", 5);
        assert_eq!(
            r,
            vec!["The tests of this repository run with `python3 -m pytest -q`."],
            "the newer value replaces the older one"
        );
        assert!(dir.path().join(".harness/memory/memory.db").is_file());
    }
}
