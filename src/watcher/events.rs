//! Watcher event types, channel capacity and change conversion.

use std::path::PathBuf;

use crossbeam_channel::Sender;

use crate::storage::RootId;

use super::debounce::ChangeKind;

/// Capacity of the bounded watcher → indexer channel. When it is saturated the
/// watcher escalates the dropped change to a whole-root rescan instead of
/// blocking or growing the queue.
pub const WATCH_CHANNEL_CAPACITY: usize = 4096;

/// Try to enqueue `msg` without blocking. On overflow, a dropped change is
/// replaced by a root rescan so the indexer still reconciles that root.
pub(super) fn forward_watch_message(tx: &Sender<WatchMessage>, msg: WatchMessage) {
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
