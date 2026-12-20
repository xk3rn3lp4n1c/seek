//! Indexed name execution (`--file` / `--dir`).

use std::collections::HashSet;
use std::time::Instant;

use crate::error::{Result, SeekError};
use crate::indexer::Scope;
use crate::indexer::reconcile::{excluded_doc_ids, removed_dir_ids};
use crate::scanner::{self, LimitState};
use crate::storage::generation::Generation;
use crate::storage::rel_bytes_to_path;

use super::super::events::{
    DirEvent, EventSink, EventSource, FileEvent, SearchEvent, SearchRoot, WarningEvent,
};
use super::super::execute::{
    RootExec, ScopeFilter, basename_str, emit_result_event, ext_allowed, indexed_display,
    live_dir_exists, live_file_metadata, root_is_missing, scope_ancestors_are_real_dirs,
    size_allowed,
};
use super::super::options::{ExecMode, SearchOptions, Target};
use super::super::query::NameMatcher;
use super::super::summary::{SnapshotInfo, Stats};
use super::verify::reconcile_for_query;

fn name_matches_rel(name_matcher: &NameMatcher, rel: &[u8]) -> bool {
    name_matcher.is_match(&basename_str(rel))
}

#[allow(clippy::too_many_arguments)]
pub(in crate::search) fn execute_indexed_names(
    opts: &SearchOptions,
    root: &SearchRoot,
    scope: &Scope,
    generation: &Generation,
    reconcile_flag: bool,
    name_matcher: &NameMatcher,
    limit: &LimitState,
    sink: &mut dyn EventSink,
) -> Result<RootExec> {
    let enrolled_root = root.enrolled_root.as_deref().ok_or_else(|| {
        SeekError::Other("internal error: indexed root without enrolled path".to_string())
    })?;
    let mut stats = Stats::default();
    let mut results = 0u64;
    let mut stopped = false;
    if reconcile_flag && root_is_missing(&root.abs_path) {
        let event = SearchEvent::Warning(WarningEvent {
            message: format!(
                "root '{}' is missing on disk (skipped)",
                root.abs_path.display()
            ),
            path: None,
        });
        stats.warnings += 1;
        if sink.on_event(event).is_break() {
            limit.stop();
            stopped = true;
        }
    }

    let diff = if reconcile_flag {
        let walk_started = Instant::now();
        let diff = reconcile_for_query(opts, scope, generation, enrolled_root)?;
        stats.elapsed_walk = walk_started.elapsed();
        stats.files_visited = diff.files_visited;
        stats.dirs_visited = diff.dirs_visited;
        stats.skipped = diff.skipped;
        stats.pruned = diff.pruned;
        stats.reconcile = Some(diff.counts);
        Some(diff)
    } else {
        None
    };
    let excluded: HashSet<u32> = diff.as_ref().map(excluded_doc_ids).unwrap_or_default();
    let removed_dirs: HashSet<u32> = diff.as_ref().map(removed_dir_ids).unwrap_or_default();
    let mut filter = ScopeFilter::new(scope, enrolled_root, &opts.filter_config())?;
    let scope_bytes = &scope.rel_path;

    let index_started = Instant::now();
    let mut index_hits = 0u64;
    let mut index_emitted = 0u64;
    match opts.target {
        Target::FileName => {
            for doc in generation.files.doc_range_for_scope_bytes(scope_bytes) {
                if stopped || limit.reached() || limit.is_cancelled() {
                    break;
                }
                let rel = generation.files.try_doc_path(doc)?;
                if !scope.contains_path(rel) || excluded.contains(&doc) {
                    continue;
                }
                if !ext_allowed(rel, &opts.ext) {
                    continue;
                }
                let meta = generation.files.try_meta(doc)?;
                if !size_allowed(meta.size, opts.max_file_size) {
                    continue;
                }
                if !filter.allows(rel, false) {
                    continue;
                }
                if !name_matches_rel(name_matcher, rel) {
                    continue;
                }
                if !opts.follow_links && !scope_ancestors_are_real_dirs(scope, enrolled_root, rel) {
                    continue;
                }
                // Verify the hit against the live filesystem so the snapshot never
                // returns deleted files or stale metadata (fresh files may still be
                // missing until a rebuild/reconcile).
                let abs = enrolled_root.join(rel_bytes_to_path(rel));
                let Some(live_meta) = live_file_metadata(&abs, opts.follow_links) else {
                    continue;
                };
                if !size_allowed(live_meta.len(), opts.max_file_size) {
                    continue;
                }
                index_hits += 1;
                let event = SearchEvent::File(FileEvent {
                    path: indexed_display(root, scope, enrolled_root, rel),
                    size: live_meta.len(),
                    mtime_ms: scanner::mtime_ns(&live_meta).div_euclid(1_000_000),
                    ext: scanner::file_ext(&rel_bytes_to_path(rel)),
                    source: EventSource::Index,
                });
                if !emit_result_event(sink, limit, event) {
                    stopped = true;
                    break;
                }
                index_emitted += 1;
                results += 1;
            }
        }
        Target::DirName => {
            for dir in generation.files.dir_range_for_scope_bytes(scope_bytes) {
                if stopped || limit.reached() || limit.is_cancelled() {
                    break;
                }
                let rel = generation.files.try_dir_path(dir)?;
                if !scope.contains_dir(rel) || removed_dirs.contains(&dir) {
                    continue;
                }
                if !filter.allows(rel, true) {
                    continue;
                }
                if !name_matches_rel(name_matcher, rel) {
                    continue;
                }
                if !opts.follow_links && !scope_ancestors_are_real_dirs(scope, enrolled_root, rel) {
                    continue;
                }
                let abs = enrolled_root.join(rel_bytes_to_path(rel));
                if !live_dir_exists(&abs, opts.follow_links) {
                    continue;
                }
                index_hits += 1;
                let event = SearchEvent::Dir(DirEvent {
                    path: indexed_display(root, scope, enrolled_root, rel),
                    source: EventSource::Index,
                });
                if !emit_result_event(sink, limit, event) {
                    stopped = true;
                    break;
                }
                index_emitted += 1;
                results += 1;
            }
        }
        _ => {}
    }
    stats.elapsed_index = index_started.elapsed();
    stats.sorted_candidates = index_hits;
    stats.verified = index_emitted;

    if let Some(diff) = &diff
        && !stopped
        && !limit.reached()
        && !limit.is_cancelled()
    {
        let scan_started = Instant::now();
        match opts.target {
            Target::FileName => {
                let mut live_targets: Vec<Vec<u8>> = Vec::new();
                for id in &diff.changed {
                    let rel = generation.files.try_doc_path(*id)?;
                    if ext_allowed(rel, &opts.ext) {
                        live_targets.push(rel.to_vec());
                    }
                }
                for entry in &diff.added {
                    if ext_allowed(&entry.rel_path, &opts.ext) {
                        live_targets.push(entry.rel_path.clone());
                    }
                }
                live_targets.sort();
                live_targets.dedup();
                for rel in live_targets {
                    if stopped || limit.reached() || limit.is_cancelled() {
                        break;
                    }
                    if !name_matches_rel(name_matcher, &rel) {
                        continue;
                    }
                    if !opts.follow_links
                        && !scope_ancestors_are_real_dirs(scope, enrolled_root, &rel)
                    {
                        continue;
                    }
                    let abs = enrolled_root.join(rel_bytes_to_path(&rel));
                    let Some(metadata) = live_file_metadata(&abs, opts.follow_links) else {
                        continue;
                    };
                    if !size_allowed(metadata.len(), opts.max_file_size) {
                        continue;
                    }
                    let event = SearchEvent::File(FileEvent {
                        path: indexed_display(root, scope, enrolled_root, &rel),
                        size: metadata.len(),
                        mtime_ms: scanner::mtime_ns(&metadata).div_euclid(1_000_000),
                        ext: scanner::file_ext(&abs),
                        source: EventSource::Scan,
                    });
                    if !emit_result_event(sink, limit, event) {
                        stopped = true;
                        break;
                    }
                    results += 1;
                }
            }
            Target::DirName => {
                for entry in &diff.added_dirs {
                    if stopped || limit.reached() || limit.is_cancelled() {
                        break;
                    }
                    if !name_matches_rel(name_matcher, &entry.rel_path) {
                        continue;
                    }
                    let event = SearchEvent::Dir(DirEvent {
                        path: indexed_display(root, scope, enrolled_root, &entry.rel_path),
                        source: EventSource::Scan,
                    });
                    if !emit_result_event(sink, limit, event) {
                        stopped = true;
                        break;
                    }
                    results += 1;
                }
            }
            _ => {}
        }
        stats.elapsed_scan = scan_started.elapsed();
    }

    stats.matches = results;
    let snapshot_info = Some(SnapshotInfo {
        generation: generation.generation,
        built_at_unix_ms: generation.meta.built_at_unix_ms,
        age: generation.age(),
    });
    Ok(RootExec {
        stats,
        results,
        stopped,
        strategy: if reconcile_flag {
            ExecMode::IndexedScan
        } else {
            ExecMode::Indexed
        },
        generation: Some(generation.generation),
        generation_age_ms: Some(generation.age_ms()),
        reconcile: diff.as_ref().map(|d| d.counts),
        snapshot_info: if reconcile_flag { None } else { snapshot_info },
    })
}
