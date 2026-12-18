//! Optional, human-readable artifacts for the CLI's existing result JSON.

use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

const README: &str = "# HarnessKit run artifacts\n\n\
- [report.md](report.md): human-readable summary of the result and its evidence.\n\
- [result.json](result.json): complete machine-readable result, identical to stdout.\n\n\
A ladder's final model is not necessarily accepted. Check acceptance, evidence and landing separately.\n\
To reproduce a run, use the same task, harness, model settings and workspace; these artifacts are not a workspace snapshot.\n\
These files may contain sensitive task or result content. Review before sharing.\n";

/// Reserve a new directory before an expensive run. Do not clobber old reports.
pub(crate) fn prepare(dir: &Path, out: Option<&Path>) -> Result<(), String> {
    // An output inside the bundle could overwrite an artifact after it is written.
    if let Some(out) = out {
        if out.starts_with(dir) {
            return Err("--out must be outside --report-dir".into());
        }
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("--report-dir {}: {e}", dir.display()))?;
    }
    fs::create_dir(dir)
        .map_err(|e| format!("--report-dir {} (must be new): {e}", dir.display()))?;
    if let Some(out) = out {
        let parent = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let (Ok(parent), Ok(bundle)) = (parent.canonicalize(), dir.canonicalize()) {
            if parent.starts_with(&bundle) {
                let _ = fs::remove_dir(dir);
                return Err("--out must be outside --report-dir".into());
            }
        }
    }
    Ok(())
}

fn create(path: &Path, contents: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(contents.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn write(dir: &Path, result: &Value, json: &str, task: &str) -> Result<(), String> {
    create(&dir.join("result.json"), &format!("{json}\n"))?;
    create(&dir.join("report.md"), &render(result, task))?;
    create(&dir.join("README.md"), README)
}

// Text from tools and models is data, not Markdown or HTML.
fn cell(value: &Value) -> String {
    if value.is_null() {
        return "—".into();
    }
    let raw = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('`', "\\`")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn field(report: &mut String, label: &str, value: &Value) {
    report.push_str(&format!("| {label} | {} |\n", cell(value)));
}

// Indented blocks keep arbitrary model output literal (even embedded fences).
fn block(report: &mut String, label: &str, value: &Value) {
    if value.is_null() || value.as_str() == Some("") {
        return;
    }
    let raw = value.as_str().map(str::to_owned).unwrap_or_else(|| {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    });
    report.push_str(&format!("\n## {label}\n\n"));
    for line in raw.lines() {
        report.push_str("    ");
        report.push_str(line);
        report.push('\n');
    }
}

fn render(result: &Value, task: &str) -> String {
    let mut report = "# HarnessKit run report\n\nFull data: [result.json](result.json).\n\n| Field | Value |\n| --- | --- |\n".to_string();
    for (label, key) in [
        ("Run", "run_id"),
        ("Ladder", "ladder"),
        ("Harness", "harness"),
        ("Outcome", "outcome"),
        ("Accepted", "accepted"),
        ("Support", "support"),
        ("Model", "model"),
        ("Final model", "final_model"),
        ("Final run", "final_run"),
        ("Reason", "reason"),
        ("Steps", "steps"),
        ("Wall time (s)", "wall_s"),
        ("Wall time (ms)", "wall_ms"),
    ] {
        if result.get(key).is_some() {
            field(&mut report, label, &result[key]);
        }
    }
    if result.get("cost_usd").is_some() {
        field(&mut report, "Reported cost (USD)", &result["cost_usd"]);
    }
    block(&mut report, "Task", &Value::String(task.into()));
    if let Some(attempts) = result["attempts"].as_array() {
        report.push_str("\n## Ladder attempts\n\n| Model | Evidence | Support | Decision | Time (s) | Tokens | Reported cost (USD) |\n| --- | --- | --- | --- | ---: | ---: | ---: |\n");
        for attempt in attempts {
            let row = [
                &attempt["model"],
                &attempt["evidence"],
                &attempt["support"],
                &attempt["decision"],
                &attempt["session"]["wall_s"],
                &attempt["session"]["tokens"],
                if attempt["session"]["cost_reported"] == false {
                    &Value::Null
                } else {
                    &attempt["session"]["cost_usd"]
                },
            ]
            .map(cell);
            report.push_str(&format!("| {} |\n", row.join(" | ")));
        }
        if let Some(last) = attempts.last() {
            block(
                &mut report,
                "Final attempt response",
                &last["session"]["final_text"],
            );
        }
    }
    block(&mut report, "Submission", &result["submission"]);
    block(&mut report, "Final response", &result["final_text"]);
    block(&mut report, "Landing", &result["landed"]);
    block(&mut report, "Usage", &result["usage"]);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn crate_time() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    #[test]
    fn embedded_result_is_readable_and_json_is_unchanged() {
        let dir = std::env::temp_dir().join(format!(
            "hk-report-test-{}-{}",
            std::process::id(),
            crate_time()
        ));
        let result = json!({"run_id":"r1", "outcome":"finished","support":"verified",
            "steps":3,"submission":{"answer":42},"final_text":"hello\n# not a heading",
            "usage":{"input_tokens":12}});
        let json = serde_json::to_string_pretty(&result).unwrap();
        prepare(&dir, None).unwrap();
        write(&dir, &result, &json, "test task").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("result.json")).unwrap(),
            format!("{json}\n")
        );
        let md = fs::read_to_string(dir.join("report.md")).unwrap();
        assert!(md.contains("| Support | verified |"));
        assert!(md.contains("    # not a heading"));
        assert!(md.contains("## Submission"));
        assert!(md.contains("    test task"));
        assert!(fs::read_to_string(dir.join("README.md"))
            .unwrap()
            .contains("[report.md](report.md)"));
        assert!(prepare(&dir, None).is_err());
        assert!(write(&dir, &json!({}), "{}", "").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ladder_report_distinguishes_rejection_and_escapes_cells() {
        let result = json!({"ladder":"l1","accepted":false,"final_model":"opus","cost_usd":0.25,
            "attempts":[{"model":"haiku","evidence":"none","decision":"retry | <bad>\nnext",
            "session":{"wall_s":1.5,"tokens":15,"cost_usd":0.1,"final_text":"not verified"}}]});
        let md = render(&result, "test task");
        assert!(md.contains("| Accepted | false |"));
        assert!(md.contains("retry \\| &lt;bad&gt; next"));
        assert!(md.contains("## Final attempt response"));
        assert!(md.contains("    not verified"));
    }
}
