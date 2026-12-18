//! Running commands: a shell in a directory with a time limit. On a timeout the whole
//! process group is stopped, so a test runner's children do not outlive it.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct ExecResult {
    /// The exit code; None when a signal ended the command.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

const MAX_CAPTURE: usize = 2_000_000;

impl ExecResult {
    /// stdout, then stderr under a heading when both have content.
    pub fn combined(&self) -> String {
        match (self.stdout.trim().is_empty(), self.stderr.trim().is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n[stderr]\n{}", self.stdout.trim_end(), self.stderr),
        }
    }
    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
}

fn drain(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < MAX_CAPTURE {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Run `command` with `sh -c` in `dir`, with `stdin` (may be empty) and a time limit.
pub fn run_shell_with_input(
    dir: &Path,
    command: &str,
    stdin: &str,
    timeout_s: u64,
    env: &[(&str, &str)],
) -> ExecResult {
    let argv = ["sh".to_string(), "-c".to_string(), command.to_string()];
    run_argv(dir, &argv, stdin, timeout_s, env)
}

/// Run a program (`argv[0]`) with arguments, in `dir`, with `stdin` and a time limit.
pub fn run_argv(
    dir: &Path,
    argv: &[String],
    stdin: &str,
    timeout_s: u64,
    env: &[(&str, &str)],
) -> ExecResult {
    let Some((program, args)) = argv.split_first() else {
        return ExecResult {
            code: Some(127),
            stderr: "nothing to run".into(),
            ..Default::default()
        };
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Programs must not wait for a terminal or page their output.
    cmd.env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("TERM", "dumb")
        .env("CI", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    for (k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecResult {
                code: Some(127),
                stderr: format!("could not start {program}: {e}"),
                ..Default::default()
            }
        }
    };
    if let Some(mut s) = child.stdin.take() {
        let input = stdin.to_string();
        std::thread::spawn(move || {
            let _ = s.write_all(input.as_bytes());
        });
    }
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + Duration::from_secs(timeout_s);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    #[cfg(unix)]
                    {
                        let _ = Command::new("kill")
                            .arg("-KILL")
                            .arg("--")
                            .arg(format!("-{}", child.id()))
                            .status();
                    }
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break None,
        }
    };
    ExecResult {
        code: status.and_then(|s| s.code()),
        stdout: out.and_then(|h| h.join().ok()).unwrap_or_default(),
        stderr: err.and_then(|h| h.join().ok()).unwrap_or_default(),
        timed_out,
    }
}

pub fn run_shell(dir: &Path, command: &str, timeout_s: u64) -> ExecResult {
    run_shell_with_input(dir, command, "", timeout_s, &[])
}

/// The last `max` characters of a text, with a note when it was cut.
pub fn tail(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        text.trim_end().to_string()
    } else {
        format!(
            "[… {} earlier characters omitted]\n{}",
            n - max,
            text.chars().skip(n - max).collect::<String>().trim_end()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_times_out_and_passes_input() {
        let dir = std::env::temp_dir();
        let r = run_shell(&dir, "echo out; echo err 1>&2; exit 3", 10);
        assert_eq!(
            (r.code, r.stdout.trim(), r.stderr.trim()),
            (Some(3), "out", "err")
        );
        assert!(r.combined().contains("[stderr]"));
        let started = Instant::now();
        let r = run_shell(&dir, "sleep 30 & sleep 30", 1);
        assert!(r.timed_out && started.elapsed() < Duration::from_secs(10));
        let r = run_shell_with_input(&dir, "cat; echo $HK_X", "hello\n", 10, &[("HK_X", "y")]);
        assert_eq!(r.stdout, "hello\ny\n");
        assert_eq!(tail("abcdef", 3), "[… 3 earlier characters omitted]\ndef");
    }
}
