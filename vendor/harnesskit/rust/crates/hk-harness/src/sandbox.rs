//! Isolation for commands the model chooses (the `shell` tool and the test runs that execute
//! code the model wrote).
//!
//! What is enforced, by platform:
//! - **macOS** (`sandbox-exec`, Seatbelt): no outbound network; writes only inside the workspace
//!   and the temporary directories. Reads are not restricted.
//! - **Linux** (`bwrap`, bubblewrap): a separate network namespace (no network); the file system
//!   is read-only except the workspace and a private `/tmp`.
//! - Elsewhere, or when the tool is missing or refused by the host (some container runtimes do
//!   not allow namespaces): nothing. `auto` then runs unsandboxed and says so; `os` refuses to start.
//!
//! The harness's own commands (spec tools, checks, the landing step) are the harness author's
//! code and are not sandboxed.

use crate::exec::{run_argv, ExecResult};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    /// The platform's sandbox when it works here, else none.
    Auto,
    /// The platform's sandbox, or an error.
    Os,
    None,
}

impl SandboxMode {
    pub fn parse(s: &str) -> Result<SandboxMode, String> {
        match s {
            "auto" | "" => Ok(SandboxMode::Auto),
            "os" => Ok(SandboxMode::Os),
            "none" | "off" => Ok(SandboxMode::None),
            other => Err(format!("unknown sandbox \"{other}\" (auto, os, none)")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    None,
    Seatbelt(String),
    Bubblewrap,
}

#[derive(Debug, Clone)]
pub struct Sandbox {
    kind: Kind,
    root: PathBuf,
    /// Why there is no sandbox, when `auto` fell back to none.
    pub note: Option<String>,
}

fn seatbelt_profile(root: &Path) -> String {
    let esc = |p: &Path| {
        p.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    };
    let mut writable = vec![
        root.to_path_buf(),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/private/var/folders"),
    ];
    if let Ok(t) = std::env::var("TMPDIR") {
        if let Ok(c) = std::fs::canonicalize(t) {
            writable.push(c);
        }
    }
    let allows: Vec<String> = writable
        .iter()
        .map(|p| format!("(subpath \"{}\")", esc(p)))
        .collect();
    format!(
        "(version 1)\n(allow default)\n(deny network-outbound (remote ip))\n(deny file-write*)\n(allow file-write* {} (subpath \"/dev\"))\n",
        allows.join(" ")
    )
}

fn have(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
}

impl Sandbox {
    pub fn none(root: &Path) -> Sandbox {
        Sandbox {
            kind: Kind::None,
            root: root.to_path_buf(),
            note: None,
        }
    }

    /// Set up the sandbox for a workspace, checking that it actually runs a command here.
    pub fn open(root: &Path, mode: SandboxMode) -> Result<Sandbox, String> {
        if mode == SandboxMode::None {
            return Ok(Sandbox::none(root));
        }
        let candidate = if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file()
        {
            Some(Kind::Seatbelt(seatbelt_profile(root)))
        } else if cfg!(target_os = "linux") && have("bwrap") {
            Some(Kind::Bubblewrap)
        } else {
            None
        };
        let why_not = match candidate {
            Some(kind) => {
                let sb = Sandbox {
                    kind,
                    root: root.to_path_buf(),
                    note: None,
                };
                let probe = sb.run("true", "", 20, &[]);
                if probe.ok() {
                    return Ok(sb);
                }
                format!(
                    "the platform sandbox does not run here: {}",
                    probe
                        .combined()
                        .trim()
                        .chars()
                        .take(200)
                        .collect::<String>()
                )
            }
            None => "no platform sandbox is available (sandbox-exec on macOS, bwrap on Linux)"
                .to_string(),
        };
        match mode {
            SandboxMode::Os => Err(format!("sandbox \"os\" was asked for, but {why_not}")),
            _ => Ok(Sandbox {
                note: Some(why_not),
                ..Sandbox::none(root)
            }),
        }
    }

    /// The same isolation, for commands run in another folder (a snapshot of the workspace).
    pub fn rooted_at(&self, dir: &Path) -> Sandbox {
        Sandbox {
            kind: match &self.kind {
                Kind::Seatbelt(_) => Kind::Seatbelt(seatbelt_profile(dir)),
                k => k.clone(),
            },
            root: dir.to_path_buf(),
            note: self.note.clone(),
        }
    }

    pub fn active(&self) -> bool {
        self.kind != Kind::None
    }

    pub fn label(&self) -> &'static str {
        match self.kind {
            Kind::None => "none",
            Kind::Seatbelt(_) => "macos-seatbelt",
            Kind::Bubblewrap => "bubblewrap",
        }
    }

    /// One sentence for tool descriptions: only what is actually enforced.
    pub fn describe(&self) -> &'static str {
        match self.kind {
            Kind::None => "Commands run without isolation: do not send the workspace's contents anywhere.",
            Kind::Seatbelt(_) | Kind::Bubblewrap => "There is no network access, and files can be written only inside the workspace and temporary directories.",
        }
    }

    pub fn argv(&self, command: &str) -> Vec<String> {
        let sh = ["sh".to_string(), "-c".to_string(), command.to_string()];
        match &self.kind {
            Kind::None => sh.to_vec(),
            Kind::Seatbelt(profile) => {
                let mut v = vec![
                    "/usr/bin/sandbox-exec".to_string(),
                    "-p".to_string(),
                    profile.clone(),
                ];
                v.extend(sh);
                v
            }
            Kind::Bubblewrap => {
                let root = self.root.to_string_lossy().to_string();
                let mut v: Vec<String> = [
                    "bwrap",
                    "--die-with-parent",
                    "--unshare-net",
                    "--ro-bind",
                    "/",
                    "/",
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--tmpfs",
                    "/tmp",
                    "--bind",
                    &root,
                    &root,
                    "--chdir",
                    &root,
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                v.extend(sh);
                v
            }
        }
    }

    pub fn run(
        &self,
        command: &str,
        stdin: &str,
        timeout_s: u64,
        env: &[(&str, &str)],
    ) -> ExecResult {
        run_argv(&self.root, &self.argv(command), stdin, timeout_s, env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_runs_plainly_and_os_is_enforced_where_available() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let plain = Sandbox::open(&root, SandboxMode::None).unwrap();
        assert!(!plain.active());
        assert_eq!(plain.run("echo hi", "", 10, &[]).stdout, "hi\n");

        let sb = Sandbox::open(&root, SandboxMode::Auto).unwrap();
        if !sb.active() {
            eprintln!("no platform sandbox here: {:?}", sb.note);
            return;
        }
        // Inside the workspace: allowed.
        let r = sb.run("echo ok > inside.txt && cat inside.txt", "", 10, &[]);
        assert!(r.ok(), "{}", r.combined());
        // Outside: refused, and nothing is written.
        let outside_dir = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
        let outside = outside_dir.path().join("escape.txt");
        let r = sb.run(&format!("echo no > '{}'", outside.display()), "", 10, &[]);
        assert!(
            !r.ok() && !outside.exists(),
            "a write outside the workspace went through"
        );
        // Network: refused.
        let r = sb.run(
            "python3 -c \"import socket; socket.create_connection(('1.1.1.1', 53), timeout=3)\"",
            "",
            20,
            &[],
        );
        assert!(!r.ok(), "an outbound connection went through");
    }
}
