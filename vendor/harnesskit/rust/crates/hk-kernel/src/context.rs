//! The context engine: what the model sees on each step.
//!
//! The loop keeps the full history. On every step the engine renders a view of it that fits
//! the model's window, by three means in order of cost:
//!
//! 1. **Supersession.** A read of a resource that a later call read again or changed is
//!    obsolete: it becomes a one-line stub. This removes the stale file views that make weak
//!    models edit against old text.
//! 2. **Pressure clearing.** Above the high-water mark, the oldest large results that can be
//!    fetched again are stubbed until the view is below the low-water mark.
//! 3. **Compaction.** If that is not enough, the oldest turns are replaced by a digest built
//!    by code from the trace (what was read, changed and run, and what failed), not by asking
//!    the model to summarise itself.
//!
//! Changes happen in batches (every `maintain_every` turns, or when pressure forces one), so
//! between batches the sent prefix is byte-identical and provider prompt caches keep hitting.
//! Everything removed stays readable through `artifact_read`.

use crate::message::{message_chars, parts_text, Message, Part, Role};
use crate::tool::{ToolDef, ToolOutput, Touch};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct ContextOptions {
    /// Assistant turns whose results are never touched.
    pub keep_recent_turns: usize,
    /// Turns between maintenance passes when there is no pressure.
    pub maintain_every: usize,
    /// Share of the prompt budget above which results are cleared.
    pub high_water: f64,
    /// Share of the prompt budget clearing and compaction aim for.
    pub low_water: f64,
    /// Results shorter than this are never stubbed for pressure.
    pub min_stub_chars: usize,
    /// Stub reads made obsolete by a later read or write of the same resource.
    pub supersede: bool,
}

impl Default for ContextOptions {
    fn default() -> Self {
        ContextOptions {
            keep_recent_turns: 6,
            maintain_every: 8,
            high_water: 0.75,
            low_water: 0.5,
            min_stub_chars: 600,
            supersede: true,
        }
    }
}

/// What the engine knows about one tool result.
#[derive(Debug, Clone)]
pub struct ResultMeta {
    pub call_id: String,
    pub tool: String,
    /// One-line rendering of the call's arguments.
    pub args: String,
    /// The assistant turn (1-based) that made the call.
    pub turn: usize,
    pub chars: usize,
    pub read_only: bool,
    pub keep: bool,
    pub touch: Option<Touch>,
    pub is_error: bool,
    pub has_image: bool,
    /// First line of the result, for digests.
    pub head: String,
    pub artifact: Option<String>,
}

/// Full texts of results that left the context: offloaded because they were long, or stubbed.
#[derive(Debug, Default)]
pub struct ArtifactStore {
    items: Vec<(String, String, String)>, // handle, label, text
}

impl ArtifactStore {
    pub fn put(&mut self, label: &str, text: &str) -> String {
        let handle = format!("a{}", self.items.len() + 1);
        self.items
            .push((handle.clone(), label.to_string(), text.to_string()));
        handle
    }
    pub fn get(&self, handle: &str) -> Option<&str> {
        self.items
            .iter()
            .find(|(h, _, _)| h == handle)
            .map(|(_, _, t)| t.as_str())
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Lines of every artifact that contain all the query's words (case-insensitive), best first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<String> {
        let words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(usize, String)> = Vec::new();
        for (handle, label, text) in &self.items {
            for (i, line) in text.lines().enumerate() {
                let low = line.to_lowercase();
                let n = words.iter().filter(|w| low.contains(w.as_str())).count();
                if n > 0 {
                    hits.push((
                        n,
                        format!(
                            "{handle} ({label}) line {}: {}",
                            i + 1,
                            clip(line.trim(), 200)
                        ),
                    ));
                }
            }
        }
        hits.sort_by_key(|a| std::cmp::Reverse(a.0));
        hits.into_iter().take(limit).map(|(_, l)| l).collect()
    }
}

pub const ARTIFACT_TOOL: &str = "artifact_read";

pub fn artifact_tool_def() -> ToolDef {
    ToolDef::new(
        ARTIFACT_TOOL,
        "Read a tool result that was shortened or removed from the conversation. Give its `handle` (shown where it was removed) and optionally `line` to start from, or `search` to find lines in every stored result.",
        json!({"type":"object","properties":{"handle":{"type":"string"},"line":{"type":"integer","minimum":1},"search":{"type":"string"}},"additionalProperties":false}),
    )
    .read_only()
}

pub fn artifact_tool_call(store: &ArtifactStore, input: &Value, window_chars: usize) -> ToolOutput {
    if let Some(q) = input
        .get("search")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty())
    {
        let hits = store.search(q, 30);
        return if hits.is_empty() {
            ToolOutput::ok(format!("No stored result mentions \"{q}\"."))
        } else {
            ToolOutput::ok(hits.join("\n"))
        };
    }
    let Some(handle) = input.get("handle").and_then(Value::as_str) else {
        return ToolOutput::err("Give a `handle` (for example \"a3\") or a `search` string.");
    };
    let Some(text) = store.get(handle) else {
        return ToolOutput::err(format!(
            "No stored result has the handle {handle}. Handles look like a1, a2, …"
        ));
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = input
        .get("line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let mut out = String::new();
    let mut i = start - 1;
    while i < lines.len() && out.len() + lines[i].len() < window_chars {
        out.push_str(lines[i]);
        out.push('\n');
        i += 1;
    }
    if i < lines.len() {
        out.push_str(&format!(
            "[lines {start}-{i} of {}; continue with line {}]",
            lines.len(),
            i + 1
        ));
    } else {
        out.push_str(&format!("[end of {handle}, {} lines]", lines.len()));
    }
    ToolOutput::ok(out)
}

pub struct ContextEngine {
    pub opts: ContextOptions,
    /// Prompt tokens available (the model's window less output and margin).
    budget_tokens: usize,
    chars_per_token: f64,
    /// Characters of the system prompt and tool schemas, sent with every request.
    fixed_chars: usize,
    max_result_chars: usize,
    meta: Vec<ResultMeta>,
    stubs: BTreeMap<String, String>,
    /// History messages `1..=compacted` are replaced by `digest`.
    compacted: usize,
    digest: String,
    last_maintenance_turn: usize,
    pub artifacts: ArtifactStore,
    /// What the last maintenance pass did, for the journal.
    pub notes: Vec<String>,
}

impl ContextEngine {
    pub fn new(
        opts: ContextOptions,
        budget_tokens: usize,
        chars_per_token: f64,
        max_result_chars: usize,
    ) -> ContextEngine {
        ContextEngine {
            opts,
            budget_tokens,
            chars_per_token,
            fixed_chars: 0,
            max_result_chars,
            meta: Vec::new(),
            stubs: BTreeMap::new(),
            compacted: 0,
            digest: String::new(),
            last_maintenance_turn: 0,
            artifacts: ArtifactStore::default(),
            notes: Vec::new(),
        }
    }

    pub fn set_fixed_chars(&mut self, chars: usize) {
        self.fixed_chars = chars;
    }

    pub fn budget_tokens(&self) -> usize {
        self.budget_tokens
    }

    pub fn chars_per_token(&self) -> f64 {
        self.chars_per_token
    }

    /// Learn the model's real characters-per-token from a step's reported usage.
    pub fn calibrate(&mut self, sent_chars: usize, prompt_tokens: u64) {
        if prompt_tokens < 200 || sent_chars < 800 {
            return;
        }
        let observed = (sent_chars as f64 / prompt_tokens as f64).clamp(1.5, 6.0);
        self.chars_per_token = 0.5 * self.chars_per_token + 0.5 * observed;
    }

    pub fn tokens_of_chars(&self, chars: usize) -> usize {
        (chars as f64 / self.chars_per_token).ceil() as usize
    }

    /// Shorten a long tool result before it enters the history: head and tail stay inline, the
    /// whole text goes to an artifact.
    pub fn admit(
        &mut self,
        tool: &str,
        args: &str,
        out: ToolOutput,
    ) -> (ToolOutput, Option<String>) {
        let text = out.text();
        if text.chars().count() <= self.max_result_chars
            || out.content.iter().any(|p| matches!(p, Part::Image { .. }))
        {
            return (out, None);
        }
        let handle = self
            .artifacts
            .put(&format!("{tool} {}", clip(args, 60)), &text);
        let chars: Vec<char> = text.chars().collect();
        let head_n = self.max_result_chars * 6 / 10;
        let tail_n = self.max_result_chars * 3 / 10;
        let head: String = chars[..head_n].iter().collect();
        let tail: String = chars[chars.len() - tail_n..].iter().collect();
        let lines = text.lines().count();
        let shown = format!(
            "{head}\n[… {} characters omitted; the full result ({lines} lines) is stored as {handle}: {ARTIFACT_TOOL}({{\"handle\":\"{handle}\"}}) reads it, {ARTIFACT_TOOL}({{\"search\":\"…\"}}) finds lines in it …]\n{tail}",
            chars.len() - head_n - tail_n
        );
        (
            ToolOutput {
                content: vec![Part::text(shown)],
                is_error: out.is_error,
            },
            Some(handle),
        )
    }

    pub fn record(&mut self, meta: ResultMeta) {
        self.meta.push(meta);
    }

    fn view_chars(&self, history: &[Message]) -> usize {
        self.render(history)
            .iter()
            .map(message_chars)
            .sum::<usize>()
            + self.fixed_chars
    }

    pub fn estimate_tokens(&self, history: &[Message]) -> usize {
        self.tokens_of_chars(self.view_chars(history))
    }

    /// The view to send on this step. Runs a maintenance pass first when one is due.
    pub fn compile(&mut self, history: &[Message]) -> Vec<Message> {
        self.notes.clear();
        let turn = history.iter().filter(|m| m.role == Role::Assistant).count();
        let over =
            self.estimate_tokens(history) as f64 > self.opts.high_water * self.budget_tokens as f64;
        if over || turn.saturating_sub(self.last_maintenance_turn) >= self.opts.maintain_every {
            self.maintain(history, turn);
            self.last_maintenance_turn = turn;
        }
        self.render(history)
    }

    /// Shrink the view as far as it goes (after the provider reported an overflow).
    pub fn force_shrink(&mut self, history: &[Message]) {
        let turn = history.iter().filter(|m| m.role == Role::Assistant).count();
        let saved = (
            self.opts.high_water,
            self.opts.low_water,
            self.opts.keep_recent_turns,
        );
        self.opts.high_water = 0.0;
        self.opts.low_water = (saved.1 * 0.6).max(0.2);
        self.opts.keep_recent_turns = saved.2.min(2);
        self.budget_tokens = (self.budget_tokens as f64 * 0.8) as usize;
        self.maintain(history, turn);
        (
            self.opts.high_water,
            self.opts.low_water,
            self.opts.keep_recent_turns,
        ) = saved;
        self.last_maintenance_turn = turn;
    }

    fn maintain(&mut self, history: &[Message], turn: usize) {
        let protected_from = turn.saturating_sub(self.opts.keep_recent_turns); // results of turns > this are untouched
        let mut superseded = 0;
        if self.opts.supersede {
            let metas = self.meta.clone();
            for (i, m) in metas.iter().enumerate() {
                if m.turn > protected_from || self.stubs.contains_key(&m.call_id) || m.is_error {
                    continue;
                }
                let (key, partial) = match &m.touch {
                    Some(Touch::Read(k)) => (k, false),
                    Some(Touch::ReadPart { key, .. }) => (key, true),
                    _ => continue,
                };
                let later = metas[i + 1..].iter().filter(|l| !l.is_error).find_map(|l| match &l.touch {
                    Some(Touch::Write(k)) if k == key => Some("changed"),
                    Some(Touch::Read(k)) if k == key => Some("read again"),
                    Some(Touch::ReadPart { key: k, part }) if k == key && partial && matches!(&m.touch, Some(Touch::ReadPart { part: p, .. }) if p == part) => Some("read again"),
                    _ => None,
                });
                if let Some(why) = later {
                    self.stub(
                        m,
                        &format!("{key} was {why} later, so this copy is out of date"),
                    );
                    superseded += 1;
                }
            }
        }
        // Images are expensive and rarely needed twice.
        let old_images: Vec<ResultMeta> = self
            .meta
            .iter()
            .filter(|m| {
                m.has_image && m.turn <= protected_from && !self.stubs.contains_key(&m.call_id)
            })
            .cloned()
            .collect();
        for m in &old_images {
            self.stub(m, "an older image");
        }
        if superseded > 0 {
            self.notes
                .push(format!("superseded: {superseded} obsolete read(s) stubbed"));
        }

        let high = (self.opts.high_water * self.budget_tokens as f64) as usize;
        let low = (self.opts.low_water * self.budget_tokens as f64) as usize;
        if self.estimate_tokens(history) > high {
            let mut cleared = 0;
            let candidates: Vec<ResultMeta> = self
                .meta
                .iter()
                .filter(|m| {
                    m.turn <= protected_from
                        && !m.keep
                        && m.chars >= self.opts.min_stub_chars
                        && !self.stubs.contains_key(&m.call_id)
                })
                .cloned()
                .collect();
            // Results that can be fetched again go first, then the rest; oldest first within each.
            let (again, rest): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|m| m.read_only);
            for m in again.iter().chain(rest.iter()) {
                if self.estimate_tokens(history) <= low {
                    break;
                }
                self.stub(m, "older result removed to make room");
                cleared += 1;
            }
            if cleared > 0 {
                self.notes.push(format!(
                    "cleared: {cleared} older result(s) stubbed under context pressure"
                ));
            }
        }
        if self.estimate_tokens(history) > high {
            self.compact(history, low);
        }
    }

    fn stub(&mut self, m: &ResultMeta, why: &str) {
        let back = match (&m.artifact, m.read_only) {
            (Some(h), _) => format!(" Stored as {h} ({ARTIFACT_TOOL})."),
            (None, true) => " Call the tool again if you need it.".to_string(),
            (None, false) => String::new(),
        };
        let text = format!(
            "[{} result removed ({} chars): {why}.{back}]",
            m.tool, m.chars
        );
        self.stubs.insert(m.call_id.clone(), text);
    }

    /// Replace the oldest turns by a digest until the view is at or below `target` tokens.
    fn compact(&mut self, history: &[Message], target: usize) {
        // Turn boundaries: indices of assistant messages after the first message.
        let starts: Vec<usize> = history
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, m)| m.role == Role::Assistant)
            .map(|(i, _)| i)
            .collect();
        if starts.len() <= self.opts.keep_recent_turns {
            return;
        }
        let last_cut = starts.len() - self.opts.keep_recent_turns; // may cut before starts[last_cut]
        let before = self.compacted;
        #[allow(clippy::needless_range_loop)]
        for cut in 1..=last_cut {
            let upto = starts[cut] - 1; // drop history[1..=upto]
            if upto <= self.compacted {
                continue;
            }
            self.compacted = upto;
            self.digest = self.build_digest(history, upto);
            if self.estimate_tokens(history) <= target {
                break;
            }
        }
        if self.compacted > before {
            self.notes.push(format!(
                "compacted: {} earlier message(s) replaced by a digest",
                self.compacted
            ));
        }
    }

    /// A digest of `history[1..=upto]`, built from the trace.
    fn build_digest(&self, history: &[Message], upto: usize) -> String {
        let dropped_turns = history[1..=upto]
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        let metas: Vec<&ResultMeta> = self
            .meta
            .iter()
            .filter(|m| m.turn <= dropped_turns)
            .collect();
        let mut read: Vec<String> = Vec::new();
        let mut written: BTreeMap<String, usize> = BTreeMap::new();
        for m in &metas {
            match &m.touch {
                Some(Touch::Read(k)) | Some(Touch::ReadPart { key: k, .. }) if !m.is_error => {
                    if !read.contains(k) {
                        read.push(k.clone());
                    }
                }
                Some(Touch::Write(k)) if !m.is_error => *written.entry(k.clone()).or_default() += 1,
                _ => {}
            }
        }
        let mut out = format!("[The harness removed {dropped_turns} earlier step(s) of this conversation to fit the context. What happened in them:]\n");
        if !written.is_empty() {
            out.push_str(&format!(
                "Changed: {}\n",
                written
                    .iter()
                    .map(|(k, n)| if *n > 1 {
                        format!("{k} ({n} edits)")
                    } else {
                        k.clone()
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let only_read: Vec<&String> = read.iter().filter(|k| !written.contains_key(*k)).collect();
        if !only_read.is_empty() {
            let shown: Vec<String> = only_read.iter().take(40).map(|s| s.to_string()).collect();
            out.push_str(&format!(
                "Read: {}{}\n",
                shown.join(", "),
                if only_read.len() > 40 {
                    format!(" and {} more", only_read.len() - 40)
                } else {
                    String::new()
                }
            ));
        }
        let other: Vec<&&ResultMeta> = metas.iter().filter(|m| m.touch.is_none()).collect();
        if !other.is_empty() {
            out.push_str("Other calls (most recent last):\n");
            for m in other.iter().rev().take(14).rev() {
                out.push_str(&format!(
                    "- {}({}) → {}{}\n",
                    m.tool,
                    clip(&m.args, 120),
                    if m.is_error { "error: " } else { "" },
                    clip(&m.head, 160)
                ));
            }
        }
        let errors: Vec<&&ResultMeta> = metas
            .iter()
            .filter(|m| m.is_error && m.touch.is_some())
            .collect();
        if !errors.is_empty() {
            out.push_str("Failed calls:\n");
            for m in errors.iter().rev().take(6).rev() {
                out.push_str(&format!(
                    "- {}({}) → {}\n",
                    m.tool,
                    clip(&m.args, 100),
                    clip(&m.head, 160)
                ));
            }
        }
        let said: Vec<String> = history[1..=upto]
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.text())
            .filter(|t| !t.trim().is_empty())
            .map(|t| clip(t.trim(), 280))
            .collect();
        if !said.is_empty() {
            out.push_str("Your own notes from those steps (most recent last):\n");
            for s in said.iter().rev().take(8).rev() {
                out.push_str(&format!("- {}\n", s.replace('\n', " ")));
            }
        }
        if !self.artifacts.is_empty() {
            out.push_str(&format!(
                "Removed results stay searchable: {ARTIFACT_TOOL}({{\"search\":\"…\"}}).\n"
            ));
        }
        out
    }

    fn render(&self, history: &[Message]) -> Vec<Message> {
        let mut out = Vec::with_capacity(history.len());
        for (i, m) in history.iter().enumerate() {
            if i == 0 {
                let mut first = m.clone();
                if self.compacted > 0 {
                    first.parts.push(Part::text(format!("\n\n{}", self.digest)));
                }
                out.push(first);
                continue;
            }
            if i <= self.compacted {
                continue;
            }
            if m.role != Role::Tool || self.stubs.is_empty() {
                out.push(m.clone());
                continue;
            }
            let parts = m
                .parts
                .iter()
                .map(|p| match p {
                    Part::ToolResult {
                        call_id, is_error, ..
                    } => match self.stubs.get(call_id) {
                        Some(stub) => Part::ToolResult {
                            call_id: call_id.clone(),
                            content: vec![Part::text(stub.clone())],
                            is_error: *is_error,
                        },
                        None => p.clone(),
                    },
                    other => other.clone(),
                })
                .collect();
            out.push(Message {
                role: m.role,
                parts,
            });
        }
        out
    }

    /// The last `n` tool calls as one line each, for digests handed to an advisor.
    pub fn trace_lines(&self, n: usize) -> Vec<String> {
        let skip = self.meta.len().saturating_sub(n);
        self.meta[skip..]
            .iter()
            .map(|m| {
                format!(
                    "{}({}) → {}{}",
                    m.tool,
                    clip(&m.args, 100),
                    if m.is_error { "error: " } else { "" },
                    clip(&m.head, 140)
                )
            })
            .collect()
    }

    pub fn stubbed(&self) -> usize {
        self.stubs.len()
    }
    pub fn compacted_messages(&self) -> usize {
        self.compacted
    }
}

pub fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// The first non-empty line of a tool result.
pub fn head_line(out: &ToolOutput) -> String {
    parts_text(&out.content)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| clip(l, 200))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn turn(
        history: &mut Vec<Message>,
        eng: &mut ContextEngine,
        n: usize,
        tool: &str,
        args: &str,
        body: &str,
        touch: Option<Touch>,
        read_only: bool,
    ) {
        let id = format!("c{n}");
        history.push(Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall {
                id: id.clone(),
                name: tool.into(),
                input: json!({"a": args}),
                raw: None,
            }],
        });
        history.push(Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                call_id: id.clone(),
                content: vec![Part::text(body)],
                is_error: false,
            }],
        });
        let turn_no = history.iter().filter(|m| m.role == Role::Assistant).count();
        eng.record(ResultMeta {
            call_id: id,
            tool: tool.into(),
            args: args.into(),
            turn: turn_no,
            chars: body.len(),
            read_only,
            keep: false,
            touch,
            is_error: false,
            has_image: false,
            head: clip(body, 80),
            artifact: None,
        });
    }

    #[test]
    fn supersedes_stale_reads_in_batches() {
        let mut eng = ContextEngine::new(
            ContextOptions {
                keep_recent_turns: 2,
                maintain_every: 4,
                ..Default::default()
            },
            100_000,
            4.0,
            8000,
        );
        let mut h = vec![Message::user("task")];
        turn(
            &mut h,
            &mut eng,
            1,
            "view",
            "a.py",
            &"old contents ".repeat(100),
            Some(Touch::Read("a.py".into())),
            true,
        );
        turn(
            &mut h,
            &mut eng,
            2,
            "edit",
            "a.py",
            "Edited a.py",
            Some(Touch::Write("a.py".into())),
            false,
        );
        turn(
            &mut h,
            &mut eng,
            3,
            "view",
            "a.py",
            &"new contents ".repeat(100),
            Some(Touch::Read("a.py".into())),
            true,
        );
        let v3 = eng.compile(&h);
        assert_eq!(eng.stubbed(), 0, "no maintenance before the batch is due");
        turn(
            &mut h, &mut eng, 4, "run", "pytest", "1 passed", None, false,
        );
        let v4 = eng.compile(&h);
        assert_eq!(eng.stubbed(), 1);
        assert!(parts_text(&v4[2].parts).contains("a.py was changed later"));
        // The latest view of the file is kept.
        assert!(parts_text(&v4[6].parts).contains("new contents"));
        // Between batches the prefix is stable.
        turn(
            &mut h, &mut eng, 5, "run", "pytest", "1 passed", None, false,
        );
        let v5 = eng.compile(&h);
        assert_eq!(&v5[..v4.len()], &v4[..]);
        assert_eq!(v3.len(), 7);
    }

    #[test]
    fn clears_then_compacts_under_pressure() {
        let mut eng = ContextEngine::new(
            ContextOptions {
                keep_recent_turns: 2,
                maintain_every: 100,
                ..Default::default()
            },
            3_000,
            4.0,
            8000,
        );
        let mut h = vec![Message::user("the task")];
        for n in 1..=8 {
            turn(
                &mut h,
                &mut eng,
                n,
                "search",
                &format!("q{n}"),
                &format!("result {n} ").repeat(300),
                None,
                true,
            );
        }
        let view = eng.compile(&h);
        assert!(eng.stubbed() >= 4, "older results are stubbed");
        assert!(eng.estimate_tokens(&h) <= 3_000);
        // The two most recent turns are untouched.
        assert!(parts_text(&view.last().unwrap().parts).contains("result 8"));
        // Results that could not be stubbed force compaction.
        let mut eng = ContextEngine::new(
            ContextOptions {
                keep_recent_turns: 2,
                maintain_every: 100,
                min_stub_chars: 1_000_000,
                ..Default::default()
            },
            3_000,
            4.0,
            8000,
        );
        let mut h = vec![Message::user("the task")];
        for n in 1..=8 {
            turn(
                &mut h,
                &mut eng,
                n,
                "run",
                &format!("cmd{n}"),
                &format!("out {n} ").repeat(300),
                None,
                false,
            );
        }
        let view = eng.compile(&h);
        assert!(eng.compacted_messages() > 0);
        let first = parts_text(&view[0].parts);
        assert!(first.starts_with("the task"));
        assert!(
            first.contains("removed") && first.contains("run(cmd1)"),
            "{first}"
        );
        // Calls and results stay paired.
        assert_eq!(view[1].role, Role::Assistant);
        assert_eq!(view.len() % 2, 1);
    }

    #[test]
    fn long_results_are_offloaded_and_readable() {
        let mut eng = ContextEngine::new(ContextOptions::default(), 100_000, 4.0, 1000);
        let body: String = (1..=400).map(|i| format!("line {i}\n")).collect();
        let (out, handle) = eng.admit("shell", "make test", ToolOutput::ok(body));
        let handle = handle.unwrap();
        let text = out.text();
        assert!(
            text.len() < 1500
                && text.contains("line 1\n")
                && text.contains("line 400")
                && text.contains(&handle)
        );
        let read = artifact_tool_call(&eng.artifacts, &json!({"handle": handle, "line": 200}), 200);
        assert!(read.text().starts_with("line 200\n"));
        let found = artifact_tool_call(&eng.artifacts, &json!({"search": "line 377"}), 200);
        assert!(found.text().contains("line 377"));
    }

    #[test]
    fn calibration_moves_toward_observed() {
        let mut eng = ContextEngine::new(ContextOptions::default(), 10_000, 4.0, 1000);
        eng.calibrate(30_000, 10_000);
        assert!((eng.chars_per_token() - 3.5).abs() < 1e-9);
    }
}
