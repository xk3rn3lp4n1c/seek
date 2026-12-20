//! Indexer timers, due-batch processing and periodic housekeeping.

use std::time::Duration;

use crate::daemon::server::state::{HEARTBEAT_MS, HOUSEKEEPING_MS, RootPhase, registry_mtime};
use crate::storage::generation::read_current;

use super::Indexer;

impl Indexer {
    pub(super) fn next_timeout(&self, now: u64) -> Duration {
        let mut wake = now.saturating_add(HOUSEKEEPING_MS);
        for rt in &self.roots {
            if matches!(rt.phase, RootPhase::Watching)
                && let Some(deadline) = rt.debouncer.next_deadline()
            {
                wake = wake.min(deadline);
            }
            if let Some(retry) = rt.publish_retry_at {
                wake = wake.min(retry);
            }
            if let Some(retry) = rt.retry_at {
                wake = wake.min(retry);
            }
        }
        let wait = wake.saturating_sub(now).clamp(1, HOUSEKEEPING_MS.max(1));
        Duration::from_millis(wait)
    }

    pub(super) fn run_due_timers(&mut self, now: u64) {
        let count = self.roots.len();
        for i in 0..count {
            match self.roots[i].phase.clone() {
                RootPhase::Watching => {
                    if self.roots[i].debouncer.is_due(now) {
                        self.apply_due_batch(i, now);
                    }
                    if self.roots[i].dirty
                        && self.roots[i].publish_retry_at.is_none_or(|at| now >= at)
                    {
                        let _ = self.publish_root(i, now);
                    }
                }
                RootPhase::Error | RootPhase::Missing => {
                    if self.roots[i].retry_at.is_some_and(|at| now >= at) {
                        self.retry_root(i, now);
                    }
                }
                RootPhase::Building => {}
            }
        }
        if now.saturating_sub(self.last_tick_at) >= HOUSEKEEPING_MS {
            self.last_tick_at = now;
            self.housekeeping(now);
        }
        if now.saturating_sub(self.last_heartbeat_at) >= HEARTBEAT_MS {
            self.last_heartbeat_at = now;
            self.write_state(now);
        }
    }

    pub(super) fn housekeeping(&mut self, now: u64) {
        let mtime = registry_mtime(&self.paths);
        if mtime != self.registry_mtime {
            self.registry_mtime = mtime;
            self.reload_registry(now);
        }
        let count = self.roots.len();
        for i in 0..count {
            if !matches!(self.roots[i].phase, RootPhase::Watching) {
                continue;
            }
            let disk = read_current(&self.paths.root_dir(&self.roots[i].root_id));
            if disk != self.roots[i].generation {
                tracing::info!(
                    root = %self.roots[i].root.path,
                    "on-disk generation changed; reloading"
                );
                self.roots[i].phase = RootPhase::Building;
                self.init_root(i, now);
            }
        }
        self.publish_status();
    }
}
