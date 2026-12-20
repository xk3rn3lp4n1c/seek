//! Debounced change batching for the filesystem watcher (architecture §8).
//!
//! Raw watcher changes are coalesced per root into a map from root-relative
//! path to [`ChangeKind`] with dominance rules:
//!
//! ```text
//! RescanRoot > RescanDir(prefix) > Remove / Upsert
//! ```
//!
//! A batch is due after a quiet window of [`QUIET_WINDOW_MS`] with no new
//! changes, or at the latest [`MAX_LATENCY_MS`] after the first pending change
//! (continuous activity never starves the flush). The clock is injected as
//! milliseconds so the state machine is pure and testable with a synthetic
//! timeline.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// Quiet window: flush after this long without new changes.
pub const QUIET_WINDOW_MS: u64 = 400;
/// Maximum latency: flush at the latest this long after the first pending change.
pub const MAX_LATENCY_MS: u64 = 2000;
/// Upper bound on distinct pending paths per root. A larger pending set is
/// collapsed into a single [`ChangeKind::RescanRoot`] so a watcher flood cannot
/// grow memory without bound.
pub const MAX_PENDING_ENTRIES: usize = 100_000;

/// Coalesced kind of change for one root-relative path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// File created or modified (or directory metadata changed).
    Upsert,
    /// Path removed (drops a document, or the subtree when it was a directory).
    Remove,
    /// Directory subtree needs a walk-and-diff; the path is root-relative.
    RescanDir(PathBuf),
    /// Whole root needs a reconcile pass.
    RescanRoot,
}

/// Coalescing debouncer for one root.
#[derive(Debug, Default)]
pub struct Debouncer {
    pending: HashMap<PathBuf, ChangeKind>,
    first_at: Option<u64>,
    last_at: Option<u64>,
    /// Mirrors `pending[PathBuf::new()] == RescanRoot`.
    rescan_root: bool,
    /// Number of `RescanDir` entries in `pending` (keeps the common
    /// no-rescan fast path O(1) even with a large pending map).
    rescan_dirs: usize,
}

impl Debouncer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a change at `now_ms`, applying dominance and updating windows.
    pub fn record(&mut self, rel: PathBuf, kind: ChangeKind, now_ms: u64) {
        let kind = match kind {
            ChangeKind::RescanDir(dir) if dir.as_os_str().is_empty() => ChangeKind::RescanRoot,
            other => other,
        };
        self.first_at.get_or_insert(now_ms);
        self.last_at = Some(now_ms);

        // RescanRoot dominates everything, including previously queued rescans.
        if matches!(kind, ChangeKind::RescanRoot) {
            self.pending.clear();
            self.rescan_dirs = 0;
            self.pending.insert(PathBuf::new(), ChangeKind::RescanRoot);
            self.rescan_root = true;
            return;
        }
        // Once a root rescan is pending, every finer change is dominated.
        if self.rescan_root {
            return;
        }
        // Escalate a flooded pending set to a single root rescan.
        if self.pending.len() >= MAX_PENDING_ENTRIES && !self.pending.contains_key(&rel) {
            self.pending.clear();
            self.rescan_dirs = 0;
            self.pending.insert(PathBuf::new(), ChangeKind::RescanRoot);
            self.rescan_root = true;
            return;
        }

        match kind {
            ChangeKind::RescanDir(dir) => {
                // An existing rescan of an ancestor directory already covers this one.
                let covered = self.rescan_dirs > 0
                    && self.pending.iter().any(|(path, existing)| {
                        matches!(existing, ChangeKind::RescanDir(_)) && dir.starts_with(path)
                    });
                if covered {
                    return;
                }
                // The new rescan dominates every pending change at or below `dir`.
                let mut removed_dirs = 0usize;
                self.pending.retain(|path, existing| {
                    let keep = !path.starts_with(&dir);
                    if !keep && matches!(existing, ChangeKind::RescanDir(_)) {
                        removed_dirs += 1;
                    }
                    keep
                });
                self.rescan_dirs -= removed_dirs;
                self.rescan_dirs += 1;
                self.pending.insert(dir.clone(), ChangeKind::RescanDir(dir));
            }
            ChangeKind::Upsert | ChangeKind::Remove => {
                // Covered by a pending directory rescan?
                let covered = self.rescan_dirs > 0
                    && self.pending.iter().any(|(path, existing)| {
                        matches!(existing, ChangeKind::RescanDir(_)) && rel.starts_with(path)
                    });
                if covered {
                    return;
                }
                // A directory rescan at the exact path dominates a file-level change.
                if matches!(self.pending.get(&rel), Some(ChangeKind::RescanDir(_))) {
                    return;
                }
                self.pending.insert(rel, kind);
            }
            ChangeKind::RescanRoot => unreachable!("handled above"),
        }
    }

    /// Number of coalesced entries waiting to be applied.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Earliest time at which the batch is due (`min(quiet, max latency)`).
    pub fn next_deadline(&self) -> Option<u64> {
        let first = self.first_at?;
        let last = self.last_at?;
        Some(
            last.saturating_add(QUIET_WINDOW_MS)
                .min(first.saturating_add(MAX_LATENCY_MS)),
        )
    }

    /// Time remaining until the batch is due at `now_ms` (zero when due).
    pub fn time_until_due(&self, now_ms: u64) -> Option<Duration> {
        self.next_deadline()
            .map(|deadline| Duration::from_millis(deadline.saturating_sub(now_ms)))
    }

    /// True when the batch should be flushed at `now_ms`.
    pub fn is_due(&self, now_ms: u64) -> bool {
        self.next_deadline()
            .is_some_and(|deadline| now_ms >= deadline)
    }

    /// Remove and return the pending changes (sorted by path) and reset windows.
    pub fn take(&mut self) -> Vec<(PathBuf, ChangeKind)> {
        let pending = std::mem::take(&mut self.pending);
        self.first_at = None;
        self.last_at = None;
        self.rescan_root = false;
        self.rescan_dirs = 0;
        let mut out: Vec<(PathBuf, ChangeKind)> = pending.into_iter().collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Drop every pending change and reset the windows (used when reloading).
    pub fn clear(&mut self) {
        self.pending.clear();
        self.first_at = None;
        self.last_at = None;
        self.rescan_root = false;
        self.rescan_dirs = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn quiet_window_flush_after_400ms() {
        let mut d = Debouncer::new();
        assert!(d.next_deadline().is_none());
        d.record(p("a.txt"), ChangeKind::Upsert, 1_000);
        assert_eq!(d.next_deadline(), Some(1_400));
        assert!(!d.is_due(1_399));
        assert!(d.is_due(1_400));
        // More changes extend the quiet deadline.
        d.record(p("b.txt"), ChangeKind::Upsert, 1_300);
        assert_eq!(d.next_deadline(), Some(1_700));
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn max_latency_caps_continuous_activity() {
        let mut d = Debouncer::new();
        d.record(p("a.txt"), ChangeKind::Upsert, 1_000);
        d.record(p("a.txt"), ChangeKind::Upsert, 1_500);
        d.record(p("a.txt"), ChangeKind::Upsert, 2_000);
        d.record(p("a.txt"), ChangeKind::Upsert, 2_900);
        // first + 2000 = 3000 beats last + 400 = 3300.
        assert_eq!(d.next_deadline(), Some(3_000));
        assert!(!d.is_due(2_999));
        assert!(d.is_due(3_000));
        assert_eq!(d.time_until_due(2_900), Some(Duration::from_millis(100)));
    }

    #[test]
    fn same_path_coalesces_last_kind_wins() {
        let mut d = Debouncer::new();
        d.record(p("a.txt"), ChangeKind::Upsert, 10);
        d.record(p("a.txt"), ChangeKind::Remove, 20);
        assert_eq!(d.len(), 1);
        assert_eq!(d.take(), vec![(p("a.txt"), ChangeKind::Remove)]);

        d.record(p("a.txt"), ChangeKind::Remove, 30);
        d.record(p("a.txt"), ChangeKind::Upsert, 40);
        assert_eq!(d.take(), vec![(p("a.txt"), ChangeKind::Upsert)]);
    }

    #[test]
    fn rescan_dir_dominates_descendants_and_merges_ancestors() {
        let mut d = Debouncer::new();
        d.record(p("src/a.rs"), ChangeKind::Upsert, 1);
        d.record(p("src/sub/b.rs"), ChangeKind::Remove, 2);
        d.record(p("other.txt"), ChangeKind::Upsert, 3);
        d.record(p("src"), ChangeKind::RescanDir(p("src")), 4);
        // Upserts/removes under src are gone; other.txt survives.
        assert_eq!(d.len(), 2);
        let taken = d.take();
        assert_eq!(
            taken,
            vec![
                (p("other.txt"), ChangeKind::Upsert),
                (p("src"), ChangeKind::RescanDir(p("src"))),
            ]
        );

        // A descendant rescan is covered by the ancestor rescan.
        d.record(p("src"), ChangeKind::RescanDir(p("src")), 10);
        d.record(p("src/sub"), ChangeKind::RescanDir(p("src/sub")), 11);
        assert_eq!(d.len(), 1);
        assert_eq!(d.take(), vec![(p("src"), ChangeKind::RescanDir(p("src")))]);

        // An ancestor rescan replaces a previously queued descendant rescan.
        d.record(p("src/sub"), ChangeKind::RescanDir(p("src/sub")), 20);
        d.record(p("src"), ChangeKind::RescanDir(p("src")), 21);
        assert_eq!(d.len(), 1);
        assert_eq!(d.take(), vec![(p("src"), ChangeKind::RescanDir(p("src")))]);
    }

    #[test]
    fn component_boundaries_prevent_false_prefix_matches() {
        let mut d = Debouncer::new();
        d.record(p("src"), ChangeKind::RescanDir(p("src")), 1);
        d.record(p("src-old/a.rs"), ChangeKind::Upsert, 2);
        assert_eq!(d.len(), 2);
        let taken = d.take();
        assert!(taken.contains(&(p("src-old/a.rs"), ChangeKind::Upsert)));
    }

    #[test]
    fn rescan_root_dominates_everything_and_blocks_later_changes() {
        let mut d = Debouncer::new();
        d.record(p("a.txt"), ChangeKind::Upsert, 10);
        d.record(p("b"), ChangeKind::Remove, 11);
        d.record(p(""), ChangeKind::RescanRoot, 12);
        assert_eq!(d.len(), 1);
        d.record(p("c.txt"), ChangeKind::Upsert, 13);
        d.record(p("sub"), ChangeKind::RescanDir(p("sub")), 14);
        assert_eq!(d.len(), 1);
        assert_eq!(d.next_deadline(), Some(414));
        assert_eq!(d.take(), vec![(p(""), ChangeKind::RescanRoot)]);

        // An empty RescanDir path normalizes to RescanRoot.
        d.record(p("x.txt"), ChangeKind::Upsert, 20);
        d.record(p(""), ChangeKind::RescanDir(p("")), 21);
        assert_eq!(d.take(), vec![(p(""), ChangeKind::RescanRoot)]);
    }

    #[test]
    fn pending_flood_escalates_to_rescan_root() {
        let mut d = Debouncer::new();
        for i in 0..MAX_PENDING_ENTRIES {
            d.record(p(&format!("f{i}.txt")), ChangeKind::Upsert, 1_000);
        }
        assert_eq!(d.len(), MAX_PENDING_ENTRIES);
        // Existing keys keep coalescing without escalation.
        d.record(p("f0.txt"), ChangeKind::Remove, 1_001);
        assert_eq!(d.len(), MAX_PENDING_ENTRIES);
        // One more distinct path collapses everything to a root rescan.
        d.record(p("one-too-many.txt"), ChangeKind::Upsert, 1_002);
        assert_eq!(d.len(), 1);
        assert_eq!(d.take(), vec![(p(""), ChangeKind::RescanRoot)]);
    }

    #[test]
    fn take_resets_windows_and_clear_drops_pending() {
        let mut d = Debouncer::new();
        d.record(p("a.txt"), ChangeKind::Upsert, 100);
        let _ = d.take();
        assert!(d.is_empty());
        assert_eq!(d.next_deadline(), None);
        d.record(p("a.txt"), ChangeKind::Upsert, 500);
        d.clear();
        assert!(d.is_empty());
        assert!(!d.is_due(99_999));
    }
}
