//! Filesystem watching and debounced change batching (architecture §8, §13).
//!
//! One `notify` watcher (the recommended backend: FSEvents on macOS, inotify on
//! Linux, ReadDirectoryChangesW on Windows) observes every enrolled root
//! recursively. Raw events are mapped to [`RawKind`] values relative to each
//! root and forwarded to the daemon indexer channel; error/overflow events
//! become [`WatchMessage::Error`] signals or full-root rescans.

pub mod debounce;
mod events;
mod map;

pub use debounce::{ChangeKind, Debouncer};
pub use events::{RawChange, RawKind, WATCH_CHANNEL_CAPACITY, WatchMessage, debounce_change};
pub use map::map_event;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use crossbeam_channel::{Receiver, Sender, unbounded};
use notify::{Event, EventKind, RecursiveMode, Watcher};

use crate::storage::RootId;

use events::forward_watch_message;

/// Commands sent from the daemon indexer to the watcher thread.
pub enum WatcherCommand {
    /// Replace the set of watched roots; the ack carries per-root watch errors.
    SetRoots {
        roots: Vec<(RootId, PathBuf)>,
        ack: Sender<Vec<(RootId, String)>>,
    },
    Stop,
}

/// Handle to the watcher thread.
pub struct WatcherHandle {
    tx: Sender<WatcherCommand>,
    join: Option<JoinHandle<()>>,
}

impl WatcherHandle {
    /// A cloneable sender for issuing [`WatcherCommand`]s.
    pub fn sender(&self) -> Sender<WatcherCommand> {
        self.tx.clone()
    }

    /// Stop the watcher thread and wait for it to exit.
    pub fn stop(&mut self) {
        let _ = self.tx.send(WatcherCommand::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the watcher thread owning the `notify` watcher.
pub fn spawn_watcher(msg_tx: Sender<WatchMessage>) -> WatcherHandle {
    let (cmd_tx, cmd_rx) = unbounded::<WatcherCommand>();
    let handler_tx = msg_tx;
    let roots: Arc<RwLock<Vec<(RootId, PathBuf)>>> = Arc::new(RwLock::new(Vec::new()));
    let handler_roots = roots.clone();
    let join = std::thread::Builder::new()
        .name("seek-watcher".to_string())
        .spawn(move || watcher_thread(cmd_rx, handler_tx, handler_roots))
        .expect("spawn watcher thread");
    WatcherHandle {
        tx: cmd_tx,
        join: Some(join),
    }
}

fn watcher_thread(
    cmd_rx: Receiver<WatcherCommand>,
    handler_tx: Sender<WatchMessage>,
    handler_roots: Arc<RwLock<Vec<(RootId, PathBuf)>>>,
) {
    let callback_roots = handler_roots.clone();
    let callback = move |result: notify::Result<Event>| {
        let roots_snapshot: Vec<(RootId, PathBuf)> = match callback_roots.read() {
            Ok(guard) => guard.clone(),
            Err(_) => return,
        };
        if roots_snapshot.is_empty() {
            return;
        }
        match result {
            Ok(event) => {
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                for (root_id, root) in &roots_snapshot {
                    for kind in map_event(root, &event) {
                        forward_watch_message(
                            &handler_tx,
                            WatchMessage::Change(RawChange {
                                root_id: *root_id,
                                kind,
                            }),
                        );
                    }
                }
            }
            Err(err) => {
                let attributed = err
                    .paths
                    .iter()
                    .filter_map(|path| {
                        roots_snapshot
                            .iter()
                            .filter(|(_, root)| path.starts_with(root))
                            .max_by_key(|(_, root)| root.components().count())
                            .map(|(root_id, _)| *root_id)
                    })
                    .next();
                forward_watch_message(
                    &handler_tx,
                    WatchMessage::Error {
                        root_id: attributed,
                        message: err.to_string(),
                    },
                );
            }
        }
    };

    let mut setup_error: Option<String> = None;
    let mut watcher = match notify::recommended_watcher(callback) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            setup_error = Some(format!("cannot start filesystem watcher: {err}"));
            None
        }
    };

    let mut watched: HashMap<RootId, PathBuf> = HashMap::new();
    while let Ok(command) = cmd_rx.recv() {
        match command {
            WatcherCommand::Stop => break,
            WatcherCommand::SetRoots { roots, ack } => {
                if let Ok(mut guard) = handler_roots.write() {
                    *guard = roots.clone();
                }
                let mut errors: Vec<(RootId, String)> = Vec::new();
                if let Some(watcher) = watcher.as_mut() {
                    let desired: HashMap<RootId, PathBuf> = roots.iter().cloned().collect();
                    for (id, path) in watched.clone() {
                        if desired.get(&id) != Some(&path) {
                            let _ = watcher.unwatch(&path);
                            watched.remove(&id);
                        }
                    }
                    for (id, path) in &desired {
                        if watched.get(id) == Some(path) {
                            continue;
                        }
                        match watcher.watch(path, RecursiveMode::Recursive) {
                            Ok(()) => {
                                watched.insert(*id, path.clone());
                            }
                            Err(err) => errors
                                .push((*id, format!("cannot watch {}: {err}", path.display()))),
                        }
                    }
                } else {
                    let message = setup_error
                        .clone()
                        .unwrap_or_else(|| "filesystem watcher is unavailable".to_string());
                    for (id, _) in &roots {
                        errors.push((*id, message.clone()));
                    }
                }
                let _ = ack.send(errors);
            }
        }
    }
    drop(watcher);
}
