//! `harnesskit init --agent <agent>`, `harnesskit sync`, `harnesskit uninstall`: connect the
//! agents a project uses, inside the project only.
//!
//! For each agent it writes three things into the project's own config files:
//! - the MCP server (`harnesskit mcp`): host mode, shared memory and board tools;
//! - native hooks (`harnesskit hook`): the project's policy and claims on the agent's own
//!   tools, shared memory at session start and on each prompt, claims released at session end;
//! - the project's skills, compiled into the folder the agent reads them from.
//!
//! Entries are found again by name (`harnesskit`) and by command (`harnesskit hook`), so
//! running it twice changes nothing and `uninstall` removes exactly what it wrote. Other
//! servers, hooks and skills in the same files are left as they were.

use crate::config::{Config, CONFIG_FILE};
use crate::skills;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const SERVER: &str = "harnesskit";

#[derive(Debug, Clone, PartialEq)]
pub struct Launcher {
    pub command: String,
    pub args: Vec<String>,
}

impl Launcher {
    pub fn with(&self, extra: &[&str]) -> (String, Vec<String>) {
        let mut a = self.args.clone();
        a.extend(extra.iter().map(|s| s.to_string()));
        (self.command.clone(), a)
    }
    /// One shell command line.
    pub fn line(&self, extra: &[&str]) -> String {
        let q = |s: &str| {
            if s.chars()
                .all(|c| c.is_alphanumeric() || "-_./=:@%+".contains(c))
            {
                s.to_string()
            } else {
                format!("'{}'", s.replace('\'', "'\\''"))
            }
        };
        std::iter::once(self.command.as_str())
            .chain(self.args.iter().map(String::as_str))
            .chain(extra.iter().copied())
            .map(q)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// How the agents start `harnesskit` in this project: the way the project installed it.
/// `HARNESSKIT_LAUNCHER` (set by the npm and Python wrappers) wins; then a dev dependency in
/// package.json on `@hkkit/cli` (`npx --no-install harnesskit`, the package's command), then a Python project (`uv run` with a uv lock,
/// else `.venv/bin/harnesskit`), else this binary's own path.
pub fn detect_launcher(root: &Path) -> Launcher {
    if let Ok(l) = std::env::var("HARNESSKIT_LAUNCHER") {
        let mut parts = l.split_whitespace().map(String::from);
        if let Some(command) = parts.next() {
            return Launcher {
                command,
                args: parts.collect(),
            };
        }
    }
    if let Ok(t) = fs::read_to_string(root.join("package.json")) {
        if let Ok(pkg) = serde_json::from_str::<Value>(&t) {
            // `harnesskit` on npm is an unrelated package; ours is @hkkit/cli.
            if pkg.pointer("/devDependencies/@hkkit~1cli").is_some()
                || pkg.pointer("/dependencies/@hkkit~1cli").is_some()
            {
                return Launcher {
                    command: "npx".into(),
                    args: vec!["--no-install".into(), "harnesskit".into()],
                };
            }
        }
    }
    let py = fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default();
    if py.contains("harnesskit") || root.join(".venv/bin/harnesskit").exists() {
        if root.join("uv.lock").exists() {
            return Launcher {
                command: "uv".into(),
                args: vec!["run".into(), "--quiet".into(), "harnesskit".into()],
            };
        }
        return Launcher {
            command: ".venv/bin/harnesskit".into(),
            args: vec![],
        };
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "harnesskit".into());
    Launcher {
        command: exe,
        args: vec![],
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Format {
    Json,
    Toml,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum HookStyle {
    /// Claude Code's event → matcher → command lists (also Codex and Devin).
    Claude {
        matcher: &'static str,
        sessions: bool,
    },
    Cursor,
    Copilot,
    Antigravity,
}

pub struct HostSpec {
    pub id: &'static str,
    pub label: &'static str,
    mcp_file: &'static str,
    format: Format,
    /// The MCP root argument the agent expands.
    root_arg: Option<&'static str>,
    hooks_file: &'static str,
    style: HookStyle,
    pub skills: &'static str,
    pub note: &'static str,
}

pub const HOSTS: &[HostSpec] = &[
    HostSpec { id: "claude-code", label: "Claude Code", mcp_file: ".mcp.json", format: Format::Json, root_arg: Some("${CLAUDE_PROJECT_DIR:-.}"), hooks_file: ".claude/settings.json", style: HookStyle::Claude { matcher: "Edit|Write|MultiEdit|NotebookEdit|Bash", sessions: true }, skills: ".claude/skills", note: "Claude Code: the server is enabled in .claude/settings.json; run /mcp to check it." },
    HostSpec { id: "codex", label: "OpenAI Codex", mcp_file: ".codex/config.toml", format: Format::Toml, root_arg: None, hooks_file: ".codex/hooks.json", style: HookStyle::Claude { matcher: "Bash|shell|apply_patch|Edit|Write", sessions: true }, skills: ".agents/skills", note: "Codex: .codex/ loads only in trusted projects. Trust this folder, then check the hooks with /hooks." },
    HostSpec { id: "cursor", label: "Cursor", mcp_file: ".cursor/mcp.json", format: Format::Json, root_arg: Some("${workspaceFolder}"), hooks_file: ".cursor/hooks.json", style: HookStyle::Cursor, skills: ".agents/skills", note: "Cursor: enable the harnesskit server in Settings → MCP." },
    HostSpec { id: "copilot", label: "GitHub Copilot", mcp_file: ".github/mcp.json", format: Format::Json, root_arg: None, hooks_file: ".github/hooks/harnesskit.json", style: HookStyle::Copilot, skills: ".agents/skills", note: "Copilot: the server is in .github/mcp.json." },
    HostSpec { id: "antigravity", label: "Antigravity", mcp_file: ".agents/mcp_config.json", format: Format::Json, root_arg: None, hooks_file: ".agents/hooks.json", style: HookStyle::Antigravity, skills: ".agents/skills", note: "Antigravity: its edit-tool names vary, so the hook sees every tool." },
    HostSpec { id: "devin", label: "Devin / Windsurf", mcp_file: ".devin/mcp_config.json", format: Format::Json, root_arg: None, hooks_file: ".devin/hooks.v1.json", style: HookStyle::Claude { matcher: "", sessions: false }, skills: ".agents/skills", note: "Devin: it also reads Claude Code's hook file; the hook gives the same answer twice." },
];

pub fn host(id: &str) -> Result<&'static HostSpec, String> {
    let id = crate::hookcmd::host_id(id).ok_or_else(|| {
        format!(
            "unknown agent \"{id}\" (one of {})",
            HOSTS.iter().map(|h| h.id).collect::<Vec<_>>().join(", ")
        )
    })?;
    Ok(HOSTS.iter().find(|h| h.id == id).expect("known host"))
}

/// What changed, for the report.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub path: String,
    pub what: String,
}

fn read_json(path: &Path) -> Result<Map<String, Value>, String> {
    match fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(Map::new()),
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(_) => Err(format!("{} is not a JSON object", path.display())),
            Err(e) => Err(format!(
                "{} is not valid JSON ({e}); fix it or move it away, then run again",
                path.display()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write_text(
    path: &Path,
    text: &str,
    changes: &mut Vec<Change>,
    root: &Path,
    what: &str,
) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() == Some(text) {
        return Ok(());
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    changes.push(Change {
        path: path
            .strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string(),
        what: what.into(),
    });
    Ok(())
}

fn write_json(
    path: &Path,
    doc: Map<String, Value>,
    changes: &mut Vec<Change>,
    root: &Path,
    what: &str,
) -> Result<(), String> {
    if doc.is_empty() {
        if path.exists() && read_json(path)?.is_empty() {
            return Ok(());
        }
        if path.exists() {
            fs::remove_file(path).map_err(|e| e.to_string())?;
            changes.push(Change {
                path: path
                    .strip_prefix(root)
                    .unwrap_or(path)
                    .display()
                    .to_string(),
                what: "removed (empty)".into(),
            });
            remove_empty_dirs(path.parent(), root);
        }
        return Ok(());
    }
    write_text(
        path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
        ),
        changes,
        root,
        what,
    )
}

fn remove_empty_dirs(mut dir: Option<&Path>, root: &Path) {
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) {
            break;
        }
        if fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

fn obj<'a>(m: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !m.get(key).is_some_and(Value::is_object) {
        m.insert(key.into(), Value::Object(Map::new()));
    }
    m.get_mut(key)
        .and_then(Value::as_object_mut)
        .expect("object")
}

/// A hook entry HarnessKit wrote (any launcher).
fn is_ours(v: &Value) -> bool {
    v.to_string().contains(" hook --host ")
}

/// Put `entry` in the list at `key`, replacing HarnessKit's entry in place.
fn upsert(m: &mut Map<String, Value>, key: &str, entry: Value) {
    let list = m
        .entry(key.to_string())
        .or_insert_with(|| Value::Array(vec![]));
    if !list.is_array() {
        *list = Value::Array(vec![]);
    }
    let arr = list.as_array_mut().unwrap();
    match arr.iter().position(is_ours) {
        Some(i) => {
            arr[i] = entry;
            let mut k = i + 1;
            while k < arr.len() {
                if is_ours(&arr[k]) {
                    arr.remove(k);
                } else {
                    k += 1;
                }
            }
        }
        None => arr.push(entry),
    }
}

fn remove_ours(m: &mut Map<String, Value>, key: &str) {
    if let Some(Value::Array(a)) = m.get_mut(key) {
        a.retain(|e| !is_ours(e));
        if a.is_empty() {
            m.remove(key);
        }
    }
}

fn mcp_entry(h: &HostSpec, l: &Launcher) -> Value {
    let mut extra = vec!["mcp"];
    if let Some(r) = h.root_arg {
        extra.extend(["--root", r]);
    }
    let (command, args) = l.with(&extra);
    if h.id == "copilot" {
        json!({ "type": "local", "command": command, "args": args, "tools": ["*"] })
    } else {
        json!({ "command": command, "args": args })
    }
}

fn set_mcp(
    root: &Path,
    h: &HostSpec,
    l: &Launcher,
    on: bool,
    changes: &mut Vec<Change>,
) -> Result<(), String> {
    let path = root.join(h.mcp_file);
    match h.format {
        Format::Json => {
            let mut doc = read_json(&path)?;
            if on {
                obj(&mut doc, "mcpServers").insert(SERVER.into(), mcp_entry(h, l));
            } else if let Some(Value::Object(s)) = doc.get_mut("mcpServers") {
                s.remove(SERVER);
                if s.is_empty() {
                    doc.remove("mcpServers");
                }
            }
            write_json(
                &path,
                doc,
                changes,
                root,
                if on {
                    "MCP server"
                } else {
                    "MCP server removed"
                },
            )
        }
        Format::Toml => {
            let text = fs::read_to_string(&path).unwrap_or_default();
            let mut doc: toml_edit::DocumentMut = text
                .parse()
                .map_err(|e| format!("{} is not valid TOML: {e}", path.display()))?;
            if on {
                let (command, args) = l.with(&["mcp"]);
                let mut t = toml_edit::Table::new();
                t.insert("command", toml_edit::value(command));
                let mut arr = toml_edit::Array::new();
                for a in args {
                    arr.push(a);
                }
                t.insert("args", toml_edit::value(arr));
                // Our tools state what they do (MCP annotations); writes need no prompt for each call.
                t.insert("startup_timeout_sec", toml_edit::value(30));
                let servers = doc
                    .entry("mcp_servers")
                    .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
                if let Some(st) = servers.as_table_mut() {
                    st.set_implicit(true);
                    st.insert(SERVER, toml_edit::Item::Table(t));
                }
            } else if let Some(st) = doc.get_mut("mcp_servers").and_then(|s| s.as_table_mut()) {
                st.remove(SERVER);
                if st.is_empty() {
                    doc.remove("mcp_servers");
                }
            }
            let out = doc.to_string();
            if out.trim().is_empty() {
                if path.exists() {
                    fs::remove_file(&path).map_err(|e| e.to_string())?;
                    changes.push(Change {
                        path: h.mcp_file.into(),
                        what: "removed (empty)".into(),
                    });
                    remove_empty_dirs(path.parent(), root);
                }
                Ok(())
            } else {
                write_text(
                    &path,
                    &out,
                    changes,
                    root,
                    if on {
                        "MCP server"
                    } else {
                        "MCP server removed"
                    },
                )
            }
        }
    }
}

fn set_hooks(
    root: &Path,
    h: &HostSpec,
    l: &Launcher,
    on: bool,
    changes: &mut Vec<Change>,
) -> Result<(), String> {
    let path = root.join(h.hooks_file);
    let mut doc = read_json(&path)?;
    let cmd = |event: &str| l.line(&["hook", "--host", h.id, "--event", event]);
    match h.style {
        HookStyle::Claude { matcher, sessions } => {
            let hooks = obj(&mut doc, "hooks");
            let entry = |m: Option<&str>, event: &str, timeout: u64| {
                let mut e = json!({ "hooks": [{ "type": "command", "command": cmd(event), "timeout": timeout }] });
                if let Some(m) = m {
                    e["matcher"] = json!(m);
                }
                e
            };
            if on {
                upsert(hooks, "PreToolUse", entry(Some(matcher), "pre-tool", 10));
                if sessions {
                    upsert(hooks, "SessionStart", entry(None, "session-start", 10));
                    upsert(hooks, "UserPromptSubmit", entry(None, "prompt", 10));
                    if h.id == "claude-code" {
                        upsert(hooks, "SessionEnd", entry(None, "session-end", 10));
                    }
                }
            } else {
                for k in [
                    "PreToolUse",
                    "SessionStart",
                    "UserPromptSubmit",
                    "SessionEnd",
                ] {
                    remove_ours(hooks, k);
                }
            }
            if hooks.is_empty() {
                doc.remove("hooks");
            }
            if h.id == "claude-code" {
                // Approve the project's own server once, here, instead of on every session.
                let list = doc
                    .entry("enabledMcpjsonServers")
                    .or_insert_with(|| json!([]));
                if let Some(a) = list.as_array_mut() {
                    a.retain(|v| v != SERVER);
                    if on {
                        a.push(json!(SERVER));
                    }
                    if a.is_empty() {
                        doc.remove("enabledMcpjsonServers");
                    }
                }
            }
        }
        HookStyle::Cursor => {
            if on && !doc.contains_key("version") {
                doc.insert("version".into(), json!(1));
            }
            let hooks = obj(&mut doc, "hooks");
            if on {
                upsert(hooks, "preToolUse", json!({ "command": cmd("pre-tool") }));
                upsert(
                    hooks,
                    "beforeShellExecution",
                    json!({ "command": cmd("pre-tool") }),
                );
            } else {
                remove_ours(hooks, "preToolUse");
                remove_ours(hooks, "beforeShellExecution");
            }
            if hooks.is_empty() {
                doc.remove("hooks");
                if doc.len() == 1 && doc.contains_key("version") {
                    doc.clear();
                }
            }
        }
        HookStyle::Copilot => {
            if on {
                doc.insert("version".into(), json!(1));
                let hooks = obj(&mut doc, "hooks");
                upsert(
                    hooks,
                    "preToolUse",
                    json!({ "type": "command", "bash": cmd("pre-tool"), "powershell": cmd("pre-tool"), "timeoutSec": 10 }),
                );
            } else {
                doc.clear(); // the file is HarnessKit's own
            }
        }
        HookStyle::Antigravity => {
            if on {
                doc.insert("harnesskit-guard".into(), json!({ "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": cmd("pre-tool"), "timeout": 10 }] }] }));
            } else {
                doc.remove("harnesskit-guard");
            }
        }
    }
    write_json(
        &path,
        doc,
        changes,
        root,
        if on {
            "native hooks"
        } else {
            "native hooks removed"
        },
    )
}

/// Lines git must ignore: HarnessKit's own state. Skills and hook scripts stay in git.
pub const IGNORED: &[&str] = &[
    ".harness/memory/",
    ".harness/runs/",
    ".harness/worktrees/",
    ".harness/team/",
    ".harness/index/",
    ".harness/tmp/",
    ".harness/ladders/",
    ".harness/build/",
];

pub fn ensure_gitignore(root: &Path, changes: &mut Vec<Change>) -> Result<(), String> {
    let path = root.join(".gitignore");
    let cur = fs::read_to_string(&path).unwrap_or_default();
    let missing: Vec<&str> = IGNORED
        .iter()
        .copied()
        .filter(|l| !cur.lines().any(|x| x.trim() == *l))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut out = cur.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("\n# HarnessKit: memory, runs and worktrees stay local\n");
    for l in missing {
        out.push_str(l);
        out.push('\n');
    }
    write_text(&path, &out, changes, root, "ignore HarnessKit state")?;
    // An older HarnessKit excluded all of .harness/, which would hide the project's skills.
    let exclude = root.join(".git/info/exclude");
    if let Ok(t) = fs::read_to_string(&exclude) {
        if t.lines().any(|l| l.trim() == ".harness/") {
            let kept: Vec<&str> = t.lines().filter(|l| l.trim() != ".harness/").collect();
            let _ = fs::write(&exclude, format!("{}\n", kept.join("\n")));
        }
    }
    Ok(())
}

pub struct InitOptions {
    pub agents: Vec<String>,
    pub model: Option<String>,
    pub launcher: Option<Launcher>,
    /// Copy HarnessKit's starter skills into `.harness/skills`.
    pub starter_skills: Option<PathBuf>,
}

/// Connect agents, write the config if there is none, and compile skills. Idempotent.
pub fn init(root: &Path, o: &InitOptions) -> Result<Vec<Change>, String> {
    let mut changes = Vec::new();
    let mut ids: Vec<&'static str> = Vec::new();
    for a in &o.agents {
        ids.push(host(a)?.id);
    }
    let cfg_path = root.join(CONFIG_FILE);
    let mut cfg = if cfg_path.is_file() {
        Config::load(root)?
    } else {
        let agents: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        write_text(
            &cfg_path,
            &crate::config::starter(o.model.as_deref(), &agents),
            &mut changes,
            root,
            "project config",
        )?;
        Config::load(root)?
    };
    // Record the agents in the config (keeps the user's formatting).
    let new: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|i| !cfg.agents.installed.iter().any(|x| x == i))
        .collect();
    if !new.is_empty() && cfg_path.is_file() {
        let text = fs::read_to_string(&cfg_path).map_err(|e| e.to_string())?;
        let mut doc: toml_edit::DocumentMut =
            text.parse().map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
        let agents = doc
            .entry("agents")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let t = agents
            .as_table_mut()
            .ok_or("[agents] in harnesskit.toml is not a table")?;
        let list = t
            .entry("installed")
            .or_insert(toml_edit::value(toml_edit::Array::new()));
        if let Some(arr) = list.as_array_mut() {
            for n in &new {
                arr.push(*n);
            }
        }
        write_text(
            &cfg_path,
            &doc.to_string(),
            &mut changes,
            root,
            "agents recorded",
        )?;
        cfg = Config::load(root)?;
    }
    for d in [".harness/skills", ".harness/hooks"] {
        let p = root.join(d);
        if !p.is_dir() {
            fs::create_dir_all(&p).map_err(|e| e.to_string())?;
            changes.push(Change {
                path: d.into(),
                what: "created".into(),
            });
        }
    }
    if let Some(src) = &o.starter_skills {
        copy_starter(src, &root.join(".harness/skills"), &mut changes, root)?;
    }
    ensure_gitignore(root, &mut changes)?;
    let launcher = o.launcher.clone().unwrap_or_else(|| detect_launcher(root));
    sync_with(root, &cfg, &launcher, &mut changes)?;
    Ok(changes)
}

fn copy_starter(
    src: &Path,
    dst: &Path,
    changes: &mut Vec<Change>,
    root: &Path,
) -> Result<(), String> {
    let (list, _) = skills::load(&[src.to_path_buf()]);
    for s in list {
        let to = dst.join(&s.name);
        if to.exists() {
            continue;
        }
        copy_dir(s.dir(), &to)?;
        changes.push(Change {
            path: to.strip_prefix(root).unwrap_or(&to).display().to_string(),
            what: "starter skill".into(),
        });
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        let name = e.file_name();
        if name.to_string_lossy() == "evals" {
            continue;
        }
        if p.is_dir() {
            copy_dir(&p, &to.join(&name))?;
        } else {
            fs::copy(&p, to.join(&name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Refresh every connected agent: server entry, hooks and compiled skills.
pub fn sync(root: &Path, launcher: Option<Launcher>) -> Result<Vec<Change>, String> {
    let cfg = Config::load(root)?;
    let mut changes = Vec::new();
    sync_with(
        root,
        &cfg,
        &launcher.unwrap_or_else(|| detect_launcher(root)),
        &mut changes,
    )?;
    Ok(changes)
}

fn sync_with(
    root: &Path,
    cfg: &Config,
    l: &Launcher,
    changes: &mut Vec<Change>,
) -> Result<(), String> {
    let mut targets: Vec<&str> = Vec::new();
    for id in &cfg.agents.installed {
        let h = host(id)?;
        set_mcp(root, h, l, true, changes)?;
        set_hooks(root, h, l, true, changes)?;
        if !targets.contains(&h.skills) {
            targets.push(h.skills);
        }
    }
    if cfg.skills.compile {
        let (list, _) = skills::load(&cfg.skill_dirs(root));
        for t in targets {
            for d in skills::compile(&list, root, t)? {
                changes.push(Change {
                    path: d.strip_prefix(root).unwrap_or(&d).display().to_string(),
                    what: "skill compiled".into(),
                });
            }
        }
    }
    Ok(())
}

/// Disconnect agents (all connected ones when `agents` is empty). The config, skills and
/// memory stay; delete `.harness/` and `harnesskit.toml` to remove everything.
pub fn uninstall(root: &Path, agents: &[String]) -> Result<Vec<Change>, String> {
    let cfg = Config::load(root)?;
    let ids: Vec<&'static str> = if agents.is_empty() {
        let mut v: Vec<&'static str> = cfg
            .agents
            .installed
            .iter()
            .filter_map(|a| host(a).ok().map(|h| h.id))
            .collect();
        if v.is_empty() {
            v = HOSTS.iter().map(|h| h.id).collect();
        }
        v
    } else {
        agents
            .iter()
            .map(|a| host(a).map(|h| h.id))
            .collect::<Result<_, _>>()?
    };
    let mut changes = Vec::new();
    let l = Launcher {
        command: "harnesskit".into(),
        args: vec![],
    };
    for id in &ids {
        let h = host(id)?;
        set_mcp(root, h, &l, false, &mut changes)?;
        set_hooks(root, h, &l, false, &mut changes)?;
    }
    let remaining: Vec<&str> = cfg
        .agents
        .installed
        .iter()
        .map(String::as_str)
        .filter(|a| !ids.contains(a))
        .collect();
    for t in [".claude/skills", ".agents/skills"] {
        let still = remaining
            .iter()
            .any(|a| host(a).map(|h| h.skills == t).unwrap_or(false));
        if !still {
            let n = skills::uncompile(root, t)?;
            if n > 0 {
                changes.push(Change {
                    path: t.into(),
                    what: format!("{n} compiled skill(s) removed"),
                });
            }
        }
    }
    let cfg_path = root.join(CONFIG_FILE);
    if cfg_path.is_file() {
        let text = fs::read_to_string(&cfg_path).map_err(|e| e.to_string())?;
        let mut doc: toml_edit::DocumentMut =
            text.parse().map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
        if let Some(arr) = doc
            .get_mut("agents")
            .and_then(|a| a.get_mut("installed"))
            .and_then(|i| i.as_array_mut())
        {
            arr.retain(|v| !v.as_str().is_some_and(|s| ids.contains(&s)));
        }
        write_text(
            &cfg_path,
            &doc.to_string(),
            &mut changes,
            root,
            "agents updated",
        )?;
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l() -> Launcher {
        Launcher {
            command: "npx".into(),
            args: vec!["--no-install".into(), "harnesskit".into()],
        }
    }

    #[test]
    fn init_writes_every_agent_once_and_uninstall_removes_only_ours() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join(".claude")).unwrap();
        fs::write(r.join(".claude/settings.json"), r#"{"permissions": {"allow": ["Bash(ls)"]}, "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "./mine.sh"}]}]}}"#).unwrap();
        fs::create_dir_all(r.join(".codex")).unwrap();
        fs::write(
            r.join(".codex/config.toml"),
            "# my settings\nmodel = \"gpt-5.6\"\n\n[mcp_servers.other]\ncommand = \"other\"\n",
        )
        .unwrap();
        fs::create_dir_all(r.join(".harness/skills/refund-bugs")).unwrap();
        fs::write(r.join(".harness/skills/refund-bugs/SKILL.md"), "---\nname: refund-bugs\ndescription: Refund bugs. Use when refunds are wrong.\n---\nCheck cents.\n").unwrap();
        let o = InitOptions {
            agents: vec![
                "claude".into(),
                "codex".into(),
                "cursor".into(),
                "copilot".into(),
                "agy".into(),
                "devin".into(),
            ],
            model: Some("anthropic:claude-haiku-5-5".into()),
            launcher: Some(l()),
            starter_skills: None,
        };
        let first = init(r, &o).unwrap();
        assert!(!first.is_empty());
        assert!(
            init(r, &o).unwrap().is_empty(),
            "a second init changes nothing"
        );

        let cfg = Config::load(r).unwrap();
        assert_eq!(cfg.agents.installed.len(), 6);
        assert_eq!(
            cfg.harness.model.as_deref(),
            Some("anthropic:claude-haiku-5-5")
        );
        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(r.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(
            mcp["mcpServers"]["harnesskit"]["args"],
            json!([
                "--no-install",
                "harnesskit",
                "mcp",
                "--root",
                "${CLAUDE_PROJECT_DIR:-.}"
            ])
        );
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(r.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["permissions"]["allow"][0], "Bash(ls)",
            "the user's settings stay"
        );
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "the user's hook and ours");
        assert!(pre[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("hook --host claude-code --event pre-tool"));
        assert!(settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("--event session-start"));
        assert_eq!(settings["enabledMcpjsonServers"], json!(["harnesskit"]));
        let codex = fs::read_to_string(r.join(".codex/config.toml")).unwrap();
        assert!(
            codex.starts_with("# my settings\nmodel = \"gpt-5.6\""),
            "{codex}"
        );
        assert!(
            codex.contains("[mcp_servers.other]")
                && codex.contains("[mcp_servers.harnesskit]")
                && codex.contains("args = [\"--no-install\", \"harnesskit\", \"mcp\"]"),
            "{codex}"
        );
        assert!(
            r.join(".claude/skills/refund-bugs/SKILL.md").is_file()
                && r.join(".agents/skills/refund-bugs/SKILL.md").is_file()
        );
        let gi = fs::read_to_string(r.join(".gitignore")).unwrap();
        assert!(gi.contains(".harness/memory/") && !gi.contains(".harness/skills"));
        let cursor: Value =
            serde_json::from_str(&fs::read_to_string(r.join(".cursor/hooks.json")).unwrap())
                .unwrap();
        assert_eq!(cursor["version"], 1);

        // Uninstall one agent: Codex's files lose our entries only.
        uninstall(r, &["codex".into()]).unwrap();
        let codex = fs::read_to_string(r.join(".codex/config.toml")).unwrap();
        assert!(
            !codex.contains("harnesskit") && codex.contains("[mcp_servers.other]"),
            "{codex}"
        );
        assert!(
            r.join(".agents/skills/refund-bugs").is_dir(),
            "other agents still read .agents/skills"
        );
        // Everything.
        uninstall(r, &[]).unwrap();
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(r.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(settings["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert!(settings.get("enabledMcpjsonServers").is_none());
        assert!(
            !r.join(".mcp.json").exists()
                && !r.join(".cursor").exists()
                && !r.join(".github").exists()
                && !r.join(".devin").exists()
        );
        assert!(!r.join(".claude/skills").exists() && !r.join(".agents").exists());
        assert!(Config::load(r).unwrap().agents.installed.is_empty());
        assert!(
            r.join(".harness/skills/refund-bugs/SKILL.md").is_file(),
            "the project's own skills stay"
        );
    }

    #[test]
    fn launchers_follow_how_the_project_installed_harnesskit() {
        std::env::remove_var("HARNESSKIT_LAUNCHER");
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"devDependencies": {"@hkkit/cli": "^0.2.0"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_launcher(dir.path()).line(&["mcp"]),
            "npx --no-install harnesskit mcp"
        );
        let py = tempfile::tempdir().unwrap();
        fs::write(
            py.path().join("pyproject.toml"),
            "[dependency-groups]\ndev = [\"harnesskit\"]\n",
        )
        .unwrap();
        fs::write(py.path().join("uv.lock"), "").unwrap();
        assert_eq!(
            detect_launcher(py.path()).line(&[]),
            "uv run --quiet harnesskit"
        );
        assert_eq!(
            Launcher {
                command: "/a b/hk".into(),
                args: vec![]
            }
            .line(&["hook"]),
            "'/a b/hk' hook"
        );
    }
}
