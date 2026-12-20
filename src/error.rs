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

    #[error("invalid query: {0}")]
    InvalidQuery(String),

    #[error("invalid regex: {0}")]
    InvalidRegex(String),

    #[error("{0}")]
    InvalidArgs(String),

    #[error("{0} is not implemented yet")]
    NotImplemented(&'static str),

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
