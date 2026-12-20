//! Indexer command and watcher event handling and registry reloads.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crossbeam_channel::bounded;

use crate::daemon::protocol::ReloadResult;
use crate::daemon::server::state::{
    IndexerCmd, RootPhase, RootRuntime, WATCHER_ACK_TIMEOUT, WATCHER_FALLBACK_MS, registry_mtime,
};
use crate::storage::RootId;
use crate::storage::now_unix_ms;
use crate::storage::registry::Registry;
use crate::watcher::{WatchMessage, WatcherCommand, debounce_change};

use super::Indexer;

impl Indexer {
    pub(super) fn handle_cmd(&mut self, cmd: IndexerCmd) -> bool {
        let now = now_unix_ms();
        self.shared.touch();
        match cmd {
            IndexerCmd::Stop => {
                self.stop_requested = true;
            }
            IndexerCmd::Flush { root, ack } => {
                let result = self.flush_cmd(root, now);
                self.publish_status();
                let _ = ack.send(result);
            }
            IndexerCmd::Reload { ack } => {
                self.reload_registry(now);
                self.publish_status();
                self.write_state(now);
                let _ = ack.send(Ok(ReloadResult {
                    roots: self.roots.len(),
                }));
            }
        }
        self.stop_requested
    }

    pub(super) fn handle_watch(&mut self, msg: WatchMessage, now: u64) {
        self.shared.touch();
        match msg {
            WatchMessage::Change(raw) => {
                let Some(i) = self.roots.iter().position(|rt| rt.root_id == raw.root_id) else {
                    return;
                };
                if !matches!(self.roots[i].phase, RootPhase::Watching) {
                    return;
                }
                self.roots[i].last_event_unix_ms = Some(now);
                let (rel, kind) = debounce_change(raw.kind);
                self.roots[i].debouncer.record(rel, kind, now);
                self.publish_status();
            }
            WatchMessage::Error { root_id, message } => {
                tracing::warn!(%message, "watcher error");
                let retry_at = now.saturating_add(WATCHER_FALLBACK_MS);
                let targets: Vec<usize> = match root_id {
                    Some(id) => self
                        .roots
                        .iter()
                        .position(|rt| rt.root_id == id)
                        .into_iter()
                        .collect(),
                    None => (0..self.roots.len()).collect(),
                };
                for i in targets {
                    let rt = &mut self.roots[i];
                    rt.watcher_failed = true;
                    rt.last_error = Some(message.clone());
                    rt.phase = RootPhase::Error;
                    rt.retry_at = Some(retry_at);
                }
                let _ = self.set_watcher_roots(now, false);
                self.publish_status();
                self.write_state(now);
            }
        }
    }

    pub(super) fn set_watcher_roots(
        &mut self,
        now: u64,
        include_failed: bool,
    ) -> HashMap<RootId, String> {
        let desired: Vec<(RootId, PathBuf)> = self
            .roots
            .iter()
            .filter(|rt| {
                rt.root_abs.is_dir()
                    && !matches!(rt.phase, RootPhase::Missing)
                    && (include_failed || !rt.watcher_failed)
            })
            .map(|rt| (rt.root_id, rt.root_abs.clone()))
            .collect();
        let (ack_tx, ack_rx) = bounded(1);
        let errors: HashMap<RootId, String> = if self
            .watcher_cmd_tx
            .send(WatcherCommand::SetRoots {
                roots: desired.clone(),
                ack: ack_tx,
            })
            .is_ok()
        {
            match ack_rx.recv_timeout(WATCHER_ACK_TIMEOUT) {
                Ok(list) => list.into_iter().collect(),
                Err(_) => HashMap::new(),
            }
        } else {
            HashMap::new()
        };
        let desired_ids: HashSet<RootId> = desired.iter().map(|(id, _)| *id).collect();
        let retry_at = now.saturating_add(WATCHER_FALLBACK_MS);
        for rt in &mut self.roots {
            if !desired_ids.contains(&rt.root_id) {
                continue;
            }
            if let Some(message) = errors.get(&rt.root_id) {
                rt.watcher_failed = true;
                rt.last_error = Some(message.clone());
                rt.phase = RootPhase::Error;
                rt.retry_at = Some(retry_at);
            } else if include_failed {
                rt.watcher_failed = false;
            }
        }
        errors
    }

    pub(super) fn reload_registry(&mut self, now: u64) {
        let registry = match Registry::load(&self.paths) {
            Ok(registry) => registry,
            Err(err) => {
                tracing::warn!(%err, "cannot load registry");
                self.registry_mtime = registry_mtime(&self.paths);
                return;
            }
        };
        let mut old: HashMap<RootId, RootRuntime> =
            self.roots.drain(..).map(|rt| (rt.root_id, rt)).collect();
        let mut new_roots: Vec<RootRuntime> = Vec::new();
        let mut new_indices: Vec<usize> = Vec::new();
        for root in registry.sorted_by_path() {
            let Some(root_id) = root.root_id() else {
                continue;
            };
            if let Some(existing) = old.remove(&root_id)
                && existing.root.path == root.path
            {
                new_roots.push(existing);
                continue;
            }
            new_roots.push(RootRuntime::new(root.clone(), root_id));
            new_indices.push(new_roots.len() - 1);
        }
        // Anything left in `old` was removed from the registry and is dropped.
        self.roots = new_roots;
        self.registry_mtime = registry_mtime(&self.paths);
        let _ = self.set_watcher_roots(now, false);
        let indices = new_indices
            .into_iter()
            .filter(|&i| !self.roots[i].watcher_failed)
            .collect::<Vec<_>>();
        for i in indices {
            self.init_root(i, now);
        }
        self.publish_status();
    }
}
