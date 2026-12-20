//! Shared streaming verification for indexed content and live-scan targets.

use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Sender, bounded};
use rayon::prelude::*;

use crate::error::Result;
use crate::indexer::Scope;
use crate::indexer::reconcile::{self, ReconcileDiff};
use crate::scanner::{self, FileItem, LimitState, SkipReason, SkipReasonOrIo, search_content};
use crate::storage::generation::Generation;
use crate::storage::rel_bytes_to_path;

use super::super::events::{
    ContextEvent, EventSink, EventSource, MatchEvent, SearchEvent, SearchRoot, WarningEvent,
};
use super::super::execute::{indexed_display, scope_ancestors_are_real_dirs};
use super::super::options::SearchOptions;
use super::super::query::ContentMatcher;
use super::super::summary::Stats;

// ── Indexed content execution ───────────────────────────────────────────────

struct FileAtomics {
    files_searched: AtomicU64,
    bytes_searched: AtomicU64,
    verified: AtomicU64,
    skipped_ext: AtomicU64,
    skipped_too_large: AtomicU64,
    skipped_binary: AtomicU64,
    skipped_unreadable: AtomicU64,
}

impl Default for FileAtomics {
    fn default() -> Self {
        Self {
            files_searched: AtomicU64::new(0),
            bytes_searched: AtomicU64::new(0),
            verified: AtomicU64::new(0),
            skipped_ext: AtomicU64::new(0),
            skipped_too_large: AtomicU64::new(0),
            skipped_binary: AtomicU64::new(0),
            skipped_unreadable: AtomicU64::new(0),
        }
    }
}

impl FileAtomics {
    fn record_skip(&self, reason: SkipReason) {
        let counter = match reason {
            SkipReason::Ext => &self.skipped_ext,
            SkipReason::TooLarge => &self.skipped_too_large,
            SkipReason::Binary => &self.skipped_binary,
            SkipReason::Unreadable => &self.skipped_unreadable,
            SkipReason::Sensitive
            | SkipReason::DefaultDir
            | SkipReason::Symlink
            | SkipReason::NonRegular => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Deliver a non-result event (context line, group marker, warning) from an
/// indexed/live-scan worker. Once the limit budget is full these are dropped:
/// the scan continues only to detect a further match and mark `limit_reached`.
fn send_plain_target(
    sender: &Sender<SearchEvent>,
    limit: &LimitState,
    event: SearchEvent,
) -> ControlFlow<()> {
    if limit.is_cancelled() {
        return ControlFlow::Break(());
    }
    if limit.is_full() {
        return ControlFlow::Continue(());
    }
    if sender.send(event).is_err() {
        limit.stop();
        return ControlFlow::Break(());
    }
    ControlFlow::Continue(())
}

/// Reserve a result slot and send one result event from a worker thread.
/// Returns `Break` when a further result is suppressed by the limit (which
/// marks `limit_reached`) or when the receiver went away.
fn emit_result_target(
    sender: &Sender<SearchEvent>,
    limit: &LimitState,
    event: SearchEvent,
) -> ControlFlow<()> {
    if limit.is_cancelled() {
        return ControlFlow::Break(());
    }
    if !limit.try_reserve() {
        return ControlFlow::Break(());
    }
    if sender.send(event).is_err() {
        limit.stop();
        return ControlFlow::Break(());
    }
    ControlFlow::Continue(())
}

/// Verify/read one enrolled-root-relative file and stream its match events
/// directly into `sender` (bounded channel; no per-file event buffer).
#[allow(clippy::too_many_arguments)]
fn process_content_target(
    rel: &[u8],
    root: &SearchRoot,
    scope: &Scope,
    enrolled_root: &Path,
    opts: &SearchOptions,
    matcher: &ContentMatcher,
    source: EventSource,
    count_verified: bool,
    atomics: &FileAtomics,
    limit: &LimitState,
    sender: &Sender<SearchEvent>,
) {
    if !opts.follow_links && !scope_ancestors_are_real_dirs(scope, enrolled_root, rel) {
        return;
    }
    let abs = enrolled_root.join(rel_bytes_to_path(rel));
    let display_path = indexed_display(root, scope, enrolled_root, rel);
    let warning = |message: String, path: PathBuf| {
        let _ = send_plain_target(
            sender,
            limit,
            SearchEvent::Warning(WarningEvent {
                message,
                path: Some(path),
            }),
        );
    };
    let link_meta = match fs::symlink_metadata(&abs) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            atomics.skipped_unreadable.fetch_add(1, Ordering::Relaxed);
            warning(format!("cannot read {}: {err}", display_path.display), abs);
            return;
        }
    };
    let metadata = if link_meta.file_type().is_symlink() {
        if !opts.follow_links {
            return;
        }
        match fs::metadata(&abs) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                atomics.skipped_unreadable.fetch_add(1, Ordering::Relaxed);
                warning(format!("cannot read {}: {err}", display_path.display), abs);
                return;
            }
        }
    } else {
        link_meta
    };
    if !metadata.is_file() {
        return;
    }
    match scanner::read_candidate(&abs, opts.max_file_size) {
        Err(SkipReasonOrIo::Skip(reason)) => {
            atomics.record_skip(reason);
        }
        Err(SkipReasonOrIo::Io(err)) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                return;
            }
            atomics.skipped_unreadable.fetch_add(1, Ordering::Relaxed);
            warning(format!("cannot read {}: {err}", display_path.display), abs);
        }
        Ok(content) => {
            atomics.files_searched.fetch_add(1, Ordering::Relaxed);
            atomics
                .bytes_searched
                .fetch_add(content.bytes.len() as u64, Ordering::Relaxed);
            if count_verified {
                atomics.verified.fetch_add(1, Ordering::Relaxed);
            }
            let mut emit = |item: FileItem<'_>| -> ControlFlow<()> {
                match item {
                    FileItem::GroupStart => {
                        send_plain_target(sender, limit, SearchEvent::GroupStart)
                    }
                    FileItem::Match {
                        line,
                        col,
                        ranges,
                        line_bytes,
                    } => emit_result_target(
                        sender,
                        limit,
                        SearchEvent::Match(MatchEvent {
                            path: display_path.clone(),
                            line,
                            col,
                            ranges: ranges.to_vec(),
                            line_bytes: line_bytes.to_vec(),
                            source,
                        }),
                    ),
                    FileItem::Context { line, bytes } => send_plain_target(
                        sender,
                        limit,
                        SearchEvent::Context(ContextEvent {
                            path: display_path.clone(),
                            line,
                            bytes: bytes.to_vec(),
                        }),
                    ),
                }
            };
            let _ = search_content(&content.bytes, matcher, opts.context, &mut emit);
        }
    }
}

/// Capacity of the bounded worker→sink channel for indexed verification and
/// auto-mode live scans: keeps memory bounded per worker regardless of file
/// match counts.
const TARGET_EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Verify/scan a list of enrolled-root-relative files in parallel, streaming
/// events through a bounded channel to the calling thread (which owns the
/// sink). Workers reserve `--limit` slots per match event, so matching stops
/// as soon as a further result is suppressed.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_file_targets(
    pool: Option<&rayon::ThreadPool>,
    targets: &[Vec<u8>],
    root: &SearchRoot,
    scope: &Scope,
    enrolled_root: &Path,
    opts: &SearchOptions,
    matcher: &ContentMatcher,
    source: EventSource,
    count_verified: bool,
    limit: &LimitState,
    sink: &mut dyn EventSink,
    stats: &mut Stats,
) -> (u64, bool) {
    if targets.is_empty() {
        return (0, false);
    }
    let (tx, rx) = bounded::<SearchEvent>(TARGET_EVENT_CHANNEL_CAPACITY);
    let atomics = FileAtomics::default();
    let mut results = 0u64;
    let mut warnings = 0u64;
    let mut sink_broke = false;

    std::thread::scope(|thread_scope| {
        let atomics_ref = &atomics;
        let sender = tx;
        let handle = thread_scope.spawn(move || {
            let visit = |rel: &Vec<u8>| {
                if limit.reached() || limit.is_cancelled() {
                    return;
                }
                process_content_target(
                    rel,
                    root,
                    scope,
                    enrolled_root,
                    opts,
                    matcher,
                    source,
                    count_verified,
                    atomics_ref,
                    limit,
                    &sender,
                );
            };
            match pool {
                Some(pool) => {
                    pool.install(|| {
                        targets.par_iter().for_each(visit);
                    });
                }
                None => {
                    for rel in targets {
                        visit(rel);
                    }
                }
            }
        });

        while let Ok(event) = rx.recv() {
            match &event {
                SearchEvent::Match(_)
                | SearchEvent::File(_)
                | SearchEvent::Dir(_)
                | SearchEvent::Fuzzy(_) => results += 1,
                SearchEvent::Warning(_) => warnings += 1,
                SearchEvent::GroupStart | SearchEvent::Context(_) => {}
            }
            if sink.on_event(event).is_break() {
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

    stats.files_searched += atomics.files_searched.load(Ordering::Relaxed);
    stats.bytes_searched += atomics.bytes_searched.load(Ordering::Relaxed);
    if count_verified {
        stats.verified += atomics.verified.load(Ordering::Relaxed);
    }
    stats.skipped.ext += atomics.skipped_ext.load(Ordering::Relaxed);
    stats.skipped.too_large += atomics.skipped_too_large.load(Ordering::Relaxed);
    stats.skipped.binary += atomics.skipped_binary.load(Ordering::Relaxed);
    stats.skipped.unreadable += atomics.skipped_unreadable.load(Ordering::Relaxed);
    stats.warnings += warnings;
    let stopped = sink_broke || limit.reached() || limit.is_cancelled();
    (results, stopped)
}

pub(super) fn reconcile_for_query(
    opts: &SearchOptions,
    scope: &Scope,
    generation: &Generation,
    enrolled_root: &Path,
) -> Result<ReconcileDiff> {
    // `--ext` only narrows which files the query reports; it does not change
    // file identity, so reconcile runs without it and we filter ext per file.
    let mut cfg = opts.filter_config();
    cfg.ext.clear();
    reconcile::reconcile(
        generation,
        enrolled_root,
        scope,
        &cfg,
        opts.effective_threads(),
    )
}
