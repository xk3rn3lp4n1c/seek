//! Daemon indexer thread: state machine driving watcher batches and publishes.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender};

use crate::config::{AppPaths, MAX_AUTO_THREADS};
use crate::daemon::protocol::{RootStatus, StateFile};
use crate::daemon::server::state::{IndexerCmd, RootPhase, RootRuntime, Shared, Wake};
use crate::storage::now_unix_ms;
use crate::storage::write_atomic;
use crate::watcher::{WatchMessage, WatcherCommand};

mod events;
mod flush;
mod roots;
mod timers;

pub(super) struct Indexer {
    paths: AppPaths,
    shared: Arc<Shared>,
    threads: usize,
    watch_rx: Receiver<WatchMessage>,
    cmd_rx: Receiver<IndexerCmd>,
    watcher_cmd_tx: Sender<WatcherCommand>,
    roots: Vec<RootRuntime>,
    registry_mtime: Option<SystemTime>,
    last_tick_at: u64,
    last_heartbeat_at: u64,
    watch_closed: bool,
    stop_requested: bool,
}

impl Indexer {
    pub(super) fn new(
        paths: AppPaths,
        shared: Arc<Shared>,
        watch_rx: Receiver<WatchMessage>,
        cmd_rx: Receiver<IndexerCmd>,
        watcher_cmd_tx: Sender<WatcherCommand>,
    ) -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, MAX_AUTO_THREADS);
        let now = now_unix_ms();
        Self {
            paths,
            shared,
            threads,
            watch_rx,
            cmd_rx,
            watcher_cmd_tx,
            roots: Vec::new(),
            registry_mtime: None,
            last_tick_at: now,
            last_heartbeat_at: now,
            watch_closed: false,
            stop_requested: false,
        }
    }

    pub(super) fn run(mut self) {
        let now = now_unix_ms();
        self.shared.touch();
        self.reload_registry(now);
        self.write_state(now);
        self.publish_status();
        loop {
            let now = now_unix_ms();
            self.run_due_timers(now);
            if self.stop_requested {
                break;
            }
            let timeout = self.next_timeout(now_unix_ms());
            let wake = if self.watch_closed {
                crossbeam_channel::select! {
                    recv(self.cmd_rx) -> msg => Wake::Cmd(msg.ok()),
                    default(timeout) => Wake::Tick,
                }
            } else {
                crossbeam_channel::select! {
                    recv(self.cmd_rx) -> msg => Wake::Cmd(msg.ok()),
                    recv(self.watch_rx) -> msg => Wake::Watch(msg.ok()),
                    default(timeout) => Wake::Tick,
                }
            };
            match wake {
                Wake::Cmd(Some(cmd)) => {
                    if self.handle_cmd(cmd) {
                        break;
                    }
                }
                Wake::Cmd(None) => break,
                Wake::Watch(Some(msg)) => self.handle_watch(msg, now_unix_ms()),
                Wake::Watch(None) => self.watch_closed = true,
                Wake::Tick => {}
            }
        }
        self.shutdown();
    }

    pub(super) fn publish_status(&self) {
        let statuses: Vec<RootStatus> = self.roots.iter().map(RootRuntime::status).collect();
        let pending_total: u64 = statuses.iter().map(|root| root.pending).sum();
        if let Ok(mut guard) = self.shared.roots.lock() {
            *guard = statuses;
        }
        self.shared
            .pending_total
            .store(pending_total, Ordering::SeqCst);
    }

    pub(super) fn write_state(&self, now: u64) {
        let state = StateFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            updated_at_unix_ms: now,
            roots: self.roots.iter().map(RootRuntime::state_root).collect(),
        };
        let mut bytes = match serde_json::to_vec(&state) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        bytes.push(b'\n');
        if let Err(err) = write_atomic(&self.paths.daemon_state_path(), &bytes) {
            tracing::warn!(%err, "cannot write daemon state.json");
        }
    }

    pub(super) fn shutdown(&mut self) {
        let now = now_unix_ms();
        let _guard = self.shared.busy();
        for i in 0..self.roots.len() {
            if !matches!(self.roots[i].phase, RootPhase::Watching) || self.roots[i].memory.is_none()
            {
                continue;
            }
            let changes = self.roots[i].debouncer.take();
            if !changes.is_empty() {
                let result = {
                    let RootRuntime {
                        memory, root_abs, ..
                    } = &mut self.roots[i];
                    memory
                        .as_mut()
                        .map(|memory| memory.apply_changes(root_abs, &changes))
                };
                if let Some(Ok(applied)) = result
                    && applied > 0
                {
                    self.roots[i].dirty = true;
                }
            }
            if self.roots[i].dirty {
                let _ = self.publish_root(i, now);
            }
        }
        self.write_state(now);
        let _ = self.watcher_cmd_tx.send(WatcherCommand::Stop);
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}
