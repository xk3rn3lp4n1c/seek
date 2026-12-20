//! Indexed content execution (`--mode indexed` and `--mode auto`).

use std::collections::HashSet;
use std::time::Instant;

use crate::error::{Result, SeekError};
use crate::indexer::Scope;
use crate::indexer::reconcile::excluded_doc_ids;
use crate::scanner::{LimitState, ScanContext, scan_parallel};
use crate::storage::generation::Generation;
use crate::storage::trigrams::Candidates;

use super::super::events::{EventSink, EventSource, SearchEvent, SearchRoot, WarningEvent};
use super::super::execute::{RootExec, ScopeFilter, ext_allowed, root_is_missing, size_allowed};
use super::super::options::{ExecMode, SearchOptions};
use super::super::query::ContentMatcher;
use super::super::summary::{SnapshotInfo, Stats};
use super::super::trigram;
use super::verify::{reconcile_for_query, run_file_targets};

#[allow(clippy::too_many_arguments)]
pub(in crate::search) fn execute_indexed_content(
    pool: Option<&rayon::ThreadPool>,
    opts: &SearchOptions,
    root: &SearchRoot,
    scope: &Scope,
    generation: &Generation,
    reconcile_flag: bool,
    matcher: &ContentMatcher,
    limit: &LimitState,
    sink: &mut dyn EventSink,
) -> Result<RootExec> {
    let enrolled_root = root.enrolled_root.as_deref().ok_or_else(|| {
        SeekError::Other("internal error: indexed root without enrolled path".to_string())
    })?;
    let mut stats = Stats::default();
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

    let index_started = Instant::now();
    let tris = trigram::query_trigrams(opts.query.as_bytes());
    let found = match generation.trigrams.candidates_bounded(
        &tris,
        trigram::MAX_CANDIDATES,
        generation.files.doc_count(),
    ) {
        Ok(found) => found,
        Err(err @ SeekError::IndexCorrupt(_)) => {
            // Corrupt postings can surface lazily during a query (headers were
            // validated at open). Auto falls back to a live scan; strict errors.
            if reconcile_flag {
                let message = format!(
                    "index for {} is corrupt ({err}); falling back to direct scan",
                    root.abs_path.display()
                );
                let event = SearchEvent::Warning(WarningEvent {
                    message,
                    path: None,
                });
                if sink.on_event(event).is_break() {
                    limit.stop();
                    stopped = true;
                }
                if !stopped && !limit.reached() && !limit.is_cancelled() {
                    let mut ctx = ScanContext {
                        matcher: Some(matcher),
                        name_matcher: None,
                        sink: &mut *sink,
                        limit,
                    };
                    let outcome = scan_parallel(root, opts, &mut ctx);
                    let mut outcome_stats = outcome.stats;
                    outcome_stats.warnings += 1;
                    return Ok(RootExec {
                        stats: outcome_stats,
                        results: outcome.results,
                        stopped: outcome.stopped,
                        strategy: ExecMode::Scan,
                        generation: None,
                        generation_age_ms: None,
                        reconcile: None,
                        snapshot_info: None,
                    });
                }
                let mut exec = RootExec::empty_scan();
                exec.stats.warnings = 1;
                return Ok(exec);
            }
            return Err(SeekError::IndexUnavailable {
                root: root.abs_path.clone(),
                state: format!("corrupt ({err})"),
            });
        }
        Err(err) => return Err(err),
    };
    let doc_ids: Vec<u32> = match found {
        Candidates::Empty => Vec::new(),
        Candidates::Docs(ids) => ids,
        Candidates::TooMany { smallest } => {
            if reconcile_flag {
                // Safety valve: too many postings for the index; fall back to a
                // live scan for this root.
                let mut ctx = ScanContext {
                    matcher: Some(matcher),
                    name_matcher: None,
                    sink: &mut *sink,
                    limit,
                };
                let outcome = scan_parallel(root, opts, &mut ctx);
                return Ok(RootExec {
                    stats: outcome.stats,
                    results: outcome.results,
                    stopped: outcome.stopped,
                    strategy: ExecMode::Scan,
                    generation: None,
                    generation_age_ms: None,
                    reconcile: None,
                    snapshot_info: None,
                });
            }
            return Err(SeekError::Other(format!(
                "query is too common for the trigram index (smallest posting list has {smallest} documents); use --mode scan or --mode auto"
            )));
        }
    };
    let excluded: HashSet<u32> = diff.as_ref().map(excluded_doc_ids).unwrap_or_default();
    let mut filter = ScopeFilter::new(scope, enrolled_root, &opts.filter_config())?;
    let mut targets: Vec<Vec<u8>> = Vec::new();
    for doc in doc_ids {
        if limit.reached() || limit.is_cancelled() {
            break;
        }
        let rel = generation.files.try_doc_path(doc)?;
        if !scope.contains_path(rel) {
            continue;
        }
        if excluded.contains(&doc) {
            continue;
        }
        if !ext_allowed(rel, &opts.ext) {
            continue;
        }
        if !size_allowed(generation.files.try_meta(doc)?.size, opts.max_file_size) {
            continue;
        }
        if !filter.allows(rel, false) {
            continue;
        }
        targets.push(rel.to_vec());
    }
    stats.sorted_candidates = targets.len() as u64;
    stats.elapsed_index = index_started.elapsed();

    let verify_started = Instant::now();
    let (verify_results, verify_stopped) = if stopped {
        (0, true)
    } else {
        run_file_targets(
            pool,
            &targets,
            root,
            scope,
            enrolled_root,
            opts,
            matcher,
            EventSource::Index,
            true,
            limit,
            sink,
            &mut stats,
        )
    };
    let mut results = verify_results;
    stopped = verify_stopped;
    stats.elapsed_verify = verify_started.elapsed();

    if let Some(diff) = &diff
        && !stopped
        && !limit.reached()
        && !limit.is_cancelled()
    {
        let scan_started = Instant::now();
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
        let (live_results, live_stopped) = run_file_targets(
            pool,
            &live_targets,
            root,
            scope,
            enrolled_root,
            opts,
            matcher,
            EventSource::Scan,
            false,
            limit,
            sink,
            &mut stats,
        );
        results += live_results;
        stopped = live_stopped;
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
