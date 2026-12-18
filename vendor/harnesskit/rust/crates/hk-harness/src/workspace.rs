//! The workspace environment: a directory of files, a shell, and the code context engine.
//!
//! The tools are built for models that make small mistakes. Search falls back to a
//! case-insensitive match; an edit whose text differs from the file only in whitespace or
//! indentation still applies; an edit that would break a file's syntax is undone and
//! reported; a failed edit shows the closest text in the file so the next attempt can copy it.

use crate::exec::{run_shell, ExecResult};
use crate::sandbox::{Sandbox, SandboxMode};
use hk_context::{Engine, EngineConfig, LocateOptions, SliceForm};
use hk_kernel::tool::{Environment, ToolDef, ToolOutput, ToolSet, Touch};
use regex::RegexBuilder;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

const IGNORED: &[&str] = &[
    ".git",
    ".harness",
    ".harnesskit",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    "target",
    "dist",
    "build",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
];

#[derive(Debug, Clone)]
pub struct WorkspaceOptions {
    /// Lines shown per `fs_view`.
    pub view_lines: usize,
    /// No tool can change anything: no edit, write or shell.
    pub read_only: bool,
    pub shell: bool,
    /// Offer `code_locate` and `code_symbol` (the code context engine).
    pub code_index: bool,
    pub shell_timeout_s: u64,
    /// Isolation for the commands the model runs (the shell tool and test runs).
    pub sandbox: SandboxMode,
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        WorkspaceOptions {
            view_lines: 200,
            read_only: false,
            shell: true,
            code_index: true,
            shell_timeout_s: 120,
            sandbox: SandboxMode::Auto,
        }
    }
}

pub struct WsState {
    pub root: PathBuf,
    pub opts: WorkspaceOptions,
    engine: Option<Engine>,
    engine_failed: bool,
    python: Option<bool>,
    /// Content hash of every file when the run started.
    pub baseline: BTreeMap<String, String>,
    pub sandbox: Sandbox,
    name: String,
}

/// A handle to a workspace, shared by the environment, its checks and its providers.
#[derive(Clone)]
pub struct Workspace(pub Rc<RefCell<WsState>>);

pub fn sha(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

impl Workspace {
    pub fn open(root: impl AsRef<Path>, opts: WorkspaceOptions) -> Result<Workspace, String> {
        let root = fs::canonicalize(root.as_ref())
            .map_err(|e| format!("workspace {}: {e}", root.as_ref().display()))?;
        let sandbox = if opts.read_only && !opts.shell {
            Sandbox::none(&root)
        } else {
            Sandbox::open(&root, opts.sandbox)?
        };
        let name = format!("workspace (sandbox: {})", sandbox.label());
        let mut st = WsState {
            root,
            opts,
            sandbox,
            name,
            engine: None,
            engine_failed: false,
            python: None,
            baseline: BTreeMap::new(),
        };
        st.baseline = st.hash_tree();
        Ok(Workspace(Rc::new(RefCell::new(st))))
    }

    pub fn root(&self) -> PathBuf {
        self.0.borrow().root.clone()
    }

    /// Files that differ from the start of the run: (changed or created, deleted).
    pub fn changes(&self) -> (Vec<String>, Vec<String>) {
        let st = self.0.borrow();
        let now = st.hash_tree();
        let changed = now
            .iter()
            .filter(|(p, h)| st.baseline.get(*p) != Some(h))
            .map(|(p, _)| p.clone())
            .collect();
        let deleted = st
            .baseline
            .keys()
            .filter(|p| !now.contains_key(*p))
            .cloned()
            .collect();
        (changed, deleted)
    }

    /// Run a command the way the model's commands run: inside the sandbox.
    pub fn exec(&self, command: &str, timeout_s: u64) -> ExecResult {
        let sandbox = self.0.borrow().sandbox.clone();
        sandbox.run(command, "", timeout_s, &[])
    }

    /// The sandbox the model's commands run in.
    pub fn sandbox(&self) -> crate::sandbox::Sandbox {
        self.0.borrow().sandbox.clone()
    }

    /// Why commands run without a sandbox, when one was wanted but is not available here.
    pub fn sandbox_note(&self) -> Option<String> {
        self.0.borrow().sandbox.note.clone()
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        let st = self.0.borrow();
        st.resolve(rel)
            .ok()
            .and_then(|p| fs::read_to_string(p).ok())
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.0
            .borrow()
            .resolve(rel)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    /// Every file path, relative to the root.
    pub fn files(&self) -> Vec<String> {
        self.0.borrow().walk()
    }

    /// Ranked files for a description, from the code context engine (empty when it is unavailable).
    pub fn locate_files(&self, query: &str, k: usize) -> Vec<String> {
        let mut st = self.0.borrow_mut();
        match st.engine() {
            Some(e) => e
                .locate(
                    query,
                    &LocateOptions {
                        max_files: k,
                        max_units: 0,
                    },
                )
                .files
                .into_iter()
                .map(|f| f.path)
                .collect(),
            None => Vec::new(),
        }
    }

    /// A ranked outline of the code a task is about, within a token budget.
    pub fn map(&self, query: &str, budget_tokens: usize) -> Option<String> {
        let mut st = self.0.borrow_mut();
        let e = st.engine()?;
        let m = e.map(query, budget_tokens);
        if m.text.trim().is_empty() {
            None
        } else {
            Some(m.text)
        }
    }

    pub fn check_syntax(&self, rel: &str) -> Option<String> {
        let mut st = self.0.borrow_mut();
        let content = st
            .resolve(rel)
            .ok()
            .and_then(|p| fs::read_to_string(p).ok())?;
        st.syntax_error(rel, &content)
    }
}

impl WsState {
    /// A path inside the workspace, or an error the model can act on.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, String> {
        let rel = rel.trim();
        if rel.is_empty() {
            return Err("The path is empty.".into());
        }
        let p = Path::new(rel);
        let joined = if p.is_absolute() {
            match p.strip_prefix(&self.root) {
                Ok(r) => self.root.join(r),
                Err(_) => {
                    return Err(format!(
                        "{rel} is outside the workspace. Paths are relative to the workspace root."
                    ))
                }
            }
        } else {
            self.root.join(p)
        };
        let mut out = PathBuf::new();
        for c in joined.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                other => out.push(other),
            }
        }
        if !out.starts_with(&self.root) {
            return Err(format!("{rel} is outside the workspace."));
        }
        Ok(out)
    }

    fn rel(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.root)
            .unwrap_or(abs)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn walk(&self) -> Vec<String> {
        let mut out = Vec::new();
        let walker = ignore::WalkBuilder::new(&self.root)
            .hidden(false)
            .git_ignore(true)
            .git_global(false)
            .git_exclude(true)
            .require_git(false)
            .filter_entry(|e| !IGNORED.contains(&e.file_name().to_string_lossy().as_ref()))
            .build();
        for entry in walker.flatten() {
            if entry.file_type().is_some_and(|t| t.is_file()) {
                out.push(self.rel(entry.path()));
            }
        }
        out.sort();
        out
    }

    fn hash_tree(&self) -> BTreeMap<String, String> {
        self.walk()
            .into_iter()
            .filter_map(|rel| {
                let p = self.root.join(&rel);
                let meta = fs::metadata(&p).ok()?;
                if meta.len() > 4 * 1024 * 1024 {
                    return Some((rel, format!("size:{}", meta.len())));
                }
                fs::read(&p).ok().map(|b| (rel, sha(&b)))
            })
            .collect()
    }

    fn engine(&mut self) -> Option<&mut Engine> {
        if self.engine.is_none() && !self.engine_failed {
            let cfg = EngineConfig {
                persist: false,
                ..EngineConfig::default()
            };
            match Engine::open(&self.root, cfg) {
                Ok(e) => self.engine = Some(e),
                Err(_) => self.engine_failed = true,
            }
        } else if let Some(e) = self.engine.as_mut() {
            let _ = e.refresh();
        }
        self.engine.as_mut()
    }

    fn has_python(&mut self) -> bool {
        if self.python.is_none() {
            self.python = Some(run_shell(&self.root, "python3 --version", 10).code == Some(0));
        }
        self.python == Some(true)
    }

    /// A syntax error in `content` as a file of this name, when the language can be checked.
    fn syntax_error(&mut self, rel: &str, content: &str) -> Option<String> {
        if rel.ends_with(".json") {
            return serde_json::from_str::<Value>(content)
                .err()
                .map(|e| format!("invalid JSON: {e}"));
        }
        if rel.ends_with(".py") && self.has_python() {
            let dir = self.root.join(".harness").join("tmp");
            fs::create_dir_all(&dir).ok()?;
            let tmp = dir.join("syntax_check.py");
            fs::write(&tmp, content).ok()?;
            let r = run_shell(&self.root, &format!("python3 -c \"import ast,sys; ast.parse(open(sys.argv[1], encoding='utf-8').read(), sys.argv[2])\" '{}' '{}'", tmp.display(), rel.replace('\'', "")), 20);
            let _ = fs::remove_file(&tmp);
            if r.code == Some(0) || r.timed_out {
                return None;
            }
            let lines: Vec<&str> = r.stderr.lines().collect();
            let tail = lines[lines.len().saturating_sub(4)..].join("\n");
            return Some(tail);
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Edit matching

#[derive(Debug, PartialEq)]
pub enum EditMatch {
    /// Byte range of the text to replace, the replacement to write, and how it matched.
    Found {
        start: usize,
        end: usize,
        replacement: String,
        how: &'static str,
    },
    /// The 1-based line numbers where `old` occurs.
    Ambiguous(Vec<usize>),
    /// Not found; the closest region of the file (first line number, text) when there is one.
    Missing(Option<(usize, String)>),
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Find where `old` should be replaced by `new` in `text`: exactly, then ignoring trailing
/// whitespace, then ignoring indentation (the replacement is re-indented to fit the file).
pub fn find_edit(text: &str, old: &str, new: &str) -> EditMatch {
    let exact: Vec<usize> = text.match_indices(old).map(|(i, _)| i).collect();
    if exact.len() == 1 {
        return EditMatch::Found {
            start: exact[0],
            end: exact[0] + old.len(),
            replacement: new.to_string(),
            how: "",
        };
    }
    let starts = line_starts(text);
    let line_no = |byte: usize| starts.partition_point(|s| *s <= byte);
    if exact.len() > 1 {
        return EditMatch::Ambiguous(exact.iter().map(|i| line_no(*i)).collect());
    }
    // A model that sent "\n" as two characters meant a newline.
    if !old.contains('\n') && old.contains("\\n") {
        let (o, n) = (
            old.replace("\\n", "\n").replace("\\t", "\t"),
            new.replace("\\n", "\n").replace("\\t", "\t"),
        );
        if let m @ EditMatch::Found { .. } = find_edit(text, &o, &n) {
            return m;
        }
    }
    let file_lines: Vec<&str> = text.lines().collect();
    let old_lines: Vec<&str> = old.trim_matches('\n').lines().collect();
    if old_lines.is_empty() || old_lines.len() > file_lines.len() {
        return EditMatch::Missing(None);
    }
    let window_range = |i: usize| -> (usize, usize) {
        let start = starts[i];
        let last = i + old_lines.len() - 1;
        let end = starts[last] + file_lines[last].len();
        (start, end)
    };
    for (how, norm) in [
        (
            "ignoring trailing whitespace",
            (|s: &str| s.trim_end().to_string()) as fn(&str) -> String,
        ),
        ("ignoring indentation", |s: &str| s.trim().to_string()),
    ] {
        let want: Vec<String> = old_lines.iter().map(|l| norm(l)).collect();
        let hits: Vec<usize> = (0..=file_lines.len() - old_lines.len())
            .filter(|&i| (0..old_lines.len()).all(|k| norm(file_lines[i + k]) == want[k]))
            .collect();
        if hits.len() > 1 {
            return EditMatch::Ambiguous(hits.iter().map(|i| i + 1).collect());
        }
        if let [i] = hits[..] {
            let (start, end) = window_range(i);
            // Re-indent the replacement by the difference between the file's indentation and the model's.
            let file_indent = indent_of(file_lines[i]);
            let old_indent = indent_of(old_lines[0]);
            let replacement = if file_indent == old_indent {
                new.trim_matches('\n').to_string()
            } else {
                new.trim_matches('\n')
                    .lines()
                    .map(|l| {
                        if l.trim().is_empty() {
                            String::new()
                        } else if let Some(rest) = l.strip_prefix(old_indent) {
                            format!("{file_indent}{rest}")
                        } else {
                            format!("{file_indent}{}", l.trim_start())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            return EditMatch::Found {
                start,
                end,
                replacement,
                how,
            };
        }
    }
    // Not found: the window sharing the most lines with `old`.
    let want: Vec<&str> = old_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let mut best: Option<(usize, usize)> = None;
    for i in 0..=file_lines.len() - old_lines.len() {
        let score = (0..old_lines.len())
            .filter(|&k| {
                !file_lines[i + k].trim().is_empty() && want.contains(&file_lines[i + k].trim())
            })
            .count();
        if score > 0 && best.is_none_or(|(_, s)| score > s) {
            best = Some((i, score));
        }
    }
    EditMatch::Missing(best.map(|(i, _)| {
        let n = old_lines.len().min(30);
        (i + 1, numbered(&file_lines[i..i + n], i + 1))
    }))
}

fn numbered(lines: &[&str], first: usize) -> String {
    lines
        .iter()
        .enumerate()
        .map(|(k, l)| format!("{:>5}  {}", first + k, l))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------------------------
// Tools

fn s<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

impl Workspace {
    fn list(&self, input: &Value) -> ToolOutput {
        let st = self.0.borrow();
        let dir = s(input, "dir");
        let prefix = if dir.is_empty() || dir == "." {
            String::new()
        } else {
            format!("{}/", dir.trim_matches('/'))
        };
        let files: Vec<String> = st
            .walk()
            .into_iter()
            .filter(|f| f.starts_with(&prefix))
            .collect();
        if files.is_empty() {
            return ToolOutput::ok(if prefix.is_empty() {
                "(the workspace has no files)".to_string()
            } else {
                format!("No files under {dir}.")
            });
        }
        if files.len() <= 300 {
            return ToolOutput::ok(files.join("\n"));
        }
        // Large trees: directories with their file counts, then the top-level files.
        let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
        let mut top = Vec::new();
        for f in &files {
            let rest = &f[prefix.len()..];
            match rest.split_once('/') {
                Some((d, tail)) => {
                    let key = match tail.split_once('/') {
                        Some((d2, _)) => format!("{prefix}{d}/{d2}/"),
                        None => format!("{prefix}{d}/"),
                    };
                    *dirs.entry(key).or_default() += 1;
                }
                None => top.push(f.clone()),
            }
        }
        let mut out = format!("{} files. Directories (files inside):\n", files.len());
        for (d, n) in dirs.iter().take(250) {
            out.push_str(&format!("{d}  ({n})\n"));
        }
        if !top.is_empty() {
            out.push_str(&format!("Files here:\n{}\n", top.join("\n")));
        }
        out.push_str("List a directory with `dir` to see its files.");
        ToolOutput::ok(out)
    }

    fn search(&self, input: &Value) -> ToolOutput {
        let st = self.0.borrow();
        let query = s(input, "query");
        if query.is_empty() {
            return ToolOutput::err("Give a `query` to search for.");
        }
        let dir = s(input, "dir").trim_matches('/').to_string();
        let files: Vec<String> = st
            .walk()
            .into_iter()
            .filter(|f| {
                dir.is_empty() || dir == "." || f.starts_with(&format!("{dir}/")) || *f == dir
            })
            .collect();
        let is_regex = input.get("regex").and_then(Value::as_bool).unwrap_or(false);
        let build = |insensitive: bool| {
            let pat = if is_regex {
                query.to_string()
            } else {
                regex::escape(query)
            };
            RegexBuilder::new(&pat)
                .case_insensitive(insensitive)
                .build()
        };
        let run = |re: &regex::Regex| -> (Vec<String>, usize, usize) {
            let (mut hits, mut total, mut in_files) = (Vec::new(), 0, 0);
            for f in &files {
                let Ok(text) = fs::read_to_string(st.root.join(f)) else {
                    continue;
                };
                let mut any = false;
                for (i, line) in text.lines().enumerate() {
                    if re.is_match(line) {
                        total += 1;
                        any = true;
                        if hits.len() < 60 {
                            let shown: String = line.trim().chars().take(220).collect();
                            hits.push(format!("{f}:{}: {shown}", i + 1));
                        }
                    }
                }
                if any {
                    in_files += 1;
                }
            }
            (hits, total, in_files)
        };
        let re = match build(false) {
            Ok(r) => r,
            Err(e) => return ToolOutput::err(format!("`query` is not a valid regular expression ({e}). Drop `regex` to search for the text as written.")),
        };
        let (mut hits, mut total, mut in_files) = run(&re);
        let mut note = String::new();
        if total == 0 {
            if let Ok(re) = build(true) {
                (hits, total, in_files) = run(&re);
                if total > 0 {
                    note = "No exact-case match; these match ignoring case.\n".into();
                }
            }
        }
        if total == 0 {
            // File names are the next thing a model means.
            let low = query.to_lowercase();
            let names: Vec<&String> = files
                .iter()
                .filter(|f| f.to_lowercase().contains(&low))
                .take(20)
                .collect();
            return ToolOutput::ok(if names.is_empty() {
                format!(
                    "No match for \"{query}\" in {} files. Try a shorter or different term.",
                    files.len()
                )
            } else {
                format!(
                    "No file contains \"{query}\", but these paths do:\n{}",
                    names
                        .iter()
                        .map(|n| n.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            });
        }
        let more = if total > hits.len() {
            format!(
                "\n[{} more matches in {in_files} files; narrow the query or give `dir`]",
                total - hits.len()
            )
        } else {
            String::new()
        };
        ToolOutput::ok(format!("{note}{}{more}", hits.join("\n")))
    }

    fn view(&self, input: &Value) -> ToolOutput {
        let st = self.0.borrow();
        let rel = s(input, "path");
        let path = match st.resolve(rel) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        if path.is_dir() {
            return ToolOutput::err(format!(
                "{rel} is a directory. Use fs_list to see its files."
            ));
        }
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) if !path.exists() => {
                // The right file under another directory is the usual cause.
                let name = Path::new(rel)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let near: Vec<String> = st
                    .walk()
                    .into_iter()
                    .filter(|f| f.ends_with(&format!("/{name}")) || *f == name)
                    .take(8)
                    .collect();
                return ToolOutput::err(if near.is_empty() {
                    format!("No such file: {rel}. Use fs_search or fs_list to find it.")
                } else {
                    format!("No such file: {rel}. Did you mean:\n{}", near.join("\n"))
                });
            }
            Err(e) => return ToolOutput::err(format!("{rel} cannot be read as text ({e}).")),
        };
        let lines: Vec<&str> = text.lines().collect();
        let window = st.opts.view_lines;
        let start = input
            .get("line")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        if start > lines.len().max(1) {
            return ToolOutput::err(format!(
                "{rel} has {} lines; line {start} is past its end.",
                lines.len()
            ));
        }
        let whole = start == 1 && lines.len() <= window + window / 2;
        let end = match input.get("end_line").and_then(Value::as_u64) {
            Some(e) => (e as usize)
                .clamp(start, lines.len())
                .min(start + window * 2 - 1),
            None if whole => lines.len(),
            None => (start + window - 1).min(lines.len()),
        };
        let body = numbered(&lines[start - 1..end], start);
        let footer = if end < lines.len() {
            format!(
                "[lines {start}-{end} of {}; view from line {} for more]",
                lines.len(),
                end + 1
            )
        } else {
            format!("[end of file, {} lines]", lines.len())
        };
        ToolOutput::ok(format!("{rel}\n{body}\n{footer}"))
    }

    fn apply(
        &self,
        rel: &str,
        path: &Path,
        before: Option<&str>,
        after: &str,
    ) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::write(path, after).map_err(|e| format!("Writing {rel} failed: {e}"))?;
        let mut st = self.0.borrow_mut();
        if let Some(err) = st.syntax_error(rel, after) {
            // Only refuse an edit that breaks a file that was fine.
            let was_ok = before.is_none_or(|b| st.syntax_error(rel, b).is_none());
            if was_ok {
                match before {
                    Some(b) => {
                        let _ = fs::write(path, b);
                    }
                    None => {
                        let _ = fs::remove_file(path);
                    }
                }
                return Err(format!("Not applied: the result would not parse, so {rel} was left as it was.\n{err}\nCheck the indentation and brackets of your new text and try again."));
            }
        }
        Ok(())
    }

    fn edit(&self, input: &Value) -> ToolOutput {
        let rel = s(input, "path").to_string();
        let (old, new) = (s(input, "old"), s(input, "new"));
        let path = match self.0.borrow().resolve(&rel) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let Ok(text) = fs::read_to_string(&path) else {
            return ToolOutput::err(format!(
                "No such file: {rel}. Use fs_write to create a file."
            ));
        };
        if old.is_empty() {
            return ToolOutput::err("`old` is empty. Give the exact text to replace, or use fs_write to replace the whole file.");
        }
        if old == new {
            return ToolOutput::err("`old` and `new` are the same, so nothing would change.");
        }
        match find_edit(&text, old, new) {
            EditMatch::Found { start, end, replacement, how } => {
                let updated = format!("{}{}{}", &text[..start], replacement, &text[end..]);
                if let Err(e) = self.apply(&rel, &path, Some(&text), &updated) {
                    return ToolOutput::err(e);
                }
                let first = text[..start].matches('\n').count() + 1;
                let lines: Vec<&str> = updated.lines().collect();
                let last = (first + replacement.lines().count().max(1) - 1).min(lines.len());
                let (a, b) = (first.saturating_sub(4).max(1), (last + 3).min(lines.len()));
                let how = if how.is_empty() { String::new() } else { format!(" (matched {how})") };
                ToolOutput::ok(format!("Edited {rel}{how}. It now reads:\n{}", numbered(&lines[a - 1..b], a)))
            }
            EditMatch::Ambiguous(at) => ToolOutput::err(format!(
                "`old` occurs {} times in {rel} (at lines {}). Add surrounding lines to `old` so it matches one place.",
                at.len(),
                at.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")
            )),
            EditMatch::Missing(Some((line, region))) => ToolOutput::err(format!("`old` was not found in {rel}. The closest text is at line {line}:\n{region}\nCopy the exact text from there (without the line numbers) into `old`.")),
            EditMatch::Missing(None) => ToolOutput::err(format!("`old` was not found in {rel}, and nothing in the file resembles it. View the file and copy the text to replace exactly.")),
        }
    }

    fn write(&self, input: &Value) -> ToolOutput {
        let rel = s(input, "path").to_string();
        let content = s(input, "content");
        let path = match self.0.borrow().resolve(&rel) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        if path.is_dir() {
            return ToolOutput::err(format!("{rel} is a directory."));
        }
        let before = fs::read_to_string(&path).ok();
        if before.as_deref() == Some(content) {
            return ToolOutput::ok(format!("{rel} already has exactly this content."));
        }
        let content = if content.ends_with('\n') || content.is_empty() {
            content.to_string()
        } else {
            format!("{content}\n")
        };
        if let Err(e) = self.apply(&rel, &path, before.as_deref(), &content) {
            return ToolOutput::err(e);
        }
        let n = content.lines().count();
        ToolOutput::ok(match before {
            Some(b) => format!("Replaced {rel} ({} lines, was {}).", n, b.lines().count()),
            None => format!("Created {rel} ({n} lines)."),
        })
    }

    fn shell(&self, input: &Value) -> ToolOutput {
        let command = s(input, "command");
        if command.trim().is_empty() {
            return ToolOutput::err("Give a `command` to run.");
        }
        let default_timeout = self.0.borrow().opts.shell_timeout_s;
        let timeout = input
            .get("timeout_s")
            .and_then(Value::as_u64)
            .unwrap_or(default_timeout)
            .clamp(1, 600);
        let r = self.exec(command, timeout);
        let mut out = match (r.code, r.timed_out) {
            (_, true) => format!("timed out after {timeout} s (the command was stopped)\n"),
            (Some(c), _) => format!("exit code {c}\n"),
            (None, _) => "the command was killed by a signal\n".to_string(),
        };
        let body = r.combined();
        out.push_str(if body.trim().is_empty() {
            "(no output)"
        } else {
            body.trim_end()
        });
        ToolOutput {
            content: vec![hk_kernel::Part::text(out)],
            is_error: r.timed_out,
        }
    }

    fn code_locate(&self, input: &Value) -> ToolOutput {
        let query = s(input, "query");
        let mut st = self.0.borrow_mut();
        let Some(e) = st.engine() else {
            return ToolOutput::err(
                "The code index is not available for this workspace. Use fs_search.",
            );
        };
        let r = e.locate(
            query,
            &LocateOptions {
                max_files: 10,
                max_units: 12,
            },
        );
        if r.files.is_empty() {
            return ToolOutput::ok(
                "Nothing in the code index matches. Try fs_search with a term from the code.",
            );
        }
        let mut out = String::from("Files, most relevant first:\n");
        for f in &r.files {
            out.push_str(&format!(
                "{}{}\n",
                f.path,
                if f.is_test { "  (test)" } else { "" }
            ));
        }
        if !r.units.is_empty() {
            out.push_str("\nDefinitions, most relevant first:\n");
            for u in &r.units {
                out.push_str(&format!("{}:{}  {}\n", u.path, u.start_line, u.signature));
            }
        }
        ToolOutput::ok(out)
    }

    fn code_symbol(&self, input: &Value) -> ToolOutput {
        let name = s(input, "name");
        let mut st = self.0.borrow_mut();
        let Some(e) = st.engine() else {
            return ToolOutput::err(
                "The code index is not available for this workspace. Use fs_search.",
            );
        };
        let hits = e.symbol(name, 6);
        if hits.is_empty() {
            return ToolOutput::ok(format!(
                "No definition named `{name}` in the code index. Try fs_search."
            ));
        }
        let mut out = String::new();
        for (i, u) in hits.iter().enumerate() {
            if i == 0 || hits.len() <= 2 {
                match e.slice(&u.id, SliceForm::Body, Some(1_200)) {
                    Ok(sl) => {
                        let lines: Vec<&str> = sl.text.lines().collect();
                        out.push_str(&format!(
                            "{} (lines {}-{}){}\n{}\n\n",
                            u.path,
                            sl.start_line,
                            sl.end_line,
                            if sl.truncated { ", shortened" } else { "" },
                            numbered(&lines, sl.start_line as usize)
                        ));
                    }
                    Err(_) => {
                        out.push_str(&format!("{}:{}  {}\n", u.path, u.start_line, u.signature))
                    }
                }
            } else {
                out.push_str(&format!(
                    "also: {}:{}  {}\n",
                    u.path, u.start_line, u.signature
                ));
            }
        }
        ToolOutput::ok(out.trim_end().to_string())
    }
}

impl ToolSet for Workspace {
    fn defs(&self) -> Vec<ToolDef> {
        let o = self.0.borrow().opts.clone();
        let obj = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false });
        let mut defs = vec![
            ToolDef::new("fs_list", "List the files of the workspace, or of one directory (`dir`). Build output and dependencies are left out.", obj(json!({ "dir": { "type": "string" } }), &[])).read_only(),
            ToolDef::new(
                "fs_search",
                "Search file contents for text. Returns `path:line: text` for each match (at most 60). The text is matched as written; set `regex` to true to use a regular expression. Give `dir` to search one directory or file.",
                obj(json!({ "query": { "type": "string", "minLength": 1 }, "dir": { "type": "string" }, "regex": { "type": "boolean" } }), &["query"]),
            )
            .read_only(),
            ToolDef::new(
                "fs_view",
                &format!("Show a file with line numbers. A short file is shown whole; a long one {} lines at a time starting at `line` (default 1), up to `end_line` when given.", o.view_lines),
                obj(json!({ "path": { "type": "string", "minLength": 1 }, "line": { "type": "integer", "minimum": 1 }, "end_line": { "type": "integer", "minimum": 1 } }), &["path"]),
            )
            .read_only(),
        ];
        if o.code_index {
            defs.push(ToolDef::new("code_locate", "Find the files and definitions a description is about (an issue, an error message, a feature). Use it first when you do not know where something is.", obj(json!({ "query": { "type": "string", "minLength": 1 } }), &["query"])).read_only());
            defs.push(ToolDef::new("code_symbol", "Show the definition of a function, class or method by name (`parse`, `Order.total`), with its source.", obj(json!({ "name": { "type": "string", "minLength": 1 } }), &["name"])).read_only());
        }
        if !o.read_only {
            defs.push(ToolDef::new(
                "fs_edit",
                "Replace one piece of a file: `old` is the text that is there now, `new` is what replaces it. `old` must identify one place; include a few surrounding lines. Copy `old` from fs_view without the line numbers.",
                obj(json!({ "path": { "type": "string", "minLength": 1 }, "old": { "type": "string" }, "new": { "type": "string" } }), &["path", "old", "new"]),
            ));
            defs.push(ToolDef::new("fs_write", "Create a file, or replace a whole file, with `content`. For a small change to an existing file use fs_edit.", obj(json!({ "path": { "type": "string", "minLength": 1 }, "content": { "type": "string" } }), &["path", "content"])));
            if o.shell {
                defs.push(ToolDef::new(
                    "shell",
                    &format!("Run a shell command in the workspace root and return its exit code and output. Use it to run tests and programs. Commands stop after {} seconds unless `timeout_s` says otherwise. Edit files with fs_edit or fs_write, not with the shell. {}", o.shell_timeout_s, self.0.borrow().sandbox.describe()),
                    obj(json!({ "command": { "type": "string", "minLength": 1 }, "timeout_s": { "type": "integer", "minimum": 1 } }), &["command"]),
                ));
            }
        }
        defs
    }

    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        match name {
            "fs_list" => self.list(input),
            "fs_search" => self.search(input),
            "fs_view" => self.view(input),
            "fs_edit" => self.edit(input),
            "fs_write" => self.write(input),
            "shell" => self.shell(input),
            "code_locate" => self.code_locate(input),
            "code_symbol" => self.code_symbol(input),
            _ => ToolOutput::err(format!("Unknown tool: {name}")),
        }
    }

    fn touch(&self, name: &str, input: &Value) -> Option<Touch> {
        let st = self.0.borrow();
        let rel = st.resolve(s(input, "path")).ok().map(|p| st.rel(&p))?;
        match name {
            "fs_edit" | "fs_write" => Some(Touch::Write(rel)),
            "fs_view" => {
                let lines = fs::read_to_string(st.root.join(&rel))
                    .map(|t| t.lines().count())
                    .unwrap_or(0);
                let start = input.get("line").and_then(Value::as_u64).unwrap_or(1);
                if start <= 1
                    && input.get("end_line").is_none()
                    && lines <= st.opts.view_lines + st.opts.view_lines / 2
                {
                    Some(Touch::Read(rel))
                } else {
                    Some(Touch::ReadPart {
                        key: rel,
                        part: format!(
                            "{start}-{}",
                            input.get("end_line").and_then(Value::as_u64).unwrap_or(0)
                        ),
                    })
                }
            }
            _ => None,
        }
    }
}

impl Environment for Workspace {
    fn name(&self) -> String {
        // The journal records which sandbox the run's commands ran in.
        self.0.borrow().name.clone()
    }

    fn observe(&mut self) -> String {
        let files = self.files();
        if files.is_empty() {
            return "The workspace is empty.".into();
        }
        if files.len() <= 40 {
            return format!("Files in the workspace:\n{}", files.join("\n"));
        }
        let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
        for f in &files {
            let top = f
                .split_once('/')
                .map(|(d, _)| format!("{d}/"))
                .unwrap_or_else(|| f.clone());
            *dirs.entry(top).or_default() += 1;
        }
        let shown: Vec<String> = dirs
            .iter()
            .take(40)
            .map(|(d, n)| {
                if d.ends_with('/') {
                    format!("{d} ({n} files)")
                } else {
                    d.clone()
                }
            })
            .collect();
        format!(
            "The workspace has {} files. Top level:\n{}",
            files.len(),
            shown.join("\n")
        )
    }

    /// A snapshot of the tree as a git tree object (needs a git repository).
    fn snapshot(&mut self) -> Option<String> {
        let root = self.root();
        if !root.join(".git").exists() {
            return None;
        }
        let index = root.join(".harness").join("tmp").join("snapshot.index");
        fs::create_dir_all(index.parent()?).ok()?;
        let _ = fs::remove_file(&index);
        let r = run_shell(&root, &format!("GIT_INDEX_FILE='{}' git add -A -- . ':!.harness' ':!.harnesskit' && GIT_INDEX_FILE='{}' git write-tree", index.display(), index.display()), 60);
        let tree = r.stdout.trim().lines().last()?.trim().to_string();
        if r.code == Some(0) && tree.len() >= 40 {
            Some(tree)
        } else {
            None
        }
    }

    fn restore(&mut self, handle: &str) -> bool {
        let root = self.root();
        if !handle.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        }
        run_shell(&root, &format!("git checkout {handle} -- ."), 60).code == Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_matching_is_forgiving_but_never_guesses() {
        let file = "def total(items):\n    s = 0\n    for i in items:\n        s += i.price   \n    return s\n\nx = 1\nx = 1\n";
        // Exact.
        assert!(matches!(
            find_edit(file, "    s = 0\n", "    s = 0.0\n"),
            EditMatch::Found { how: "", .. }
        ));
        // Trailing whitespace differs.
        match find_edit(
            file,
            "        s += i.price\n    return s",
            "        s += i.price * i.qty\n    return s",
        ) {
            EditMatch::Found {
                how, replacement, ..
            } => {
                assert_eq!(how, "ignoring trailing whitespace");
                assert!(replacement.starts_with("        s += i.price * i.qty"));
            }
            other => panic!("{other:?}"),
        }
        // Indentation differs: the replacement is re-indented to the file's.
        match find_edit(
            file,
            "for i in items:\n    s += i.price",
            "for i in items:\n    s += i.price * 2",
        ) {
            EditMatch::Found {
                how,
                replacement,
                start,
                ..
            } => {
                assert_eq!(how, "ignoring indentation");
                assert_eq!(replacement, "    for i in items:\n        s += i.price * 2");
                assert_eq!(&file[start..start + 7], "    for");
            }
            other => panic!("{other:?}"),
        }
        // Two places: say where, do not pick one.
        assert_eq!(
            find_edit(file, "x = 1", "x = 2"),
            EditMatch::Ambiguous(vec![7, 8])
        );
        // Not there: show the closest text.
        match find_edit(file, "    for i in item:\n        s += i.price", "x") {
            EditMatch::Missing(Some((line, region))) => {
                assert_eq!(line, 3);
                assert!(region.contains("for i in items:"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            find_edit(file, "nothing like this", "x"),
            EditMatch::Missing(None)
        );
        // Escaped newlines.
        assert!(matches!(
            find_edit(
                file,
                "    s = 0\\n    for i in items:",
                "    s = 1\\n    for i in items:"
            ),
            EditMatch::Found { .. }
        ));
    }
}
