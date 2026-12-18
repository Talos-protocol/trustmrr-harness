//! `harnesskit hook --host <agent> --event <event>`: the project's policy inside each agent's
//! own tools, and its shared memory at the start of each session and prompt.
//!
//! `init --agent` registers this command in the agent's native hook file. The agent runs it
//! with a JSON payload on stdin; it answers in that agent's own format:
//!
//! - `pre-tool`: the agent's call is mapped to the harness's terms (`Edit` → `fs_edit` with a
//!   `path`, `Bash` → `shell` with a `command`) and judged by the same hooks an embedded run
//!   uses: the built-in policy, claims on the board (an edit holds the file for this agent;
//!   another agent's file is refused) and the config's command hooks. Allow is "no decision":
//!   exit 0 and no output, so the agent's own permission flow goes on;
//! - `session-start` and `prompt`: what the shared memory recalls (for the prompt) and what
//!   other agents hold, as context the agent adds (Claude Code and Codex);
//! - `session-end`: the session's claims are released.
//!
//! Never fails closed on its own errors: a broken hook must not stop an agent's work.

use crate::board::{agent_identity, Board};
use crate::config::{find_root, Config};
use crate::policy::{project_hooks, Actor};
use hk_kernel::hooks::{Event, HookResult};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const HOSTS: &[&str] = &[
    "claude-code",
    "codex",
    "cursor",
    "copilot",
    "antigravity",
    "devin",
];

pub fn host_id(name: &str) -> Option<&'static str> {
    let n = match name {
        "claude" => "claude-code",
        "grok-build" | "grok" => "cursor",
        "agy" => "antigravity",
        "windsurf" => "devin",
        "github-copilot" => "copilot",
        other => other,
    };
    HOSTS.iter().copied().find(|h| *h == n)
}

#[derive(Debug, PartialEq)]
pub struct Response {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Response {
    fn none() -> Response {
        Response {
            exit: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}

/// A call in the harness's terms: (tool, input, read_only).
pub type Call = (String, Value, bool);

const PATH_KEYS: &[&str] = &[
    "file_path",
    "path",
    "notebook_path",
    "TargetFile",
    "target_file",
    "AbsolutePath",
    "filePath",
    "file",
    "filename",
    "target",
];
const COMMAND_KEYS: &[&str] = &["command", "CommandLine", "commandLine", "cmd", "script"];

fn is_shell(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "bash"
            | "shell"
            | "sh"
            | "zsh"
            | "powershell"
            | "run_command"
            | "run_shell_command"
            | "run_in_terminal"
            | "terminal"
            | "exec"
            | "exec_command"
            | "execute_command"
            | "local_shell"
            | "container.exec"
    )
}
fn is_write(name: &str) -> bool {
    let n = name.to_lowercase();
    [
        "edit", "write", "replace", "create", "delete", "remove", "patch", "insert", "notebook",
        "move", "rename",
    ]
    .iter()
    .any(|w| n.contains(w))
}
fn is_read(name: &str) -> bool {
    let n = name.to_lowercase();
    [
        "read", "view", "grep", "glob", "search", "list", "find", "fetch", "open",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n == "ls"
}

fn first_string(o: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        o.get(*k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    })
}

fn shell_call(cmd: &Value) -> Call {
    let command = match cmd {
        Value::Array(parts) => {
            let p: Vec<String> = parts
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect();
            // ["bash", "-lc", "<script>"] is the script.
            if p.len() >= 3
                && ["bash", "sh", "zsh", "dash"]
                    .iter()
                    .any(|s| p[0].ends_with(s))
                && p[1].starts_with('-')
                && p[1].ends_with('c')
            {
                p[2..].join(" ")
            } else {
                p.join(" ")
            }
        }
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    ("shell".into(), json!({ "command": command }), false)
}

/// Codex `apply_patch`: one write per file the patch touches.
fn patch_calls(patch: &str) -> Vec<Call> {
    patch
        .lines()
        .filter_map(|l| {
            [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|p| l.strip_prefix(p))
            .map(|f| ("fs_edit".to_string(), json!({ "path": f.trim() }), false))
        })
        .collect()
}

fn classify(name: &str, input: &Value) -> Vec<Call> {
    if name.starts_with("mcp__") || name.starts_with("MCP:") || name.starts_with("hk_") {
        return Vec::new(); // HarnessKit's own server judges its tools itself
    }
    if name.eq_ignore_ascii_case("apply_patch") {
        let p = first_string(input, &["command", "input", "patch"]).unwrap_or_else(|| {
            input
                .get("command")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        });
        return patch_calls(&p);
    }
    if is_shell(name) {
        let cmd = COMMAND_KEYS
            .iter()
            .find_map(|k| input.get(*k))
            .cloned()
            .unwrap_or(Value::Null);
        if let Value::Array(a) = &cmd {
            if a.first().and_then(Value::as_str) == Some("apply_patch") {
                return patch_calls(a.get(1).and_then(Value::as_str).unwrap_or(""));
            }
        }
        return vec![shell_call(&cmd)];
    }
    if input.get("command").and_then(Value::as_str) == Some("view") {
        return vec![(
            "fs_view".into(),
            json!({ "path": first_string(input, PATH_KEYS) }),
            true,
        )];
    }
    if is_write(name) {
        return match first_string(input, PATH_KEYS) {
            Some(p) => vec![("fs_edit".into(), json!({ "path": p }), false)],
            None => Vec::new(),
        };
    }
    if is_read(name) {
        return vec![(
            "fs_view".into(),
            json!({ "path": first_string(input, PATH_KEYS) }),
            true,
        )];
    }
    Vec::new()
}

/// The agent's payload as harness calls, with the dialect to answer in and the working folder.
/// Copilot's events are camelCase (`toolName`, `toolArgs`); Cursor's are lower-camel event names.
pub fn normalize(host: &str, p: &Value) -> (String, Vec<Call>, Option<String>) {
    let cwd = p
        .get("cwd")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            p.get("workspace_roots")
                .and_then(|w| w.get(0))
                .and_then(Value::as_str)
                .map(String::from)
        });
    let event = p
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(tool) = p.get("toolName").and_then(Value::as_str) {
        let args = match p.get("toolArgs") {
            Some(Value::String(s)) => {
                serde_json::from_str(s).unwrap_or_else(|_| json!({ "command": s }))
            }
            Some(v) => v.clone(),
            None => Value::Null,
        };
        return ("copilot".into(), classify(tool, &args), cwd);
    }
    if event.starts_with(|c: char| c.is_ascii_lowercase()) {
        let calls = match event {
            "beforeShellExecution" => vec![shell_call(p.get("command").unwrap_or(&Value::Null))],
            "beforeReadFile" => vec![(
                "fs_view".into(),
                json!({ "path": first_string(p, PATH_KEYS) }),
                true,
            )],
            "beforeMCPExecution" => Vec::new(),
            _ => classify(
                p.get("tool_name").and_then(Value::as_str).unwrap_or(""),
                p.get("tool_input").unwrap_or(&Value::Null),
            ),
        };
        return ("cursor".into(), calls, cwd);
    }
    (
        host.into(),
        classify(
            p.get("tool_name").and_then(Value::as_str).unwrap_or(""),
            p.get("tool_input").unwrap_or(&Value::Null),
        ),
        cwd,
    )
}

/// A refusal in the agent's own format.
pub fn render_deny(dialect: &str, reason: &str) -> Response {
    let j = |v: Value| format!("{v}\n");
    match dialect {
        "claude-code" => Response {
            exit: 0,
            stdout: j(
                json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } }),
            ),
            stderr: String::new(),
        },
        "codex" => Response {
            exit: 2,
            stdout: String::new(),
            stderr: format!("{reason}\n"),
        },
        "cursor" => Response {
            exit: 0,
            stdout: j(
                json!({ "permission": "deny", "user_message": reason, "agent_message": reason }),
            ),
            stderr: String::new(),
        },
        "copilot" => Response {
            exit: 0,
            stdout: j(json!({ "permissionDecision": "deny", "permissionDecisionReason": reason })),
            stderr: String::new(),
        },
        "antigravity" => Response {
            exit: 0,
            stdout: j(json!({ "decision": "deny", "reason": reason })),
            stderr: String::new(),
        },
        _ => Response {
            exit: 2,
            stdout: j(json!({ "decision": "block", "reason": reason })),
            stderr: format!("{reason}\n"),
        },
    }
}

fn render_context(dialect: &str, event_name: &str, text: &str) -> Response {
    match dialect {
        "claude-code" | "codex" => Response {
            exit: 0,
            stdout: format!(
                "{}\n",
                json!({ "hookSpecificOutput": { "hookEventName": event_name, "additionalContext": text } })
            ),
            stderr: String::new(),
        },
        _ => Response {
            exit: 0,
            stdout: format!("{text}\n"),
            stderr: String::new(),
        },
    }
}

fn root_of(cwd: Option<&str>, fallback: &Path) -> PathBuf {
    find_root(
        &cwd.map(PathBuf::from)
            .unwrap_or_else(|| fallback.to_path_buf()),
    )
}

/// The whole hook: the payload text in, the agent's answer out. Never panics.
pub fn run(host: &str, event: &str, stdin: &str, cwd: &Path) -> Response {
    let Some(host) = host_id(host) else {
        return Response {
            exit: 1,
            stdout: String::new(),
            stderr: format!(
                "harnesskit hook: unknown --host {host}; one of {} (no decision)\n",
                HOSTS.join(", ")
            ),
        };
    };
    let payload: Value = match serde_json::from_str(stdin) {
        Ok(v) => v,
        Err(_) if stdin.trim().is_empty() => Value::Object(Default::default()),
        Err(e) => return error(host, &format!("the payload is not JSON: {e}")),
    };
    match std::panic::catch_unwind(|| handle(host, event, &payload, cwd)) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => error(host, &e),
        Err(_) => error(host, "internal failure"),
    }
}

fn error(host: &str, message: &str) -> Response {
    // Copilot fails closed on any non-zero exit, which would block every tool call.
    Response {
        exit: if host == "copilot" { 0 } else { 1 },
        stdout: String::new(),
        stderr: format!("harnesskit hook: {message} (no decision)\n"),
    }
}

fn handle(host: &str, event: &str, payload: &Value, cwd: &Path) -> Result<Response, String> {
    let session = payload
        .get("session_id")
        .or_else(|| payload.get("conversation_id"))
        .and_then(Value::as_str);
    let (owner, label) = agent_identity(host, session);
    match event {
        "pre-tool" | "pre_tool" | "PreToolUse" => {
            let (dialect, calls, cwd_p) = normalize(host, payload);
            if calls.is_empty() {
                return Ok(Response::none());
            }
            let root = root_of(cwd_p.as_deref(), cwd);
            let cfg = Config::load(&root)?;
            let mut hooks = project_hooks(
                &root,
                &cfg,
                "agent",
                &format!("{host}-session"),
                Some(&Actor { owner, label }),
            )?;
            let mut warnings = Vec::new();
            for (tool, input, read_only) in calls {
                let mut p =
                    json!({ "tool": tool, "input": input, "read_only": read_only, "agent": host });
                for h in hooks.iter_mut() {
                    if !h.wants(Event::BeforeTool, &p) {
                        continue;
                    }
                    let r: HookResult = match h.call(Event::BeforeTool, &p) {
                        Ok(r) => r,
                        Err(e) if h.fail_closed() => HookResult::deny(format!(
                            "the {} hook failed ({e}) and is set to refuse when it fails",
                            h.id()
                        )),
                        Err(e) => {
                            warnings.push(format!("hook {} failed: {e}", h.id()));
                            continue;
                        }
                    };
                    if r.denied() {
                        return Ok(render_deny(
                            &dialect,
                            &format!("HarnessKit: {}", r.reason.unwrap_or_default()),
                        ));
                    }
                    if let Some(c) = r.context {
                        warnings.push(c);
                    }
                    if let Some(i) = r.input {
                        p["input"] = i;
                    }
                }
            }
            Ok(Response {
                exit: 0,
                stdout: String::new(),
                stderr: if warnings.is_empty() {
                    String::new()
                } else {
                    format!("HarnessKit: {}\n", warnings.join("\n"))
                },
            })
        }
        "session-start" | "SessionStart" | "prompt" | "UserPromptSubmit" => {
            let root = root_of(payload.get("cwd").and_then(Value::as_str), cwd);
            let cfg = Config::load(&root)?;
            if cfg.memory.mode != "shared" {
                return Ok(Response::none());
            }
            let start = event.to_lowercase().contains("start");
            let query = if start {
                String::new()
            } else {
                payload
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let dir = cfg.memory_dir(&root);
            if let Ok(b) = Board::open(&dir) {
                let _ = b.seen(&owner, &label, None, crate::board::now_ms());
            }
            let k = if start { 5 } else { cfg.memory.recall.min(6) };
            Ok(
                match crate::shared::session_context(&root, &cfg, &owner, &query, k) {
                    Some(text) => render_context(
                        host,
                        if start {
                            "SessionStart"
                        } else {
                            "UserPromptSubmit"
                        },
                        &text,
                    ),
                    None => Response::none(),
                },
            )
        }
        "session-end" | "SessionEnd" => {
            let root = root_of(payload.get("cwd").and_then(Value::as_str), cwd);
            let cfg = Config::load(&root)?;
            if let Ok(b) = Board::open(&cfg.memory_dir(&root)) {
                let _ = b.release(&owner, None);
            }
            Ok(Response::none())
        }
        other => Err(format!(
            "unknown --event {other} (pre-tool, session-start, prompt, session-end)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_from_every_agent_map_to_harness_calls() {
        let (d, c, _) = normalize(
            "claude-code",
            &json!({ "hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": { "file_path": "/w/src/a.py" } }),
        );
        assert_eq!(
            (d.as_str(), c[0].0.as_str(), c[0].1["path"].as_str()),
            ("claude-code", "fs_edit", Some("/w/src/a.py"))
        );
        let (_, c, _) = normalize(
            "claude-code",
            &json!({ "tool_name": "Bash", "tool_input": { "command": "pytest -q" } }),
        );
        assert_eq!(c[0].1["command"], "pytest -q");
        let (_, c, _) = normalize(
            "codex",
            &json!({ "tool_name": "shell", "tool_input": { "command": ["bash", "-lc", "rm -rf build"] } }),
        );
        assert_eq!(c[0].1["command"], "rm -rf build");
        let (_, c, _) = normalize(
            "codex",
            &json!({ "tool_name": "apply_patch", "tool_input": { "command": "*** Begin Patch\n*** Update File: src/a.py\n*** Add File: src/b.py\n*** End Patch" } }),
        );
        assert_eq!(c.len(), 2);
        let (d, c, _) = normalize(
            "copilot",
            &json!({ "toolName": "bash", "toolArgs": "{\"command\": \"git push\"}" }),
        );
        assert_eq!((d.as_str(), c[0].0.as_str()), ("copilot", "shell"));
        let (d, c, _) = normalize(
            "cursor",
            &json!({ "hook_event_name": "beforeShellExecution", "command": "ls" }),
        );
        assert_eq!((d.as_str(), c[0].0.as_str()), ("cursor", "shell"));
        let (_, c, _) = normalize(
            "claude-code",
            &json!({ "tool_name": "mcp__harnesskit__fs_edit", "tool_input": {} }),
        );
        assert!(
            c.is_empty(),
            "the harness's own tools are judged by its server"
        );
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("harnesskit.toml"),
            "[policy]\nprotect = [\"migrations\"]\n",
        )
        .unwrap();
        dir
    }

    /// Claims by default (warn): a second agent is told to re-read, not refused. Called from the
    /// claims test, which owns the process's HK_AGENT_OWNER while it runs.
    fn second_agent_is_told_to_reread_by_default() {
        let dir = project();
        let cwd = dir.path().to_string_lossy().to_string();
        let ev = |tool: &str, input: Value| {
            json!({ "hook_event_name": "PreToolUse", "cwd": cwd, "tool_name": tool, "tool_input": input }).to_string()
        };
        std::env::set_var("HK_AGENT_OWNER", "claude@3");
        run(
            "claude-code",
            "pre-tool",
            &ev("Edit", json!({ "file_path": "src/cart.py" })),
            dir.path(),
        );
        std::env::set_var("HK_AGENT_OWNER", "codex@4");
        let r = run(
            "codex",
            "pre-tool",
            &ev(
                "apply_patch",
                json!({ "command": "*** Update File: src/cart.py\n" }),
            ),
            dir.path(),
        );
        assert!(
            r.exit == 0 && r.stderr.contains("Heads up") && r.stderr.contains("Read it again"),
            "{r:?}"
        );
        std::env::remove_var("HK_AGENT_OWNER");
    }

    #[test]
    fn policy_and_claims_apply_to_agents_own_tools() {
        second_agent_is_told_to_reread_by_default();
        let dir = project();
        // This project chose claims that block.
        std::fs::write(
            dir.path().join("harnesskit.toml"),
            "[policy]\nprotect = [\"migrations\"]\nclaims = \"block\"\n",
        )
        .unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        let ev = |tool: &str, input: Value| {
            json!({ "hook_event_name": "PreToolUse", "cwd": cwd, "tool_name": tool, "tool_input": input }).to_string()
        };
        let r = run(
            "claude-code",
            "pre-tool",
            &ev(
                "Write",
                json!({ "file_path": format!("{cwd}/migrations/001.sql") }),
            ),
            dir.path(),
        );
        assert!(
            r.stdout.contains("\"permissionDecision\":\"deny\"") && r.stdout.contains("protected"),
            "{r:?}"
        );
        let r = run(
            "codex",
            "pre-tool",
            &ev(
                "shell",
                json!({ "command": ["bash", "-lc", "git push origin main"] }),
            ),
            dir.path(),
        );
        assert_eq!(r.exit, 2);
        assert!(r.stderr.contains("pushing"));
        assert_eq!(
            run(
                "claude-code",
                "pre-tool",
                &ev("Bash", json!({ "command": "pytest -q" })),
                dir.path()
            ),
            Response::none()
        );

        // Two agents: the first edit holds the file, the second is refused.
        std::env::set_var("HK_AGENT_OWNER", "claude@1");
        let r = run(
            "claude-code",
            "pre-tool",
            &ev("Edit", json!({ "file_path": "src/billing.py" })),
            dir.path(),
        );
        assert_eq!(r, Response::none());
        let b = Board::open(&dir.path().join(".harness/memory")).unwrap();
        assert_eq!(
            b.claims(crate::board::now_ms()).unwrap().len(),
            1,
            "the edit holds the file"
        );
        std::env::set_var("HK_AGENT_OWNER", "codex@2");
        let r = run(
            "codex",
            "pre-tool",
            &ev(
                "apply_patch",
                json!({ "command": "*** Update File: src/billing.py\n" }),
            ),
            dir.path(),
        );
        assert!(r.exit == 2 && r.stderr.contains("another agent"), "{r:?}");
        std::env::set_var("HK_AGENT_OWNER", "claude@1");
        run(
            "claude-code",
            "session-end",
            &json!({ "cwd": cwd }).to_string(),
            dir.path(),
        );
        std::env::set_var("HK_AGENT_OWNER", "codex@2");
        assert_eq!(
            run(
                "codex",
                "pre-tool",
                &ev(
                    "apply_patch",
                    json!({ "command": "*** Update File: src/billing.py\n" })
                ),
                dir.path()
            )
            .exit,
            0
        );
        // Session start shows another agent's hold.
        std::env::set_var("HK_AGENT_OWNER", "claude@1");
        let r = run(
            "claude-code",
            "session-start",
            &json!({ "cwd": cwd, "source": "startup" }).to_string(),
            dir.path(),
        );
        assert!(
            r.stdout.contains("additionalContext") && r.stdout.contains("src/billing.py"),
            "{r:?}"
        );
        std::env::remove_var("HK_AGENT_OWNER");
        // Bad input never blocks.
        assert_eq!(run("copilot", "pre-tool", "{not json", dir.path()).exit, 0);
    }
}
