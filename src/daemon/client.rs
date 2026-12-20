//! Daemon client: connect, NDJSON requests and pid liveness helpers
//! (architecture §8).
//!
//! The protocol is one request line then one response line per connection, so
//! a [`DaemonClient`] stores the socket path and opens a fresh connection per
//! request. Connect probes for CLI commands use a short 500 ms timeout so a
//! dead or hung daemon never blocks search or index operations.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::protocol::{
    FlushResult, PingResult, ReloadResult, Request, Response, ShutdownResult, StatusPayload,
    parse_response_line,
};
#[cfg(unix)]
use super::transport_unix as transport;
#[cfg(not(unix))]
use super::transport_unsupported as transport;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};

/// Timeout for connect probes from `daemon start|status|stop`.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// Timeout for ordinary requests (`ping`, `status`, `shutdown`).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for a synchronous `flush` (applies pending changes and publishes).
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for `reload` (re-reads the registry and indexes new roots).
pub const RELOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum accepted response line length.
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// `daemon::snapshot` treats `state.json` as fresh for this long.
pub const SNAPSHOT_FRESH_MS: u64 = 15_000;

/// Client for the daemon's Unix-domain socket.
#[derive(Clone, Debug)]
pub struct DaemonClient {
    socket: PathBuf,
    connect_timeout: Duration,
    request_timeout: Duration,
}

impl DaemonClient {
    /// Client configured for `paths` with the given connect-probe timeout.
    pub fn for_paths(paths: &AppPaths, connect_timeout: Duration) -> Self {
        Self {
            socket: paths.daemon_socket_path(),
            connect_timeout,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// Client for an explicit socket path.
    pub fn from_socket(socket: PathBuf) -> Self {
        Self {
            socket,
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    /// Socket path used by this client.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Override the timeout used by [`DaemonClient::request`].
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Verify a daemon is accepting connections on the socket.
    ///
    /// Returns a connection error (`SeekError::Io`) when no daemon is running
    /// and `SeekError::DaemonUnsupported` on non-Unix platforms.
    pub fn connect(paths: &AppPaths, connect_timeout: Duration) -> Result<Self> {
        let client = Self::for_paths(paths, connect_timeout);
        transport::connect(&client.socket, connect_timeout)?;
        Ok(client)
    }

    /// True when the socket currently accepts connections.
    pub fn is_reachable(&self) -> bool {
        transport::socket_is_live(&self.socket, self.connect_timeout)
    }

    /// Send one request with the default request timeout.
    pub fn request(&mut self, request: &Request) -> Result<Response> {
        self.request_with_timeout(request, self.request_timeout)
    }

    /// Send one request with an explicit timeout.
    pub fn request_with_timeout(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<Response> {
        let line = request.to_line();
        let raw =
            transport::send_request(&self.socket, timeout, line.as_bytes(), MAX_RESPONSE_BYTES)?;
        parse_response_line(&raw).map_err(|msg| SeekError::Other(format!("daemon error: {msg}")))
    }

    fn call<T: serde::de::DeserializeOwned>(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<T> {
        let response = self.request_with_timeout(request, timeout)?;
        response.result_as::<T>().map_err(SeekError::Other)
    }

    /// `{"cmd":"ping"}`.
    pub fn ping(&mut self) -> Result<PingResult> {
        self.call(&Request::Ping, self.request_timeout)
    }

    /// `{"cmd":"status"}`.
    pub fn status(&mut self) -> Result<StatusPayload> {
        self.call(&Request::Status, self.request_timeout)
    }

    /// `{"cmd":"shutdown"}`.
    pub fn shutdown(&mut self) -> Result<ShutdownResult> {
        self.call(&Request::Shutdown, self.request_timeout)
    }

    /// `{"cmd":"flush","root":...}`. `root = None` flushes every root.
    pub fn flush(&mut self, root: Option<&str>) -> Result<FlushResult> {
        let request = Request::Flush {
            root: root.map(str::to_string),
        };
        self.call(&request, FLUSH_TIMEOUT)
    }

    /// `{"cmd":"reload"}`.
    pub fn reload(&mut self) -> Result<ReloadResult> {
        self.call(&Request::Reload, RELOAD_TIMEOUT)
    }
}

impl From<super::protocol::ErrorPayload> for SeekError {
    fn from(payload: super::protocol::ErrorPayload) -> Self {
        SeekError::Other(format!("{:?}: {}", payload.code, payload.message))
    }
}

/// True when `err` represents a transport failure (no daemon listening, socket
/// missing, connection reset or read timeout).
pub fn is_connection_error(err: &SeekError) -> bool {
    match err {
        SeekError::Io { source, .. } => matches!(
            source.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

/// True when `pid` refers to a live (and signalable) process.
///
/// On Unix this uses `kill(pid, 0)`: a zero signal performs existence and
/// permission checks without delivering anything. `EPERM` means the process
/// exists but belongs to another user, which still counts as alive.
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` delivers no signal; it only queries whether the
    // process exists and is accessible. No pointers are involved.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn pid_alive(_pid: u32) -> bool {
    false
}

/// Send `SIGTERM` to `pid` (best-effort; Unix only).
#[cfg(unix)]
pub fn terminate_process(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: plain `kill` syscall with a valid pid and signal number; no
    // memory access or pointer arguments.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0 }
}

#[cfg(not(unix))]
pub fn terminate_process(_pid: u32) -> bool {
    false
}

/// Send `SIGKILL` to `pid` (best-effort; Unix only, used by test guards).
#[cfg(unix)]
pub fn kill_process(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: plain `kill` syscall with a valid pid and signal number; no
    // memory access or pointer arguments.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) == 0 }
}

#[cfg(not(unix))]
pub fn kill_process(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_alive_and_bogus_pid_is_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        // Pids are capped below i32::MAX on supported Unix platforms.
        assert!(!pid_alive(u32::MAX));
    }

    #[test]
    fn connection_errors_are_classified() {
        let missing = SeekError::Io {
            path: PathBuf::from("/nonexistent.sock"),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        };
        assert!(is_connection_error(&missing));
        let other = SeekError::Other("bad".to_string());
        assert!(!is_connection_error(&other));
    }
}
