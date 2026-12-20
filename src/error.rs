//! Fatal error type shared across the crate.
//!
//! Fatal errors always map to exit code 2 (bad arguments, invalid regex, missing
//! paths, corrupt index in strict mode, ...). Per-file problems during a scan are
//! non-fatal warnings and never change the exit code.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum SeekError {
    #[error("path not found: {}", .path.display())]
    PathNotFound { path: PathBuf },

    /// Strict `--mode indexed` for a path outside every enrolled root.
    #[error(
        "--mode indexed requires an indexed root: '{}' is not inside an enrolled root (run 'seek index add {}')",
        .path.display(),
        .path.display()
    )]
    NotEnrolled { path: PathBuf },

    /// Strict `--mode indexed` for a query the trigram index cannot answer.
    #[error(
        "--mode indexed requires a case-sensitive literal query of at least 3 bytes without --regex/--ignore-case/--fuzzy; use --mode auto"
    )]
    QueryNotEligible,

    /// Strict `--mode indexed` against a root whose generation is unusable.
    #[error(
        "index for {} is {}; run 'seek index rebuild {}'",
        .root.display(),
        .state,
        .root.display()
    )]
    IndexUnavailable { root: PathBuf, state: String },

    /// Strict `--mode indexed` query policy is looser than the index policy.
    #[error(
        "index for {} was built {}; use --mode auto (reconciles live) or run 'seek index rebuild {} {}'",
        .root.display(),
        .detail,
        .root.display(),
        .flag
    )]
    PolicyIncompatible {
        root: PathBuf,
        detail: String,
        flag: String,
    },

    /// Index metadata has a different schema version than this binary.
    #[error(
        "index for {} has incompatible schema version {} (expected {}); run 'seek index rebuild {}'",
        .root.display(),
        .found,
        .expected,
        .root.display()
    )]
    IncompatibleIndex {
        root: PathBuf,
        found: u32,
        expected: u32,
    },

    /// Another writer holds the root or registry lock past the timeout.
    #[error(
        "index busy for {}: {} (run 'seek daemon stop' if the daemon is updating it)",
        .root.display(),
        .message
    )]
    IndexBusy { root: PathBuf, message: String },

    /// `index status|remove|rebuild` selector did not resolve to an enrolled root.
    #[error("root is not enrolled: {}", .path.display())]
    RootNotEnrolled { path: PathBuf },

    /// Corrupt registry / index bytes detected while reading.
    #[error("corrupt index: {0}")]
    IndexCorrupt(String),

    #[error("invalid query: {0}")]
    InvalidQuery(String),

    #[error("invalid regex: {0}")]
    InvalidRegex(String),

    #[error("{0}")]
    InvalidArgs(String),

    #[error("{0} is not implemented yet")]
    NotImplemented(&'static str),

    /// Daemon commands are only available on Unix platforms (architecture §2.6, §10).
    #[error("daemon is not supported on this platform")]
    DaemonUnsupported,

    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to write output: {0}")]
    Output(#[source] std::io::Error),

    #[error("{0}")]
    Other(String),
}

impl SeekError {
    /// Exit code for a fatal error. Always 2 per the CLI contract.
    pub fn exit_code(&self) -> i32 {
        2
    }
}

pub type Result<T> = std::result::Result<T, SeekError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_unsupported_contract() {
        let err = SeekError::DaemonUnsupported;
        assert_eq!(err.to_string(), "daemon is not supported on this platform");
        assert_eq!(err.exit_code(), 2);
    }
}
