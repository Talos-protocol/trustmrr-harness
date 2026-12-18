//! Finding the files to index.
//!
//! The walk respects `.gitignore`, `.ignore` and git's global excludes (ripgrep's `ignore`
//! crate), always skips VCS and HarnessKit state directories, and only yields files that some
//! registered parser accepts. Paths are workspace-relative with `/` separators on every platform,
//! so ids and rankings are identical across operating systems.

use crate::error::{Error, Result};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Directories never indexed, whatever the ignore files say.
pub const ALWAYS_SKIP: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".harness",
    ".harnesskit",
    "node_modules",
    "__pycache__",
    ".venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
];

/// A candidate file with the metadata used to decide whether it changed.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Workspace-relative path with `/` separators.
    pub rel: String,
    /// Absolute path.
    pub abs: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (0 when unavailable).
    pub mtime_ns: u128,
}

/// Walk `root` and return the files `accept` takes, sorted by relative path.
///
/// Files larger than `max_bytes` are returned in the second list (skipped, but reported).
pub fn walk(
    root: &Path,
    accept: &dyn Fn(&str) -> bool,
    max_bytes: u64,
    follow_links: bool,
) -> Result<(Vec<SourceFile>, Vec<String>)> {
    if !root.is_dir() {
        return Err(Error::NotADirectory(root.to_path_buf()));
    }
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(false)
        .follow_links(follow_links)
        .require_git(false)
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| ALWAYS_SKIP.contains(&n)))
        });
    let mut files = Vec::new();
    let mut too_large = Vec::new();
    for entry in builder.build() {
        // Unreadable entries (permissions, races with deletion) are skipped, not fatal: the
        // index covers what can be read, and the next refresh retries.
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let abs = entry.path().to_path_buf();
        let Ok(relp) = abs.strip_prefix(root) else {
            continue;
        };
        let Some(rel) = rel_string(relp) else {
            continue;
        };
        if !accept(&rel) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        if meta.len() > max_bytes {
            too_large.push(rel);
            continue;
        }
        files.push(SourceFile {
            rel,
            abs,
            size: meta.len(),
            mtime_ns,
        });
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    too_large.sort();
    Ok((files, too_large))
}

/// A relative path as a `/`-separated UTF-8 string; None for non-UTF-8 names.
fn rel_string(p: &Path) -> Option<String> {
    let mut out = String::new();
    for (i, c) in p.components().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(c.as_os_str().to_str()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn walk_respects_gitignore_and_skips_state_dirs() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for (p, s) in [
            ("a.py", "x"),
            ("pkg/b.py", "y"),
            ("build/c.py", "z"),
            (".harness/d.py", "w"),
            ("node_modules/e.py", "v"),
            ("big.py", &"#".repeat(100)),
            ("notes.txt", "t"),
        ] {
            fs::create_dir_all(r.join(p).parent().unwrap()).unwrap();
            fs::write(r.join(p), s).unwrap();
        }
        fs::write(r.join(".gitignore"), "build/\n").unwrap();
        let (files, large) = walk(r, &|p| p.ends_with(".py"), 50, false).unwrap();
        let rels: Vec<_> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, vec!["a.py", "pkg/b.py"]);
        assert_eq!(large, vec!["big.py"]);
    }

    #[test]
    fn walk_rejects_missing_root() {
        assert!(matches!(
            walk(Path::new("/definitely/not/here"), &|_| true, 10, false),
            Err(Error::NotADirectory(_))
        ));
    }
}
