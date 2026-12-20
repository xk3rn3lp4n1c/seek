//! Parallel root scanning, limit handling and result delivery.

use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkState};

use crate::policy::FilterConfig;
use crate::search::{
    ContentMatcher, ContextEvent, DirEvent, EventSink, EventSource, FileEvent, MatchEvent,
    NameMatcher, PruneCounts, SearchEvent, SearchOptions, SearchRoot, SkipCounts, Stats, Target,
    WarningEvent,
};

use super::content::{FileItem, search_content};
use super::walk::{
    SkipReason, SkipReasonOrIo, WalkCounters, classify_entry, display_path_for, file_ext, mtime_ns,
    read_candidate, walk_builder_with_counters,
};

/// Capacity of the bounded channel between walker workers and the sink thread.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Shared result-slot budget for `--limit` (also used by indexed verification).
///
/// `limit == 0` means unlimited. Workers reserve a slot before emitting a result
/// event; once every slot is taken (`is_full`) no further result events may be
/// emitted. `reached` (reported as `limit_reached`) becomes true only when a
/// further result actually arrives while the budget is full, i.e. when at least
/// one result was suppressed by the limit.
#[derive(Debug)]
pub struct LimitState {
    limit: u64,
    reserved: AtomicU64,
    limit_reached: AtomicBool,
    cancel: AtomicBool,
}

impl LimitState {
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit as u64,
            reserved: AtomicU64::new(0),
            limit_reached: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        }
    }

    /// Reserve a result slot. Returns `false` when the limit is already full
    /// (which marks `limit_reached`, because a result is being suppressed).
    pub fn try_reserve(&self) -> bool {
        if self.limit == 0 {
            self.reserved.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let mut current = self.reserved.load(Ordering::Relaxed);
        loop {
            if current >= self.limit {
                self.limit_reached.store(true, Ordering::Release);
                return false;
            }
            match self.reserved.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// True when every result slot has been reserved (no further results may
    /// be emitted). Does not imply `reached`: exactly N results with `--limit N`
    /// never observed an (N+1)th result.
    pub fn is_full(&self) -> bool {
        self.limit > 0 && self.reserved.load(Ordering::Acquire) >= self.limit
    }

    /// True once a result was suppressed because the configured limit was full.
    pub fn reached(&self) -> bool {
        self.limit_reached.load(Ordering::Acquire)
    }

    /// True when the sink asked to stop (broken pipe, TUI cancel) or delivery failed.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Ask all workers to stop as soon as possible.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Number of result slots reserved so far.
    pub fn reserved(&self) -> u64 {
        self.reserved.load(Ordering::Relaxed)
    }
}

/// Per-root context for [`scan_parallel`].
pub struct ScanContext<'a> {
    /// Compiled content matcher for `Target::Content`.
    pub matcher: Option<&'a ContentMatcher>,
    /// Compiled basename matcher for `Target::FileName` / `Target::DirName`.
    pub name_matcher: Option<&'a NameMatcher>,
    /// Where result/warning events are delivered (called on the calling thread).
    pub sink: &'a mut dyn EventSink,
    /// Shared result-limit budget (engine-wide across roots).
    pub limit: &'a LimitState,
}

/// Outcome of scanning one root.
#[derive(Clone, Debug, Default)]
pub struct ScanOutcome {
    /// Per-root statistics (merged into the run summary by the engine).
    pub stats: Stats,
    /// Result records (match lines, files, dirs, fuzzy hits) delivered to the sink.
    pub results: u64,
    /// True when scanning stopped because `--limit` was reached.
    pub limit_reached: bool,
    /// True when scanning stopped early (limit reached or sink requested stop).
    pub stopped: bool,
}

/// Scan one root with the `ignore` parallel walker plus a bounded event channel.
///
/// Walker worker threads send events into a bounded channel; the calling thread
/// receives them and calls the sink sequentially, so output is streaming with
/// backpressure and the sink never leaves the calling thread. Returning
/// `ControlFlow::Break` from the sink (broken pipe, cancel) disconnects the
/// channel and stops all workers.
pub fn scan_parallel(
    root: &SearchRoot,
    opts: &SearchOptions,
    ctx: &mut ScanContext<'_>,
) -> ScanOutcome {
    let started = Instant::now();
    let limit = ctx.limit;
    let threads = opts.effective_threads();
    if limit.reached() || limit.is_cancelled() {
        return ScanOutcome {
            stats: Stats {
                threads,
                limit_reached: limit.reached(),
                ..Stats::default()
            },
            results: 0,
            limit_reached: limit.reached(),
            stopped: true,
        };
    }

    let cfg = opts.filter_config();
    let atomics = Arc::new(ScanAtomics::default());
    let walk_counters = Arc::new(WalkCounters::default());
    let (tx, rx) = bounded::<SearchEvent>(EVENT_CHANNEL_CAPACITY);

    let matcher = ctx.matcher;
    let name_matcher = ctx.name_matcher;
    let mut results = 0u64;
    let mut warnings = 0u64;
    let mut sink_broke = false;

    std::thread::scope(|scope| {
        let walker_tx = tx.clone();
        let walker_atomics = atomics.clone();
        let walker_counters = walk_counters.clone();
        let handle = scope.spawn(move || {
            let job = WalkJob {
                root,
                opts,
                matcher,
                name_matcher,
                cfg: &cfg,
                limit,
                atomics: &walker_atomics,
                walk_counters: &walker_counters,
            };
            run_walk(&job, walker_tx);
        });
        drop(tx);

        while let Ok(event) = rx.recv() {
            match &event {
                SearchEvent::Match(_)
                | SearchEvent::File(_)
                | SearchEvent::Dir(_)
                | SearchEvent::Fuzzy(_) => results += 1,
                SearchEvent::Warning(_) => warnings += 1,
                SearchEvent::GroupStart | SearchEvent::Context(_) => {}
            }
            if ctx.sink.on_event(event).is_break() {
                limit.stop();
                sink_broke = true;
                break;
            }
        }
        drop(rx);
        if let Err(payload) = handle.join() {
            std::panic::resume_unwind(payload);
        }
    });

    let elapsed = started.elapsed();
    let limit_reached = limit.reached();
    let skipped = SkipCounts {
        ext: walk_counters.ext.load(Ordering::Relaxed)
            + atomics.skipped_ext.load(Ordering::Relaxed),
        too_large: walk_counters.too_large.load(Ordering::Relaxed)
            + atomics.skipped_too_large.load(Ordering::Relaxed),
        binary: atomics.skipped_binary.load(Ordering::Relaxed),
        unreadable: atomics.skipped_unreadable.load(Ordering::Relaxed),
    };
    let pruned = PruneCounts {
        sensitive: walk_counters.sensitive.load(Ordering::Relaxed)
            + atomics.pruned_sensitive.load(Ordering::Relaxed),
        default_dir: walk_counters.default_dir.load(Ordering::Relaxed)
            + atomics.pruned_default_dir.load(Ordering::Relaxed),
        symlink: walk_counters.symlink.load(Ordering::Relaxed)
            + atomics.pruned_symlink.load(Ordering::Relaxed),
    };
    let stats = Stats {
        files_visited: atomics.files_visited.load(Ordering::Relaxed),
        dirs_visited: atomics.dirs_visited.load(Ordering::Relaxed),
        files_searched: atomics.files_searched.load(Ordering::Relaxed),
        bytes_searched: atomics.bytes_searched.load(Ordering::Relaxed),
        skipped,
        pruned,
        sorted_candidates: 0,
        verified: 0,
        reconcile: None,
        matches: results,
        elapsed,
        elapsed_walk: elapsed,
        elapsed_scan: Duration::from_nanos(atomics.scan_time_ns.load(Ordering::Relaxed)),
        elapsed_verify: Duration::ZERO,
        elapsed_index: Duration::ZERO,
        threads,
        limit_reached,
        warnings,
    };
    let stopped = limit_reached || sink_broke || limit.is_cancelled();
    ScanOutcome {
        stats,
        results,
        limit_reached,
        stopped,
    }
}

/// Atomics shared by all walker workers of one root scan.
#[derive(Debug, Default)]
struct ScanAtomics {
    files_visited: AtomicU64,
    dirs_visited: AtomicU64,
    files_searched: AtomicU64,
    bytes_searched: AtomicU64,
    skipped_ext: AtomicU64,
    skipped_too_large: AtomicU64,
    skipped_binary: AtomicU64,
    skipped_unreadable: AtomicU64,
    pruned_sensitive: AtomicU64,
    pruned_default_dir: AtomicU64,
    pruned_symlink: AtomicU64,
    scan_time_ns: AtomicU64,
}

/// Read-only job shared by the walker threads of one root scan.
struct WalkJob<'a> {
    root: &'a SearchRoot,
    opts: &'a SearchOptions,
    matcher: Option<&'a ContentMatcher>,
    name_matcher: Option<&'a NameMatcher>,
    cfg: &'a FilterConfig,
    limit: &'a LimitState,
    atomics: &'a ScanAtomics,
    walk_counters: &'a Arc<WalkCounters>,
}

/// Per-worker traversal context (borrows the job and the event sender).
struct WorkerCtx<'a> {
    job: &'a WalkJob<'a>,
    tx: &'a Sender<SearchEvent>,
}

fn run_walk(job: &WalkJob<'_>, tx: Sender<SearchEvent>) {
    let builder =
        walk_builder_with_counters(&job.root.abs_path, job.cfg, job.walk_counters.clone());
    let worker_ctx = WorkerCtx { job, tx: &tx };
    let mut visitor_builder = VisitorBuilder { ctx: &worker_ctx };
    builder.build_parallel().visit(&mut visitor_builder);
}

struct VisitorBuilder<'a> {
    ctx: &'a WorkerCtx<'a>,
}

impl<'s> ParallelVisitorBuilder<'s> for VisitorBuilder<'s> {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(EntryVisitor { ctx: self.ctx })
    }
}

struct EntryVisitor<'a> {
    ctx: &'a WorkerCtx<'a>,
}

impl ParallelVisitor for EntryVisitor<'_> {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        visit_entry(self.ctx, entry)
    }
}

/// Stop condition shared by all workers: limit reached or sink requested stop.
fn should_stop(job: &WalkJob<'_>) -> bool {
    job.limit.reached() || job.limit.is_cancelled()
}

fn visit_entry(ctx: &WorkerCtx<'_>, entry: Result<DirEntry, ignore::Error>) -> WalkState {
    let job = ctx.job;
    if should_stop(job) {
        return WalkState::Quit;
    }
    let entry = match entry {
        Ok(entry) => entry,
        Err(err) => {
            // Walker error (unreadable directory, loop, ignore-file error):
            // report as a warning and keep going.
            let _ = ctx.tx.send(SearchEvent::Warning(WarningEvent {
                message: err.to_string(),
                path: None,
            }));
            return WalkState::Continue;
        }
    };

    let depth = entry.depth();
    let file_type = entry.file_type();
    let is_dir = file_type.map(|t| t.is_dir()).unwrap_or(false);

    if is_dir {
        if depth == 0 {
            // Never report or count the search root itself.
            return WalkState::Continue;
        }
        job.atomics.dirs_visited.fetch_add(1, Ordering::Relaxed);
        if job.opts.target == Target::DirName
            && let Some(matcher) = job.name_matcher
            && matcher.is_match(&entry.file_name().to_string_lossy())
        {
            let path = display_path_for(job.root, &entry);
            if emit_result(
                ctx,
                SearchEvent::Dir(DirEvent {
                    path,
                    source: EventSource::Scan,
                }),
            )
            .is_break()
            {
                return WalkState::Quit;
            }
        }
        return WalkState::Continue;
    }

    // Non-directory entries are regular files once filter_entry has run; an
    // explicit single-file root bypasses filter_entry, so classify it here.
    if depth == 0
        && let Some(reason) = classify_entry(&entry, job.cfg)
    {
        record_skip(job.atomics, &reason);
        return WalkState::Continue;
    }
    let is_file = file_type.map(|t| t.is_file()).unwrap_or(false);
    if !is_file {
        return WalkState::Continue;
    }

    job.atomics.files_visited.fetch_add(1, Ordering::Relaxed);
    match job.opts.target {
        Target::Content => process_content_file(ctx, &entry),
        Target::FileName => process_file_name(ctx, &entry),
        Target::DirName | Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => {
            WalkState::Continue
        }
    }
}

fn process_content_file(ctx: &WorkerCtx<'_>, entry: &DirEntry) -> WalkState {
    let job = ctx.job;
    let Some(matcher) = job.matcher else {
        return WalkState::Continue;
    };
    let display = display_path_for(job.root, entry);
    let file_start = Instant::now();
    match read_candidate(entry.path(), job.opts.max_file_size) {
        Err(SkipReasonOrIo::Skip(reason)) => {
            record_skip(job.atomics, &reason);
            WalkState::Continue
        }
        Err(SkipReasonOrIo::Io(err)) => {
            job.atomics
                .skipped_unreadable
                .fetch_add(1, Ordering::Relaxed);
            let _ = ctx.tx.send(SearchEvent::Warning(WarningEvent {
                message: format!("cannot read {}: {err}", display.display),
                path: None,
            }));
            WalkState::Continue
        }
        Ok(content) => {
            job.atomics.files_searched.fetch_add(1, Ordering::Relaxed);
            job.atomics
                .bytes_searched
                .fetch_add(content.bytes.len() as u64, Ordering::Relaxed);
            let mut emit = |item: FileItem<'_>| -> ControlFlow<()> {
                match item {
                    FileItem::GroupStart => send_plain(ctx, SearchEvent::GroupStart),
                    FileItem::Match {
                        line,
                        col,
                        ranges,
                        line_bytes,
                    } => emit_result(
                        ctx,
                        SearchEvent::Match(MatchEvent {
                            path: display.clone(),
                            line,
                            col,
                            ranges: ranges.to_vec(),
                            line_bytes: line_bytes.to_vec(),
                            source: EventSource::Scan,
                        }),
                    ),
                    FileItem::Context { line, bytes } => send_plain(
                        ctx,
                        SearchEvent::Context(ContextEvent {
                            path: display.clone(),
                            line,
                            bytes: bytes.to_vec(),
                        }),
                    ),
                }
            };
            let _outcome = search_content(&content.bytes, matcher, job.opts.context, &mut emit);
            let nanos = file_start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            job.atomics.scan_time_ns.fetch_add(nanos, Ordering::Relaxed);
            if should_stop(job) {
                WalkState::Quit
            } else {
                WalkState::Continue
            }
        }
    }
}

fn process_file_name(ctx: &WorkerCtx<'_>, entry: &DirEntry) -> WalkState {
    let job = ctx.job;
    let Some(matcher) = job.name_matcher else {
        return WalkState::Continue;
    };
    if !matcher.is_match(&entry.file_name().to_string_lossy()) {
        return WalkState::Continue;
    }
    match entry.metadata() {
        Ok(metadata) => {
            let path = display_path_for(job.root, entry);
            let event = SearchEvent::File(FileEvent {
                path,
                size: metadata.len(),
                mtime_ms: mtime_ns(&metadata) / 1_000_000,
                ext: file_ext(entry.path()),
                source: EventSource::Scan,
            });
            if emit_result(ctx, event).is_break() {
                WalkState::Quit
            } else {
                WalkState::Continue
            }
        }
        Err(err) => {
            job.atomics
                .skipped_unreadable
                .fetch_add(1, Ordering::Relaxed);
            let display = display_path_for(job.root, entry).display;
            let _ = ctx.tx.send(SearchEvent::Warning(WarningEvent {
                message: format!("cannot stat {display}: {err}"),
                path: None,
            }));
            WalkState::Continue
        }
    }
}

/// Deliver an event that does not consume a result slot (context, group marker).
///
/// Once the limit budget is full these events are dropped so output stops
/// cleanly at the last allowed match; scanning continues only so that a further
/// match can mark `limit_reached`.
fn send_plain(ctx: &WorkerCtx<'_>, event: SearchEvent) -> ControlFlow<()> {
    let limit = ctx.job.limit;
    if limit.is_cancelled() {
        return ControlFlow::Break(());
    }
    if limit.is_full() {
        return ControlFlow::Continue(());
    }
    if ctx.tx.send(event).is_err() {
        limit.stop();
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

/// Reserve a result slot and deliver a result event.
///
/// Returns `Break` when the limit is full (a further result is suppressed and
/// `limit_reached` becomes true) or the sink stopped accepting events.
fn emit_result(ctx: &WorkerCtx<'_>, event: SearchEvent) -> ControlFlow<()> {
    let limit = ctx.job.limit;
    if limit.is_cancelled() {
        return ControlFlow::Break(());
    }
    if !limit.try_reserve() {
        return ControlFlow::Break(());
    }
    if ctx.tx.send(event).is_err() {
        limit.stop();
        return ControlFlow::Break(());
    }
    ControlFlow::Continue(())
}

fn record_skip(atomics: &ScanAtomics, reason: &SkipReason) {
    let counter = match reason {
        SkipReason::Sensitive => &atomics.pruned_sensitive,
        SkipReason::DefaultDir => &atomics.pruned_default_dir,
        SkipReason::Symlink => &atomics.pruned_symlink,
        SkipReason::Ext => &atomics.skipped_ext,
        SkipReason::TooLarge => &atomics.skipped_too_large,
        SkipReason::Binary => &atomics.skipped_binary,
        SkipReason::Unreadable => &atomics.skipped_unreadable,
        SkipReason::NonRegular => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_state_reserves_exactly_limit_slots() {
        let state = LimitState::new(2);
        assert!(state.try_reserve());
        assert!(!state.reached());
        assert!(!state.is_full());
        assert!(state.try_reserve());
        // Exactly `limit` results: the budget is full but nothing was suppressed.
        assert!(state.is_full());
        assert!(!state.reached());
        // A further result is suppressed and marks the limit as reached.
        assert!(!state.try_reserve());
        assert!(state.reached());
        assert!(!state.try_reserve());
        assert_eq!(state.reserved(), 2);
        let unlimited = LimitState::new(0);
        for _ in 0..10 {
            assert!(unlimited.try_reserve());
        }
        assert!(!unlimited.reached());
        assert!(!unlimited.is_full());
    }
}
