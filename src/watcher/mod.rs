//! Filesystem watching and debounced change batching (architecture §8, §13).
//!
//! One `notify` watcher (the recommended backend: FSEvents on macOS, inotify on
//! Linux, ReadDirectoryChangesW on Windows) observes every enrolled root
//! recursively. Raw events are mapped to [`RawKind`] values relative to each
//! root and forwarded to the daemon indexer channel; error/overflow events
//! become [`WatchMessage::Error`] signals or full-root rescans.

pub mod debounce;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use crossbeam_channel::{Receiver, Sender, unbounded};
use notify::{Event, EventKind, RecursiveMode, Watcher};

use crate::storage::RootId;

pub use debounce::{ChangeKind, Debouncer};

/// Capacity of the bounded watcher → indexer channel. When it is saturated the
/// watcher escalates the dropped change to a whole-root rescan instead of
/// blocking or growing the queue.
pub const WATCH_CHANNEL_CAPACITY: usize = 4096;

/// Try to enqueue `msg` without blocking. On overflow, a dropped change is
/// replaced by a root rescan so the indexer still reconciles that root.
fn forward_watch_message(tx: &Sender<WatchMessage>, msg: WatchMessage) {
    match tx.try_send(msg) {
        Ok(()) => {}
        Err(crossbeam_channel::TrySendError::Full(msg)) => {
            if let WatchMessage::Change(raw) = msg {
                let _ = tx.try_send(WatchMessage::Change(RawChange {
                    root_id: raw.root_id,
                    kind: RawKind::RescanRoot,
                }));
            }
        }
        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {}
    }
}

/// One raw change for an enrolled root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawChange {
    pub root_id: RootId,
    pub kind: RawKind,
}

/// Raw change mapped from a `notify` event, with root-relative paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawKind {
    /// File created or modified; the path may or may not still exist.
    Upsert(PathBuf),
    /// Path removed (or no longer exists); the path was a file or directory.
    Remove(PathBuf),
    /// Existing directory whose subtree changed.
    RescanDir(PathBuf),
    /// Whole root must be reconciled.
    RescanRoot,
}

/// Message sent from the watcher thread to the daemon indexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchMessage {
    Change(RawChange),
    /// Watcher backend error (including `MaxFilesWatch`). `root_id` is `None`
    /// when the event could not be attributed to one root.
    Error {
        root_id: Option<RootId>,
        message: String,
    },
}

/// Convert a raw watcher change into the debouncer representation.
pub fn debounce_change(kind: RawKind) -> (PathBuf, ChangeKind) {
    match kind {
        RawKind::Upsert(rel) => (rel, ChangeKind::Upsert),
        RawKind::Remove(rel) => (rel, ChangeKind::Remove),
        RawKind::RescanDir(rel) => (rel.clone(), ChangeKind::RescanDir(rel)),
        RawKind::RescanRoot => (PathBuf::new(), ChangeKind::RescanRoot),
    }
}

/// True for ignore files whose change alters the set of indexed files.
fn is_ignore_file(rel: &Path) -> bool {
    if let Some(name) = rel.file_name().and_then(|name| name.to_str())
        && matches!(name, ".gitignore" | ".ignore" | ".seekignore")
    {
        return true;
    }
    let bytes = crate::storage::path_to_rel_bytes(rel);
    bytes == b".git/info/exclude" || bytes.ends_with(b"/.git/info/exclude")
}

/// Map one `notify::Event` to raw changes relative to `root` (architecture §8).
///
/// - `Access` events are ignored.
/// - `need_rescan()` events become [`RawKind::RescanRoot`] (when relevant to
///   this root).
/// - Paths outside `root` are skipped.
/// - Changes to ignore files (`.gitignore`, `.ignore`, `.seekignore`,
///   `.git/info/exclude`) or events on the root itself become `RescanRoot`.
/// - Removed or no-longer-existing paths become `Remove(rel)`.
/// - Existing directories become `RescanDir(rel)`.
/// - Everything else becomes `Upsert(rel)`.
pub fn map_event(root: &Path, event: &Event) -> Vec<RawKind> {
    if matches!(event.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    if event.need_rescan() {
        if event.paths.is_empty() {
            return vec![RawKind::RescanRoot];
        }
        let relevant = event
            .paths
            .iter()
            .any(|path| path.starts_with(root) || root.starts_with(path));
        return if relevant {
            vec![RawKind::RescanRoot]
        } else {
            Vec::new()
        };
    }

    let removed_kind = matches!(event.kind, EventKind::Remove(_));
    let mut out: Vec<RawKind> = Vec::new();
    for path in &event.paths {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() || is_ignore_file(rel) {
            return vec![RawKind::RescanRoot];
        }
        let exists = std::fs::symlink_metadata(path).is_ok();
        let kind = if removed_kind || !exists {
            RawKind::Remove(rel.to_path_buf())
        } else if std::fs::metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
        {
            RawKind::RescanDir(rel.to_path_buf())
        } else {
            RawKind::Upsert(rel.to_path_buf())
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    out
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, Flag, ModifyKind, RemoveKind};

    #[test]
    fn ignore_files_are_detected() {
        assert!(is_ignore_file(Path::new(".gitignore")));
        assert!(is_ignore_file(Path::new("sub/.ignore")));
        assert!(is_ignore_file(Path::new("a/b/.seekignore")));
        assert!(is_ignore_file(Path::new(".git/info/exclude")));
        assert!(is_ignore_file(Path::new("repo/.git/info/exclude")));
        assert!(!is_ignore_file(Path::new("a.txt")));
        assert!(!is_ignore_file(Path::new(".git/config")));
    }

    #[test]
    fn access_and_outside_events_are_dropped() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Access(notify::event::AccessKind::Read));
        event.paths = vec![root.join("a.txt")];
        assert!(map_event(root, &event).is_empty());

        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![PathBuf::from("/somewhere/else/a.txt")];
        assert!(map_event(root, &event).is_empty());
    }

    #[test]
    fn rescan_flag_maps_to_root_rescan() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Other);
        event.attrs.set_flag(Flag::Rescan);
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
        // Unrelated path is ignored for this root.
        event.paths = vec![PathBuf::from("/somewhere/else")];
        assert!(map_event(root, &event).is_empty());
        // Ancestor of the root still triggers the rescan.
        event.paths = vec![PathBuf::from("/tmp")];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
    }

    #[test]
    fn remove_kind_and_missing_paths_map_to_remove() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Remove(RemoveKind::File));
        event.paths = vec![root.join("gone.txt")];
        assert_eq!(
            map_event(root, &event),
            vec![RawKind::Remove(PathBuf::from("gone.txt"))]
        );
        // A non-remove kind for a path that no longer exists also means remove.
        let mut event = Event::new(EventKind::Modify(ModifyKind::Any));
        event.paths = vec![root.join("vanished.txt")];
        assert_eq!(
            map_event(root, &event),
            vec![RawKind::Remove(PathBuf::from("vanished.txt"))]
        );
    }

    #[test]
    fn ignore_file_changes_and_root_events_map_to_rescan_root() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content,
        )));
        event.paths = vec![root.join(".gitignore")];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);

        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![root.to_path_buf()];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
    }

    #[test]
    fn existing_directory_maps_to_rescan_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), b"abc").unwrap();
        let mut event = Event::new(EventKind::Create(CreateKind::Folder));
        event.paths = vec![root.join("sub")];
        assert_eq!(
            map_event(&root, &event),
            vec![RawKind::RescanDir(PathBuf::from("sub"))]
        );
        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![root.join("sub/a.txt")];
        assert_eq!(
            map_event(&root, &event),
            vec![RawKind::Upsert(PathBuf::from("sub/a.txt"))]
        );
    }
}
