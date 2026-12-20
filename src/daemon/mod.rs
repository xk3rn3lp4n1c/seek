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

use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::cli::DaemonAction;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::output::{escape_display, escape_path, escape_text};
use crate::search::DaemonFreshness;

/// Maximum bytes read from the end of `daemon.log` when reporting a failed
/// `daemon start` (bounds memory for a runaway log).
const LOG_TAIL_BYTES: u64 = 64 * 1024;

/// Execute a `seek daemon ...` subcommand and return the process exit code.
pub fn run_command(action: &DaemonAction) -> Result<i32> {
    if !cfg!(unix) {
        return Err(SeekError::DaemonUnsupported);
    }
    let paths = AppPaths::resolve()?;
    match action {
        DaemonAction::Start => daemon_start(&paths),
        DaemonAction::Status { json } => daemon_status(&paths, *json),
        DaemonAction::Stop => daemon_stop(&paths),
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

// ── daemon start ────────────────────────────────────────────────────────────

fn open_daemon_lock(path: &Path) -> Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|source| SeekError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = file.metadata() {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                let mut permissions = metadata.permissions();
                permissions.set_mode(0o600);
                let _ = file.set_permissions(permissions);
            }
        }
    }
    Ok(file)
}

fn try_lock_daemon(file: &File) -> std::result::Result<bool, SeekError> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(source)) => Err(SeekError::Io {
            path: std::path::PathBuf::from("daemon.lock"),
            source,
        }),
    }
}

fn read_pid_file(paths: &AppPaths) -> Option<u32> {
    std::fs::read_to_string(paths.daemon_pid_path())
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn read_state_pid(paths: &AppPaths) -> Option<u32> {
    let bytes = std::fs::read(paths.daemon_state_path()).ok()?;
    let state: protocol::StateFile = serde_json::from_slice(&bytes).ok()?;
    Some(state.pid)
}

fn read_running_pid(paths: &AppPaths) -> Option<u32> {
    for _ in 0..20 {
        if let Some(pid) = read_pid_file(paths) {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    read_state_pid(paths).or_else(|| {
        let mut client = client::DaemonClient::for_paths(paths, client::CONNECT_TIMEOUT);
        client.ping().ok().map(|ping| ping.pid)
    })
}

fn remove_if_exists(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

fn print_log_tail(path: &Path, max_lines: usize) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let file_len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start_offset = file_len.saturating_sub(LOG_TAIL_BYTES);
    if start_offset > 0 && file.seek(SeekFrom::Start(start_offset)).is_err() {
        return;
    }
    let mut bytes = Vec::new();
    if file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes).is_err() {
        return;
    }
    // Drop the partial first line when we started reading mid-file.
    if start_offset > 0
        && let Some(newline) = bytes.iter().position(|&b| b == b'\n')
    {
        bytes.drain(..=newline);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    for line in &lines[start..] {
        eprintln!("{}", escape_display(line.as_bytes(), None));
    }
}

/// Serialize concurrent `daemon start` invocations: held from the liveness
/// check through stale-file cleanup, spawning and the readiness wait so two
/// starts can never both decide "not running" and unlink each other's socket.
fn acquire_start_lock(paths: &AppPaths) -> Result<File> {
    let path = paths.daemon_dir().join("daemon.start.lock");
    let file = open_daemon_lock(&path)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(SeekError::Other(
                        "timed out waiting for another 'seek daemon start' to finish".to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(SeekError::Io { path, source });
            }
        }
    }
}

fn daemon_start(paths: &AppPaths) -> Result<i32> {
    paths.ensure_layout()?;
    // Held for the whole function (released on drop/return).
    let _start_lock = acquire_start_lock(paths)?;
    let lock_file = open_daemon_lock(&paths.daemon_lock_path())?;
    let acquired = try_lock_daemon(&lock_file)?;
    if !acquired {
        let pid = read_running_pid(paths).unwrap_or(0);
        println!("daemon already running (pid {pid})");
        return Ok(0);
    }
    // We hold the daemon lock (and the start lock): no live daemon exists.
    // Release the daemon lock before spawning so the child can take it, and
    // clean up stale files left by a dead daemon.
    drop(lock_file);
    remove_if_exists(&paths.daemon_socket_path());
    remove_if_exists(&paths.daemon_pid_path());
    remove_if_exists(&paths.daemon_state_path());

    let log_path = paths.daemon_log_path();
    let log = crate::storage::create_private_file(&log_path)?;
    let log_err = log.try_clone().map_err(|source| SeekError::Io {
        path: log_path.clone(),
        source,
    })?;
    let exe = std::env::current_exe()
        .map_err(|err| SeekError::Other(format!("cannot locate seek executable: {err}")))?;
    let mut command = Command::new(exe);
    command
        .arg("daemon")
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|err| SeekError::Other(format!("cannot spawn daemon: {err}")))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut client = client::DaemonClient::for_paths(paths, client::CONNECT_TIMEOUT);
    let mut ready = false;
    loop {
        if client.ping().is_ok() {
            ready = true;
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    if ready {
        let pid = read_pid_file(paths)
            .or_else(|| client.ping().ok().map(|ping| ping.pid))
            .unwrap_or(0);
        println!(
            "daemon started (pid {pid}, socket {})",
            escape_path(&paths.daemon_socket_path())
        );
        return Ok(0);
    }

    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    print_log_tail(&log_path, 10);
    remove_if_exists(&paths.daemon_socket_path());
    remove_if_exists(&paths.daemon_pid_path());
    Err(SeekError::Other("daemon failed to start".to_string()))
}

// ── daemon status ───────────────────────────────────────────────────────────

fn format_uptime(uptime_ms: u64) -> String {
    let total_secs = uptime_ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}s")
    } else {
        format!("{minutes}m {seconds:02}s")
    }
}

fn print_status_text(payload: &protocol::StatusPayload) {
    println!(
        "daemon: running (pid {}, uptime {})",
        payload.pid,
        format_uptime(payload.uptime_ms)
    );
    println!("socket: {}", escape_text(&payload.socket));
    println!("idle timeout: {}s", payload.idle_timeout_secs);
    if payload.roots.is_empty() {
        println!("roots: none");
    } else {
        println!("roots:");
        for root in &payload.roots {
            let generation = root
                .generation
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_string());
            let last_flush = root
                .last_flush_unix_ms
                .map(crate::config::format_unix_ms)
                .unwrap_or_else(|| "never".to_string());
            let mut line = format!(
                "  {} ({}) {} generation={} pending={} last_flush={}",
                escape_text(&root.path),
                escape_text(&root.root_id),
                escape_text(&root.state),
                generation,
                root.pending,
                last_flush
            );
            if let Some(error) = &root.last_error {
                line.push_str(&format!(" error={}", escape_text(error)));
            }
            println!("{line}");
        }
    }
}

fn daemon_status(paths: &AppPaths, json: bool) -> Result<i32> {
    let mut client = client::DaemonClient::for_paths(paths, client::CONNECT_TIMEOUT);
    let payload = match client.status() {
        Ok(payload) => payload,
        Err(err) if client::is_connection_error(&err) => {
            println!("daemon: not running");
            return Ok(1);
        }
        Err(err) => return Err(err),
    };
    if json {
        let line = serde_json::to_string(&payload)
            .map_err(|err| SeekError::Other(format!("cannot serialize JSON: {err}")))?;
        println!("{line}");
    } else {
        print_status_text(&payload);
    }
    Ok(0)
}

// ── daemon stop ─────────────────────────────────────────────────────────────

fn daemon_stop(paths: &AppPaths) -> Result<i32> {
    let mut client = client::DaemonClient::for_paths(paths, client::CONNECT_TIMEOUT);
    let pid = match client.shutdown() {
        Ok(result) => Some(result.pid),
        Err(err) if client::is_connection_error(&err) => {
            println!("daemon not running");
            return Ok(0);
        }
        Err(err) => return Err(err),
    };
    let pid = pid
        .or_else(|| read_pid_file(paths))
        .or_else(|| read_state_pid(paths));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let alive = match pid {
            Some(pid) => client::pid_alive(pid),
            None => client.is_reachable(),
        };
        if !alive {
            break;
        }
        if Instant::now() >= deadline {
            if let Some(pid) = pid {
                let _ = client::terminate_process(pid);
                let escalate = Instant::now() + Duration::from_secs(2);
                while client::pid_alive(pid) && Instant::now() < escalate {
                    std::thread::sleep(Duration::from_millis(25));
                }
                if client::pid_alive(pid) {
                    return Err(SeekError::Other(format!("daemon (pid {pid}) did not stop")));
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    println!("daemon stopped");
    Ok(0)
}
