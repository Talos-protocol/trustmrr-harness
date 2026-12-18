//! Skills: know-how written as `SKILL.md` files, chosen by the engine for each task.
//!
//! A skill is a folder with a `SKILL.md` (YAML front matter with `name` and `description`, then
//! Markdown) and optional `references/`. The format is the Agent Skills layout Claude Code and
//! Codex read, so the same folder serves every agent. HarnessKit adds:
//!
//! - **selection by code**: for each task the engine ranks skills by how well their name and
//!   description match it (BM25), weighted by how runs that saw them ended, and puts the best
//!   few in context. The others stay listed and readable with `skill_read`. Models are bad at
//!   deciding to open a skill; code is not;
//! - **measurement**: every run records which skills it saw and how it ended
//!   ([`crate::board::Board::record_skills`]); a skill that keeps going with bad outcomes ranks
//!   lower and is flagged by `harnesskit skills report`;
//! - **lint**: names, descriptions, size, references and overlaps are checked;
//! - **compilation** into each agent's own skills folder (`.claude/skills`, `.agents/skills`).
//!
//! Optional front matter: `metadata.harnesskit.harness` (a preset name or a list; default: any).

use crate::board::SkillStats;
use hk_kernel::harness::ContextProvider;
use hk_kernel::tool::{ToolDef, ToolOutput, ToolSet};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const READ_TOOL: &str = "skill_read";

#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    #[serde(skip)]
    pub body: String,
    pub path: PathBuf,
    /// Harnesses it is for (empty: every harness).
    pub harness: Vec<String>,
    pub references: Vec<String>,
    #[serde(skip)]
    pub front: Value,
}

impl Skill {
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }
    pub fn applies_to(&self, harness: &str) -> bool {
        self.harness.is_empty()
            || self
                .harness
                .iter()
                .any(|h| h == harness || h == "shared" || h == "*" || h == "any")
    }
    /// The first sentence of the description.
    pub fn summary(&self) -> String {
        let d = self.description.replace('\n', " ");
        match d.find(". ") {
            Some(i) if i < 200 => d[..=i].to_string(),
            _ => d.chars().take(200).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub path: String,
    /// `error` or `warning`.
    pub level: String,
    pub message: String,
}

fn finding(path: &Path, level: &str, message: impl Into<String>) -> Finding {
    Finding {
        path: path.display().to_string(),
        level: level.into(),
        message: message.into(),
    }
}

// ---------------------------------------------------------------------------------------------
// Front matter: the YAML subset skills use (maps, lists, quoted and block scalars)

pub fn parse_front_matter(text: &str) -> Result<(Value, String), String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("SKILL.md must start with a front matter block (--- on line 1)".into());
    }
    let rest: Vec<&str> = lines.collect();
    let close = rest
        .iter()
        .position(|l| l.trim_end() == "---" || l.trim_end() == "...")
        .ok_or("the front matter block has no closing ---")?;
    let yaml: Vec<&str> = rest[..close].to_vec();
    let body = rest[close + 1..].join("\n");
    let mut i = 0;
    let v = parse_block(&yaml, &mut i, 0)?;
    Ok((v, body))
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

fn skip_blank(lines: &[&str], i: &mut usize) {
    while *i < lines.len()
        && (lines[*i].trim().is_empty() || lines[*i].trim_start().starts_with('#'))
    {
        *i += 1;
    }
}

fn parse_block(lines: &[&str], i: &mut usize, min_indent: usize) -> Result<Value, String> {
    skip_blank(lines, i);
    if *i >= lines.len() {
        return Ok(Value::Null);
    }
    let indent = indent_of(lines[*i]);
    if indent < min_indent {
        return Ok(Value::Null);
    }
    let first = lines[*i].trim_start();
    if first == "-" || first.starts_with("- ") {
        let mut items = Vec::new();
        loop {
            skip_blank(lines, i);
            if *i >= lines.len() || indent_of(lines[*i]) != indent {
                break;
            }
            let t = lines[*i].trim_start();
            if !(t == "-" || t.starts_with("- ")) {
                break;
            }
            let rest = t[1..].trim_start();
            *i += 1;
            if rest.is_empty() {
                items.push(parse_block(lines, i, indent + 1)?);
            } else {
                items.push(scalar(rest)?);
            }
        }
        return Ok(Value::Array(items));
    }
    let mut map = Map::new();
    loop {
        skip_blank(lines, i);
        if *i >= lines.len() {
            break;
        }
        let l = lines[*i];
        let ind = indent_of(l);
        if ind < indent {
            break;
        }
        if ind > indent {
            return Err(format!("line {}: unexpected indentation", *i + 2));
        }
        let t = l.trim_start();
        let Some(colon) = key_colon(t) else {
            return Err(format!("line {}: expected `key: value`", *i + 2));
        };
        let key = unquote(t[..colon].trim());
        let rest = t[colon + 1..].trim();
        *i += 1;
        let value = if rest.is_empty() {
            parse_block(lines, i, indent + 1)?
        } else if rest.starts_with('|') || rest.starts_with('>') {
            block_scalar(lines, i, indent, rest.starts_with('>'), rest.contains('-'))
        } else {
            scalar(rest)?
        };
        map.insert(key, value);
    }
    Ok(Value::Object(map))
}

fn key_colon(t: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in t.char_indices() {
        match (quote, c) {
            (None, '"') | (None, '\'') if i == 0 => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, ':') if t[i + 1..].is_empty() || t[i + 1..].starts_with(' ') => return Some(i),
            _ => {}
        }
    }
    None
}

fn block_scalar(lines: &[&str], i: &mut usize, parent: usize, fold: bool, strip: bool) -> Value {
    let mut raw: Vec<&str> = Vec::new();
    let mut ind: Option<usize> = None;
    while *i < lines.len() {
        let l = lines[*i];
        if l.trim().is_empty() {
            raw.push("");
            *i += 1;
            continue;
        }
        let li = indent_of(l);
        if li <= parent {
            break;
        }
        let base = *ind.get_or_insert(li);
        raw.push(if li >= base {
            &l[base..]
        } else {
            l.trim_start()
        });
        *i += 1;
    }
    while raw.last() == Some(&"") {
        raw.pop();
    }
    let text = if fold {
        let mut out = String::new();
        for l in raw {
            if l.is_empty() {
                out.push('\n');
            } else {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(l.trim());
            }
        }
        out
    } else {
        raw.join("\n")
    };
    let _ = strip; // trailing newlines are dropped either way: skills never need them
    Value::String(text.trim_end_matches('\n').to_string())
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        let inner = &s[1..s.len() - 1];
        if s.starts_with('"') {
            inner
                .replace("\\\"", "\"")
                .replace("\\n", "\n")
                .replace("\\\\", "\\")
        } else {
            inner.replace("''", "'")
        }
    } else {
        s.to_string()
    }
}

fn scalar(s: &str) -> Result<Value, String> {
    let s = s.trim();
    if s.starts_with('[') {
        let inner = s.trim_start_matches('[').trim_end_matches(']');
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for c in inner.chars() {
            match (quote, c) {
                (None, '"') | (None, '\'') => {
                    quote = Some(c);
                    cur.push(c)
                }
                (Some(q), c) if c == q => {
                    quote = None;
                    cur.push(c)
                }
                (None, ',') => {
                    if !cur.trim().is_empty() {
                        items.push(scalar(&cur)?);
                    }
                    cur.clear()
                }
                _ => cur.push(c),
            }
        }
        if !cur.trim().is_empty() {
            items.push(scalar(&cur)?);
        }
        return Ok(Value::Array(items));
    }
    if s.starts_with('"') || s.starts_with('\'') {
        return Ok(Value::String(unquote(s)));
    }
    let s = match s.find(" #") {
        Some(i) => s[..i].trim(),
        None => s,
    };
    Ok(match s {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" | "~" => Value::Null,
        _ => match s.parse::<i64>() {
            Ok(n) if !s.starts_with('0') || s == "0" => json!(n),
            _ => Value::String(s.to_string()),
        },
    })
}

// ---------------------------------------------------------------------------------------------
// Loading

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

/// Load one skill folder.
pub fn load_skill(dir: &Path) -> Result<Skill, Finding> {
    let path = dir.join("SKILL.md");
    let text = fs::read_to_string(&path)
        .map_err(|e| finding(&path, "error", format!("unreadable: {e}")))?;
    let (front, body) = parse_front_matter(&text).map_err(|e| finding(&path, "error", e))?;
    let name = front
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let description = front
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let hk = front.pointer("/metadata/harnesskit");
    let harness = strings(hk.and_then(|h| h.get("harness")));
    let mut references = Vec::new();
    let refs = dir.join("references");
    if refs.is_dir() {
        let mut stack = vec![refs.clone()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(rel) = p.strip_prefix(&refs) {
                    references.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        references.sort();
    }
    Ok(Skill {
        name,
        description,
        body,
        path,
        harness,
        references,
        front,
    })
}

/// Every skill under the given folders (`<skill>/SKILL.md` up to three levels deep). The first
/// folder wins when two define the same name. Problems are returned, never thrown.
pub fn load(dirs: &[PathBuf]) -> (Vec<Skill>, Vec<Finding>) {
    let mut skills: Vec<Skill> = Vec::new();
    let mut problems = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in dirs {
        let mut found = Vec::new();
        find_skill_dirs(root, 0, &mut found);
        found.sort();
        for d in found {
            match load_skill(&d) {
                Ok(s) => {
                    if let Some(first) = seen.get(&s.name) {
                        if !s.name.is_empty() {
                            problems.push(finding(&s.path, "warning", format!("a skill named `{}` is already loaded from {}; this one is ignored", s.name, first.display())));
                            continue;
                        }
                    }
                    seen.insert(s.name.clone(), s.path.clone());
                    skills.push(s);
                }
                Err(f) => problems.push(f),
            }
        }
    }
    (skills, problems)
}

fn find_skill_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    if dir.join("SKILL.md").is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_dir()
            && !name.starts_with('.')
            && name != "references"
            && name != "evals"
            && name != "node_modules"
        {
            find_skill_dirs(&p, depth + 1, out);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lint

const KNOWN_TOOLS: &[&str] = &[
    "fs_view",
    "fs_list",
    "fs_search",
    "fs_edit",
    "fs_write",
    "shell",
    "code_locate",
    "code_symbol",
    "search",
    "read",
    "related",
    "data_tables",
    "data_profile",
    "data_sql",
    "submit",
    "answer",
    "report",
    "note",
    "artifact_read",
    "skill_read",
    "memory_search",
    "memory_note",
    "memory_feedback",
    "board_claim",
    "board_release",
    "board_post",
    "board_read",
    "web_search",
    "web_fetch",
    "hk_start",
    "plan",
];

pub fn lint(skills: &[Skill], problems: &[Finding]) -> Vec<Finding> {
    let mut out: Vec<Finding> = problems.to_vec();
    let presets: Vec<&str> = crate::presets::PRESETS.iter().map(|(n, _)| *n).collect();
    for s in skills {
        let p = &s.path;
        let dir_name = s
            .dir()
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if s.name.is_empty() {
            out.push(finding(p, "error", "`name` is missing"));
        } else {
            if !s
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                || s.name.starts_with('-')
                || s.name.ends_with('-')
            {
                out.push(finding(
                    p,
                    "error",
                    format!(
                        "`name` \"{}\" must be lowercase letters, digits and hyphens",
                        s.name
                    ),
                ));
            }
            if s.name.len() > 64 {
                out.push(finding(p, "error", "`name` is longer than 64 characters"));
            }
            if s.name != dir_name {
                out.push(finding(p, "warning", format!("`name` \"{}\" differs from its folder \"{dir_name}\" (agents look skills up by folder)", s.name)));
            }
        }
        let d = s.description.len();
        if d == 0 {
            out.push(finding(
                p,
                "error",
                "`description` is missing: it is what selection matches tasks against",
            ));
        } else if d < 40 {
            out.push(finding(
                p,
                "warning",
                "`description` is very short: say what the skill does and when to use it",
            ));
        } else if d > 1024 {
            out.push(finding(
                p,
                "error",
                "`description` is longer than 1024 characters",
            ));
        }
        if d > 0
            && !s.description.to_lowercase().contains("use ")
            && !s.description.to_lowercase().contains("when ")
        {
            out.push(finding(
                p,
                "warning",
                "`description` does not say when to use the skill (\"Use when …\")",
            ));
        }
        let lines = s.body.lines().count();
        if s.body.trim().is_empty() {
            out.push(finding(p, "error", "the body is empty"));
        } else if lines > 500 {
            out.push(finding(p, "warning", format!("the body is {lines} lines; keep SKILL.md under 500 and move detail to references/")));
        }
        for h in &s.harness {
            if !presets.contains(&h.as_str())
                && !matches!(h.as_str(), "shared" | "*" | "any" | "team")
            {
                out.push(finding(
                    p,
                    "warning",
                    format!(
                        "metadata.harnesskit.harness names \"{h}\", which is not a harness ({})",
                        presets.join(", ")
                    ),
                ));
            }
        }
        for t in strings(s.front.pointer("/metadata/harnesskit/tools")) {
            if !KNOWN_TOOLS.contains(&t.as_str()) {
                out.push(finding(
                    p,
                    "warning",
                    format!("metadata.harnesskit.tools names `{t}`, which no harness offers"),
                ));
            }
        }
        for cap in s.body.match_indices("references/") {
            let rest = &s.body[cap.0 + "references/".len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
                .collect();
            let name = name.trim_end_matches('.').to_string();
            if !name.is_empty()
                && !s.references.contains(&name)
                && !s.references.contains(&format!("{name}.md"))
            {
                out.push(finding(
                    p,
                    "error",
                    format!("the body mentions references/{name}, which does not exist"),
                ));
            }
        }
    }
    // Overlap: two skills that describe the same thing compete for the same tasks.
    for (i, a) in skills.iter().enumerate() {
        for b in &skills[i + 1..] {
            let (wa, wb) = (word_set(&a.description), word_set(&b.description));
            if wa.len() < 6 || wb.len() < 6 {
                continue;
            }
            let inter = wa.intersection(&wb).count() as f64;
            let j = inter / (wa.len() + wb.len()) as f64 * 2.0;
            if j > 0.7 {
                out.push(finding(&b.path, "warning", format!("its description overlaps `{}` ({:.0}% of words shared); selection cannot tell them apart", a.name, j * 100.0)));
            }
        }
    }
    out
}

fn word_set(s: &str) -> BTreeSet<String> {
    hk_core::text::tokenize(s)
        .into_iter()
        .filter(|w| w.len() > 2)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Selection

/// Rank skills for a task: BM25 of the task's terms over each skill's name and description
/// (and the start of its body, at lower weight), times the outcome prior. Only skills for this
/// harness with some match are returned, best first.
pub fn select<'a>(
    skills: &'a [Skill],
    task: &str,
    harness: &str,
    k: usize,
    stats: &BTreeMap<String, SkillStats>,
) -> Vec<(f64, &'a Skill)> {
    let pool: Vec<&Skill> = skills
        .iter()
        .filter(|s| s.applies_to(harness) && !s.name.is_empty())
        .collect();
    if pool.is_empty() || k == 0 {
        return Vec::new();
    }
    let docs: Vec<Vec<String>> = pool
        .iter()
        .map(|s| {
            let mut t = hk_core::text::tokenize(&format!(
                "{} {} {}",
                s.name.replace('-', " "),
                s.description,
                s.description
            ));
            let head: String = s.body.chars().take(600).collect();
            t.extend(hk_core::text::tokenize(&head));
            t
        })
        .collect();
    let n = docs.len() as f64;
    let avg = docs.iter().map(|d| d.len()).sum::<usize>() as f64 / n.max(1.0);
    let mut df: BTreeMap<&str, usize> = BTreeMap::new();
    for d in &docs {
        for t in d.iter().collect::<BTreeSet<_>>() {
            *df.entry(t.as_str()).or_default() += 1;
        }
    }
    let query: BTreeSet<String> = hk_core::text::tokenize(task).into_iter().collect();
    let (k1, b) = (1.2, 0.75);
    let mut scored: Vec<(f64, &Skill)> = pool
        .iter()
        .zip(&docs)
        .map(|(s, d)| {
            let mut tf: BTreeMap<&str, usize> = BTreeMap::new();
            for t in d {
                *tf.entry(t.as_str()).or_default() += 1;
            }
            let mut score = 0.0;
            for q in &query {
                if let Some(&f) = tf.get(q.as_str()) {
                    let dfq = *df.get(q.as_str()).unwrap_or(&0) as f64;
                    let idf = ((n - dfq + 0.5) / (dfq + 0.5) + 1.0).ln();
                    let f = f as f64;
                    score += idf * f * (k1 + 1.0)
                        / (f + k1 * (1.0 - b + b * d.len() as f64 / avg.max(1.0)));
                }
            }
            let prior = stats.get(&s.name).map(SkillStats::prior).unwrap_or(0.5);
            (score * (0.5 + prior), *s)
        })
        .filter(|(sc, _)| *sc > 0.0)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.name.cmp(&b.1.name))
    });
    scored.truncate(k);
    scored
}

/// The skills a run saw (filled by the provider, read when the run ends).
pub type Seen = Rc<RefCell<Vec<String>>>;

/// Puts the selected skills in the first message.
pub struct SkillsProvider {
    pub skills: Rc<Vec<Skill>>,
    pub harness: String,
    pub k: usize,
    pub stats: BTreeMap<String, SkillStats>,
    pub seen: Seen,
}

/// The selected skills as context, within a token budget (a skill that does not fit is listed
/// by name to read with `skill_read`).
pub fn render_selected(chosen: &[(f64, &Skill)], budget_tokens: usize) -> Option<String> {
    if chosen.is_empty() {
        return None;
    }
    let mut out = String::from("Chosen for this task from the project's skills. Follow them where they fit; read others with `skill_read`.\n");
    let mut left = budget_tokens.saturating_mul(4);
    for (_, s) in chosen {
        let body = s.body.trim();
        if body.len() + 200 <= left {
            out.push_str(&format!("\n#### Skill: {}\n{}\n", s.name, body));
            left -= body.len() + 200;
        } else {
            out.push_str(&format!(
                "\n#### Skill: {} (too long to include; read it with `skill_read`)\n{}\n",
                s.name,
                s.summary()
            ));
        }
    }
    Some(out)
}

impl ContextProvider for SkillsProvider {
    fn name(&self) -> &str {
        "skills"
    }
    fn budgeted(&self) -> bool {
        false
    }
    fn pack(&mut self, task: &str, budget_tokens: usize) -> Option<String> {
        let chosen = select(&self.skills, task, &self.harness, self.k, &self.stats);
        *self.seen.borrow_mut() = chosen.iter().map(|(_, s)| s.name.clone()).collect();
        // Skills get a larger share than the default split: they are short and load-bearing.
        render_selected(&chosen, budget_tokens.max(1_500))
    }
}

/// `skill_read`: any skill (or one of its references) by name.
pub struct SkillTools {
    pub skills: Rc<Vec<Skill>>,
    pub harness: String,
    pub seen: Seen,
}

pub fn skill_index(skills: &[Skill], harness: &str, max: usize) -> String {
    let mut lines: Vec<String> = skills
        .iter()
        .filter(|s| s.applies_to(harness) && !s.name.is_empty())
        .map(|s| format!("{}: {}", s.name, s.summary()))
        .collect();
    let more = lines.len().saturating_sub(max);
    lines.truncate(max);
    if more > 0 {
        lines.push(format!("(and {more} more)"));
    }
    lines.join("\n")
}

pub fn read_skill(skills: &[Skill], input: &Value) -> ToolOutput {
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let Some(s) = skills.iter().find(|s| s.name == name) else {
        return ToolOutput::err(format!(
            "There is no skill named `{name}`. Skills: {}.",
            skills
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    match input
        .get("reference")
        .and_then(Value::as_str)
        .filter(|r| !r.trim().is_empty())
    {
        None => {
            let mut text = format!(
                "# Skill: {}\n{}\n\n{}",
                s.name,
                s.description,
                s.body.trim()
            );
            if !s.references.is_empty() {
                text.push_str(&format!(
                    "\n\nReferences (read with `reference`): {}",
                    s.references.join(", ")
                ));
            }
            ToolOutput::ok(text)
        }
        Some(r) => {
            let r = r.trim_start_matches("references/");
            if r.contains("..") || r.starts_with('/') {
                return ToolOutput::err(
                    "A reference is a file inside the skill's references/ folder.",
                );
            }
            let candidates = [r.to_string(), format!("{r}.md")];
            for c in candidates {
                let p = s.dir().join("references").join(&c);
                if p.is_file() {
                    return match fs::read_to_string(&p) {
                        Ok(t) => ToolOutput::ok(t),
                        Err(e) => ToolOutput::err(format!("{c}: {e}")),
                    };
                }
            }
            ToolOutput::err(format!(
                "Skill `{}` has no reference `{r}`. It has: {}.",
                s.name,
                s.references.join(", ")
            ))
        }
    }
}

pub fn read_tool_def(skills: &[Skill], harness: &str) -> ToolDef {
    ToolDef::new(
        READ_TOOL,
        &format!("Read one of the project's skills (know-how for a kind of task), or one of its reference files. Skills:\n{}", skill_index(skills, harness, 40)),
        json!({ "type": "object", "properties": { "name": { "type": "string", "description": "The skill's name." }, "reference": { "type": "string", "description": "Optional: a file in the skill's references/ folder." } }, "required": ["name"], "additionalProperties": false }),
    )
    .read_only()
}

impl ToolSet for SkillTools {
    fn defs(&self) -> Vec<ToolDef> {
        vec![read_tool_def(&self.skills, &self.harness)]
    }
    fn call(&mut self, _name: &str, input: &Value) -> ToolOutput {
        let out = read_skill(&self.skills, input);
        if !out.is_error {
            if let Some(n) = input.get("name").and_then(Value::as_str) {
                let mut seen = self.seen.borrow_mut();
                if !seen.iter().any(|s| s == n) {
                    seen.push(n.to_string());
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Compilation into agents' own folders

pub const GENERATED_MARK: &str = ".harnesskit-generated";

/// Write each skill into `<root>/<target>/<name>/` (SKILL.md with `name` and `description`,
/// and its references), and remove skills this function wrote earlier that are gone.
/// Returns the folders written.
pub fn compile(skills: &[Skill], root: &Path, target: &str) -> Result<Vec<PathBuf>, String> {
    let base = root.join(target);
    let mut written = Vec::new();
    let names: BTreeSet<&str> = skills
        .iter()
        .filter(|s| !s.name.is_empty())
        .map(|s| s.name.as_str())
        .collect();
    if base.is_dir() {
        for e in fs::read_dir(&base).map_err(|e| e.to_string())?.flatten() {
            let p = e.path();
            if p.join(GENERATED_MARK).is_file()
                && !names.contains(e.file_name().to_string_lossy().as_ref())
            {
                fs::remove_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
    }
    for s in skills.iter().filter(|s| !s.name.is_empty()) {
        let dir = base.join(&s.name);
        if dir.exists() && !dir.join(GENERATED_MARK).is_file() {
            // Someone's own skill of the same name: leave it alone.
            continue;
        }
        let desc = s.description.replace('\n', " ");
        let text = format!(
            "---\nname: {}\ndescription: {}\n---\n{}\n",
            s.name,
            serde_json::to_string(&desc).unwrap_or_default(),
            s.body.trim_end()
        );
        let same = fs::read_to_string(dir.join("SKILL.md")).ok().as_deref() == Some(text.as_str())
            && s.references.iter().all(|r| {
                fs::read(dir.join("references").join(r)).ok()
                    == fs::read(s.dir().join("references").join(r)).ok()
            })
            && count_files(&dir.join("references")) == s.references.len();
        if same {
            continue;
        }
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        fs::write(dir.join("SKILL.md"), text).map_err(|e| e.to_string())?;
        for r in &s.references {
            let from = s.dir().join("references").join(r);
            let to = dir.join("references").join(r);
            if let Some(p) = to.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            fs::copy(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
        }
        fs::write(
            dir.join(GENERATED_MARK),
            format!(
                "Written by `harnesskit sync` from {}. Edit the source, not this copy.\n",
                s.path.display()
            ),
        )
        .map_err(|e| e.to_string())?;
        written.push(dir);
    }
    Ok(written)
}

fn count_files(dir: &Path) -> usize {
    let mut n = 0;
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        n += if p.is_dir() { count_files(&p) } else { 1 };
    }
    n
}

/// Remove every skill folder [`compile`] wrote under `<root>/<target>`.
pub fn uncompile(root: &Path, target: &str) -> Result<usize, String> {
    let base = root.join(target);
    let mut n = 0;
    if base.is_dir() {
        for e in fs::read_dir(&base).map_err(|e| e.to_string())?.flatten() {
            if e.path().join(GENERATED_MARK).is_file() {
                fs::remove_dir_all(e.path()).map_err(|e| e.to_string())?;
                n += 1;
            }
        }
        // Remove the folders left empty, up to the project root.
        let mut d = Some(base.as_path());
        while let Some(dir) = d {
            if dir == root || !dir.starts_with(root) || fs::remove_dir(dir).is_err() {
                break;
            }
            d = dir.parent();
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, front: &str, body: &str) {
        let d = dir.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), format!("---\n{front}\n---\n{body}\n")).unwrap();
    }

    #[test]
    fn the_shipped_starter_skills_lint_clean_and_cover_every_preset() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills");
        let (skills, problems) = load(&[dir]);
        assert!(skills.len() >= 8, "{}", skills.len());
        let findings = lint(&skills, &problems);
        assert!(findings.is_empty(), "{findings:#?}");
        for preset in ["solve", "locate", "answer", "analyze", "plan"] {
            assert!(
                skills.iter().any(|s| s.harness.iter().any(|h| h == preset)),
                "no starter skill for {preset}"
            );
        }
        let none = BTreeMap::new();
        let pick = |task: &str, h: &str| {
            select(&skills, task, h, 1, &none)
                .first()
                .map(|(_, s)| s.name.clone())
        };
        assert_eq!(
            pick(
                "total() returns the wrong value for a refund; fix the bug",
                "solve"
            )
            .as_deref(),
            Some("reproduce-before-fixing")
        );
        assert_eq!(
            pick(
                "What is the total amount of paid orders last month?",
                "analyze"
            )
            .as_deref(),
            Some("check-your-totals")
        );
        assert_eq!(
            pick(
                "What is the capital of the country where the composer was born?",
                "answer"
            )
            .as_deref(),
            Some("multi-hop-questions")
        );
    }

    #[test]
    fn front_matter_subset() {
        let (v, body) = parse_front_matter("---\nname: x\ndescription: >-\n  Folded\n  text.\nmetadata:\n  harnesskit:\n    harness: [solve, locate]\n    tools:\n      - shell\n      - fs_edit\n    version: 0.1.0\nquoted: \"a: b\"\nn: 3\n---\n# Body\n").unwrap();
        assert_eq!(v["name"], "x");
        assert_eq!(v["description"], "Folded text.");
        assert_eq!(
            v["metadata"]["harnesskit"]["harness"],
            json!(["solve", "locate"])
        );
        assert_eq!(
            v["metadata"]["harnesskit"]["tools"],
            json!(["shell", "fs_edit"])
        );
        assert_eq!(v["metadata"]["harnesskit"]["version"], "0.1.0");
        assert_eq!(v["quoted"], "a: b");
        assert_eq!(v["n"], 3);
        assert_eq!(body.trim(), "# Body");
        let (v, _) =
            parse_front_matter("---\ndescription: |\n  line one\n  line two\n---\n").unwrap();
        assert_eq!(v["description"], "line one\nline two");
        assert!(parse_front_matter("no front matter").is_err());
    }

    #[test]
    fn selection_matches_the_task_learns_from_outcomes_and_respects_the_harness() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "refund-bugs", "name: refund-bugs\ndescription: Fixing refund and chargeback bugs in billing. Use when a refund total is wrong.", "Check cents vs. dollars first.");
        write(dir.path(), "flaky-tests", "name: flaky-tests\ndescription: Stabilise flaky tests. Use when a test passes and fails at random.", "Look for time and order dependence.");
        write(dir.path(), "sql-totals", "name: sql-totals\ndescription: Check SQL totals reconcile. Use when answering questions about totals in data.\nmetadata:\n  harnesskit:\n    harness: analyze", "Sum twice, two ways.");
        let (skills, problems) = load(&[dir.path().to_path_buf()]);
        assert!(problems.is_empty(), "{problems:?}");
        let none = BTreeMap::new();
        let r = select(
            &skills,
            "The refund total is wrong for partial refunds",
            "solve",
            2,
            &none,
        );
        assert_eq!(r[0].1.name, "refund-bugs");
        assert!(
            r.iter().all(|(_, s)| s.name != "sql-totals"),
            "analyze-only skill"
        );
        assert!(
            select(&skills, "totals of paid orders", "analyze", 3, &none)
                .iter()
                .any(|(_, s)| s.name == "sql-totals")
        );
        // A skill with a bad record ranks below an equally relevant one with a good record.
        write(dir.path(), "refund-bugs-2", "name: refund-bugs-2\ndescription: Fixing refund and chargeback bugs in billing. Use when a refund total is wrong.", "Other advice.");
        let (skills, _) = load(&[dir.path().to_path_buf()]);
        let mut stats = BTreeMap::new();
        stats.insert(
            "refund-bugs".to_string(),
            SkillStats {
                runs: 8,
                verified: 0,
                partial: 0,
                failed: 8,
            },
        );
        stats.insert(
            "refund-bugs-2".to_string(),
            SkillStats {
                runs: 8,
                verified: 8,
                partial: 0,
                failed: 0,
            },
        );
        let r = select(&skills, "refund total wrong", "solve", 1, &stats);
        assert_eq!(r[0].1.name, "refund-bugs-2");
        assert!(stats["refund-bugs"].harmful());
    }

    #[test]
    fn lint_finds_real_problems() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "Bad_Name",
            "name: Bad_Name\ndescription: short",
            "See references/missing.md",
        );
        write(dir.path(), "ok-skill", "name: ok-skill\ndescription: A good description that says what it does. Use when testing the linter.", "Fine.");
        let (skills, problems) = load(&[dir.path().to_path_buf()]);
        let f = lint(&skills, &problems);
        let text = format!("{f:?}");
        assert!(
            text.contains("lowercase")
                && text.contains("very short")
                && text.contains("references/missing.md"),
            "{text}"
        );
        assert!(!f.iter().any(|x| x.path.contains("ok-skill")), "{text}");
    }

    #[test]
    fn compile_writes_agent_folders_and_cleans_up_only_its_own() {
        let src = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "alpha",
            "name: alpha\ndescription: Alpha. Use when alpha.",
            "Body.",
        );
        fs::create_dir_all(src.path().join("alpha/references")).unwrap();
        fs::write(src.path().join("alpha/references/notes.md"), "n").unwrap();
        fs::create_dir_all(root.path().join(".claude/skills/mine")).unwrap();
        fs::write(
            root.path().join(".claude/skills/mine/SKILL.md"),
            "user's own",
        )
        .unwrap();
        let (skills, _) = load(&[src.path().to_path_buf()]);
        compile(&skills, root.path(), ".claude/skills").unwrap();
        let text = fs::read_to_string(root.path().join(".claude/skills/alpha/SKILL.md")).unwrap();
        assert!(
            text.starts_with(
                "---\nname: alpha\ndescription: \"Alpha. Use when alpha.\"\n---\nBody."
            ),
            "{text}"
        );
        assert!(root
            .path()
            .join(".claude/skills/alpha/references/notes.md")
            .is_file());
        compile(&[], root.path(), ".claude/skills").unwrap();
        assert!(!root.path().join(".claude/skills/alpha").exists());
        assert!(
            root.path().join(".claude/skills/mine/SKILL.md").is_file(),
            "the user's own skill stays"
        );
        let mut seen = SkillTools {
            skills: Rc::new(skills),
            harness: "solve".into(),
            seen: Rc::default(),
        };
        assert!(
            seen.call(READ_TOOL, &json!({"name": "alpha", "reference": "notes"}))
                .text()
                == "n"
        );
        assert!(
            seen.call(
                READ_TOOL,
                &json!({"name": "alpha", "reference": "../../etc/passwd"})
            )
            .is_error
        );
        assert_eq!(seen.seen.borrow().clone(), vec!["alpha"]);
    }
}
