//! The requirement register: the open sub-questions of a task, with rules the code enforces.
//!
//! The agent proposes; the register decides what counts. A sub-question is resolved only with
//! an answer and evidence that exists (and, given a corpus, was read); it is retired only with a
//! reason and evidence; a resolved one is reopened only explicitly, with a reason. Notes are
//! appended, never rewritten. The run's answer is due when nothing is open, and not before:
//! search does not drift away from an unanswered hop (ExecutionRAG, 2026).
//!
//! Pure: [`Register::apply`] returns a new register, so a journaled caller replays it exactly.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Pending,
    Active,
    Resolved,
    Retired,
}

/// One sub-question.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub status: ItemStatus,
    /// Sub-questions whose answers this one needs (their answers are carried into its search).
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Passage ids that support the answer (or the retirement).
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Item {
    /// One line for a context pack.
    pub fn line(&self) -> String {
        let mark = match self.status {
            ItemStatus::Resolved => "[x]",
            ItemStatus::Active => "[>]",
            ItemStatus::Retired => "[-]",
            ItemStatus::Pending => "[ ]",
        };
        let mut s = format!("  {mark} {} {}", self.id, self.text);
        if let Some(a) = &self.answer {
            s.push_str(&format!(" → {a}"));
        }
        if !self.evidence.is_empty() {
            s.push_str(&format!(" (evidence: {})", self.evidence.join(", ")));
        }
        if let Some(r) = &self.reason {
            s.push_str(&format!(" (retired: {r})"));
        }
        if !self.depends_on.is_empty() && matches!(self.status, ItemStatus::Pending) {
            s.push_str(&format!(" (after {})", self.depends_on.join(", ")));
        }
        s
    }
}

/// An operation on the register.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Add a sub-question (`id` defaults to R<n>).
    Add {
        #[serde(default)]
        id: Option<String>,
        text: String,
        #[serde(default)]
        depends_on: Vec<String>,
    },
    /// Make a pending sub-question the one being worked on (its dependencies must be resolved).
    Activate {
        id: String,
    },
    Resolve {
        id: String,
        answer: String,
        evidence: Vec<String>,
    },
    Retire {
        id: String,
        reason: String,
        evidence: Vec<String>,
    },
    Note {
        id: String,
        text: String,
    },
    /// Reopen a resolved sub-question (its answer was wrong); the old answer is kept as a note.
    Reopen {
        id: String,
        reason: String,
    },
}

/// What to do next.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Next {
    /// `work`: `item` needs evidence. `answer`: nothing is open. `blocked`: open items wait on
    /// retired dependencies (retire them or add a replacement).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<Item>,
    /// Answers of the item's dependencies: carry them into its search.
    pub carry: Vec<String>,
    /// The item's text with the carried answers, ready to search.
    pub query: String,
}

impl Next {
    pub fn status_line(&self) -> String {
        match self.status.as_str() {
            "answer" => "Every requirement is resolved or retired: give the final answer from the resolved ones.".into(),
            "blocked" => "Open requirements depend on retired ones: retire them too, or add a replacement.".into(),
            _ => format!("Work on: {}", self.query),
        }
    }
}

/// The register: the question and its sub-questions.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Register {
    pub question: String,
    #[serde(default)]
    pub items: Vec<Item>,
}

impl Register {
    pub fn new(question: impl Into<String>) -> Register {
        Register {
            question: question.into(),
            items: Vec::new(),
        }
    }

    fn get(&self, id: &str) -> Result<usize> {
        self.items
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| Error::register(format!("no requirement {id}")))
    }

    fn deps_resolved(&self, it: &Item) -> bool {
        it.depends_on.iter().all(|d| {
            self.items
                .iter()
                .any(|x| &x.id == d && x.status == ItemStatus::Resolved)
        })
    }

    /// Items not yet resolved or retired.
    pub fn open(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.status, ItemStatus::Pending | ItemStatus::Active))
            .count()
    }

    /// Apply `op`. `evidence_ok` checks a passage id (exists, was read); it returns the problem, if any.
    pub fn apply(&self, op: &Op, evidence_ok: &dyn Fn(&str) -> Option<String>) -> Result<Register> {
        let mut r = self.clone();
        let check = |ev: &[String]| -> Result<()> {
            if ev.is_empty() {
                return Err(Error::register(
                    "evidence is required: cite the passage ids that show it",
                ));
            }
            for e in ev {
                if let Some(p) = evidence_ok(e) {
                    return Err(Error::register(format!("evidence {e}: {p}")));
                }
            }
            Ok(())
        };
        match op {
            Op::Add {
                id,
                text,
                depends_on,
            } => {
                if text.trim().is_empty() {
                    return Err(Error::register("a requirement needs text"));
                }
                let id = id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        let mut n = r.items.len() + 1;
                        while r.items.iter().any(|i| i.id == format!("R{n}")) {
                            n += 1;
                        }
                        format!("R{n}")
                    });
                if r.items.iter().any(|i| i.id == id) {
                    return Err(Error::register(format!("requirement {id} already exists")));
                }
                for d in depends_on {
                    r.get(d)?;
                }
                r.items.push(Item {
                    id,
                    text: text.trim().to_string(),
                    status: ItemStatus::Pending,
                    depends_on: depends_on.clone(),
                    answer: None,
                    evidence: Vec::new(),
                    reason: None,
                    notes: Vec::new(),
                });
            }
            Op::Activate { id } => {
                let i = r.get(id)?;
                if r.items[i].status != ItemStatus::Pending
                    && r.items[i].status != ItemStatus::Active
                {
                    return Err(Error::register(
                        format!(
                            "{id} is {:?}; only an open requirement can be worked on",
                            r.items[i].status
                        )
                        .to_lowercase(),
                    ));
                }
                if !r.deps_resolved(&r.items[i]) {
                    return Err(Error::register(format!(
                        "{id} waits on {}",
                        r.items[i].depends_on.join(", ")
                    )));
                }
                for it in &mut r.items {
                    if it.status == ItemStatus::Active {
                        it.status = ItemStatus::Pending;
                    }
                }
                r.items[i].status = ItemStatus::Active;
            }
            Op::Resolve {
                id,
                answer,
                evidence,
            } => {
                let i = r.get(id)?;
                if !matches!(r.items[i].status, ItemStatus::Pending | ItemStatus::Active) {
                    return Err(Error::register(format!(
                        "{id} is not open (reopen it with a reason to change its answer)"
                    )));
                }
                if !r.deps_resolved(&r.items[i]) {
                    return Err(Error::register(format!(
                        "{id} waits on {}",
                        r.items[i].depends_on.join(", ")
                    )));
                }
                if answer.trim().is_empty() {
                    return Err(Error::register("an answer is required"));
                }
                check(evidence)?;
                let it = &mut r.items[i];
                it.status = ItemStatus::Resolved;
                it.answer = Some(answer.trim().to_string());
                it.evidence = dedup(evidence);
            }
            Op::Retire {
                id,
                reason,
                evidence,
            } => {
                let i = r.get(id)?;
                if !matches!(r.items[i].status, ItemStatus::Pending | ItemStatus::Active) {
                    return Err(Error::register(format!("{id} is not open")));
                }
                if reason.trim().is_empty() {
                    return Err(Error::register("retiring needs a reason"));
                }
                check(evidence)?;
                let it = &mut r.items[i];
                it.status = ItemStatus::Retired;
                it.reason = Some(reason.trim().to_string());
                it.evidence = dedup(evidence);
            }
            Op::Note { id, text } => {
                let i = r.get(id)?;
                if !text.trim().is_empty() {
                    r.items[i].notes.push(text.trim().to_string());
                }
            }
            Op::Reopen { id, reason } => {
                let i = r.get(id)?;
                if r.items[i].status != ItemStatus::Resolved {
                    return Err(Error::register(format!(
                        "only a resolved requirement can be reopened; {id} is not"
                    )));
                }
                if reason.trim().is_empty() {
                    return Err(Error::register("reopening needs a reason"));
                }
                let it = &mut r.items[i];
                it.notes.push(format!(
                    "reopened ({}); was: {}",
                    reason.trim(),
                    it.answer.take().unwrap_or_default()
                ));
                it.evidence.clear();
                it.status = ItemStatus::Pending;
                // Dependents built on the old answer are open again too.
                let id = id.clone();
                for j in 0..r.items.len() {
                    if r.items[j].depends_on.contains(&id)
                        && r.items[j].status == ItemStatus::Resolved
                    {
                        let d = &mut r.items[j];
                        d.notes.push(format!(
                            "reopened: depends on {id}; was: {}",
                            d.answer.take().unwrap_or_default()
                        ));
                        d.evidence.clear();
                        d.status = ItemStatus::Pending;
                    }
                }
            }
        }
        Ok(r)
    }

    /// The active item, else the first pending one whose dependencies are resolved.
    pub fn next(&self) -> Next {
        let pick = self
            .items
            .iter()
            .find(|i| i.status == ItemStatus::Active)
            .or_else(|| {
                self.items
                    .iter()
                    .find(|i| i.status == ItemStatus::Pending && self.deps_resolved(i))
            });
        match pick {
            Some(it) => {
                let carry: Vec<String> = it
                    .depends_on
                    .iter()
                    .filter_map(|d| {
                        self.items
                            .iter()
                            .find(|x| &x.id == d)
                            .and_then(|x| x.answer.clone())
                    })
                    .collect();
                let query = if carry.is_empty() {
                    it.text.clone()
                } else {
                    format!("{} ({})", it.text, carry.join("; "))
                };
                Next {
                    status: "work".into(),
                    item: Some(it.clone()),
                    carry,
                    query,
                }
            }
            None if self.open() == 0 => Next {
                status: "answer".into(),
                item: None,
                carry: Vec::new(),
                query: String::new(),
            },
            None => Next {
                status: "blocked".into(),
                item: None,
                carry: Vec::new(),
                query: String::new(),
            },
        }
    }
}

fn dedup(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for x in v {
        if !out.contains(x) {
            out.push(x.clone());
        }
    }
    out
}
