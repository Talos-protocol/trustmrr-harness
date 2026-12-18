//! The project's hooks: built-in policy, claims on the board, commands from `harnesskit.toml`,
//! and functions in the host language. One set, built once from the config, fires in an
//! embedded run, in host mode and in the agents' own tools (`harnesskit hook`).
//!
//! Every hook sees a tool call in the harness's terms: `fs_edit` / `fs_write` with a `path`,
//! `shell` with a `command`. The native-hook command maps an agent's own tools onto these
//! (Claude Code's `Edit` is `fs_edit`, its `Bash` is `shell`), so a rule written once covers
//! every agent.

use crate::board::{covers, file_resource, now_ms, Board, Claimed};
use crate::config::{Config, HookDecl};
use globset::{Glob, GlobSet, GlobSetBuilder};
use hk_kernel::hooks::{tool_matches, Event, Hook, HookResult};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// Shell commands, parsed enough to see what they write

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ShellInfo {
    /// Each simple command: its name (basename) and arguments.
    pub commands: Vec<(String, Vec<String>)>,
    /// `NAME=value` prefixes and exports.
    pub assignments: Vec<String>,
    /// Paths the command writes (redirections and file-writing commands).
    pub writes: Vec<String>,
}

fn split_words(cmd: &str) -> Vec<Vec<String>> {
    // Words, grouped into simple commands at ; & | && || and newlines. Quotes are honoured;
    // `$(...)` and backticks are kept inside the word.
    let mut groups: Vec<Vec<String>> = vec![Vec::new()];
    let mut cur = String::new();
    let mut has = false;
    let mut chars = cmd.chars().peekable();
    let mut quote: Option<char> = None;
    let push = |groups: &mut Vec<Vec<String>>, cur: &mut String, has: &mut bool| {
        if *has {
            groups.last_mut().unwrap().push(std::mem::take(cur));
            *has = false;
        }
    };
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        if n != '\n' {
                            cur.push(n);
                            has = true;
                        }
                    }
                }
                ' ' | '\t' => push(&mut groups, &mut cur, &mut has),
                ';' | '\n' | '&' | '|' | '(' | ')' => {
                    push(&mut groups, &mut cur, &mut has);
                    if c == '&' && chars.peek() == Some(&'>') {
                        // &> file: a redirection, not a separator.
                        cur.push('&');
                        has = true;
                        continue;
                    }
                    while matches!(chars.peek(), Some('&') | Some('|')) {
                        chars.next();
                    }
                    if !groups.last().unwrap().is_empty() {
                        groups.push(Vec::new());
                    }
                }
                '>' | '<' => {
                    // A redirection operator is its own word (`2>`, `>>`, `&>`).
                    let digits_before =
                        !cur.is_empty() && cur.chars().all(|d| d.is_ascii_digit() || d == '&');
                    if !digits_before {
                        push(&mut groups, &mut cur, &mut has);
                    }
                    cur.push(c);
                    while matches!(chars.peek(), Some('>') | Some('&') | Some('|')) {
                        cur.push(chars.next().unwrap());
                    }
                    has = true;
                    push(&mut groups, &mut cur, &mut has);
                }
                _ => {
                    cur.push(c);
                    has = true;
                }
            },
        }
    }
    push(&mut groups, &mut cur, &mut has);
    groups.into_iter().filter(|g| !g.is_empty()).collect()
}

fn is_assignment(w: &str) -> bool {
    match w.find('=') {
        Some(i) if i > 0 => {
            w[..i]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !w.starts_with(|c: char| c.is_ascii_digit())
        }
        _ => false,
    }
}

pub fn analyze_shell(cmd: &str) -> ShellInfo {
    let mut info = ShellInfo::default();
    analyze_into(cmd, &mut info, 0);
    info
}

fn analyze_into(cmd: &str, info: &mut ShellInfo, depth: usize) {
    for words in split_words(cmd) {
        let mut i = 0;
        let mut args: Vec<String> = Vec::new();
        let mut name: Option<String> = None;
        while i < words.len() {
            let w = &words[i];
            if w.starts_with('>')
                || w.ends_with(">>")
                || w.ends_with('>')
                    && w.chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit() || c == '&')
            {
                if let Some(t) = words.get(i + 1) {
                    if !t.starts_with('&')
                        && t != "/dev/null"
                        && t != "/dev/stderr"
                        && t != "/dev/stdout"
                    {
                        info.writes.push(t.clone());
                    }
                }
                i += 2;
                continue;
            }
            if w.starts_with('<') {
                i += 2;
                continue;
            }
            if name.is_none() && is_assignment(w) {
                info.assignments.push(w[..w.find('=').unwrap()].to_string());
                i += 1;
                continue;
            }
            if name.is_none() {
                name = Some(
                    Path::new(w)
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| w.clone()),
                );
            } else {
                args.push(w.clone());
            }
            i += 1;
        }
        let Some(mut n) = name else { continue };
        // Wrappers: the real command follows.
        while matches!(
            n.as_str(),
            "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "nice" | "xargs"
        ) && !args.is_empty()
        {
            let mut k = 0;
            while k < args.len() && (args[k].starts_with('-') || is_assignment(&args[k])) {
                if is_assignment(&args[k]) {
                    info.assignments
                        .push(args[k][..args[k].find('=').unwrap()].to_string());
                }
                k += 1;
            }
            if k >= args.len() {
                break;
            }
            n = Path::new(&args[k])
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            args = args[k + 1..].to_vec();
        }
        if matches!(n.as_str(), "export" | "declare" | "typeset") {
            for a in &args {
                if is_assignment(a) {
                    info.assignments.push(a[..a.find('=').unwrap()].to_string());
                }
            }
        }
        if matches!(n.as_str(), "sh" | "bash" | "zsh" | "dash") && depth < 3 {
            if let Some(p) = args
                .iter()
                .position(|a| a.starts_with('-') && a.contains('c'))
            {
                if let Some(inner) = args.get(p + 1) {
                    analyze_into(inner, info, depth + 1);
                }
            }
        }
        let operands: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        match n.as_str() {
            "rm" | "rmdir" | "touch" | "truncate" | "shred" | "chmod" | "chown" | "mkdir"
            | "unlink" => {
                let skip = usize::from(matches!(n.as_str(), "chmod" | "chown"));
                info.writes
                    .extend(operands.iter().skip(skip).map(|s| s.to_string()));
            }
            "mv" => info.writes.extend(operands.iter().map(|s| s.to_string())),
            "cp" | "install" | "ln" | "rsync" => {
                if let Some(last) = operands.last() {
                    info.writes.push(last.to_string());
                }
            }
            "tee" => info.writes.extend(operands.iter().map(|s| s.to_string())),
            "sed" | "perl"
                if args.iter().any(|a| {
                    a == "-i" || a.starts_with("-i") || a == "--in-place" || a.starts_with("-pi")
                }) =>
            {
                // sed -i 's/a/b/' file…: the files are the operands after the script.
                info.writes
                    .extend(operands.iter().skip(1).map(|s| s.to_string()));
            }
            "dd" => {
                for a in &args {
                    if let Some(f) = a.strip_prefix("of=") {
                        info.writes.push(f.to_string());
                    }
                }
            }
            "git" => {
                if let Some(sub) = operands.first() {
                    if matches!(sub.as_str(), "checkout" | "restore") {
                        if let Some(p) = args.iter().position(|a| a == "--") {
                            info.writes.extend(args[p + 1..].iter().cloned());
                        }
                    }
                }
            }
            _ => {}
        }
        info.commands.push((n, args));
    }
}

const HOOK_SKIP_ENV: &[&str] = &[
    "HUSKY",
    "HUSKY_SKIP_HOOKS",
    "HUSKY_SKIP_INSTALL",
    "SKIP",
    "PRE_COMMIT_ALLOW_NO_CONFIG",
    "LEFTHOOK",
    "LEFTHOOK_EXCLUDE",
    "LEFTHOOK_SKIP",
    "OVERCOMMIT_DISABLE",
    "NO_VERIFY",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
];

/// Why a command skips hooks or checks, pushes, or rewrites history; None when it does not.
pub fn bypass_reason(command: &str) -> Option<String> {
    if command.to_lowercase().contains("core.hookspath") {
        return Some("it changes core.hooksPath".into());
    }
    let a = analyze_shell(command);
    for n in &a.assignments {
        if HOOK_SKIP_ENV.contains(&n.as_str())
            || n.starts_with("SKIP_")
            || n.starts_with("GIT_CONFIG_KEY_")
            || n.starts_with("GIT_CONFIG_VALUE_")
        {
            return Some(format!("setting {n} skips hooks or checks"));
        }
    }
    for (name, args) in &a.commands {
        if args
            .iter()
            .any(|x| x == "--no-verify" || x.starts_with("--no-verify="))
        {
            return Some("--no-verify skips hooks".into());
        }
        if name == "git" {
            if let Some(r) = git_bypass(args) {
                return Some(r);
            }
        }
    }
    for w in &a.writes {
        let p = w.trim_start_matches("./");
        if p == ".git" || p.starts_with(".git/") || p.contains("/.git/") {
            return Some(format!("it writes {w}, inside .git/"));
        }
    }
    None
}

fn git_bypass(args: &[String]) -> Option<String> {
    let mut k = 0;
    while k < args.len() && args[k].starts_with('-') {
        let a = &args[k];
        k += if matches!(
            a.as_str(),
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            2
        } else {
            1
        };
    }
    let sub = args.get(k).map(String::as_str).unwrap_or("");
    let rest = &args[(k + 1).min(args.len())..];
    match sub {
        "push" => return Some("pushing is not allowed; a person pushes".into()),
        "rebase" | "filter-branch" | "filter-repo" => {
            return Some(format!("git {sub} rewrites history"))
        }
        "reset" if rest.iter().any(|x| x == "--hard") => {
            return Some("git reset --hard discards work".into())
        }
        _ => {}
    }
    if rest.iter().any(|x| x.starts_with("--force")) {
        return Some(format!("git {sub} --force is not allowed"));
    }
    if sub == "commit" {
        let mut i = 0;
        while i < rest.len() {
            let a = &rest[i];
            if a == "--" {
                break;
            }
            if a == "--amend" {
                return Some("git commit --amend rewrites history".into());
            }
            if a.starts_with("--") {
                if !a.contains('=')
                    && [
                        "--message",
                        "--file",
                        "--reuse-message",
                        "--reedit-message",
                        "--template",
                        "--author",
                        "--date",
                        "--trailer",
                        "--fixup",
                        "--squash",
                        "--cleanup",
                        "--pathspec-from-file",
                    ]
                    .contains(&a.as_str())
                {
                    i += 1;
                }
                i += 1;
                continue;
            }
            if a.starts_with('-') && a.len() > 1 {
                for (j, ch) in a.chars().enumerate().skip(1) {
                    if ch == 'n' {
                        return Some("git commit -n skips hooks".into());
                    }
                    if "mFCct".contains(ch) {
                        if j == a.len() - 1 {
                            i += 1;
                        }
                        break;
                    }
                    if "uS".contains(ch) {
                        break;
                    }
                }
            }
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// What a tool call does

#[derive(Debug, Clone, PartialEq)]
pub enum CallKind {
    /// Changes these paths (workspace-relative when inside the workspace).
    Write(Vec<String>),
    Shell(String),
    Read,
    Other,
}

/// A path as the policy sees it: relative to the workspace when inside it. Symlinks in the
/// existing part of the path are resolved (on macOS `/var` is `/private/var`), `..` is folded.
pub fn rel_path(root: &Path, p: &str) -> String {
    let pb = PathBuf::from(p);
    let abs = if pb.is_absolute() { pb } else { root.join(pb) };
    let mut norm = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                norm.pop();
            }
            std::path::Component::CurDir => {}
            other => norm.push(other),
        }
    }
    let resolved = canon_lenient(&norm);
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    for (path, base) in [
        (&resolved, canon_root.as_path()),
        (&norm, root),
        (&norm, canon_root.as_path()),
    ] {
        if let Ok(r) = path.strip_prefix(base) {
            return r.to_string_lossy().replace('\\', "/");
        }
    }
    resolved.to_string_lossy().to_string()
}

/// Canonicalize the longest existing prefix of a path and append the rest.
fn canon_lenient(p: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (
            cur.file_name().map(|f| f.to_os_string()),
            cur.parent().map(Path::to_path_buf),
        ) {
            (Some(f), Some(parent)) => {
                rest.push(f);
                cur = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// A harness tool call's kind. `fs_edit`/`fs_write` write their `path`; `shell` runs its `command`.
pub fn classify(root: &Path, tool: &str, input: &Value, read_only: bool) -> CallKind {
    if tool == "shell" {
        return CallKind::Shell(
            input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
    }
    if read_only {
        return CallKind::Read;
    }
    let paths: Vec<String> = ["path", "file_path", "file", "target"]
        .iter()
        .filter_map(|k| input.get(*k).and_then(Value::as_str))
        .map(|p| rel_path(root, p))
        .collect();
    if !paths.is_empty()
        && (tool.starts_with("fs_") || tool.contains("edit") || tool.contains("write"))
    {
        return CallKind::Write(paths);
    }
    CallKind::Other
}

// ---------------------------------------------------------------------------------------------
// Built-in policy

/// HarnessKit's and the agents' own configuration: an agent changing its guard is tampering.
pub fn is_config_path(p: &str) -> bool {
    let p = p.trim_start_matches("./");
    const EXACT: &[&str] = &[
        "harnesskit.toml",
        ".mcp.json",
        ".cursor/mcp.json",
        ".cursor/hooks.json",
        ".agents/mcp_config.json",
        ".agents/hooks.json",
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".github/mcp.json",
        ".gemini/settings.json",
    ];
    const DIRS: &[&str] = &[
        ".harness/hooks",
        ".harness/memory",
        ".harness/runs",
        ".codex",
        ".devin",
        ".github/hooks",
    ];
    EXACT.contains(&p)
        || DIRS
            .iter()
            .any(|d| p == *d || p.starts_with(&format!("{d}/")))
}

pub struct Policy {
    pub root: PathBuf,
    protect: GlobSet,
    protect_list: Vec<String>,
    pub no_bypass: bool,
    pub config_guard: bool,
    pub redact: bool,
    gate: hk_memory::GateConfig,
}

impl Policy {
    pub fn new(root: &Path, c: &Config) -> Result<Policy, String> {
        let mut b = GlobSetBuilder::new();
        for p in &c.policy.protect {
            b.add(Glob::new(p).map_err(|e| format!("policy.protect \"{p}\": {e}"))?);
            if !p.contains('*') {
                b.add(
                    Glob::new(&format!("{}/**", p.trim_end_matches('/')))
                        .map_err(|e| e.to_string())?,
                );
            }
        }
        Ok(Policy {
            root: root.to_path_buf(),
            protect: b.build().map_err(|e| e.to_string())?,
            protect_list: c.policy.protect.clone(),
            no_bypass: c.policy.no_bypass,
            config_guard: c.policy.config_guard,
            redact: c.policy.redact_secrets,
            gate: hk_memory::GateConfig::default().with_env_secrets(std::env::vars()),
        })
    }

    fn write_refusal(&self, path: &str) -> Option<String> {
        let inside = !path.starts_with('/') && !path.starts_with("..");
        if inside && self.config_guard && is_config_path(path) {
            return Some(format!("{path} is HarnessKit or agent configuration; agents do not change it (a person edits it)."));
        }
        if inside && self.protect.is_match(path) {
            return Some(format!(
                "{path} is protected in harnesskit.toml (policy.protect: {}).",
                self.protect_list.join(", ")
            ));
        }
        None
    }

    /// Why this call must not run, if it must not.
    pub fn judge(&self, kind: &CallKind) -> Option<String> {
        match kind {
            CallKind::Write(paths) => paths.iter().find_map(|p| self.write_refusal(p)),
            CallKind::Shell(cmd) => {
                if self.no_bypass {
                    if let Some(r) = bypass_reason(cmd) {
                        return Some(format!("Commands that skip hooks or checks, push, or rewrite history are not allowed ({r})."));
                    }
                }
                analyze_shell(cmd)
                    .writes
                    .iter()
                    .map(|w| rel_path(&self.root, w))
                    .find_map(|p| {
                        self.write_refusal(&p)
                            .map(|r| format!("This command writes {p}: {r}"))
                    })
            }
            _ => None,
        }
    }

    pub fn redact_text(&self, text: &str) -> Option<String> {
        if !self.redact {
            return None;
        }
        let out = hk_memory::gate::redact(text, &self.gate);
        (out != text).then_some(out)
    }
}

pub struct PolicyHook(pub Rc<Policy>);

impl Hook for PolicyHook {
    fn id(&self) -> &str {
        "policy"
    }
    fn wants(&self, event: Event, _: &Value) -> bool {
        matches!(event, Event::BeforeTool | Event::AfterTool)
    }
    fn call(&mut self, event: Event, p: &Value) -> Result<HookResult, String> {
        let tool = p.get("tool").and_then(Value::as_str).unwrap_or("");
        let input = p.get("input").cloned().unwrap_or(Value::Null);
        if event == Event::AfterTool {
            return Ok(
                match self
                    .0
                    .redact_text(p.get("output").and_then(Value::as_str).unwrap_or(""))
                {
                    Some(o) => HookResult {
                        output: Some(o),
                        ..Default::default()
                    },
                    None => HookResult::allow(),
                },
            );
        }
        let kind = classify(
            &self.0.root,
            tool,
            &input,
            p.get("read_only").and_then(Value::as_bool).unwrap_or(false),
        );
        Ok(match self.0.judge(&kind) {
            Some(r) => HookResult::deny(r),
            None => HookResult::allow(),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Claims: an agent cannot change a file another agent is changing

pub struct Claims {
    pub board: Board,
    pub root: PathBuf,
    pub owner: String,
    pub label: String,
    /// `block` or `warn`.
    pub mode: String,
    pub lease_ms: i64,
}

impl Claims {
    /// Check the paths a call writes, and hold them for this agent when they are free.
    pub fn judge(&self, paths: &[String]) -> HookResult {
        let now = now_ms();
        let mut warnings = Vec::new();
        for p in paths {
            if p.starts_with('/') || p.starts_with("..") || p.starts_with(".harness/") {
                continue;
            }
            let res = file_resource(p);
            match self
                .board
                .claim(&res, &self.owner, &self.label, None, self.lease_ms, now)
            {
                Ok(Claimed::Held(_)) => {}
                Ok(Claimed::Taken(c)) => {
                    if self.mode == "block" {
                        return HookResult::deny(Board::refusal(&c[0], p, now));
                    }
                    warnings.push(Board::heads_up(&c[0], p, now));
                }
                Err(_) => {} // the board is advisory: an unreadable board never blocks work
            }
        }
        if warnings.is_empty() {
            HookResult::allow()
        } else {
            HookResult::context(warnings.join("\n"))
        }
    }
}

pub struct ClaimsHook(pub Rc<Claims>);

impl Hook for ClaimsHook {
    fn id(&self) -> &str {
        "claims"
    }
    fn wants(&self, event: Event, _: &Value) -> bool {
        event == Event::BeforeTool
    }
    fn call(&mut self, _: Event, p: &Value) -> Result<HookResult, String> {
        let tool = p.get("tool").and_then(Value::as_str).unwrap_or("");
        let input = p.get("input").cloned().unwrap_or(Value::Null);
        let kind = classify(
            &self.0.root,
            tool,
            &input,
            p.get("read_only").and_then(Value::as_bool).unwrap_or(false),
        );
        let paths = match kind {
            CallKind::Write(p) => p,
            CallKind::Shell(c) => analyze_shell(&c)
                .writes
                .iter()
                .map(|w| rel_path(&self.0.root, w))
                .collect(),
            _ => return Ok(HookResult::allow()),
        };
        Ok(self.0.judge(&paths))
    }
}

/// True when any live claim by another owner covers this path (for display).
pub fn claimed_by_other(board: &Board, path: &str, owner: &str) -> bool {
    board
        .claims(now_ms())
        .map(|cs| {
            cs.iter()
                .any(|c| c.owner != owner && covers(&c.resource, &file_resource(path)))
        })
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// Command hooks

pub struct CommandHook {
    pub id: String,
    pub decl: HookDecl,
    pub events: Vec<Event>,
    pub root: PathBuf,
    pub harness: String,
    pub run_id: String,
}

impl CommandHook {
    pub fn new(
        decl: &HookDecl,
        root: &Path,
        harness: &str,
        run_id: &str,
        index: usize,
    ) -> Result<CommandHook, String> {
        let events = decl
            .event
            .iter()
            .map(|e| Event::parse(e))
            .collect::<Result<Vec<_>, _>>()?;
        let id = decl.id.clone().unwrap_or_else(|| {
            let first = decl.command.split_whitespace().next().unwrap_or("hook");
            let base = Path::new(first)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "hook".into());
            format!("{base}#{index}")
        });
        Ok(CommandHook {
            id,
            decl: decl.clone(),
            events,
            root: root.to_path_buf(),
            harness: harness.into(),
            run_id: run_id.into(),
        })
    }
}

/// Run a command with JSON on stdin and a time limit; its stdout as JSON (empty: no decision).
pub fn run_json_command(
    command: &str,
    root: &Path,
    input: &Value,
    timeout: Duration,
    env: &[(&str, String)],
) -> Result<Value, String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start `{command}`: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "`{command}` took longer than {} ms",
                timeout.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = out_reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    // Exit 2 is the agents' convention for "refuse, with the reason on stderr".
    if status.code() == Some(2) {
        let reason = if err.trim().is_empty() {
            out.trim()
        } else {
            err.trim()
        };
        return Ok(
            json!({ "deny": if reason.is_empty() { format!("`{command}` refused this") } else { reason.to_string() } }),
        );
    }
    if !status.success() {
        return Err(format!(
            "`{command}` exited with {}: {}",
            status.code().unwrap_or(-1),
            err.trim().chars().take(400).collect::<String>()
        ));
    }
    let t = out.trim();
    if t.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(t).unwrap_or_else(|_| Value::String(t.to_string())))
}

impl Hook for CommandHook {
    fn id(&self) -> &str {
        &self.id
    }
    fn wants(&self, event: Event, payload: &Value) -> bool {
        self.events.contains(&event)
            && tool_matches(&self.decl.tools, payload)
            && (self.decl.harness.is_empty() || self.decl.harness.contains(&self.harness))
    }
    fn call(&mut self, event: Event, payload: &Value) -> Result<HookResult, String> {
        let input = json!({ "event": event.as_str(), "payload": payload, "harness": self.harness, "run_id": self.run_id, "root": self.root });
        let reply = run_json_command(
            &self.decl.command,
            &self.root,
            &input,
            Duration::from_millis(self.decl.timeout_ms),
            &[
                ("HK_EVENT", event.as_str().into()),
                ("HK_RUN_ID", self.run_id.clone()),
                ("HK_ROOT", self.root.display().to_string()),
            ],
        )?;
        HookResult::from_reply(event, reply)
    }
    fn fail_closed(&self) -> bool {
        self.decl.on_error == "deny"
    }
}

// ---------------------------------------------------------------------------------------------
// The project's hook set

/// Who the hooks act for: owner and label on the board.
#[derive(Clone)]
pub struct Actor {
    pub owner: String,
    pub label: String,
}

/// Every hook the project declares, in order: built-in policy, claims, then the config's commands.
pub fn project_hooks(
    root: &Path,
    c: &Config,
    harness: &str,
    run_id: &str,
    actor: Option<&Actor>,
) -> Result<Vec<Box<dyn Hook>>, String> {
    let mut hooks: Vec<Box<dyn Hook>> = vec![Box::new(PolicyHook(Rc::new(Policy::new(root, c)?)))];
    if let Some(a) = actor {
        if c.policy.claims != "off" && c.memory.mode != "off" {
            if let Ok(board) = Board::open(&c.memory_dir(root)) {
                hooks.push(Box::new(ClaimsHook(Rc::new(Claims {
                    board,
                    root: root.to_path_buf(),
                    owner: a.owner.clone(),
                    label: a.label.clone(),
                    mode: c.policy.claims.clone(),
                    lease_ms: (c.policy.lease_minutes.max(1) * 60_000) as i64,
                }))));
            }
        }
    }
    for (i, d) in c.hooks.iter().enumerate() {
        hooks.push(Box::new(CommandHook::new(d, root, harness, run_id, i + 1)?));
    }
    Ok(hooks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_writes_and_bypasses() {
        let a = analyze_shell(
            "echo hi > out.txt && cat a | tee -a log.txt; sed -i 's/a/b/' x.py y.py 2>/dev/null",
        );
        assert_eq!(a.writes, vec!["out.txt", "log.txt", "x.py", "y.py"]);
        assert_eq!(
            analyze_shell("bash -lc 'rm -rf build'").writes,
            vec!["build"]
        );
        assert_eq!(analyze_shell("cp a.txt .env").writes, vec![".env"]);
        assert_eq!(
            analyze_shell("python3 -m pytest -q").writes,
            Vec::<String>::new()
        );
        assert!(analyze_shell("grep -n -m 1 foo bar.txt").writes.is_empty());
        assert!(bypass_reason("git commit -nm 'x'").is_some());
        assert!(bypass_reason("git commit -m 'no -n here'").is_none());
        assert!(bypass_reason("HUSKY=0 git commit -m x").is_some());
        assert!(bypass_reason("git push origin main").is_some());
        assert!(bypass_reason("git -c core.hooksPath=/dev/null commit -m x").is_some());
        assert!(bypass_reason("echo x > .git/hooks/pre-commit").is_some());
        assert!(bypass_reason("git status && git diff").is_none());
        assert!(bypass_reason("sudo env SKIP_LINT=1 make").is_some());
    }

    #[test]
    fn policy_protects_config_and_declared_paths() {
        let dir = tempfile::tempdir().unwrap();
        let c = Config::parse("[policy]\nprotect = [\".env*\", \"migrations\"]\n").unwrap();
        let p = Policy::new(dir.path(), &c).unwrap();
        let w = |path: &str| {
            p.judge(&classify(
                dir.path(),
                "fs_edit",
                &json!({ "path": path }),
                false,
            ))
        };
        assert!(w(".env.local").is_some());
        assert!(w("migrations/001.sql").is_some());
        assert!(w(".claude/settings.json").is_some());
        assert!(
            w(&dir.path().join("harnesskit.toml").to_string_lossy()).is_some(),
            "absolute paths too"
        );
        assert!(w("src/app.py").is_none());
        let s = |cmd: &str| {
            p.judge(&classify(
                dir.path(),
                "shell",
                &json!({ "command": cmd }),
                false,
            ))
        };
        assert!(s("echo KEY=1 >> .env").is_some());
        assert!(s("rm -rf .harness/memory").is_some());
        assert!(s("pytest -q").is_none());
        std::env::set_var("HK_TEST_SECRET_TOKEN", "hk-very-secret-value-123456");
        let p = Policy::new(dir.path(), &c).unwrap();
        let r = p
            .redact_text("token is hk-very-secret-value-123456 ok")
            .unwrap();
        assert!(!r.contains("hk-very-secret-value-123456"), "{r}");
    }

    #[test]
    fn claims_block_another_agents_edit() {
        let dir = tempfile::tempdir().unwrap();
        let mk = |owner: &str, mode: &str| Claims {
            board: Board::open(&dir.path().join(".harness/memory")).unwrap(),
            root: dir.path().to_path_buf(),
            owner: owner.into(),
            label: owner.to_uppercase(),
            mode: mode.into(),
            lease_ms: 60_000,
        };
        let a = mk("a", "block");
        let b = mk("b", "block");
        assert!(!a.judge(&["src/x.py".into()]).denied());
        let r = b.judge(&["src/x.py".into()]);
        assert!(r.denied() && r.reason.unwrap().contains("another agent (A"));
        assert!(!b.judge(&["src/y.py".into()]).denied());
        let warn = mk("c", "warn").judge(&["src/x.py".into()]);
        assert!(!warn.denied() && warn.context.is_some());
    }

    #[test]
    fn command_hooks_speak_json_and_exit_2() {
        let dir = tempfile::tempdir().unwrap();
        let decl = HookDecl { event: vec!["before_tool".into()], command: "read x; case \"$x\" in *kubectl*) echo '{\"deny\": \"Deploys go through CI.\"}';; esac".into(), tools: vec!["shell".into()], harness: vec![], timeout_ms: 5_000, on_error: "allow".into(), id: Some("no-deploys".into()) };
        let mut h = CommandHook::new(&decl, dir.path(), "solve", "r1", 1).unwrap();
        let r = h
            .call(
                Event::BeforeTool,
                &json!({ "tool": "shell", "input": { "command": "kubectl apply -f x" } }),
            )
            .unwrap();
        assert!(r.denied() && r.reason.as_deref() == Some("Deploys go through CI."));
        assert!(h
            .call(
                Event::BeforeTool,
                &json!({ "tool": "shell", "input": { "command": "ls" } })
            )
            .unwrap()
            .is_empty());
        assert!(!h.wants(Event::BeforeTool, &json!({ "tool": "fs_edit" })));
        let decl2 = HookDecl {
            command: "echo 'no' >&2; exit 2".into(),
            id: None,
            ..decl.clone()
        };
        let mut h2 = CommandHook::new(&decl2, dir.path(), "solve", "r1", 2).unwrap();
        assert_eq!(
            h2.call(Event::BeforeTool, &json!({}))
                .unwrap()
                .reason
                .as_deref(),
            Some("no")
        );
        let slow = HookDecl {
            command: "sleep 2".into(),
            timeout_ms: 100,
            on_error: "deny".into(),
            ..decl
        };
        let mut h3 = CommandHook::new(&slow, dir.path(), "solve", "r1", 3).unwrap();
        assert!(h3
            .call(Event::BeforeTool, &json!({}))
            .unwrap_err()
            .contains("longer than 100 ms"));
        assert!(h3.fail_closed());
    }
}
