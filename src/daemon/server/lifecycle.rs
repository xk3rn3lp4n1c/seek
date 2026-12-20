//! Daemon process lifecycle: locks, pid file, tracing and foreground run.

use std::io::Write;
use std::sync::Arc;

use crossbeam_channel::bounded;

use crate::config::{AppPaths, create_private_dir_all};
use crate::daemon::protocol::StateFile;
use crate::daemon::server::control::control_loop;
use crate::daemon::server::indexer::Indexer;
use crate::daemon::server::state::{Shared, resolve_idle_timeout_secs};
use crate::daemon::transport_unix;
use crate::error::{Result, SeekError};
use crate::storage::{now_unix_ms, write_atomic};
use crate::watcher::{WATCH_CHANNEL_CAPACITY, WatcherHandle, spawn_watcher};

fn acquire_daemon_lock(paths: &AppPaths) -> Result<std::fs::File> {
    create_private_dir_all(&paths.daemon_dir())?;
    let path = paths.daemon_lock_path();
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|source| SeekError::Io {
        path: path.clone(),
        source,
    })?;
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
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(SeekError::Other(
            "another daemon is already running".to_string(),
        )),
        Err(std::fs::TryLockError::Error(source)) => Err(SeekError::Io { path, source }),
    }
}

fn write_pid_file(paths: &AppPaths) -> Result<()> {
    let path = paths.daemon_pid_path();
    let mut file = crate::storage::create_private_file(&path)?;
    let pid = std::process::id();
    file.write_all(format!("{pid}\n").as_bytes())
        .map_err(|source| SeekError::Io { path, source })?;
    file.sync_all().ok();
    Ok(())
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("SEEK_DAEMON_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init();
}

/// Run the daemon in the foreground until `shutdown`, idle timeout or error.
pub fn run_foreground(paths: &AppPaths) -> Result<i32> {
    init_tracing();
    paths.ensure_layout()?;
    let _lock = acquire_daemon_lock(paths)?;
    write_pid_file(paths)?;
    let socket_path = paths.daemon_socket_path();
    let listener = match transport_unix::bind_listener(&socket_path) {
        Ok(listener) => listener,
        Err(err) => {
            let _ = std::fs::remove_file(paths.daemon_pid_path());
            return Err(err);
        }
    };
    let pid = std::process::id();
    let started = now_unix_ms();
    let idle_timeout = resolve_idle_timeout_secs();
    tracing::info!(
        pid,
        socket = %socket_path.display(),
        idle_timeout_secs = idle_timeout,
        "daemon starting"
    );
    // Initial heartbeat so `daemon::snapshot` and permission checks see a
    // fresh state.json as soon as the socket accepts requests.
    let initial_state = StateFile {
        pid,
        version: env!("CARGO_PKG_VERSION").to_string(),
        updated_at_unix_ms: started,
        roots: Vec::new(),
    };
    let initial_write = serde_json::to_vec(&initial_state)
        .map_err(|err| SeekError::Other(format!("cannot serialize state.json: {err}")))
        .and_then(|mut bytes| {
            bytes.push(b'\n');
            write_atomic(&paths.daemon_state_path(), &bytes)
        });
    if let Err(err) = initial_write {
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_file(paths.daemon_pid_path());
        return Err(err);
    }
    let shared = Arc::new(Shared::new(pid, socket_path.clone(), started, idle_timeout));
    let (watch_tx, watch_rx) = bounded(WATCH_CHANNEL_CAPACITY);
    let mut watcher: WatcherHandle = spawn_watcher(watch_tx);
    let watcher_cmd_tx = watcher.sender();
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let indexer = Indexer::new(
        paths.clone(),
        shared.clone(),
        watch_rx,
        cmd_rx,
        watcher_cmd_tx,
    );
    let indexer_handle = std::thread::Builder::new()
        .name("seek-indexer".to_string())
        .spawn(move || indexer.run())
        .map_err(|err| SeekError::Other(format!("cannot spawn indexer thread: {err}")))?;

    let result = control_loop(listener, socket_path.clone(), shared, cmd_tx);
    let _ = indexer_handle.join();
    watcher.stop();

    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(paths.daemon_pid_path());
    let _ = std::fs::remove_file(paths.daemon_state_path());
    tracing::info!("daemon stopped");
    result
}
