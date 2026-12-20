//! Filesystem traversal, candidate classification and the shared content-matching routine.
//!
//! One walker configuration is used by direct scans, index builds and reconcile.
//! The `ignore` crate applies hidden filtering and ignore files (`.seekignore` >
//! `.ignore` > `.gitignore` > `.git/info/exclude` > global gitignore); our
//! `filter_entry` predicate prunes policy-level entries (sensitive paths,
//! default-skip directories, symlinks, non-regular files, extension mismatches,
//! oversized files). Everything else (binary probe, unreadable files) is handled
//! when opening a candidate in [`read_candidate`].

use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crossbeam_channel::{Sender, bounded};
use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};

use crate::policy::{
    FilterConfig, is_default_skip_dir_name, is_sensitive_dir_name, is_sensitive_file_name,
};
use crate::search::{
    ContentMatcher, ContextEvent, DirEvent, DisplayPath, EventSink, EventSource, FileEvent,
    MatchEvent, NameMatcher, PruneCounts, SearchEvent, SearchOptions, SearchRoot, SkipCounts,
    Stats, Target, WarningEvent,
};

/// Number of leading file bytes probed for a NUL byte (binary detection).
pub const BINARY_PROBE_LEN: usize = 8192;

/// Capacity of the bounded channel between walker workers and the sink thread.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Initial capacity when reading a candidate file (larger files grow the buffer).
const READ_INITIAL_CAP: u64 = 1024 * 1024;

/// Reason a path was excluded from results (classification precedence, §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Sensitive directory (prunes) or sensitive file basename.
    Sensitive,
    /// Directory in the default-skip list (unless `--no-ignore`).
    DefaultDir,
    /// Symlink entry when `follow_links` is off.
    Symlink,
    /// Not a regular file or directory (FIFO, socket, device).
    NonRegular,
    /// File extension not in the active `--ext` filter.
    Ext,
    /// File larger than `max_file_size`.
    TooLarge,
    /// One of the first 8192 bytes is NUL.
    Binary,
    /// Opening or reading the file failed (warning + count, never fatal).
    Unreadable,
}

/// Atomic skip counters shared by the walker's `filter_entry` predicate.
///
/// Counts entries pruned or skipped before opening. Binary/unreadable files are
/// counted by the scan visitor instead (they require an open/read).
#[derive(Debug, Default)]
pub struct WalkCounters {
    pub sensitive: AtomicU64,
    pub default_dir: AtomicU64,
    pub symlink: AtomicU64,
    pub ext: AtomicU64,
    pub too_large: AtomicU64,
}

impl WalkCounters {
    pub fn record(&self, reason: &SkipReason) {
        let counter = match reason {
            SkipReason::Sensitive => &self.sensitive,
            SkipReason::DefaultDir => &self.default_dir,
            SkipReason::Symlink => &self.symlink,
            SkipReason::Ext => &self.ext,
            SkipReason::TooLarge => &self.too_large,
            SkipReason::NonRegular | SkipReason::Binary | SkipReason::Unreadable => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Pruned-directory/entry counts collected so far.
    pub fn pruned(&self) -> PruneCounts {
        PruneCounts {
            sensitive: self.sensitive.load(Ordering::Relaxed),
            default_dir: self.default_dir.load(Ordering::Relaxed),
            symlink: self.symlink.load(Ordering::Relaxed),
        }
    }

    /// Skipped-file counts collected so far (binary/unreadable are always zero here).
    pub fn skipped(&self) -> SkipCounts {
        SkipCounts {
            ext: self.ext.load(Ordering::Relaxed),
            too_large: self.too_large.load(Ordering::Relaxed),
            binary: 0,
            unreadable: 0,
        }
    }
}

/// True when `root` lies inside a git repository: any ancestor (including
/// `root` itself) contains a `.git` entry.
///
/// The entry may be a directory (regular repository) or a file (worktree or
/// submodule), so existence is checked rather than `is_dir()`. A root that
/// cannot be canonicalized falls back to the raw path.
pub(crate) fn in_git_repo(root: &Path) -> bool {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    canonical
        .ancestors()
        .any(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// Apply the shared walker policy configuration to `builder`.
///
/// One builder per root, never multi-root: it gives root attribution, correct
/// ignore-file anchoring and Windows drive safety.
///
/// Git semantics are hybrid: inside a repository, `.gitignore` rules from the
/// root and its parent directories up to the repository boundary apply
/// (ripgrep parity), so searching a subdirectory respects the repository's
/// `.gitignore`. Outside a repository, ignore files at or under `root` still
/// apply, but ancestor ignore files (for example a home-directory
/// `.gitignore` containing `*`) are never loaded.
pub(crate) fn configure_walk_builder(builder: &mut WalkBuilder, root: &Path, f: &FilterConfig) {
    builder.threads(f.threads.max(1));
    builder.hidden(!f.hidden);
    builder.ignore(!f.no_ignore);
    builder.git_ignore(!f.no_ignore);
    builder.git_global(!f.no_ignore);
    builder.git_exclude(!f.no_ignore);
    if in_git_repo(root) {
        builder.parents(true);
        builder.require_git(true);
    } else {
        builder.parents(false);
        builder.require_git(false);
    }
    builder.follow_links(f.follow_links);
    builder.max_filesize(None);
    if !f.no_ignore {
        builder.add_custom_ignore_filename(".seekignore");
    }
}

/// Build a configured walker for `root` with the policy filter predicate.
pub fn walk_builder(root: &Path, f: &FilterConfig) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    configure_walk_builder(&mut builder, root, f);
    let cfg = f.clone();
    builder.filter_entry(move |entry| classify_entry(entry, &cfg).is_none());
    builder
}

/// Like [`walk_builder`], but also returns the counters recorded by the
/// `filter_entry` predicate (policy-pruned entries and pre-open skips).
pub fn walk_builder_counted(root: &Path, f: &FilterConfig) -> (WalkBuilder, Arc<WalkCounters>) {
    let counters = Arc::new(WalkCounters::default());
    let builder = walk_builder_with_counters(root, f, counters.clone());
    (builder, counters)
}

fn walk_builder_with_counters(
    root: &Path,
    f: &FilterConfig,
    counters: Arc<WalkCounters>,
) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    configure_walk_builder(&mut builder, root, f);
    let cfg = f.clone();
    builder.filter_entry(move |entry| match classify_entry(entry, &cfg) {
        None => true,
        Some(reason) => {
            counters.record(&reason);
            false
        }
    });
    builder
}

/// Policy-level classification of a walk entry (first hit wins, §4).
///
/// Hidden filtering and ignore files are applied by the `ignore` crate before
/// this predicate runs. Returns `None` when the entry may be visited.
///
/// This is also used for explicit single-file roots, which the ignore walker
/// never passes through `filter_entry`.
pub fn classify_entry(entry: &DirEntry, f: &FilterConfig) -> Option<SkipReason> {
    let file_type = entry.file_type();
    let is_dir = file_type.map(|t| t.is_dir()).unwrap_or(false);
    let is_symlink = file_type.map(|t| t.is_symlink()).unwrap_or(false) || entry.path_is_symlink();
    let name = entry.path().file_name().and_then(|n| n.to_str());

    // 1. Sensitive directory (prunes) or sensitive file basename.
    if !f.include_sensitive
        && let Some(name) = name
        && ((is_dir && is_sensitive_dir_name(name)) || (!is_dir && is_sensitive_file_name(name)))
    {
        return Some(SkipReason::Sensitive);
    }

    // (2. hidden is handled by the ignore crate's hidden filter.)

    // 3. Default-skip directories, unless --no-ignore.
    if is_dir
        && !f.no_ignore
        && let Some(name) = name
        && is_default_skip_dir_name(name)
    {
        return Some(SkipReason::DefaultDir);
    }

    // (4. ignore files are handled by the ignore crate.)

    // 5. Symlinks, unless --follow.
    if !f.follow_links && is_symlink {
        return Some(SkipReason::Symlink);
    }

    // 6. Anything that is neither a regular file nor a directory.
    let is_file = file_type.map(|t| t.is_file()).unwrap_or(false);
    if !is_file && !is_dir {
        return Some(SkipReason::NonRegular);
    }

    // 7. Extension filter (files only; directories are never filtered by ext).
    if is_file
        && !f.ext.is_empty()
        && !file_ext(entry.path()).is_some_and(|ext| f.ext.iter().any(|allowed| allowed == &ext))
    {
        return Some(SkipReason::Ext);
    }

    // 8. Size limit (files only, 0 = unlimited).
    if is_file
        && f.max_file_size > 0
        && let Ok(metadata) = entry.metadata()
        && metadata.len() > f.max_file_size
    {
        return Some(SkipReason::TooLarge);
    }

    None
}

/// Content of a successfully read candidate file.
#[derive(Clone, Debug)]
pub struct FileContent {
    pub bytes: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
}

/// Failure while reading a candidate: a classified skip or an I/O error.
#[derive(Debug)]
pub enum SkipReasonOrIo {
    Skip(SkipReason),
    Io(std::io::Error),
}

impl From<std::io::Error> for SkipReasonOrIo {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Stat, size check, read and NUL-probe a candidate file.
///
/// Reads at most `max_file_size + 1` bytes when a limit is set, so a file that
/// grows between stat and read cannot exhaust memory. With `max_file_size == 0`
/// the file is read in full (documented as unlimited).
pub fn read_candidate(path: &Path, max_file_size: u64) -> Result<FileContent, SkipReasonOrIo> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(SkipReasonOrIo::Skip(SkipReason::NonRegular));
    }
    let meta_size = metadata.len();
    if max_file_size > 0 && meta_size > max_file_size {
        return Err(SkipReasonOrIo::Skip(SkipReason::TooLarge));
    }
    let mtime_ns = mtime_ns(&metadata);
    let file = fs::File::open(path)?;
    let mut bytes: Vec<u8> = Vec::with_capacity(meta_size.min(READ_INITIAL_CAP) as usize);
    if max_file_size > 0 {
        let limit = max_file_size.saturating_add(1);
        file.take(limit).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_file_size {
            return Err(SkipReasonOrIo::Skip(SkipReason::TooLarge));
        }
    } else {
        let mut file = file;
        file.read_to_end(&mut bytes)?;
    }
    let probe_len = bytes.len().min(BINARY_PROBE_LEN);
    if memchr::memchr(0, &bytes[..probe_len]).is_some() {
        return Err(SkipReasonOrIo::Skip(SkipReason::Binary));
    }
    let size = bytes.len() as u64;
    Ok(FileContent {
        bytes,
        size,
        mtime_ns,
    })
}

/// One item emitted by the shared file-matching routine.
pub enum FileItem<'a> {
    /// Start of a context group (print `--` before it in text context output).
    GroupStart,
    /// A matching line: 1-based line number, 1-based byte column of the first
    /// match, byte ranges within the line, and the stripped line bytes.
    Match {
        line: u64,
        col: u64,
        ranges: &'a [(u32, u32)],
        line_bytes: &'a [u8],
    },
    /// A non-matching context line.
    Context { line: u64, bytes: &'a [u8] },
}

/// What [`search_content`] did with a buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileSearchOutcome {
    /// Bytes examined (the buffer length).
    pub bytes_searched: u64,
    /// Matching lines offered to the emit callback.
    pub matches: u64,
}

/// The single file-matching routine shared by direct scans and indexed verification.
///
/// Matching is line-oriented (§4). Context windows are merged when they overlap
/// or are adjacent; `FileItem::GroupStart` is emitted before every group.
/// Returning `ControlFlow::Break` from `emit` stops the search immediately.
pub fn search_content(
    content: &[u8],
    matcher: &ContentMatcher,
    context: usize,
    emit: &mut dyn FnMut(FileItem<'_>) -> ControlFlow<()>,
) -> FileSearchOutcome {
    let matches = matcher.find_line_matches(content);
    if matches.is_empty() {
        return FileSearchOutcome {
            bytes_searched: content.len() as u64,
            matches: 0,
        };
    }
    let mut emitted_matches = 0u64;
    let mut offset = 0usize;
    let mut line_no = 0u64;
    let mut match_idx = 0usize;

    if context == 0 {
        while match_idx < matches.len()
            && let Some((line, next)) = next_line(content, offset)
        {
            offset = next;
            line_no += 1;
            if matches[match_idx].0 == line_no {
                let ranges = &matches[match_idx].1;
                let col = ranges[0].0 as u64 + 1;
                emitted_matches += 1;
                let flow = emit(FileItem::Match {
                    line: line_no,
                    col,
                    ranges: ranges.as_slice(),
                    line_bytes: line,
                });
                match_idx += 1;
                if flow.is_break() {
                    break;
                }
            }
        }
        return FileSearchOutcome {
            bytes_searched: content.len() as u64,
            matches: emitted_matches,
        };
    }

    // Context groups: merge overlapping or adjacent windows (grep semantics).
    let last_line = count_lines(content);
    let context_u64 = context as u64;
    let mut groups: Vec<(u64, u64)> = Vec::new();
    for (line, _) in &matches {
        let start = line.saturating_sub(context_u64).max(1);
        let end = line.saturating_add(context_u64).min(last_line);
        match groups.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => groups.push((start, end)),
        }
    }

    let mut group_idx = 0usize;
    while let Some((line, next)) = next_line(content, offset) {
        offset = next;
        line_no += 1;
        let Some(&(group_start, group_end)) = groups.get(group_idx) else {
            break;
        };
        if line_no < group_start {
            continue;
        }
        if line_no == group_start && emit(FileItem::GroupStart).is_break() {
            break;
        }
        if match_idx < matches.len() && matches[match_idx].0 == line_no {
            let ranges = &matches[match_idx].1;
            let col = ranges[0].0 as u64 + 1;
            emitted_matches += 1;
            let flow = emit(FileItem::Match {
                line: line_no,
                col,
                ranges: ranges.as_slice(),
                line_bytes: line,
            });
            match_idx += 1;
            if flow.is_break() {
                break;
            }
        } else if emit(FileItem::Context {
            line: line_no,
            bytes: line,
        })
        .is_break()
        {
            break;
        }
        if line_no == group_end {
            group_idx += 1;
        }
    }
    FileSearchOutcome {
        bytes_searched: content.len() as u64,
        matches: emitted_matches,
    }
}

/// Return the next stripped line and the offset of the line after it.
fn next_line(content: &[u8], start: usize) -> Option<(&[u8], usize)> {
    if start >= content.len() {
        return None;
    }
    let end = memchr::memchr(b'\n', &content[start..]).map_or(content.len(), |i| start + i);
    let mut line = &content[start..end];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    let next = if end < content.len() {
        end + 1
    } else {
        content.len()
    };
    Some((line, next))
}

/// Number of lines in a buffer (same counting as [`next_line`]).
fn count_lines(content: &[u8]) -> u64 {
    if content.is_empty() {
        return 0;
    }
    let newlines = memchr::memchr_iter(b'\n', content).count() as u64;
    if content.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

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

/// Build the display/absolute path record for a walker entry.
pub(crate) fn display_path_for(root: &SearchRoot, entry: &DirEntry) -> DisplayPath {
    let abs = entry.path().to_path_buf();
    let rel = entry
        .path()
        .strip_prefix(&root.abs_path)
        .unwrap_or(Path::new(""));
    let display = join_display(&root.display_prefix, &rel_display(rel));
    DisplayPath {
        display,
        abs,
        root: root.abs_path.clone(),
        root_id: root.root_id,
    }
}

/// Join a cleaned display prefix and a `/`-separated relative path.
pub(crate) fn join_display(prefix: &str, rel: &str) -> String {
    if rel.is_empty() {
        return prefix.to_string();
    }
    if prefix.is_empty() {
        return rel.to_string();
    }
    if prefix.ends_with('/') {
        format!("{prefix}{rel}")
    } else {
        format!("{prefix}/{rel}")
    }
}

/// Render a root-relative path using `/` separators (lossy for non-UTF-8 names).
pub(crate) fn rel_display(rel: &Path) -> String {
    let mut out = String::new();
    for component in rel.components() {
        if let Component::Normal(name) = component {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&name.to_string_lossy());
        }
    }
    out
}

/// Clean a `PATH` argument into a display prefix (§2.3):
/// strips leading `./` and trailing `/`; `.` becomes the empty string; on
/// Windows `\` is normalized to `/`.
pub(crate) fn clean_display_prefix(arg: &Path) -> String {
    let raw = arg.to_string_lossy();
    #[cfg(windows)]
    let raw: String = raw.replace('\\', "/");
    let mut text: &str = &raw;
    while let Some(rest) = text.strip_prefix("./") {
        text = rest;
    }
    if text == "." {
        return String::new();
    }
    while text.len() > 1 && text.ends_with('/') {
        text = &text[..text.len() - 1];
    }
    text.to_string()
}

/// Lowercased file extension without the dot, or `None` when there is none.
pub fn file_ext(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_lowercase())
}

/// Modification time in nanoseconds since the Unix epoch (0 when unavailable or pre-1970).
pub fn mtime_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_iteration_and_counting() {
        assert_eq!(next_line(b"", 0), None);
        assert_eq!(next_line(b"a", 0), Some((&b"a"[..], 1)));
        assert_eq!(next_line(b"a\n", 0), Some((&b"a"[..], 2)));
        assert_eq!(next_line(b"a\r\nb", 0), Some((&b"a"[..], 3)));
        assert_eq!(next_line(b"a\r\nb", 3), Some((&b"b"[..], 4)));
        assert_eq!(next_line(b"\n", 0), Some((&b""[..], 1)));
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"\n"), 1);
        assert_eq!(count_lines(b"\n\n"), 2);
        assert_eq!(count_lines(b"a\nb"), 2);
    }

    #[test]
    fn context_groups_merge_adjacent_and_overlapping_windows() {
        use crate::search::regex::RegexMatcher;
        use crate::search::{ContentMatcher, EventSource};

        // Matches on lines 1, 3, 8, 9 (line 2 and 7 exist).
        let content = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\n";
        let matcher =
            ContentMatcher::Regex(RegexMatcher::new("one|three|eight|nine", false).unwrap());
        let mut items: Vec<String> = Vec::new();
        let outcome = search_content(content, &matcher, 1, &mut |item| {
            match item {
                FileItem::GroupStart => items.push("--".to_string()),
                FileItem::Match {
                    line,
                    col,
                    line_bytes,
                    ..
                } => {
                    items.push(format!(
                        "{line}:{col}:{}",
                        String::from_utf8_lossy(line_bytes)
                    ));
                }
                FileItem::Context { line, bytes } => {
                    items.push(format!("{line}-{}", String::from_utf8_lossy(bytes)));
                }
            }
            ControlFlow::Continue(())
        });
        // Windows: [1,2] and [2,4] merge to [1,4]; then [7,9] and [8,9] merge to [7,9].
        assert_eq!(
            items,
            vec![
                "--",
                "1:1:one",
                "2-two",
                "3:1:three",
                "4-four",
                "--",
                "7-seven",
                "8:1:eight",
                "9:1:nine",
            ]
        );
        assert_eq!(outcome.matches, 4);
        assert_eq!(outcome.bytes_searched, content.len() as u64);

        // Context zero: one Match item per matching line, no group markers.
        let mut lines = Vec::new();
        let outcome = search_content(content, &matcher, 0, &mut |item| {
            if let FileItem::Match { line, .. } = item {
                lines.push(line);
            }
            assert!(!matches!(
                item,
                FileItem::GroupStart | FileItem::Context { .. }
            ));
            ControlFlow::Continue(())
        });
        assert_eq!(lines, vec![1, 3, 8, 9]);
        assert_eq!(outcome.matches, 4);

        // The shared event source is Scan for direct scans.
        assert_eq!(EventSource::Scan.as_str(), "scan");
    }

    #[test]
    fn context_break_stops_emission() {
        use crate::search::ContentMatcher;
        use crate::search::literal::LiteralMatcher;

        let content = b"a needle\nb\nc needle\n";
        let matcher = ContentMatcher::Literal(LiteralMatcher::new("needle", false).unwrap());
        let mut seen = 0;
        search_content(content, &matcher, 5, &mut |_| {
            seen += 1;
            if seen >= 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert_eq!(seen, 2);
    }

    #[test]
    fn clean_display_prefix_rules() {
        assert_eq!(clean_display_prefix(Path::new(".")), "");
        assert_eq!(clean_display_prefix(Path::new("./")), "");
        assert_eq!(clean_display_prefix(Path::new("./.")), "");
        assert_eq!(clean_display_prefix(Path::new("./src")), "src");
        assert_eq!(clean_display_prefix(Path::new("./src/")), "src");
        assert_eq!(
            clean_display_prefix(Path::new("src/main.rs")),
            "src/main.rs"
        );
        assert_eq!(clean_display_prefix(Path::new("/abs/dir/")), "/abs/dir");
        assert_eq!(join_display("", "a/b.rs"), "a/b.rs");
        assert_eq!(join_display("src", "a/b.rs"), "src/a/b.rs");
        assert_eq!(join_display("/abs", "a.rs"), "/abs/a.rs");
        assert_eq!(join_display("", ""), "");
        assert_eq!(join_display("file.txt", ""), "file.txt");
    }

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
