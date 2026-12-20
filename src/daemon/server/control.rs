//! Daemon IPC connection handling and control loop.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Sender, bounded};

use crate::daemon::protocol::{
    ErrorCode, MAX_LINE_BYTES, PingResult, Request, Response, ShutdownResult, parse_request_line,
};
use crate::daemon::server::state::{
    CONTROL_POLL_MS, INDEXER_ACK_TIMEOUT, IndexerCmd, SERVER_READ_TIMEOUT, Shared,
};
use crate::error::{Result, SeekError};
use crate::storage::now_unix_ms;

fn process_request(
    request: Request,
    shared: &Arc<Shared>,
    cmd_tx: &Sender<IndexerCmd>,
    shutdown: &mut bool,
) -> Response {
    shared.touch();
    match request {
        Request::Ping => Response::ok(PingResult {
            pong: true,
            pid: shared.pid,
            version: shared.version.clone(),
        }),
        Request::Status => Response::ok(shared.status_payload()),
        Request::Shutdown => {
            *shutdown = true;
            Response::ok(ShutdownResult {
                stopping: true,
                pid: shared.pid,
            })
        }
        Request::Flush { root } => {
            let (ack_tx, ack_rx) = bounded(1);
            if cmd_tx
                .send(IndexerCmd::Flush { root, ack: ack_tx })
                .is_err()
            {
                return Response::error(ErrorCode::Internal, "indexer is not running");
            }
            match ack_rx.recv_timeout(INDEXER_ACK_TIMEOUT) {
                Ok(Ok(result)) => Response::ok(result),
                Ok(Err(payload)) => Response::from_error(payload),
                Err(_) => Response::error(ErrorCode::Internal, "indexer did not respond"),
            }
        }
        Request::Reload => {
            let (ack_tx, ack_rx) = bounded(1);
            if cmd_tx.send(IndexerCmd::Reload { ack: ack_tx }).is_err() {
                return Response::error(ErrorCode::Internal, "indexer is not running");
            }
            match ack_rx.recv_timeout(INDEXER_ACK_TIMEOUT) {
                Ok(Ok(result)) => Response::ok(result),
                Ok(Err(payload)) => Response::from_error(payload),
                Err(_) => Response::error(ErrorCode::Internal, "indexer did not respond"),
            }
        }
    }
}

/// Handle one accepted connection; returns true when it requested shutdown.
fn handle_connection(
    stream: UnixStream,
    shared: &Arc<Shared>,
    cmd_tx: &Sender<IndexerCmd>,
) -> bool {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SERVER_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SERVER_READ_TIMEOUT));
    let mut buf = Vec::new();
    let mut limited = BufReader::new((&stream).take(MAX_LINE_BYTES as u64 + 2));
    if limited.read_until(b'\n', &mut buf).is_err() {
        return false;
    }
    if buf.is_empty() {
        return false;
    }
    let line_end = buf.iter().position(|&b| b == b'\n').unwrap_or(buf.len());
    let line = &buf[..line_end];
    let mut shutdown = false;
    let response = if line.len() > MAX_LINE_BYTES {
        Response::error(
            ErrorCode::BadRequest,
            format!("request line exceeds {MAX_LINE_BYTES} bytes"),
        )
    } else {
        match parse_request_line(line) {
            Ok(request) => process_request(request, shared, cmd_tx, &mut shutdown),
            Err(message) => Response::error(ErrorCode::BadRequest, message),
        }
    };
    let out = response.to_line();
    let _ = (&stream).write_all(out.as_bytes());
    let _ = (&stream).flush();
    shutdown
}

pub(super) fn control_loop(
    listener: UnixListener,
    socket_path: PathBuf,
    shared: Arc<Shared>,
    cmd_tx: Sender<IndexerCmd>,
) -> Result<i32> {
    listener
        .set_nonblocking(true)
        .map_err(|source| SeekError::Io {
            path: socket_path.clone(),
            source,
        })?;
    shared.touch();
    let mut shutdown = false;
    while !shutdown {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    shared.touch();
                    if handle_connection(stream, &shared, &cmd_tx) {
                        shutdown = true;
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    tracing::warn!(%err, "accept failed");
                    break;
                }
            }
        }
        if shutdown {
            break;
        }
        if shared.idle_timeout_secs > 0 && !shared.is_busy() {
            let idle_ms = shared.idle_timeout_secs.saturating_mul(1000);
            if now_unix_ms().saturating_sub(shared.last_activity()) >= idle_ms {
                tracing::info!("idle timeout reached; shutting down");
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(CONTROL_POLL_MS));
    }
    // Graceful stop: let the indexer flush pending work, then clean up.
    let _ = cmd_tx.send(IndexerCmd::Stop);
    Ok(0)
}
