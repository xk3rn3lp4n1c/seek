//! Summary, statistics and freshness model.

use std::path::PathBuf;
use std::time::Duration;

use crate::storage::RootId;

use super::options::ExecMode;

// ── Summary model ───────────────────────────────────────────────────────────

/// Freshness of the result set.
///
/// `Snapshot(None)` reports snapshot freshness without a single global
/// snapshot record: this happens for multi-root strict-indexed runs whose
/// roots are on different generations (per-root generation data stays in
/// `roots[]`).
#[derive(Clone, Debug)]
pub enum Freshness {
    Live,
    Snapshot(Option<SnapshotInfo>),
}

impl Freshness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Snapshot(_) => "snapshot",
        }
    }
}

/// Snapshot metadata for strict `--mode indexed` results.
#[derive(Clone, Debug)]
pub struct SnapshotInfo {
    pub generation: u64,
    pub built_at_unix_ms: u64,
    pub age: Duration,
}

/// Optional daemon state attached to a summary (from `daemon::snapshot`).
#[derive(Clone, Debug)]
pub struct DaemonFreshness {
    pub running: bool,
    pub pending_changes: u64,
    pub generation: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SkipCounts {
    pub ext: u64,
    pub too_large: u64,
    pub binary: u64,
    pub unreadable: u64,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PruneCounts {
    pub sensitive: u64,
    pub default_dir: u64,
    pub symlink: u64,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ReconcileCounts {
    pub changed: u64,
    pub added: u64,
    pub removed: u64,
    pub unchanged: u64,
}

/// Single source of statistics for the text stats block and JSON `stats` object.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub files_visited: u64,
    pub dirs_visited: u64,
    pub files_searched: u64,
    pub bytes_searched: u64,
    pub skipped: SkipCounts,
    pub pruned: PruneCounts,
    pub sorted_candidates: u64,
    pub verified: u64,
    pub reconcile: Option<ReconcileCounts>,
    pub matches: u64,
    pub elapsed: Duration,
    pub elapsed_walk: Duration,
    pub elapsed_scan: Duration,
    pub elapsed_verify: Duration,
    pub elapsed_index: Duration,
    pub threads: usize,
    pub limit_reached: bool,
    pub warnings: u64,
}

/// Per-root execution outcome reported in the summary.
#[derive(Clone, Debug)]
pub struct RootOutcome {
    pub root_id: Option<RootId>,
    pub path: PathBuf,
    pub strategy: ExecMode,
    pub generation: Option<u64>,
    pub generation_age_ms: Option<u64>,
    pub reconcile: Option<ReconcileCounts>,
}

/// Result of a complete search run (all roots).
#[derive(Clone, Debug)]
pub struct RunSummary {
    pub results: u64,
    pub mode: ExecMode,
    pub freshness: Freshness,
    pub limit_reached: bool,
    pub elapsed: Duration,
    pub roots: Vec<RootOutcome>,
    pub daemon: Option<DaemonFreshness>,
    pub stats: Stats,
}

pub(super) fn merge_stats(total: &mut Stats, part: &Stats) {
    total.files_visited += part.files_visited;
    total.dirs_visited += part.dirs_visited;
    total.files_searched += part.files_searched;
    total.bytes_searched += part.bytes_searched;
    total.skipped.ext += part.skipped.ext;
    total.skipped.too_large += part.skipped.too_large;
    total.skipped.binary += part.skipped.binary;
    total.skipped.unreadable += part.skipped.unreadable;
    total.pruned.sensitive += part.pruned.sensitive;
    total.pruned.default_dir += part.pruned.default_dir;
    total.pruned.symlink += part.pruned.symlink;
    total.sorted_candidates += part.sorted_candidates;
    total.verified += part.verified;
    if let Some(reconcile) = part.reconcile {
        let target = total.reconcile.get_or_insert_with(ReconcileCounts::default);
        target.changed += reconcile.changed;
        target.added += reconcile.added;
        target.removed += reconcile.removed;
        target.unchanged += reconcile.unchanged;
    }
    total.matches += part.matches;
    total.elapsed_walk += part.elapsed_walk;
    total.elapsed_scan += part.elapsed_scan;
    total.elapsed_verify += part.elapsed_verify;
    total.elapsed_index += part.elapsed_index;
    total.warnings += part.warnings;
}
