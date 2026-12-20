//! NDJSON record shapes and summary serialization.

use std::time::Duration;

use serde::Serialize;

use crate::search::{Freshness, ReconcileCounts, RunSummary, SearchOptions, Stats};
use crate::storage::RootId;

use super::snippet::{escape_path, escape_str};

// ── JSON record shapes (field order is part of the contract) ────────────────

#[derive(Serialize)]
pub(super) struct JsonMatch {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) line: u64,
    pub(super) col: u64,
    pub(super) text: String,
    pub(super) ranges: Vec<(u32, u32)>,
    pub(super) abs_path: String,
    pub(super) root_id: Option<String>,
    pub(super) root: String,
    pub(super) source: &'static str,
}

#[derive(Serialize)]
pub(super) struct JsonContext {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) line: u64,
    pub(super) text: String,
    pub(super) abs_path: String,
    pub(super) root_id: Option<String>,
    pub(super) root: String,
}

#[derive(Serialize)]
pub(super) struct JsonFile {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) abs_path: String,
    pub(super) root_id: Option<String>,
    pub(super) root: String,
    pub(super) name: String,
    pub(super) ext: Option<String>,
    pub(super) size: u64,
    pub(super) mtime_ms: i64,
}

#[derive(Serialize)]
pub(super) struct JsonDir {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) abs_path: String,
    pub(super) root_id: Option<String>,
    pub(super) root: String,
    pub(super) name: String,
}

#[derive(Serialize)]
pub(super) struct JsonFuzzy {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) path: String,
    pub(super) abs_path: String,
    pub(super) root_id: Option<String>,
    pub(super) root: String,
    pub(super) score: u32,
    pub(super) positions: Vec<u32>,
    pub(super) is_dir: bool,
}

#[derive(Serialize)]
struct JsonQuery {
    text: String,
    target: &'static str,
    regex: bool,
    ignore_case: bool,
    mode: &'static str,
    global: bool,
}

#[derive(Serialize)]
struct JsonReconcile {
    changed: u64,
    added: u64,
    removed: u64,
    unchanged: u64,
}

impl From<ReconcileCounts> for JsonReconcile {
    fn from(counts: ReconcileCounts) -> Self {
        Self {
            changed: counts.changed,
            added: counts.added,
            removed: counts.removed,
            unchanged: counts.unchanged,
        }
    }
}

#[derive(Serialize)]
struct JsonRoot {
    root_id: Option<String>,
    path: String,
    strategy: &'static str,
    generation: Option<u64>,
    generation_age_ms: Option<u64>,
    reconcile: Option<JsonReconcile>,
}

#[derive(Serialize)]
struct JsonSnapshot {
    generation: u64,
    built_at_unix_ms: u64,
    age_ms: u64,
}

#[derive(Serialize)]
struct JsonDaemon {
    running: bool,
    pending_changes: u64,
    generation: Option<u64>,
}

#[derive(Serialize)]
struct JsonSkipCounts {
    ext: u64,
    too_large: u64,
    binary: u64,
    unreadable: u64,
}

#[derive(Serialize)]
struct JsonPruneCounts {
    sensitive: u64,
    default_dir: u64,
    symlink: u64,
}

#[derive(Serialize)]
struct JsonStats {
    files_visited: u64,
    dirs_visited: u64,
    files_searched: u64,
    bytes_searched: u64,
    skipped: JsonSkipCounts,
    pruned: JsonPruneCounts,
    sorted_candidates: u64,
    verified: u64,
    reconcile: Option<JsonReconcile>,
    matches: u64,
    elapsed_ms: f64,
    elapsed_walk_ms: f64,
    elapsed_scan_ms: f64,
    elapsed_verify_ms: f64,
    elapsed_index_ms: f64,
    threads: usize,
    limit_reached: bool,
    warnings: u64,
}

impl JsonStats {
    fn from_stats(stats: &Stats) -> Self {
        Self {
            files_visited: stats.files_visited,
            dirs_visited: stats.dirs_visited,
            files_searched: stats.files_searched,
            bytes_searched: stats.bytes_searched,
            skipped: JsonSkipCounts {
                ext: stats.skipped.ext,
                too_large: stats.skipped.too_large,
                binary: stats.skipped.binary,
                unreadable: stats.skipped.unreadable,
            },
            pruned: JsonPruneCounts {
                sensitive: stats.pruned.sensitive,
                default_dir: stats.pruned.default_dir,
                symlink: stats.pruned.symlink,
            },
            sorted_candidates: stats.sorted_candidates,
            verified: stats.verified,
            reconcile: stats.reconcile.map(JsonReconcile::from),
            matches: stats.matches,
            elapsed_ms: ms_rounded(stats.elapsed),
            elapsed_walk_ms: ms_rounded(stats.elapsed_walk),
            elapsed_scan_ms: ms_rounded(stats.elapsed_scan),
            elapsed_verify_ms: ms_rounded(stats.elapsed_verify),
            elapsed_index_ms: ms_rounded(stats.elapsed_index),
            threads: stats.threads,
            limit_reached: stats.limit_reached,
            warnings: stats.warnings,
        }
    }
}

#[derive(Serialize)]
struct JsonSummary {
    #[serde(rename = "type")]
    kind: &'static str,
    results: u64,
    mode: &'static str,
    freshness: &'static str,
    limit_reached: bool,
    elapsed_ms: f64,
    query: JsonQuery,
    roots: Vec<JsonRoot>,
    snapshot: Option<JsonSnapshot>,
    daemon: Option<JsonDaemon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<JsonStats>,
}

pub(super) fn root_id_hex(id: Option<RootId>) -> Option<String> {
    id.map(RootId::to_hex)
}

fn ms_rounded(duration: Duration) -> f64 {
    let ms = duration.as_secs_f64() * 1000.0;
    (ms * 100.0).round() / 100.0
}

pub(super) fn summary_json(opts: &SearchOptions, summary: &RunSummary) -> String {
    let query = JsonQuery {
        text: escape_str(&opts.query),
        target: opts.target.as_str(),
        regex: opts.regex,
        ignore_case: opts.ignore_case,
        mode: opts.mode.as_str(),
        global: opts.global,
    };
    let roots = summary
        .roots
        .iter()
        .map(|root| JsonRoot {
            root_id: root_id_hex(root.root_id),
            path: escape_path(&root.path),
            strategy: root.strategy.as_str(),
            generation: root.generation,
            generation_age_ms: root.generation_age_ms,
            reconcile: root.reconcile.map(JsonReconcile::from),
        })
        .collect();
    let snapshot = match &summary.freshness {
        Freshness::Live | Freshness::Snapshot(None) => None,
        Freshness::Snapshot(Some(info)) => Some(JsonSnapshot {
            generation: info.generation,
            built_at_unix_ms: info.built_at_unix_ms,
            age_ms: u64::try_from(info.age.as_millis()).unwrap_or(u64::MAX),
        }),
    };
    let daemon = summary.daemon.as_ref().map(|daemon| JsonDaemon {
        running: daemon.running,
        pending_changes: daemon.pending_changes,
        generation: daemon.generation,
    });
    let stats = opts.stats.then(|| JsonStats::from_stats(&summary.stats));
    let record = JsonSummary {
        kind: "summary",
        results: summary.results,
        mode: summary.mode.as_str(),
        freshness: summary.freshness.as_str(),
        limit_reached: summary.limit_reached,
        elapsed_ms: ms_rounded(summary.elapsed),
        query,
        roots,
        snapshot,
        daemon,
        stats,
    };
    serde_json::to_string(&record).expect("summary serialization cannot fail")
}
