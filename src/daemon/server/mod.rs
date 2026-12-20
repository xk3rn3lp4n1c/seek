//! Daemon control loop, IPC server and indexer thread (architecture §8).
//!
//! Threads:
//! - *control* (main): non-blocking accept loop on the Unix socket; serves
//!   `ping`/`status` directly, forwards `flush`/`reload` to the indexer and
//!   triggers graceful shutdown on `shutdown` or idle timeout.
//! - *watcher-io*: owns the `notify` watcher and forwards mapped events to the
//!   indexer channel ([`crate::watcher`]).
//! - *indexer*: owns the per-root state machine (`Indexer`), debouncers and
//!   in-memory indexes; applies changes, publishes generations, writes
//!   `daemon/state.json` heartbeats and reloads the registry.

#[cfg(unix)]
mod control;
#[cfg(unix)]
mod indexer;
#[cfg(unix)]
mod lifecycle;
#[cfg(unix)]
mod state;

#[cfg(unix)]
pub use lifecycle::run_foreground;
#[cfg(unix)]
pub use state::{
    DEFAULT_IDLE_TIMEOUT_SECS, FULL_REBUILD_MIN_THRESHOLD, IDLE_TIMEOUT_ENV,
    resolve_idle_timeout_secs,
};

#[cfg(not(unix))]
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1800;
#[cfg(not(unix))]
pub const IDLE_TIMEOUT_ENV: &str = "SEEK_DAEMON_IDLE_SECS";
#[cfg(not(unix))]
pub const FULL_REBUILD_MIN_THRESHOLD: u64 = 2000;

#[cfg(not(unix))]
pub fn resolve_idle_timeout_secs() -> u64 {
    DEFAULT_IDLE_TIMEOUT_SECS
}

/// Non-Unix stub: the daemon is not supported on this platform.
#[cfg(not(unix))]
pub fn run_foreground(_paths: &crate::config::AppPaths) -> crate::error::Result<i32> {
    Err(crate::error::SeekError::DaemonUnsupported)
}
