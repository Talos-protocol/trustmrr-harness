//! Errors returned by the engine.

use std::path::PathBuf;

/// Result alias for engine operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong in the engine. Variants carry enough context for a caller to
/// report the problem without access to the engine's internals.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The workspace root does not exist or is not a directory.
    #[error("workspace root {0} is not a directory")]
    NotADirectory(PathBuf),
    /// Reading or writing a file failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// What the engine was doing ("read", "write", "rename", ...).
        op: &'static str,
        /// The file involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A tree-sitter grammar could not be loaded (a build or version mismatch).
    #[error("language {language}: {message}")]
    Grammar {
        /// Language id, e.g. "python".
        language: &'static str,
        /// What failed.
        message: String,
    },
    /// The persisted snapshot is unreadable. The engine discards it and rebuilds; this error is
    /// only surfaced by the snapshot API itself.
    #[error("snapshot {path}: {reason}")]
    Snapshot {
        /// The snapshot file.
        path: PathBuf,
        /// Why it was rejected (version, checksum, decode).
        reason: String,
    },
    /// A unit id does not name a unit in the current index.
    #[error("unknown unit id: {0}")]
    UnknownUnit(String),
    /// A caller passed an argument the engine cannot use.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

impl Error {
    pub(crate) fn io(op: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            op,
            path: path.into(),
            source,
        }
    }
}
