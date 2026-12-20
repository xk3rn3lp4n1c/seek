//! Non-Unix transport stub: every daemon operation reports unsupported
//! (architecture §2.6, §10).

use std::path::Path;
use std::time::Duration;

use crate::error::{Result, SeekError};

/// Always fails: the daemon is Unix-only.
pub fn connect(_socket: &Path, _timeout: Duration) -> Result<()> {
    Err(SeekError::DaemonUnsupported)
}

/// Always false: no daemon can be reachable on this platform.
pub fn socket_is_live(_socket: &Path, _timeout: Duration) -> bool {
    false
}

/// Always fails: the daemon is Unix-only.
pub fn send_request(
    _socket: &Path,
    _timeout: Duration,
    _request_line: &[u8],
    _max_response: usize,
) -> Result<Vec<u8>> {
    Err(SeekError::DaemonUnsupported)
}
