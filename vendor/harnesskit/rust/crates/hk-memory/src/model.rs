//! The memory data model: what callers write ([`Draft`]), what the engine stores ([`Item`]) and
//! the operations its log records ([`Op`]).

use serde::{Deserialize, Serialize};

/// What a memory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A statement about the world or the project ("money is stored in integer cents").
    Fact,
    /// Something that happened at a time ("the billing service moved to Postgres on 2026-03-02").
    Event,
    /// What a person or team prefers ("reviews in the morning", "no ORMs").
    Preference,
    /// How to do something ("run `make test-billing` before submitting").
    Procedure,
    /// The record of a run: symptom, cause, fix.
    Episode,
    /// A longer reviewed note (a convention, a decision).
    Note,
    /// A raw conversation turn, kept as source material.
    Message,
}

impl Kind {
    /// All kinds, in declaration order.
    pub const ALL: [Kind; 7] = [
        Kind::Fact,
        Kind::Event,
        Kind::Preference,
        Kind::Procedure,
        Kind::Episode,
        Kind::Note,
        Kind::Message,
    ];

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Fact => "fact",
            Kind::Event => "event",
            Kind::Preference => "preference",
            Kind::Procedure => "procedure",
            Kind::Episode => "episode",
            Kind::Note => "note",
            Kind::Message => "message",
        }
    }
}

/// Where an item stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Served by search.
    Active,
    /// Waiting for review or for a second independent run; served only when asked for.
    Proposed,
    /// Held by the write gate (untrusted or injection-like); never served by search.
    Quarantined,
    /// Expired, rejected in review, or retired by consolidation; kept for history.
    Retired,
    /// Deleted on request: its text is gone from memory and from disk.
    Forgotten,
}

impl Status {
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Proposed => "proposed",
            Status::Quarantined => "quarantined",
            Status::Retired => "retired",
            Status::Forgotten => "forgotten",
        }
    }
}

/// Who wrote a memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// An agent, during or at the end of a run.
    Agent,
    /// A person.
    Human,
    /// The consolidation job.
    Consolidation,
    /// A bulk import (conversation history, an older store).
    Import,
}

/// Where a memory came from. Required on every write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    /// The run (or import batch, or person) that produced it.
    pub run_id: String,
    /// Who wrote it.
    pub source: Source,
    /// Journal references, file paths, URLs: whatever lets a reviewer check the claim.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Set when the content was derived from attacker-controllable text (issue bodies, web
    /// pages, tool output).
    #[serde(default)]
    pub untrusted: bool,
}

/// A piece of code a memory is about. The memory is stale once the code's hash changes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    /// Workspace-relative file path.
    pub path: String,
    /// Unit id (`path::qualname`) from the context engine, when the memory is about one unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Hash of the unit (16 hex digits) or of the file (64 hex digits) when the memory was
    /// written. Filled in from the code index when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// A memory to write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    /// What it is.
    pub kind: Kind,
    /// The memory itself: one statement, step, preference or turn.
    pub text: String,
    /// A short title (notes, episodes).
    #[serde(default)]
    pub title: Option<String>,
    /// Supporting source text (the raw excerpt the statement came from, an assistant reply).
    /// Searchable at lower weight; returned on request.
    #[serde(default)]
    pub detail: Option<String>,
    /// The slot this value fills (`user.home_city`, `billing.money_type`). A newer value in the
    /// same scope and slot supersedes the older one, which stays in history.
    #[serde(default)]
    pub key: Option<String>,
    /// Where it applies (`project`, `team`, `user:ana`). Default `project`.
    #[serde(default)]
    pub scope: Option<String>,
    /// People, systems and things it mentions. Extracted from the text as well.
    #[serde(default)]
    pub entities: Vec<String>,
    /// Free labels.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Groups items written together (a conversation session, a run).
    #[serde(default)]
    pub session: Option<String>,
    /// When it became true or happened (RFC 3339 or `YYYY-MM-DD`). Default: when it is recorded.
    #[serde(default)]
    pub valid_from: Option<String>,
    /// When it stopped being true, if known.
    #[serde(default)]
    pub valid_to: Option<String>,
    /// When it should stop being served.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// Code it is about.
    #[serde(default)]
    pub anchors: Vec<Anchor>,
    /// Where it came from.
    pub provenance: Provenance,
}

/// A stored memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Content-addressed id (`m` + 15 hex digits).
    pub id: String,
    /// Log sequence number of the write that created it.
    pub seq: u64,
    /// What it is.
    pub kind: Kind,
    /// Where it applies.
    pub scope: String,
    /// Slot, for supersession.
    pub key: Option<String>,
    /// Title.
    pub title: Option<String>,
    /// The memory.
    pub text: String,
    /// Supporting source text.
    pub detail: Option<String>,
    /// Normalized entity names, sorted.
    pub entities: Vec<String>,
    /// Normalized tags, sorted.
    pub tags: Vec<String>,
    /// Group.
    pub session: Option<String>,
    /// When it became true (Unix ms).
    pub valid_from: Option<i64>,
    /// When it stopped being true (Unix ms).
    pub valid_to: Option<i64>,
    /// When it was recorded (Unix ms).
    pub recorded_at: i64,
    /// When it stops being served (Unix ms).
    pub expires_at: Option<i64>,
    /// Code it is about.
    pub anchors: Vec<Anchor>,
    /// Every write that produced it (merged duplicates add theirs).
    pub provenance: Vec<Provenance>,
    /// Status changes: (seq, status, reason), first entry at creation.
    pub status_log: Vec<(u64, Status, String)>,
    /// (seq, id of the item that replaced it) once superseded.
    pub superseded: Option<(u64, String)>,
    /// Outcome feedback: (seq, helpful).
    pub feedback: Vec<(u64, bool)>,
    /// Hash of the normalized content, for exact deduplication.
    pub content_hash: String,
    /// Findings the write gate recorded without blocking the write.
    pub flags: Vec<String>,
}

impl Item {
    /// Status as of log position `seq`.
    pub fn status_at(&self, seq: u64) -> Option<Status> {
        self.status_log
            .iter()
            .take_while(|(s, _, _)| *s <= seq)
            .last()
            .map(|(_, st, _)| *st)
    }

    /// Current status.
    pub fn status(&self) -> Status {
        self.status_log.last().map_or(Status::Active, |x| x.1)
    }

    /// The item that replaced this one, as of `seq`.
    pub fn superseded_at(&self, seq: u64) -> Option<&str> {
        self.superseded
            .as_ref()
            .filter(|(s, _)| *s <= seq)
            .map(|(_, by)| by.as_str())
    }

    /// (helpful, harmful) feedback counts as of `seq`.
    pub fn feedback_at(&self, seq: u64) -> (u32, u32) {
        let mut h = (0, 0);
        for (s, helpful) in &self.feedback {
            if *s <= seq {
                if *helpful {
                    h.0 += 1;
                } else {
                    h.1 += 1;
                }
            }
        }
        h
    }

    /// True when any provenance entry is untrusted.
    pub fn untrusted(&self) -> bool {
        self.provenance.iter().any(|p| p.untrusted)
    }

    /// The time the item is about: `valid_from`, or when it was recorded.
    pub fn when(&self) -> i64 {
        self.valid_from.unwrap_or(self.recorded_at)
    }
}

/// One logged change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Op {
    /// A new item.
    Put(Box<Item>),
    /// The same content was written again: add its provenance.
    Merge {
        /// Item id.
        id: String,
        /// The new write's provenance.
        provenance: Provenance,
    },
    /// `old` is replaced by `by` (same scope and key).
    Supersede {
        /// The older value.
        old: String,
        /// The newer value.
        by: String,
    },
    /// A status change.
    Status {
        /// Item id.
        id: String,
        /// New status.
        status: Status,
        /// Why.
        reason: String,
    },
    /// Outcome feedback from a run that used the item.
    Feedback {
        /// Item id.
        id: String,
        /// Whether it helped.
        helpful: bool,
        /// The run reporting it.
        run_id: String,
    },
    /// Delete the item's content.
    Forget {
        /// Item id.
        id: String,
        /// Why.
        reason: String,
    },
    /// Code moved: replace the item's anchors.
    Reanchor {
        /// Item id.
        id: String,
        /// New anchors.
        anchors: Vec<Anchor>,
    },
}

/// A log record: an operation at a position and a time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Position in the log (1-based, gapless).
    pub seq: u64,
    /// When it was written (Unix ms).
    pub at: i64,
    /// The change.
    pub op: Op,
}
