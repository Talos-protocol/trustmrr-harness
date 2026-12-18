//! The board: what agents working in one project right now need to know about each other.
//!
//! Memory ([`hk_memory`]) holds what lasts (facts, procedures, lessons). The board holds
//! what is live:
//! - **claims**: an agent holds a file (or a glob, or a task) for a lease. An edit renews it;
//!   a crashed agent's claims expire on their own;
//! - **posts**: findings, decisions, questions and status lines, for the agents that come next;
//! - **skill outcomes**: which skills each run saw and how the run ended, so skill selection
//!   learns which ones help.
//!
//! It is one SQLite file next to the shared memory (`<memory dir>/board.db`), in WAL mode, so
//! every agent's server, every hook and every script can use it at once.

use globset::Glob;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const BOARD_FILE: &str = "board.db";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Claim {
    pub resource: String,
    pub owner: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_ms: i64,
    pub expires_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Post {
    pub id: i64,
    pub owner: String,
    pub label: String,
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Claimed {
    /// The resource is held by this owner until the given time.
    Held(i64),
    /// Other owners hold it (or something it overlaps).
    Taken(Vec<Claim>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SkillStats {
    pub runs: u32,
    pub verified: u32,
    pub partial: u32,
    pub failed: u32,
}

impl SkillStats {
    /// How often runs that saw this skill ended well, with a prior of one success in two.
    pub fn prior(&self) -> f64 {
        (self.verified as f64 + 0.5 * self.partial as f64 + 1.0) / (self.runs as f64 + 2.0)
    }
    /// Enough runs, and mostly bad ones: flag the skill for review.
    pub fn harmful(&self) -> bool {
        self.runs >= 5 && self.prior() < 0.3
    }
}

pub struct Board {
    conn: Connection,
    path: PathBuf,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A file resource for a workspace-relative path.
pub fn file_resource(path: &str) -> String {
    format!("file:{}", path.trim_start_matches("./"))
}

/// True when a claim on `resource` covers `target` (equal, or the claim is a glob that matches it).
pub fn covers(resource: &str, target: &str) -> bool {
    if resource == target {
        return true;
    }
    let (Some(pat), Some(path)) = (resource.strip_prefix("file:"), target.strip_prefix("file:"))
    else {
        return false;
    };
    if !pat.contains(['*', '?', '[', '{']) {
        // A folder claim covers what is inside it.
        return path.starts_with(&format!("{}/", pat.trim_end_matches('/')));
    }
    Glob::new(pat)
        .map(|g| g.compile_matcher().is_match(path))
        .unwrap_or(false)
}

/// Two claims overlap when either covers the other.
fn overlaps(a: &str, b: &str) -> bool {
    covers(a, b) || covers(b, a)
}

fn minutes_left(expires_ms: i64, now: i64) -> i64 {
    ((expires_ms - now).max(0) + 59_999) / 60_000
}

impl Board {
    /// Open (or create) the board in a memory folder.
    pub fn open(memory_dir: &Path) -> Result<Board, String> {
        std::fs::create_dir_all(memory_dir)
            .map_err(|e| format!("{}: {e}", memory_dir.display()))?;
        let path = memory_dir.join(BOARD_FILE);
        let conn = Connection::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| e.to_string())?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS claims (
                resource TEXT NOT NULL, owner TEXT NOT NULL, label TEXT NOT NULL, note TEXT,
                created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
                PRIMARY KEY (resource, owner));
             CREATE TABLE IF NOT EXISTS posts (
                id INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, label TEXT NOT NULL,
                kind TEXT NOT NULL, text TEXT NOT NULL, resource TEXT,
                created_ms INTEGER NOT NULL, expires_ms INTEGER);
             CREATE TABLE IF NOT EXISTS skill_runs (
                skill TEXT NOT NULL, run_id TEXT NOT NULL, harness TEXT, support TEXT,
                created_ms INTEGER NOT NULL, PRIMARY KEY (skill, run_id));
             CREATE TABLE IF NOT EXISTS routes (
                id INTEGER PRIMARY KEY AUTOINCREMENT, harness TEXT NOT NULL, task TEXT NOT NULL,
                tier INTEGER NOT NULL, ladder TEXT NOT NULL, created_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS experience (
                id INTEGER PRIMARY KEY AUTOINCREMENT, ladder TEXT NOT NULL, harness TEXT NOT NULL,
                step INTEGER NOT NULL, data TEXT NOT NULL, created_ms INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS experience_harness ON experience (harness, id);
             CREATE TABLE IF NOT EXISTS sessions (
                owner TEXT PRIMARY KEY, label TEXT NOT NULL, run_id TEXT,
                started_ms INTEGER NOT NULL, seen_ms INTEGER NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        Ok(Board { conn, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn live_claims(&self, now: i64) -> Result<Vec<Claim>, String> {
        let mut st = self
            .conn
            .prepare("SELECT resource, owner, label, note, created_ms, expires_ms FROM claims WHERE expires_ms > ?1 ORDER BY created_ms")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![now], |r| {
                Ok(Claim {
                    resource: r.get(0)?,
                    owner: r.get(1)?,
                    label: r.get(2)?,
                    note: r.get(3)?,
                    created_ms: r.get(4)?,
                    expires_ms: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Live claims, oldest first.
    pub fn claims(&self, now: i64) -> Result<Vec<Claim>, String> {
        self.live_claims(now)
    }

    /// Live claims by other owners that cover `resource` or overlap it.
    pub fn conflicts(&self, resource: &str, owner: &str, now: i64) -> Result<Vec<Claim>, String> {
        Ok(self
            .live_claims(now)?
            .into_iter()
            .filter(|c| c.owner != owner && overlaps(&c.resource, resource))
            .collect())
    }

    /// Hold a resource for `lease_ms`, unless another owner holds something that overlaps it.
    /// Holding it again renews the lease.
    pub fn claim(
        &self,
        resource: &str,
        owner: &str,
        label: &str,
        note: Option<&str>,
        lease_ms: i64,
        now: i64,
    ) -> Result<Claimed, String> {
        let taken = self.conflicts(resource, owner, now)?;
        if !taken.is_empty() {
            return Ok(Claimed::Taken(taken));
        }
        let expires = now + lease_ms;
        self.conn
            .execute(
                "INSERT INTO claims (resource, owner, label, note, created_ms, expires_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (resource, owner) DO UPDATE SET expires_ms = excluded.expires_ms, note = COALESCE(excluded.note, claims.note), label = excluded.label",
                params![resource, owner, label, note, now, expires],
            )
            .map_err(|e| e.to_string())?;
        Ok(Claimed::Held(expires))
    }

    /// Release one resource, or everything the owner holds. Returns how many claims ended.
    pub fn release(&self, owner: &str, resource: Option<&str>) -> Result<usize, String> {
        let n = match resource {
            Some(r) => self.conn.execute(
                "DELETE FROM claims WHERE owner = ?1 AND resource = ?2",
                params![owner, r],
            ),
            None => self
                .conn
                .execute("DELETE FROM claims WHERE owner = ?1", params![owner]),
        };
        n.map_err(|e| e.to_string())
    }

    /// Release a resource whoever holds it (a person's decision).
    pub fn force_release(&self, resource: &str) -> Result<usize, String> {
        self.conn
            .execute("DELETE FROM claims WHERE resource = ?1", params![resource])
            .map_err(|e| e.to_string())
    }

    pub fn post(
        &self,
        owner: &str,
        label: &str,
        kind: &str,
        text: &str,
        resource: Option<&str>,
        now: i64,
    ) -> Result<i64, String> {
        if !matches!(kind, "finding" | "decision" | "question" | "status") {
            return Err(format!(
                "a post is a finding, decision, question or status, not \"{kind}\""
            ));
        }
        let text = text.trim();
        if text.is_empty() {
            return Err("the post is empty".into());
        }
        let text: String = text.chars().take(2_000).collect();
        self.conn
            .execute(
                "INSERT INTO posts (owner, label, kind, text, resource, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![owner, label, kind, text, resource, now],
            )
            .map_err(|e| e.to_string())?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Posts newer than `since_ms`, newest first.
    pub fn posts(&self, since_ms: i64, limit: usize) -> Result<Vec<Post>, String> {
        let mut st = self
            .conn
            .prepare("SELECT id, owner, label, kind, text, resource, created_ms FROM posts WHERE created_ms > ?1 ORDER BY id DESC LIMIT ?2")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![since_ms, limit as i64], |r| {
                Ok(Post {
                    id: r.get(0)?,
                    owner: r.get(1)?,
                    label: r.get(2)?,
                    kind: r.get(3)?,
                    text: r.get(4)?,
                    resource: r.get(5)?,
                    created_ms: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// An agent is working here (renewed on every call).
    pub fn seen(
        &self,
        owner: &str,
        label: &str,
        run_id: Option<&str>,
        now: i64,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO sessions (owner, label, run_id, started_ms, seen_ms) VALUES (?1, ?2, ?3, ?4, ?4)
                 ON CONFLICT (owner) DO UPDATE SET seen_ms = excluded.seen_ms, label = excluded.label, run_id = COALESCE(excluded.run_id, sessions.run_id)",
                params![owner, label, run_id, now],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Agents seen in the last `window_ms`: (owner, label, run id).
    pub fn active(
        &self,
        now: i64,
        window_ms: i64,
    ) -> Result<Vec<(String, String, Option<String>)>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT owner, label, run_id FROM sessions WHERE seen_ms > ?1 ORDER BY started_ms",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![now - window_ms], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// The skills a run saw and how it ended.
    pub fn record_skills(
        &self,
        run_id: &str,
        harness: &str,
        skills: &[String],
        support: Option<&str>,
        now: i64,
    ) -> Result<(), String> {
        for s in skills {
            self.conn
                .execute(
                    "INSERT INTO skill_runs (skill, run_id, harness, support, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (skill, run_id) DO UPDATE SET support = excluded.support",
                    params![s, run_id, harness, support, now],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn skill_stats(&self) -> Result<BTreeMap<String, SkillStats>, String> {
        let mut st = self
            .conn
            .prepare("SELECT skill, support FROM skill_runs")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut out: BTreeMap<String, SkillStats> = BTreeMap::new();
        for row in rows {
            let (skill, support) = row.map_err(|e| e.to_string())?;
            let s = out.entry(skill).or_default();
            s.runs += 1;
            match support.as_deref() {
                Some("verified") => s.verified += 1,
                Some("partial") => s.partial += 1,
                _ => s.failed += 1,
            }
        }
        Ok(out)
    }

    /// The tier a task's ladder ended at with an accepted result.
    pub fn record_route(
        &self,
        harness: &str,
        task: &str,
        tier: usize,
        ladder: &str,
        now: i64,
    ) -> Result<(), String> {
        let task: String = task.chars().take(4_000).collect();
        self.conn
            .execute("INSERT INTO routes (harness, task, tier, ladder, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)", params![harness, task, tier as i64, ladder, now])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Earlier tasks of a harness and the tier each needed, newest first (at most 500).
    pub fn routes(&self, harness: &str) -> Result<Vec<(String, usize)>, String> {
        let mut st = self
            .conn
            .prepare("SELECT task, tier FROM routes WHERE harness = ?1 ORDER BY id DESC LIMIT 500")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![harness], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Keep a finished ladder's attempts (the conductor's experience).
    pub fn record_experience(
        &self,
        rows: &[crate::conductor::Exp],
        now: i64,
    ) -> Result<(), String> {
        for r in rows {
            let mut r = r.clone();
            r.task = r.task.chars().take(4_000).collect();
            let data = serde_json::to_string(&r).map_err(|e| e.to_string())?;
            self.conn
                .execute(
                    "INSERT INTO experience (ladder, harness, step, data, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![r.ladder, r.harness, r.step as i64, data, now],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Earlier attempts on a kind of task, oldest first (at most the latest 3,000).
    pub fn experience(&self, harness: &str) -> Result<Vec<crate::conductor::Exp>, String> {
        let mut st = self
            .conn
            .prepare("SELECT data FROM (SELECT id, data FROM experience WHERE harness = ?1 ORDER BY id DESC LIMIT 3000) ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![harness], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|d| serde_json::from_str(&d).ok())
            .collect())
    }

    /// The kinds of task with experience, and how many attempts each.
    pub fn experience_kinds(&self) -> Result<Vec<(String, usize)>, String> {
        let mut st = self
            .conn
            .prepare("SELECT harness, COUNT(*) FROM experience GROUP BY harness ORDER BY harness")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// The experience of a kind of task as it stood when a ladder started (its own rows and
    /// later ones left out): what replaying its decisions needs.
    pub fn experience_before(
        &self,
        harness: &str,
        ladder: &str,
    ) -> Result<Vec<crate::conductor::Exp>, String> {
        let first: Option<i64> = self
            .conn
            .query_row(
                "SELECT MIN(id) FROM experience WHERE ladder = ?1",
                params![ladder],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let Some(first) = first else {
            return Err(format!("no ladder {ladder} in this project's record"));
        };
        let mut st = self
            .conn
            .prepare("SELECT data FROM (SELECT id, data FROM experience WHERE harness = ?1 AND id < ?2 ORDER BY id DESC LIMIT 3000) ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![harness, first], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|d| serde_json::from_str(&d).ok())
            .collect())
    }

    /// What a person actually did on a task a ladder drafted in shadow: every attempt whose
    /// result is comparable is labeled by whether it matches.
    pub fn label_by_truth(&self, ladder: &str, truth: &str) -> Result<usize, String> {
        let mut st = self
            .conn
            .prepare("SELECT id, data FROM experience WHERE ladder = ?1")
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, String)> = st
            .query_map(params![ladder], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();
        let mut n = 0;
        for (id, d) in rows {
            let Ok(mut e) = serde_json::from_str::<crate::conductor::Exp>(&d) else {
                continue;
            };
            let Some(a) = &e.answer else { continue };
            e.label = Some(a == truth);
            e.label_source = Some("what the person did".into());
            let data = serde_json::to_string(&e).map_err(|e| e.to_string())?;
            n += self
                .conn
                .execute(
                    "UPDATE experience SET data = ?1 WHERE id = ?2",
                    params![data, id],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(n)
    }

    /// A person's verdict on a ladder's outcome: labels the attempt whose result it was.
    pub fn rate_ladder(&self, ladder: &str, right: bool) -> Result<usize, String> {
        let mut st = self
            .conn
            .prepare("SELECT id, data FROM experience WHERE ladder = ?1")
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, String)> = st
            .query_map(params![ladder], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();
        let mut n = 0;
        for (id, d) in rows {
            let Ok(mut e) = serde_json::from_str::<crate::conductor::Exp>(&d) else {
                continue;
            };
            if !e.outcome {
                continue;
            }
            e.label = Some(right);
            e.label_source = Some("a person".into());
            let data = serde_json::to_string(&e).map_err(|e| e.to_string())?;
            n += self
                .conn
                .execute(
                    "UPDATE experience SET data = ?1 WHERE id = ?2",
                    params![data, id],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(n)
    }

    /// The owner of a claim, if the resource is held by anyone.
    pub fn holder(&self, resource: &str, now: i64) -> Result<Option<Claim>, String> {
        self.conn
            .query_row(
                "SELECT resource, owner, label, note, created_ms, expires_ms FROM claims WHERE resource = ?1 AND expires_ms > ?2 ORDER BY created_ms LIMIT 1",
                params![resource, now],
                |r| {
                    Ok(Claim {
                        resource: r.get(0)?,
                        owner: r.get(1)?,
                        label: r.get(2)?,
                        note: r.get(3)?,
                        created_ms: r.get(4)?,
                        expires_ms: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    /// What an agent should know about the others when it starts: their claims and recent posts.
    /// None when nobody else is around.
    pub fn summary(&self, me: &str, now: i64) -> Result<Option<String>, String> {
        let claims: Vec<Claim> = self
            .live_claims(now)?
            .into_iter()
            .filter(|c| c.owner != me)
            .collect();
        let posts: Vec<Post> = self
            .posts(now - 24 * 3_600_000, 8)?
            .into_iter()
            .filter(|p| p.owner != me)
            .collect();
        if claims.is_empty() && posts.is_empty() {
            return Ok(None);
        }
        let mut out = String::new();
        if !claims.is_empty() {
            out.push_str(
                "Held by other agents right now (do not change these; pick other work or ask):\n",
            );
            for c in &claims {
                out.push_str(&format!(
                    "- {} — {} for {} more min{}\n",
                    c.resource,
                    c.label,
                    minutes_left(c.expires_ms, now),
                    c.note
                        .as_deref()
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default()
                ));
            }
        }
        if !posts.is_empty() {
            out.push_str("Recent posts by other agents (their claims, not verified facts):\n");
            for p in posts.iter().rev() {
                out.push_str(&format!(
                    "- [{}] {}: {}\n",
                    p.kind,
                    p.label,
                    p.text.replace('\n', " ")
                ));
            }
        }
        Ok(Some(out.trim_end().to_string()))
    }

    /// The text a refused edit shows.
    /// What an agent is told when another agent is working on a file it is about to change, when
    /// claims inform instead of block: re-read and keep both changes, rather than stop.
    pub fn heads_up(c: &Claim, path: &str, now: i64) -> String {
        format!(
            "Heads up: {path} is also being changed by another agent ({}, for about {} more min{}). Read it again right before you edit, keep their change as well as yours, and post with `board_post` if you need to agree on something.",
            c.label,
            minutes_left(c.expires_ms, now),
            c.note.as_deref().map(|n| format!(": {n}")).unwrap_or_default(),
        )
    }

    pub fn refusal(c: &Claim, path: &str, now: i64) -> String {
        format!(
            "{path} is being changed by another agent ({}, holding {} for {} more min{}). Work on something else, or coordinate with `board_post`; a person can free it with `harnesskit board release {}`.",
            c.label,
            c.resource,
            minutes_left(c.expires_ms, now),
            c.note.as_deref().map(|n| format!(": {n}")).unwrap_or_default(),
            c.resource
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Who is asking

/// The identity of the agent session this process serves.
///
/// An agent's MCP server and its hook commands are different processes, but both descend from
/// the agent's own process. The owner is that process: the nearest ancestor whose name is a
/// known agent (claude, codex, cursor, …), else the nearest ancestor that is not a shell or a
/// package-runner wrapper. Falls back to `<host>:<session>` when given one and no process
/// table is readable.
pub fn agent_owner(host: &str, session: Option<&str>) -> String {
    agent_identity(host, session).0
}

/// The owner (see [`agent_owner`]) and a label to show other agents: the agent's process name
/// when one was found, else `host`.
pub fn agent_identity(host: &str, session: Option<&str>) -> (String, String) {
    if let Ok(o) = std::env::var("HK_AGENT_OWNER") {
        if !o.trim().is_empty() {
            let label = std::env::var("HK_AGENT_LABEL").unwrap_or_else(|_| host.to_string());
            return (o, label);
        }
    }
    match agent_pid() {
        Some((pid, name)) => {
            let label = name.unwrap_or_else(|| host.to_string());
            (format!("{label}@{pid}"), label)
        }
        None => (
            format!("{host}:{}", session.unwrap_or("default")),
            host.to_string(),
        ),
    }
}

const AGENT_NAMES: &[&str] = &[
    "claude",
    "codex",
    "cursor",
    "cursor-agent",
    "copilot",
    "agy",
    "antigravity",
    "devin",
    "windsurf",
    "gemini",
    "grok",
    "opencode",
    "aider",
    "goose",
    "amp",
];
const WRAPPERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "env",
    "node",
    "npm",
    "npx",
    "pnpm",
    "bun",
    "bunx",
    "uv",
    "uvx",
    "python",
    "python3",
    "harnesskit",
    "hk-harness",
    "timeout",
    "nice",
    "nohup",
    "sudo",
    "login",
];

/// The agent's process id, and its name when it is a known agent.
fn agent_pid() -> Option<(u32, Option<String>)> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,comm="])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut table: BTreeMap<u32, (u32, String)> = BTreeMap::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (it.next(), it.next()) else {
            continue;
        };
        let comm: String = it.collect::<Vec<_>>().join(" ");
        if let (Ok(pid), Ok(ppid)) = (pid.parse(), ppid.parse()) {
            let name = Path::new(&comm)
                .file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            table.insert(pid, (ppid, name.trim_start_matches('-').to_string()));
        }
    }
    let mut pid = std::process::id();
    let mut first_other: Option<u32> = None;
    for _ in 0..16 {
        let (ppid, _) = table.get(&pid)?.clone();
        if ppid <= 1 {
            break;
        }
        let name = table.get(&ppid).map(|(_, n)| n.clone()).unwrap_or_default();
        if let Some(a) = AGENT_NAMES.iter().find(|a| {
            name == **a || name.starts_with(&format!("{a}-")) || name.starts_with(&format!("{a}."))
        }) {
            return Some((ppid, Some(a.to_string())));
        }
        if first_other.is_none()
            && !WRAPPERS
                .iter()
                .any(|w| name == *w || name.starts_with("python3."))
        {
            first_other = Some(ppid);
        }
        pid = ppid;
    }
    first_other.map(|p| (p, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_lease_and_block_overlaps_by_other_owners() {
        let dir = tempfile::tempdir().unwrap();
        let b = Board::open(dir.path()).unwrap();
        let t = 1_000_000;
        assert_eq!(
            b.claim(
                "file:src/billing/**",
                "a",
                "Claude Code",
                Some("refunds"),
                60_000,
                t
            )
            .unwrap(),
            Claimed::Held(t + 60_000)
        );
        // Another owner cannot take a file inside the glob…
        match b
            .claim(
                "file:src/billing/refunds.py",
                "b",
                "Codex",
                None,
                60_000,
                t + 1,
            )
            .unwrap()
        {
            Claimed::Taken(c) => assert_eq!(c[0].owner, "a"),
            other => panic!("{other:?}"),
        }
        // …nor the folder that contains it.
        assert!(matches!(
            b.claim("file:src", "b", "Codex", None, 60_000, t + 1)
                .unwrap(),
            Claimed::Taken(_)
        ));
        // But can take something else, and the holder can renew.
        assert!(matches!(
            b.claim("file:src/shop/cart.py", "b", "Codex", None, 60_000, t + 1)
                .unwrap(),
            Claimed::Held(_)
        ));
        assert_eq!(
            b.claim(
                "file:src/billing/**",
                "a",
                "Claude Code",
                None,
                60_000,
                t + 10
            )
            .unwrap(),
            Claimed::Held(t + 60_010)
        );
        // After the lease the file is free.
        assert!(matches!(
            b.claim(
                "file:src/billing/refunds.py",
                "b",
                "Codex",
                None,
                60_000,
                t + 70_000
            )
            .unwrap(),
            Claimed::Held(_)
        ));
        assert_eq!(b.release("b", None).unwrap(), 2);
        let s = b.summary("b", t + 20).unwrap().unwrap();
        assert!(
            s.contains("file:src/billing/**") && s.contains("Claude Code") && s.contains("refunds"),
            "{s}"
        );
        assert!(b.summary("a", t + 20).unwrap().is_none());
    }

    #[test]
    fn posts_and_skill_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let b = Board::open(dir.path()).unwrap();
        b.post(
            "a",
            "Claude Code",
            "finding",
            "Refund totals are in cents.",
            Some("file:billing.py"),
            10,
        )
        .unwrap();
        assert!(b.post("a", "x", "gossip", "x", None, 10).is_err());
        assert_eq!(
            b.posts(0, 10).unwrap()[0].text,
            "Refund totals are in cents."
        );
        assert!(b
            .summary("b", 20)
            .unwrap()
            .unwrap()
            .contains("[finding] Claude Code: Refund totals are in cents."));
        b.record_skills(
            "r1",
            "solve",
            &["tdd".into(), "refunds".into()],
            Some("verified"),
            1,
        )
        .unwrap();
        b.record_skills("r2", "solve", &["refunds".into()], Some("rejected"), 2)
            .unwrap();
        let s = b.skill_stats().unwrap();
        assert_eq!(s["refunds"].runs, 2);
        assert_eq!(s["tdd"].verified, 1);
        assert!(s["tdd"].prior() > s["refunds"].prior());
    }

    #[test]
    fn covers_globs_folders_and_tasks() {
        assert!(covers("file:src/**/*.py", "file:src/a/b.py"));
        assert!(!covers("file:src/**/*.py", "file:docs/a.md"));
        assert!(covers("file:src", "file:src/x.py"));
        assert!(!covers("file:src", "file:srcx/y.py"));
        assert!(covers("task:refunds", "task:refunds"));
        assert!(!covers("task:refunds", "file:refunds"));
    }
}
