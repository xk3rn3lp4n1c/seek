//! Optional background index daemon (architecture §8).
//!
//! The daemon watches enrolled roots, applies debounced incremental updates and
//! publishes new index generations. It never executes queries: CLI and TUI read
//! the published generation directly, and [`snapshot`] reports daemon freshness
//! from `daemon/state.json` without blocking on IPC.
//!
//! Lifecycle commands:
//! - `seek daemon start` (idempotent) spawns `seek daemon run` in the background
//! - `seek daemon status [--json]` queries the socket (`StatusPayload`)
//! - `seek daemon stop` sends `shutdown` and waits for the process to exit
//! - `seek daemon run` is the hidden foreground entry point
//!
//! The daemon is Unix-only; on other platforms every command fails with
//! [`SeekError::DaemonUnsupported`] (`error: daemon is not supported on this
//! platform`, exit 2).

pub mod client;
pub mod memory;
pub mod protocol;
pub mod server;
#[cfg(unix)]
pub mod transport_unix;
#[cfg(not(unix))]
pub mod transport_unsupported;

mod lifecycle;

use std::time::Duration;

use crate::cli::DaemonAction;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::search::DaemonFreshness;

/// Execute a `seek daemon ...` subcommand and return the process exit code.
pub fn run_command(action: &DaemonAction) -> Result<i32> {
    if !cfg!(unix) {
        return Err(SeekError::DaemonUnsupported);
    }
    let paths = AppPaths::resolve()?;
    match action {
        DaemonAction::Start => lifecycle::daemon_start(&paths),
        DaemonAction::Status { json } => lifecycle::daemon_status(&paths, *json),
        DaemonAction::Stop => lifecycle::daemon_stop(&paths),
        DaemonAction::Run => {
            paths.ensure_layout()?;
            server::run_foreground(&paths)
        }
    }
}

/// Read daemon freshness for search summaries without blocking on IPC.
///
/// Reads `daemon/state.json`; the daemon counts as running when its pid is
/// alive and the heartbeat is less than 15 seconds old.
pub fn snapshot(paths: &AppPaths) -> Option<DaemonFreshness> {
    let bytes = std::fs::read(paths.daemon_state_path()).ok()?;
    let state: protocol::StateFile = serde_json::from_slice(&bytes).ok()?;
    if !client::pid_alive(state.pid) {
        return None;
    }
    let now = crate::storage::now_unix_ms();
    if now.saturating_sub(state.updated_at_unix_ms) > client::SNAPSHOT_FRESH_MS {
        return None;
    }
    let pending_changes: u64 = state.roots.iter().map(|root| root.pending).sum();
    let generation = state.roots.iter().filter_map(|root| root.generation).max();
    Some(DaemonFreshness {
        running: true,
        pending_changes,
        generation,
    })
}

/// Best-effort `reload` notification sent by index CLI commands after the
/// registry or a root index changed. Failures (no daemon running, timeout) are
/// ignored.
pub fn notify_reload(paths: &AppPaths) {
    let mut client = client::DaemonClient::for_paths(paths, Duration::from_millis(200));
    let _ = client.request_with_timeout(&protocol::Request::Reload, Duration::from_secs(5));
}
