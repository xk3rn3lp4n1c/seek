//! Search engine: reusable worker pool and run orchestration.

use std::ops::ControlFlow;
use std::time::Instant;

use crate::config::{AppPaths, MAX_THREADS};
use crate::daemon;
use crate::error::{Result, SeekError};
use crate::scanner::{LimitState, ScanContext, scan_parallel};

use super::events::{DisplayPath, EventSink, FuzzyEvent, SearchEvent, WarningEvent};
use super::execute::{
    RootExec, emit_warning, fuzzy_candidates_from_table, fuzzy_candidates_from_walk,
    root_is_missing,
};
use super::fuzzy::{FuzzyCandidate, FuzzyQuery, fuzzy_rank_with_pool};
use super::indexed::{execute_indexed_content, execute_indexed_names};
use super::options::{ExecMode, SearchOptions, Target};
use super::plan::{PlannedRoot, Strategy, plan_detailed};
use super::query::{NameMatcher, Query};
use super::summary::{Freshness, RootOutcome, RunSummary, SnapshotInfo, Stats, merge_stats};

/// Search engine: holds the data paths and a reusable rayon pool.
pub struct Engine<'a> {
    paths: &'a AppPaths,
    /// Built once per engine for parallel indexed verification and fuzzy
    /// scoring. `None` means pool creation failed and work runs sequentially.
    pool: Option<rayon::ThreadPool>,
}

impl<'a> Engine<'a> {
    /// Build an engine, reporting a thread-pool creation failure as an error.
    pub fn try_new(paths: &'a AppPaths, threads: usize) -> Result<Self> {
        let threads = threads.clamp(1, MAX_THREADS);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("seek-worker-{index}"))
            .build()
            .map_err(|err| SeekError::Other(format!("cannot create worker thread pool: {err}")))?;
        Ok(Self {
            paths,
            pool: Some(pool),
        })
    }

    /// Infallible constructor for callers that cannot propagate errors (TUI
    /// worker): if the pool cannot be created, searches run on one thread.
    pub fn new(paths: &'a AppPaths, threads: usize) -> Self {
        match Self::try_new(paths, threads) {
            Ok(engine) => engine,
            Err(_) => Self { paths, pool: None },
        }
    }

    /// Execute a search, streaming events to `sink`.
    pub fn search(&self, opts: &SearchOptions, sink: &mut dyn EventSink) -> Result<RunSummary> {
        let started = Instant::now();
        opts.validate()?;

        // Compile the query before touching the filesystem (invalid regexes fail fast).
        let content_query = if opts.target == Target::Content {
            Some(if opts.regex {
                Query::regex(&opts.query, opts.ignore_case)?
            } else {
                Query::literal(&opts.query, opts.ignore_case)?
            })
        } else {
            None
        };
        let fuzzy_query = if opts.target.is_fuzzy() {
            Some(FuzzyQuery::new(&opts.query)?)
        } else {
            None
        };
        let name_matcher = match opts.target {
            Target::FileName | Target::DirName => {
                Some(NameMatcher::new(&opts.query, opts.regex, opts.ignore_case)?)
            }
            _ => None,
        };
        let matcher = content_query.as_ref().map(Query::content_matcher);

        let planned = plan_detailed(opts, self.paths)?;
        let limit = LimitState::new(opts.limit);
        let mut results = 0u64;
        let mut extra_warnings = 0u64;
        let mut stats = Stats::default();
        let mut root_outcomes: Vec<RootOutcome> = Vec::with_capacity(planned.roots.len());
        let mut snapshot_infos: Vec<SnapshotInfo> = Vec::new();
        let mut stop = false;

        if opts.include_sensitive {
            let event = SearchEvent::Warning(WarningEvent {
                message: crate::policy::INCLUDE_SENSITIVE_WARNING.to_string(),
                path: None,
            });
            extra_warnings += 1;
            if sink.on_event(event).is_break() {
                limit.stop();
                stop = true;
            }
        }
        for message in &planned.warnings {
            let event = SearchEvent::Warning(WarningEvent {
                message: message.clone(),
                path: None,
            });
            extra_warnings += 1;
            if sink.on_event(event).is_break() {
                limit.stop();
                stop = true;
                break;
            }
        }

        // Fuzzy targets are ranked globally across all planned roots.
        if !stop && opts.target.is_fuzzy() {
            return self.search_fuzzy(
                opts,
                planned.roots,
                fuzzy_query
                    .as_ref()
                    .expect("fuzzy targets compile a FuzzyQuery"),
                &limit,
                sink,
                started,
                extra_warnings,
            );
        }

        for planned_root in planned.roots {
            if stop || limit.reached() || limit.is_cancelled() {
                break;
            }
            let root = planned_root.root;
            let scope = planned_root.scope;
            let exec: RootExec = match planned_root.strategy {
                Strategy::Scan => {
                    if root_is_missing(&root.abs_path) {
                        let event = SearchEvent::Warning(WarningEvent {
                            message: format!(
                                "root '{}' is missing on disk (skipped)",
                                root.abs_path.display()
                            ),
                            path: None,
                        });
                        extra_warnings += 1;
                        if sink.on_event(event).is_break() {
                            limit.stop();
                            stop = true;
                        }
                        RootExec::empty_scan()
                    } else {
                        let mut ctx = ScanContext {
                            matcher,
                            name_matcher: name_matcher.as_ref(),
                            sink: &mut *sink,
                            limit: &limit,
                        };
                        let outcome = scan_parallel(&root, opts, &mut ctx);
                        RootExec {
                            stats: outcome.stats,
                            results: outcome.results,
                            stopped: outcome.stopped,
                            strategy: ExecMode::Scan,
                            generation: None,
                            generation_age_ms: None,
                            reconcile: None,
                            snapshot_info: None,
                        }
                    }
                }
                Strategy::Index { reconcile, .. } => {
                    let generation = planned_root
                        .generation
                        .as_ref()
                        .expect("index strategy carries a loaded generation");
                    match opts.target {
                        Target::Content => execute_indexed_content(
                            self.pool.as_ref(),
                            opts,
                            &root,
                            &scope,
                            generation,
                            reconcile,
                            matcher.expect("content queries compile a matcher"),
                            &limit,
                            &mut *sink,
                        )?,
                        Target::FileName | Target::DirName => execute_indexed_names(
                            opts,
                            &root,
                            &scope,
                            generation,
                            reconcile,
                            name_matcher
                                .as_ref()
                                .expect("name queries compile a NameMatcher"),
                            &limit,
                            &mut *sink,
                        )?,
                        Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => {
                            return Err(SeekError::Other(
                                "internal error: fuzzy target planned as an index query"
                                    .to_string(),
                            ));
                        }
                    }
                }
            };
            results += exec.results;
            merge_stats(&mut stats, &exec.stats);
            if let Some(info) = exec.snapshot_info {
                snapshot_infos.push(info);
            }
            root_outcomes.push(RootOutcome {
                root_id: root.root_id,
                path: root.abs_path.clone(),
                strategy: exec.strategy,
                generation: exec.generation,
                generation_age_ms: exec.generation_age_ms,
                reconcile: exec.reconcile,
            });
            if exec.stopped {
                stop = true;
            }
        }

        let elapsed = started.elapsed();
        let any_indexed_scan = root_outcomes
            .iter()
            .any(|root| root.strategy == ExecMode::IndexedScan);
        let any_indexed = root_outcomes
            .iter()
            .any(|root| root.strategy == ExecMode::Indexed);
        let any_scan = root_outcomes
            .iter()
            .any(|root| root.strategy == ExecMode::Scan);
        let mode = if any_indexed_scan {
            ExecMode::IndexedScan
        } else if any_indexed {
            ExecMode::Indexed
        } else {
            ExecMode::Scan
        };
        let freshness = if mode == ExecMode::Indexed && !any_scan {
            match snapshot_infos.first() {
                Some(first)
                    if snapshot_infos
                        .iter()
                        .all(|info| info.generation == first.generation) =>
                {
                    // Every indexed root shares one generation number: report
                    // the first root's snapshot record (per-root age/generation
                    // details stay in `roots[]`).
                    Freshness::Snapshot(Some(first.clone()))
                }
                // Multiple roots on different generations: no single global
                // snapshot record; per-root data remains in `roots[]`.
                Some(_) => Freshness::Snapshot(None),
                None => Freshness::Live,
            }
        } else {
            Freshness::Live
        };

        stats.matches = results;
        stats.elapsed = elapsed;
        stats.threads = opts.effective_threads();
        stats.limit_reached = limit.reached();
        stats.warnings += extra_warnings;

        Ok(RunSummary {
            results,
            mode,
            freshness,
            limit_reached: limit.reached(),
            elapsed,
            roots: root_outcomes,
            daemon: daemon::snapshot(self.paths),
            stats,
        })
    }

    /// Collect up to `cap` events into memory (TUI/tests convenience; `cap == 0`
    /// means unlimited).
    pub fn collect(
        &self,
        opts: &SearchOptions,
        cap: usize,
    ) -> Result<(Vec<SearchEvent>, RunSummary)> {
        struct CollectSink {
            events: Vec<SearchEvent>,
            cap: usize,
        }
        impl EventSink for CollectSink {
            fn on_event(&mut self, ev: SearchEvent) -> ControlFlow<()> {
                self.events.push(ev);
                if self.cap > 0 && self.events.len() >= self.cap {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        let mut sink = CollectSink {
            events: Vec::new(),
            cap,
        };
        let summary = self.search(opts, &mut sink)?;
        Ok((sink.events, summary))
    }

    /// Fuzzy execution: collect candidates per root (path table or walk), rank
    /// globally, then emit the top-N.
    #[allow(clippy::too_many_arguments)]
    fn search_fuzzy(
        &self,
        opts: &SearchOptions,
        planned: Vec<PlannedRoot>,
        fuzzy_query: &FuzzyQuery,
        limit_state: &LimitState,
        sink: &mut dyn EventSink,
        started: Instant,
        mut extra_warnings: u64,
    ) -> Result<RunSummary> {
        let mut candidates: Vec<FuzzyCandidate> = Vec::new();
        let mut root_outcomes: Vec<RootOutcome> = Vec::new();
        let mut stats = Stats::default();
        let mut snapshot_infos: Vec<SnapshotInfo> = Vec::new();
        let mut stop = false;

        for planned_root in planned {
            if stop || limit_state.is_cancelled() {
                break;
            }
            let root = planned_root.root;
            let scope = planned_root.scope;
            match planned_root.strategy {
                Strategy::Index { .. } if planned_root.generation.is_some() => {
                    let generation = planned_root
                        .generation
                        .as_ref()
                        .expect("index strategy carries a loaded generation");
                    let index_started = Instant::now();
                    let table_candidates =
                        fuzzy_candidates_from_table(opts, &root, &scope, generation)?;
                    stats.elapsed_index += index_started.elapsed();
                    candidates.extend(table_candidates);
                    snapshot_infos.push(SnapshotInfo {
                        generation: generation.generation,
                        built_at_unix_ms: generation.meta.built_at_unix_ms,
                        age: generation.age(),
                    });
                    root_outcomes.push(RootOutcome {
                        root_id: root.root_id,
                        path: root.abs_path.clone(),
                        strategy: ExecMode::Indexed,
                        generation: Some(generation.generation),
                        generation_age_ms: Some(generation.age_ms()),
                        reconcile: None,
                    });
                }
                _ => {
                    if root_is_missing(&root.abs_path) {
                        let message = format!(
                            "root '{}' is missing on disk (skipped)",
                            root.abs_path.display()
                        );
                        if !emit_warning(sink, limit_state, &mut extra_warnings, message) {
                            stop = true;
                        }
                        root_outcomes.push(RootOutcome {
                            root_id: root.root_id,
                            path: root.abs_path.clone(),
                            strategy: ExecMode::Scan,
                            generation: None,
                            generation_age_ms: None,
                            reconcile: None,
                        });
                        if stop {
                            break;
                        }
                        continue;
                    }
                    let (walk_candidates, walk_stats, warnings) =
                        fuzzy_candidates_from_walk(opts, &root)?;
                    candidates.extend(walk_candidates);
                    merge_stats(&mut stats, &walk_stats);
                    for warning in warnings {
                        if !emit_warning(sink, limit_state, &mut extra_warnings, warning) {
                            stop = true;
                            break;
                        }
                    }
                    root_outcomes.push(RootOutcome {
                        root_id: root.root_id,
                        path: root.abs_path.clone(),
                        strategy: ExecMode::Scan,
                        generation: None,
                        generation_age_ms: None,
                        reconcile: None,
                    });
                    if stop {
                        break;
                    }
                }
            }
        }

        let candidate_count = candidates.len() as u64;
        let mut results = 0u64;
        let mut selected = 0usize;
        let mut total_matches = 0usize;
        if !stop && !limit_state.is_cancelled() {
            let rank_started = Instant::now();
            let (hits, total) =
                fuzzy_rank_with_pool(self.pool.as_ref(), fuzzy_query, candidates, opts.limit);
            stats.elapsed_verify += rank_started.elapsed();
            total_matches = total;
            selected = hits.len();
            stats.sorted_candidates = candidate_count;
            stats.verified = total as u64;
            for hit in hits {
                if limit_state.is_cancelled() {
                    break;
                }
                let candidate = hit.candidate;
                let path = DisplayPath {
                    display: candidate.display,
                    abs: candidate.abs,
                    root: candidate.root,
                    root_id: candidate.root_id,
                };
                let event = SearchEvent::Fuzzy(FuzzyEvent {
                    path,
                    score: hit.score,
                    positions: hit.positions,
                    is_dir: candidate.is_dir,
                });
                if sink.on_event(event).is_break() {
                    limit_state.stop();
                    break;
                }
                results += 1;
            }
        }
        let limit_reached = opts.limit > 0 && total_matches > selected;

        let any_indexed = root_outcomes
            .iter()
            .any(|root| root.strategy == ExecMode::Indexed);
        let any_scan = root_outcomes
            .iter()
            .any(|root| root.strategy == ExecMode::Scan);
        let mode = if any_indexed {
            ExecMode::Indexed
        } else {
            ExecMode::Scan
        };
        let freshness = if mode == ExecMode::Indexed && !any_scan && !root_outcomes.is_empty() {
            match snapshot_infos.first() {
                Some(first)
                    if snapshot_infos
                        .iter()
                        .all(|info| info.generation == first.generation) =>
                {
                    Freshness::Snapshot(Some(first.clone()))
                }
                Some(_) => Freshness::Snapshot(None),
                None => Freshness::Live,
            }
        } else {
            Freshness::Live
        };

        let elapsed = started.elapsed();
        stats.matches = results;
        stats.elapsed = elapsed;
        stats.threads = opts.effective_threads();
        stats.limit_reached = limit_reached;
        stats.warnings += extra_warnings;

        Ok(RunSummary {
            results,
            mode,
            freshness,
            limit_reached,
            elapsed,
            roots: root_outcomes,
            daemon: daemon::snapshot(self.paths),
            stats,
        })
    }
}
