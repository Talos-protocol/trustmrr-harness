//! Finding and running a workspace's tests, and reading which tests failed.
//!
//! The regression check rests on this: a test that passed before the run and fails after it
//! is objective evidence against the change. Everything else a test run says (tests the
//! model wrote, a suite that never ran) is weaker and is reported as such.

use crate::exec::{tail, ExecResult};
use crate::workspace::Workspace;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default)]
pub struct TestRun {
    pub code: Option<i32>,
    pub timed_out: bool,
    /// The run got as far as executing tests.
    pub ran: bool,
    pub failing: BTreeSet<String>,
    pub output: String,
}

impl TestRun {
    pub fn green(&self) -> bool {
        self.ran && self.code == Some(0) && !self.timed_out
    }
    pub fn tail(&self, max: usize) -> String {
        tail(&self.output, max)
    }
}

/// The command that runs the workspace's tests, when one can be worked out.
pub fn detect_command(ws: &Workspace) -> Option<String> {
    let files = ws.files();
    let has = |name: &str| files.iter().any(|f| f == name);
    // The project's own runner comes first: it knows the environment the tests need.
    for script in [
        "check",
        "test",
        "run_tests",
        "run_tests.sh",
        "scripts/test",
        "scripts/check",
        "bin/test",
    ] {
        if has(script) && ws.read(script).is_some_and(|t| t.starts_with("#!")) {
            return Some(format!("./{script}"));
        }
    }
    if has("Makefile")
        && ws
            .read("Makefile")
            .is_some_and(|m| m.lines().any(|l| l.starts_with("test:")))
        && !has("package.json")
        && !has("Cargo.toml")
    {
        return Some("make test".into());
    }
    let py_tests = files.iter().any(|f| {
        let base = f.rsplit('/').next().unwrap_or(f);
        f.ends_with(".py")
            && (base.starts_with("test_")
                || base.ends_with("_test.py")
                || f.starts_with("tests/")
                || f.contains("/tests/"))
    });
    if py_tests {
        if ws.exec("python3 -m pytest --version", 20).code == Some(0) {
            return Some("python3 -m pytest -q -x --no-header -p no:cacheprovider".into());
        }
        // unittest discovers test*.py by default; *_test.py files need the pattern.
        let pattern = if files
            .iter()
            .any(|f| f.rsplit('/').next().unwrap_or(f).ends_with("_test.py"))
        {
            " -p '*_test.py'"
        } else {
            ""
        };
        return Some(format!("python3 -m unittest discover{pattern}"));
    }
    if has("package.json") {
        if let Some(pkg) = ws
            .read("package.json")
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        {
            if pkg["scripts"]["test"]
                .as_str()
                .is_some_and(|t| !t.contains("no test specified"))
            {
                return Some("npm test --silent".into());
            }
        }
    }
    if has("Cargo.toml") {
        return Some("cargo test -q".into());
    }
    if has("go.mod") {
        return Some("go test ./...".into());
    }
    if has("Makefile")
        && ws
            .read("Makefile")
            .is_some_and(|m| m.lines().any(|l| l.starts_with("test:")))
    {
        return Some("make test".into());
    }
    None
}

/// Test identifiers that failed or errored, from the output of the common runners.
pub fn parse_failures(output: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in output.lines() {
        let l = line.trim();
        // pytest: "FAILED tests/test_a.py::test_x - AssertionError" / "ERROR tests/test_a.py::test_x"
        for prefix in ["FAILED ", "ERROR "] {
            if let Some(rest) = l.strip_prefix(prefix) {
                let id = rest.split(" - ").next().unwrap_or(rest).trim();
                if id.contains("::") || id.ends_with(".py") {
                    out.insert(id.to_string());
                }
            }
        }
        // unittest: "FAIL: test_x (pkg.mod.Class.test_x)" / "ERROR: test_x (pkg.mod.Class)"
        for prefix in ["FAIL: ", "ERROR: "] {
            if let Some(rest) = l.strip_prefix(prefix) {
                if let (Some(name), Some(open)) = (rest.split_whitespace().next(), rest.find('(')) {
                    let owner = rest[open + 1..].trim_end_matches(')');
                    let id = if owner.ends_with(name) {
                        owner.to_string()
                    } else {
                        format!("{owner}.{name}")
                    };
                    out.insert(id);
                }
            }
        }
        // go: "--- FAIL: TestX (0.00s)"
        if let Some(rest) = l.strip_prefix("--- FAIL: ") {
            out.insert(rest.split_whitespace().next().unwrap_or(rest).to_string());
        }
        // cargo: "test path::name ... FAILED"
        if let Some(rest) = l.strip_prefix("test ") {
            if let Some(name) = rest.strip_suffix(" ... FAILED") {
                out.insert(name.to_string());
            }
        }
        // jest / vitest: "✕ name" or "× name"
        for mark in ["✕ ", "× "] {
            if let Some(rest) = l.strip_prefix(mark) {
                out.insert(rest.split(" (").next().unwrap_or(rest).trim().to_string());
            }
        }
    }
    out
}

fn classify(r: &ExecResult) -> TestRun {
    let output = r.combined();
    let low = output.to_lowercase();
    let could_not_run = matches!(r.code, Some(126) | Some(127))
        || low.contains("no module named pytest")
        || low.contains("command not found")
        || low.contains("no tests ran")
        || low.contains("ran 0 tests")
        || r.code == Some(5) && low.contains("no tests");
    let collected_error =
        low.contains("error collecting") || low.contains("errors during collection");
    // pytest stops the whole session on a collection error ("Interrupted: 1 error during
    // collection"); unittest reports a module it could not import as a `_FailedTest`. Either way
    // no test executed, whatever failure lines the output has.
    let failing = parse_failures(&output);
    let interrupted = low.contains("interrupted:") && low.contains("during collection");
    let import_only = !failing.is_empty()
        && failing
            .iter()
            .all(|f| f.contains("_FailedTest") || f.contains("loader."));
    TestRun {
        code: r.code,
        timed_out: r.timed_out,
        ran: !(could_not_run
            || r.timed_out
            || interrupted
            || import_only
            || collected_error && failing.is_empty()),
        failing: parse_failures(&output),
        output,
    }
}

/// How the tests stood before the change, taken in the background on a snapshot of the workspace
/// (a git worktree of its state when the run started), so the agent starts work at once.
pub struct Baseline {
    handle: std::thread::JoinHandle<TestRun>,
}

impl Baseline {
    /// Start one, when the workspace is a git repository a worktree can be made from.
    pub fn start(ws: &Workspace, command: &str, timeout_s: u64) -> Option<Baseline> {
        let root = ws.root();
        if !root.join(".git").exists() {
            return None;
        }
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .ok()
        };
        let _ = git(&["worktree", "prune"]);
        let snap = git(&["stash", "create"])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                git(&["rev-parse", "HEAD"])
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
            })?;
        let dir = std::env::temp_dir().join(format!(
            "hk-baseline-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let d = dir.to_string_lossy().to_string();
        let made = git(&["worktree", "add", "--detach", "--quiet", &d, &snap])?;
        if !made.status.success() {
            return None;
        }
        // Files the agent's workspace has but git does not track yet: copied, so the snapshot
        // tests what is there (a missing fixture would make tests fail before the change that do
        // not, and fake a fix).
        if let Some(o) = git(&["ls-files", "--others", "--exclude-standard", "-z"]) {
            for f in String::from_utf8_lossy(&o.stdout)
                .split('\0')
                .filter(|f| !f.is_empty())
            {
                let (src, dst) = (root.join(f), dir.join(f));
                if src.metadata().map(|m| m.len() > 5_000_000).unwrap_or(true) {
                    continue;
                }
                if let Some(p) = dst.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                let _ = std::fs::copy(&src, &dst);
            }
        }
        // What a test run needs but git does not hold: installed dependencies.
        #[cfg(unix)]
        for dep in ["node_modules", ".venv", "venv", "vendor", "target"] {
            if root.join(dep).is_dir() && !dir.join(dep).exists() {
                let _ = std::os::unix::fs::symlink(root.join(dep), dir.join(dep));
            }
        }
        let sandbox = ws.sandbox().rooted_at(&dir);
        let full = command.replace(" -x ", " ").replace(" -x", "");
        let handle = std::thread::spawn(move || {
            let r = classify(&sandbox.run(&format!("{full} 2>&1"), "", timeout_s, &[]));
            let _ = std::process::Command::new("git")
                .args(["worktree", "remove", "--force", &d])
                .current_dir(&root)
                .output();
            r
        });
        Some(Baseline { handle })
    }

    /// Wait for it.
    pub fn finish(self) -> TestRun {
        self.handle.join().unwrap_or_default()
    }
}

pub fn run_tests(ws: &Workspace, command: &str, timeout_s: u64) -> TestRun {
    // `-x` stops at the first failure, which hides the others: a full list needs a full run.
    let full = command.replace(" -x ", " ").replace(" -x", "");
    classify(&ws.exec(&format!("{full} 2>&1"), timeout_s))
}

/// The file a test identifier names, when it names one (`tests/test_a.py::test_x`, `pkg.test_mod.Class.test_x`).
pub fn test_file(id: &str, files: &[String]) -> Option<String> {
    if let Some((path, _)) = id.split_once("::") {
        return Some(path.to_string());
    }
    if id.ends_with(".py") {
        return Some(id.to_string());
    }
    // Dotted unittest id: the longest prefix that is a module file.
    let parts: Vec<&str> = id.split('.').collect();
    for n in (1..parts.len()).rev() {
        let candidate = format!("{}.py", parts[..n].join("/"));
        if files.contains(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_failures_from_common_runners() {
        let out = "FAILED tests/test_a.py::test_x - AssertionError: 1 != 2\nERROR tests/test_b.py::test_y\nFAIL: test_z (pkg.test_mod.Case.test_z)\nERROR: test_w (pkg.test_mod.Case)\n--- FAIL: TestGo (0.00s)\ntest util::tests::adds ... FAILED\n  ✕ renders (3 ms)\nFAILED (failures=2)\n";
        let f = parse_failures(out);
        assert_eq!(
            f.into_iter().collect::<Vec<_>>(),
            [
                "TestGo",
                "pkg.test_mod.Case.test_w",
                "pkg.test_mod.Case.test_z",
                "renders",
                "tests/test_a.py::test_x",
                "tests/test_b.py::test_y",
                "util::tests::adds"
            ]
        );
    }

    #[test]
    fn maps_test_ids_to_files() {
        let files = vec!["pkg/test_mod.py".to_string()];
        assert_eq!(
            test_file("tests/test_a.py::test_x", &files).as_deref(),
            Some("tests/test_a.py")
        );
        assert_eq!(
            test_file("pkg.test_mod.Case.test_z", &files).as_deref(),
            Some("pkg/test_mod.py")
        );
        assert_eq!(test_file("TestGo", &files), None);
    }
}
