//! Unix-domain socket transport for the daemon (architecture §8, §10).
//!
//! The socket lives at `<data_dir>/daemon/seek.sock` inside the 0700 daemon
//! directory and is chmodded to 0600. The client sends one request line and
//! reads one response line per connection with bounded line lengths.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use crate::config::create_private_dir_all;
use crate::error::{Result, SeekError};

fn io_error(path: &Path, source: std::io::Error) -> SeekError {
    SeekError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Probe the socket by connecting and immediately closing the connection.
pub fn connect(socket: &Path, timeout: Duration) -> Result<()> {
    let stream = UnixStream::connect(socket).map_err(|err| io_error(socket, err))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    Ok(())
}

/// True when a daemon is accepting connections on `socket`.
pub fn socket_is_live(socket: &Path, timeout: Duration) -> bool {
    connect(socket, timeout).is_ok()
}

/// Send one request line and read one response line.
pub fn send_request(
    socket: &Path,
    timeout: Duration,
    request_line: &[u8],
    max_response: usize,
) -> Result<Vec<u8>> {
    let mut stream = UnixStream::connect(socket).map_err(|err| io_error(socket, err))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| io_error(socket, err))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| io_error(socket, err))?;
    stream
        .write_all(request_line)
        .map_err(|err| io_error(socket, err))?;
    stream.flush().map_err(|err| io_error(socket, err))?;

    let mut line = Vec::new();
    let mut reader = BufReader::new((&stream).take(max_response as u64 + 1));
    let _ = reader.read_until(b'\n', &mut line).map_err(|err| {
        // Timeouts surface as WouldBlock/TimedOut; keep the error kind so the
        // caller can classify the daemon as not responding.
        io_error(socket, err)
    })?;
    if line.len() > max_response {
        return Err(SeekError::Other(format!(
            "daemon response exceeds {max_response} bytes"
        )));
    }
    if line.is_empty() {
        return Err(SeekError::Other(
            "daemon closed the connection without a response".to_string(),
        ));
    }
    Ok(line)
}

/// Bind the daemon socket, cleaning up a stale socket left by a dead daemon.
///
/// A socket that still accepts connections means another daemon is running.
pub fn bind_listener(socket: &Path) -> Result<UnixListener> {
    if let Some(parent) = socket.parent() {
        create_private_dir_all(parent)?;
    }
    match fs::symlink_metadata(socket) {
        Ok(_) => {
            if socket_is_live(socket, Duration::from_millis(200)) {
                return Err(SeekError::Other(
                    "another daemon is already running".to_string(),
                ));
            }
            fs::remove_file(socket).map_err(|err| io_error(socket, err))?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(io_error(socket, err)),
    }
    let listener = UnixListener::bind(socket).map_err(|err| io_error(socket, err))?;
    let metadata = fs::symlink_metadata(socket).map_err(|err| io_error(socket, err))?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o600);
    fs::set_permissions(socket, permissions).map_err(|err| io_error(socket, err))?;
    Ok(listener)
}
