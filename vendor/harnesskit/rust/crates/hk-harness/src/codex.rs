//! Non-interactive Codex CLI adapter for the same evidence-gated ladder.
//! No provider API key or persistent MCP registration is required.

use crate::ladder::{run_process, ClaudeRun, Session, Tier};
use serde_json::Value;
use toml_edit::{Array, InlineTable, Value as TomlValue};

/// Codex has different model names and effort levels from Claude Code.
pub(crate) fn parse_tier(s: &str) -> Result<Tier, String> {
    let s = s.trim();
    let (model, effort) = match s.rsplit_once('@') {
        Some((m, e)) => (m, Some(e.to_string())),
        None => (s, None),
    };
    let model = model.strip_prefix("openai:").unwrap_or(model);
    if model.is_empty() || model.contains(char::is_whitespace) || model.contains(':') {
        return Err(format!("invalid Codex model tier: {s}"));
    }
    if effort
        .as_deref()
        .is_some_and(|e| !matches!(e, "minimal" | "low" | "medium" | "high" | "xhigh"))
    {
        return Err(format!(
            "invalid Codex effort in {s}: use minimal, low, medium, high or xhigh"
        ));
    }
    Ok(Tier {
        model: model.into(),
        effort,
    })
}

fn strings(items: impl IntoIterator<Item = String>) -> TomlValue {
    let mut a = Array::new();
    for item in items {
        a.push(item);
    }
    TomlValue::Array(a)
}

/// Per-invocation MCP settings; no writes to ~/.codex/config.toml.
fn mcp_config(r: &ClaudeRun, engine: &str, env_vars: &[String]) -> String {
    let mut servers = InlineTable::new();
    if let Some(args) = &r.mcp {
        let mut server = InlineTable::new();
        server.insert("command", TomlValue::from(engine));
        server.insert("args", strings(args.iter().cloned()));
        server.insert("cwd", TomlValue::from(r.root.to_string_lossy().as_ref()));
        server.insert("required", TomlValue::from(true));
        let mut env = InlineTable::new();
        for (k, v) in &r.env {
            env.insert(k, TomlValue::from(v.as_str()));
        }
        // The outer ladder alone owns escalation. The existing consult tool uses Claude.
        env.insert("HK_ESCALATED", TomlValue::from("1"));
        env.insert("HK_LADDER_AGENT", TomlValue::from("codex"));
        server.insert("env", TomlValue::InlineTable(env));
        server.insert("env_vars", strings(env_vars.iter().cloned()));
        servers.insert("harnesskit", TomlValue::InlineTable(server));
    }
    format!("mcp_servers={servers}")
}

fn args_for(r: &ClaudeRun, harness_only: bool, engine: &str, env_vars: &[String]) -> Vec<String> {
    let restricted = harness_only || r.lean_system.is_some();
    let mut args = vec![
        "--ask-for-approval".into(),
        "never".into(),
        "--sandbox".into(),
        if restricted {
            "read-only"
        } else {
            "workspace-write"
        }
        .into(),
        "-c".into(),
        mcp_config(r, engine, env_vars),
        "-c".into(),
        "web_search=\"disabled\"".into(),
        "-c".into(),
        "features.apps=false".into(),
        "-c".into(),
        "features.multi_agent=false".into(),
    ];
    if restricted {
        args.extend(["-c".into(), "features.shell_tool=false".into()]);
    }
    if let Some(e) = &r.tier.effort {
        args.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", TomlValue::from(e.as_str())),
        ]);
    }
    args.extend([
        "exec".into(),
        "--json".into(),
        "--ephemeral".into(),
        "--ignore-user-config".into(),
        "--skip-git-repo-check".into(),
        "--model".into(),
        r.tier.model.clone(),
        "--".into(),
        match &r.lean_system {
            Some(sys) => format!("{sys}\n\n{}", r.prompt),
            None => r.prompt.clone(),
        },
    ]);
    args
}

pub(crate) fn run(r: &ClaudeRun, harness_only: bool) -> Session {
    let engine = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().to_string(),
        Err(e) => {
            return Session {
                is_error: true,
                final_text: format!("cannot locate harnesskit executable: {e}"),
                ..Default::default()
            }
        }
    };
    // Stdio MCP hosts filter their environment. Expose additional project inputs only on opt-in.
    let env_vars = std::env::var("HARNESSKIT_CODEX_ENV")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let args = args_for(r, harness_only, &engine, &env_vars);
    run_process(r, &args, parse_stream, true)
}

/// Read Codex exec JSONL; cached input and reasoning output are subsets, not extra tokens.
/// Codex reports usage but not USD. Never infer API spend from subscription usage.
pub(crate) fn parse_stream(stdout: &str) -> Session {
    let mut s = Session {
        is_error: true,
        ..Default::default()
    };
    for line in stdout.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match e["type"].as_str() {
            Some("item.completed") if e["item"]["type"] == "agent_message" => {
                s.final_text = e["item"]["text"].as_str().unwrap_or("").to_string();
            }
            Some("turn.completed") => {
                s.is_error = false;
                s.turns += 1;
                s.tokens += e["usage"]["input_tokens"].as_u64().unwrap_or(0)
                    + e["usage"]["output_tokens"].as_u64().unwrap_or(0);
            }
            Some("turn.failed" | "error") => {
                s.is_error = true;
                s.final_text = e["error"]["message"]
                    .as_str()
                    .or_else(|| e["message"].as_str())
                    .unwrap_or("Codex session failed")
                    .to_string();
            }
            _ => {}
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, time::Duration};

    #[test]
    fn codex_jsonl_usage_and_failure() {
        let s = parse_stream(concat!(
            "{\"type\":\"thread.started\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"done\"}}\n",
            "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":20,\"cached_input_tokens\":8,\"output_tokens\":10,\"reasoning_output_tokens\":3}}\n"
        ));
        assert!(!s.is_error && s.tokens == 30 && s.turns == 1);
        assert_eq!(s.final_text, "done");
        assert!(!s.cost_reported);
        let failed = parse_stream(
            "{\"type\":\"turn.failed\",\"error\":{\"message\":\"authentication failed\"}}",
        );
        assert!(failed.is_error);
        assert_eq!(failed.final_text, "authentication failed");
        assert!(parse_stream("{\"type\":\"thread.started\"}").is_error);
    }

    #[test]
    fn args_wire_engine_and_keep_sandbox() {
        let tier = parse_tier("openai:gpt-5.4@high").unwrap();
        assert!(parse_tier("gpt-5.4@max").is_err());
        assert!(parse_tier("anthropic:haiku").is_err());
        let r = ClaudeRun {
            bin: "codex",
            root: Path::new("/workspace/a b"),
            tier: &tier,
            prompt: "--task with spaces".into(),
            mcp: Some(vec![
                "mcp".into(),
                "--task-file".into(),
                "a \"quoted\" file".into(),
            ]),
            lean_system: None,
            extra: vec![],
            timeout: Duration::from_secs(1),
            log: None,
            env: vec![("HK_DEFER_LAND".into(), "1".into())],
        };
        let args = args_for(
            &r,
            true,
            "/path/with spaces/harnesskit",
            &["INPUT_FILE".into()],
        );
        assert!(args.windows(2).any(|a| a == ["--sandbox", "read-only"]));
        assert!(args.contains(&"features.shell_tool=false".into()));
        assert!(args.contains(&"model_reasoning_effort=\"high\"".into()));
        assert_eq!(args.last().unwrap(), "--task with spaces");
        let config = args.iter().find(|a| a.starts_with("mcp_servers=")).unwrap();
        let parsed: toml::Value = toml::from_str(config).unwrap();
        let server = &parsed["mcp_servers"]["harnesskit"];
        assert_eq!(
            server["command"].as_str(),
            Some("/path/with spaces/harnesskit")
        );
        assert_eq!(server["args"][2].as_str(), Some("a \"quoted\" file"));
        assert_eq!(server["env"]["HK_DEFER_LAND"].as_str(), Some("1"));
        assert_eq!(server["env"]["HK_LADDER_AGENT"].as_str(), Some("codex"));
        assert_eq!(server["env_vars"][0].as_str(), Some("INPUT_FILE"));
    }
}
