//! Index building and management commands (owned by WP2).
//!
//! WP1 stub: `seek index ...` reports "not implemented yet" through the normal
//! error path (exit code 2). WP2 replaces this module with the registry, build
//! pipeline and `add` / `list` / `status` / `rebuild` / `remove` / `clear`
//! handlers.

use crate::cli::IndexAction;
use crate::error::{Result, SeekError};

/// Execute a `seek index ...` subcommand and return the process exit code.
pub fn run_command(_action: &IndexAction) -> Result<i32> {
    Err(SeekError::NotImplemented("seek index"))
}
