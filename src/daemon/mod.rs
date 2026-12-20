//! Optional background index daemon (owned by WP3).
//!
//! WP1 stub: `seek daemon ...` reports "not implemented yet" (exit code 2) and
//! [`snapshot`] always returns `None`. WP3 implements the lifecycle, IPC
//! protocol and per-root indexer state machine.

pub mod client;
pub mod protocol;
pub mod server;
#[cfg(unix)]
pub mod transport_unix;
#[cfg(not(unix))]
pub mod transport_unsupported;

use crate::cli::DaemonAction;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::search::DaemonFreshness;

/// Execute a `seek daemon ...` subcommand and return the process exit code.
pub fn run_command(_action: &DaemonAction) -> Result<i32> {
    Err(SeekError::NotImplemented("seek daemon"))
}

/// Read daemon freshness for search summaries without blocking on IPC.
///
/// WP1 stub: returns `None`; WP3 reads `daemon/state.json` and checks pid
/// liveness.
pub fn snapshot(_paths: &AppPaths) -> Option<DaemonFreshness> {
    None
}
