//! Indexer per-root state machine: batches, retries, rebuilds and publishes.

use std::path::PathBuf;

use crate::daemon::memory::MemoryIndex;
use crate::daemon::protocol::ErrorPayload;
use crate::error::SeekError;
use crate::indexer::{ReconcileDiff, Scope, build_enrolled_root, reconcile};
use crate::policy::{IndexPolicy, PathFilter};
use crate::storage::generation::{Generation, OpenOutcome, next_generation, read_current};
use crate::storage::lock::RootLock;
use crate::watcher::debounce::ChangeKind;

use super::super::state::{
    ERROR_RETRY_MS, FULL_REBUILD_MIN_THRESHOLD, MISSING_RETRY_MS, PUBLISH_LOCK_TIMEOUT,
    PUBLISH_RETRY_MS, REBUILD_LOCK_TIMEOUT, RootPhase, RootRuntime,
};
use super::Indexer;

impl Indexer {
    pub(super) fn apply_due_batch(&mut self, i: usize, now: u64) {
        let changes = self.roots[i].debouncer.take();
        if changes.is_empty() {
            return;
        }
        let _guard = self.shared.busy();
        let result = {
            let RootRuntime {
                memory, root_abs, ..
            } = &mut self.roots[i];
            match memory.as_mut() {
                Some(memory) => memory
                    .apply_changes(root_abs, &changes)
                    .map_err(|err| err.to_string()),
                None => Err("root index is not loaded".to_string()),
            }
        };
        match result {
            Ok(applied) => {
                if applied > 0 {
                    self.roots[i].dirty = true;
                }
                if self.roots[i].dirty {
                    let _ = self.publish_root(i, now);
                } else {
                    self.publish_status();
                }
            }
            Err(message) => self.set_error(i, message, now),
        }
    }

    pub(super) fn set_error(&mut self, i: usize, message: String, now: u64) {
        tracing::warn!(root = %self.roots[i].root.path, %message, "root error");
        let retry_at = now.saturating_add(ERROR_RETRY_MS);
        let rt = &mut self.roots[i];
        rt.last_error = Some(message.clone());
        rt.phase = RootPhase::Error;
        rt.retry_at = Some(retry_at);
        rt.dirty = false;
        rt.publish_retry_at = None;
        self.publish_status();
        self.write_state(now);
    }

    pub(super) fn retry_root(&mut self, i: usize, now: u64) {
        if !matches!(self.roots[i].phase, RootPhase::Error | RootPhase::Missing) {
            return;
        }
        if self.roots[i].watcher_failed {
            let _ = self.set_watcher_roots(now, true);
            if self.roots[i].watcher_failed {
                // Fall back to periodic reconcile while the watcher is down.
                self.reconcile_without_watcher(i, now);
                self.publish_status();
                return;
            }
        }
        self.roots[i].phase = RootPhase::Building;
        self.init_root(i, now);
    }

    pub(super) fn reconcile_without_watcher(&mut self, i: usize, now: u64) {
        if self.roots[i].memory.is_none() {
            return;
        }
        let _guard = self.shared.busy();
        let result = {
            let RootRuntime {
                memory, root_abs, ..
            } = &mut self.roots[i];
            match memory.as_mut() {
                Some(memory) => memory
                    .apply_changes(root_abs, &[(PathBuf::new(), ChangeKind::RescanRoot)])
                    .map_err(|err| err.to_string()),
                None => Ok(0),
            }
        };
        match result {
            Ok(applied) => {
                if applied > 0 {
                    self.roots[i].dirty = true;
                }
                if self.roots[i].dirty {
                    let _ = self.publish_root(i, now);
                }
            }
            Err(message) => self.set_error(i, message, now),
        }
    }

    pub(super) fn init_root(&mut self, i: usize, now: u64) {
        if self.roots[i].watcher_failed {
            return;
        }
        let _guard = self.shared.busy();
        {
            let rt = &mut self.roots[i];
            rt.phase = RootPhase::Building;
            rt.debouncer.clear();
            rt.dirty = false;
            rt.publish_retry_at = None;
            rt.last_error = None;
            rt.retry_at = None;
        }
        let root_abs = self.roots[i].root_abs.clone();
        let root_id = self.roots[i].root_id;
        if !root_abs.is_dir() {
            let rt = &mut self.roots[i];
            rt.phase = RootPhase::Missing;
            rt.memory = None;
            rt.generation = read_current(&self.paths.root_dir(&root_id));
            rt.retry_at = Some(now.saturating_add(MISSING_RETRY_MS));
            self.publish_status();
            return;
        }
        self.publish_status();
        let _ = self.set_watcher_roots(now, false);
        if self.roots[i].watcher_failed {
            self.publish_status();
            self.write_state(now);
            return;
        }

        let root_dir = self.paths.root_dir(&root_id);
        self.roots[i].policy = IndexPolicy::default();
        match Generation::open_current(&root_dir, root_id) {
            Ok(OpenOutcome::Valid(generation)) => {
                let policy = generation.meta.policy.clone();
                let memory = match MemoryIndex::from_generation(&generation, policy.clone()) {
                    Ok(memory) => memory,
                    Err(err) => {
                        tracing::warn!(%err, "cannot load in-memory index; rebuilding");
                        self.roots[i].policy = policy;
                        self.full_rebuild_locked(i, now);
                        return;
                    }
                };
                let cfg = policy.filter_config(self.threads);
                let diff =
                    match reconcile(&generation, &root_abs, &Scope::all(), &cfg, self.threads) {
                        Ok(diff) => diff,
                        Err(err) => {
                            tracing::warn!(%err, "startup reconcile failed; rebuilding");
                            self.roots[i].policy = policy;
                            self.full_rebuild_locked(i, now);
                            return;
                        }
                    };
                let counts = diff.counts;
                let changed = counts.changed + counts.added + counts.removed;
                let threshold = FULL_REBUILD_MIN_THRESHOLD.max(generation.meta.doc_count / 4);
                if changed > threshold {
                    self.roots[i].policy = policy;
                    self.full_rebuild_locked(i, now);
                    return;
                }
                {
                    let rt = &mut self.roots[i];
                    rt.policy = policy;
                    rt.memory = Some(memory);
                    rt.generation = Some(generation.generation);
                    rt.baseline_built_at_ns = generation.meta.built_at_unix_ns;
                    rt.watcher_failed = false;
                    rt.last_error = None;
                    rt.retry_at = None;
                }
                if changed > 0 {
                    match self.apply_reconcile_diff(i, &generation, &diff) {
                        Ok(()) => {
                            self.roots[i].dirty = true;
                            if let Err(err) = self.publish_root(i, now) {
                                // Busy root lock: keep `dirty` and the
                                // publish retry deadline, and transition out
                                // of Building so `run_due_timers` retries
                                // (other errors already moved to Error).
                                if matches!(self.roots[i].phase, RootPhase::Building) {
                                    self.roots[i].phase = RootPhase::Watching;
                                }
                                tracing::warn!(
                                    root = %self.roots[i].root.path,
                                    error = %err.message,
                                    "startup publish deferred"
                                );
                            }
                        }
                        Err(message) => self.set_error(i, message, now),
                    }
                } else {
                    self.roots[i].phase = RootPhase::Watching;
                    self.write_state(now);
                }
            }
            _ => self.full_rebuild_locked(i, now),
        }
        self.shared.touch();
        self.publish_status();
    }

    pub(super) fn apply_reconcile_diff(
        &mut self,
        i: usize,
        generation: &Generation,
        diff: &ReconcileDiff,
    ) -> std::result::Result<(), String> {
        let threads = self.threads;
        let RootRuntime {
            memory,
            policy,
            root_abs,
            ..
        } = &mut self.roots[i];
        let memory = memory
            .as_mut()
            .ok_or_else(|| "root index is not loaded".to_string())?;
        let cfg = policy.filter_config(threads);
        let mut filter = PathFilter::new(root_abs, &cfg).map_err(|err| err.to_string())?;
        let files = &generation.files;
        for &id in &diff.removed {
            memory.remove_exact(files.try_doc_path(id).map_err(|err| err.to_string())?);
        }
        for &id in &diff.changed {
            let rel = files.try_doc_path(id).map_err(|err| err.to_string())?;
            memory.upsert_rel_bytes(root_abs, rel, &mut filter);
        }
        for entry in &diff.added {
            memory.upsert_rel_bytes(root_abs, &entry.rel_path, &mut filter);
        }
        for &id in &diff.removed_dirs {
            let rel = files.try_dir_path(id).map_err(|err| err.to_string())?;
            memory.remove_dir(rel);
        }
        for entry in &diff.added_dirs {
            memory.insert_dir(&entry.rel_path);
        }
        Ok(())
    }

    pub(super) fn full_rebuild_locked(&mut self, i: usize, now: u64) {
        let _guard = self.shared.busy();
        let root_id = self.roots[i].root_id;
        let root_abs = self.roots[i].root_abs.clone();
        let policy = self.roots[i].policy.clone();
        let lock =
            match RootLock::acquire_for(&self.paths, root_id, &root_abs, REBUILD_LOCK_TIMEOUT) {
                Ok(lock) => lock,
                Err(err) => {
                    self.set_error(i, err.to_string(), now);
                    return;
                }
            };
        let result = build_enrolled_root(
            &self.paths,
            &root_abs,
            root_id,
            &policy,
            self.threads,
            "daemon",
            None,
        );
        drop(lock);
        if let Err(err) = result {
            self.set_error(i, err.to_string(), now);
            return;
        }
        let root_dir = self.paths.root_dir(&root_id);
        match Generation::open_current(&root_dir, root_id) {
            Ok(OpenOutcome::Valid(generation)) => {
                match MemoryIndex::from_generation(&generation, generation.meta.policy.clone()) {
                    Ok(memory) => {
                        let rt = &mut self.roots[i];
                        rt.policy = generation.meta.policy.clone();
                        rt.memory = Some(memory);
                        rt.generation = Some(generation.generation);
                        rt.baseline_built_at_ns = generation.meta.built_at_unix_ns;
                        rt.last_flush_unix_ms = Some(now);
                        rt.last_error = None;
                        rt.retry_at = None;
                        rt.dirty = false;
                        rt.publish_retry_at = None;
                        rt.watcher_failed = false;
                        rt.phase = RootPhase::Watching;
                        tracing::info!(
                            root = %rt.root.path,
                            generation = generation.generation,
                            "rebuilt index generation"
                        );
                        self.write_state(now);
                    }
                    Err(err) => self.set_error(i, err.to_string(), now),
                }
            }
            Ok(other) => self.set_error(
                i,
                format!("cannot open rebuilt generation ({})", other.state_str()),
                now,
            ),
            Err(err) => self.set_error(i, err.to_string(), now),
        }
        self.shared.touch();
        self.publish_status();
    }

    pub(super) fn publish_root(
        &mut self,
        i: usize,
        now: u64,
    ) -> std::result::Result<(), ErrorPayload> {
        if !self.roots[i].dirty {
            return Ok(());
        }
        let _guard = self.shared.busy();
        let root_id = self.roots[i].root_id;
        let root_abs = self.roots[i].root_abs.clone();
        let lock =
            match RootLock::acquire_for(&self.paths, root_id, &root_abs, PUBLISH_LOCK_TIMEOUT) {
                Ok(lock) => lock,
                Err(SeekError::IndexBusy { message, .. }) => {
                    let err = SeekError::IndexBusy {
                        root: root_abs,
                        message,
                    };
                    self.roots[i].publish_retry_at = Some(now.saturating_add(PUBLISH_RETRY_MS));
                    return Err(ErrorPayload::busy(err.to_string()));
                }
                Err(err) => {
                    let message = err.to_string();
                    self.set_error(i, message.clone(), now);
                    return Err(ErrorPayload::internal(message));
                }
            };

        let root_dir = self.paths.root_dir(&root_id);
        let disk_current = read_current(&root_dir);
        if disk_current != self.roots[i].generation {
            // Another writer published (or removed) the index: discard the
            // in-memory state and reload/reconcile from disk.
            drop(lock);
            self.init_root(i, now);
            return Ok(());
        }
        let generation = match next_generation(&root_dir) {
            Ok(generation) => generation,
            Err(err) => {
                drop(lock);
                let message = err.to_string();
                self.set_error(i, message.clone(), now);
                return Err(ErrorPayload::internal(message));
            }
        };
        let write_result = match self.roots[i].memory.as_ref() {
            Some(memory) => {
                memory.write_generation(&self.paths, &root_abs, root_id, generation, "daemon")
            }
            None => Err(SeekError::Other("root index is not loaded".to_string())),
        };
        drop(lock);
        match write_result {
            Ok(published) => {
                let rt = &mut self.roots[i];
                rt.generation = Some(published.generation);
                rt.baseline_built_at_ns = published.built_at_unix_ns;
                rt.last_flush_unix_ms = Some(now);
                rt.last_error = None;
                rt.dirty = false;
                rt.publish_retry_at = None;
                if !rt.watcher_failed {
                    rt.phase = RootPhase::Watching;
                    rt.retry_at = None;
                }
                tracing::debug!(
                    root = %rt.root.path,
                    generation = published.generation,
                    doc_count = published.doc_count,
                    "published index generation"
                );
                self.write_state(now);
                self.publish_status();
                Ok(())
            }
            Err(err) => {
                let message = err.to_string();
                self.set_error(i, message.clone(), now);
                Err(ErrorPayload::internal(message))
            }
        }
    }
}
