//! Query compilation, search options, the event model and the execution planner.
//!
//! Public types here are the contract consumed by the CLI, the output writer,
//! the indexed engine (WP2), the daemon and the TUI. WP1 implements the direct
//! scan strategy; `plan` and `Strategy` are the seam where WP2 adds
//! indexed / `indexed+scan` execution.

pub mod fuzzy;
pub mod literal;
pub mod regex;
pub mod trigram;

use std::collections::HashSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use self::literal::LiteralMatcher;
use self::regex::RegexMatcher;
use crate::cli::{ColorArg, ModeArg, SearchArgs};
use crate::config::{AppPaths, FUZZY_DEFAULT_LIMIT, MAX_AUTO_THREADS};
use crate::daemon;
use crate::error::{Result, SeekError};
use crate::policy::FilterConfig;
use crate::scanner::{self, LimitState, ScanContext, scan_parallel};
use crate::storage::RootId;

// ── Options ─────────────────────────────────────────────────────────────────

/// `--mode` value: requested execution strategy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Scan,
    Indexed,
    Auto,
}

impl SearchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Indexed => "indexed",
            Self::Auto => "auto",
        }
    }
}

impl From<ModeArg> for SearchMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Scan => Self::Scan,
            ModeArg::Indexed => Self::Indexed,
            ModeArg::Auto => Self::Auto,
        }
    }
}

/// Strategy actually executed for a root (reported in summaries).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExecMode {
    Scan,
    Indexed,
    IndexedScan,
}

impl ExecMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Indexed => "indexed",
            Self::IndexedScan => "indexed+scan",
        }
    }
}

impl std::fmt::Display for ExecMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What is being searched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Content,
    FileName,
    DirName,
    FuzzyPath,
    FuzzyFile,
    FuzzyDir,
}

impl Target {
    pub fn is_fuzzy(self) -> bool {
        matches!(self, Self::FuzzyPath | Self::FuzzyFile | Self::FuzzyDir)
    }

    /// Short name used in JSON summaries (`query.target`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::FileName => "file",
            Self::DirName => "dir",
            Self::FuzzyPath => "fuzzy",
            Self::FuzzyFile => "fuzzy_file",
            Self::FuzzyDir => "fuzzy_dir",
        }
    }
}

/// Requested color policy (`--color` / `--no-color`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

impl From<ColorArg> for ColorMode {
    fn from(value: ColorArg) -> Self {
        match value {
            ColorArg::Auto => Self::Auto,
            ColorArg::Always => Self::Always,
            ColorArg::Never => Self::Never,
        }
    }
}

/// Fully resolved search options (a normalized [`SearchArgs`]).
#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub query: String,
    pub target: Target,
    pub regex: bool,
    pub ignore_case: bool,
    /// Search paths; empty with `!global` means `["."]`.
    pub paths: Vec<PathBuf>,
    pub global: bool,
    /// Normalized extensions (lowercase, no leading dot, deduplicated).
    pub ext: Vec<String>,
    pub hidden: bool,
    pub no_ignore: bool,
    pub include_sensitive: bool,
    pub follow_links: bool,
    /// Maximum file size in bytes; `0` = unlimited.
    pub max_file_size: u64,
    /// Worker threads; `0` = auto.
    pub threads: usize,
    /// Result limit; `0` = unlimited (fuzzy default 100 resolved from the CLI).
    pub limit: usize,
    pub context: usize,
    pub mode: SearchMode,
    pub json: bool,
    pub color: ColorMode,
    pub stats: bool,
}

impl SearchOptions {
    /// Resolve CLI arguments into normalized search options.
    pub fn from_cli(args: &SearchArgs) -> Result<Self> {
        let target = if args.fuzzy {
            if args.file {
                Target::FuzzyFile
            } else if args.dir {
                Target::FuzzyDir
            } else {
                Target::FuzzyPath
            }
        } else if args.file {
            Target::FileName
        } else if args.dir {
            Target::DirName
        } else {
            Target::Content
        };

        let limit = match (args.limit, target.is_fuzzy()) {
            (Some(limit), _) => limit,
            (None, true) => FUZZY_DEFAULT_LIMIT,
            (None, false) => 0,
        };

        let mut ext: Vec<String> = Vec::new();
        for raw in &args.ext {
            for part in raw.split(',') {
                if let Some(normalized) = normalize_ext(part)
                    && !ext.contains(&normalized)
                {
                    ext.push(normalized);
                }
            }
        }

        let paths = if args.global {
            Vec::new()
        } else if args.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            args.paths.clone()
        };

        let color = if args.no_color {
            ColorMode::Never
        } else {
            ColorMode::from(args.color)
        };

        Ok(Self {
            query: args.query.clone().unwrap_or_default(),
            target,
            regex: args.regex,
            ignore_case: args.ignore_case,
            paths,
            global: args.global,
            ext,
            hidden: args.hidden,
            no_ignore: args.no_ignore,
            include_sensitive: args.include_sensitive,
            follow_links: args.follow,
            max_file_size: args.max_file_size,
            threads: args.threads,
            limit,
            context: args.context,
            mode: SearchMode::from(args.mode),
            json: args.json,
            color,
            stats: args.stats,
        })
    }

    /// Validate option combinations that the CLI also enforces via clap.
    pub fn validate(&self) -> Result<()> {
        if self.query.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if self.query.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        if self.regex && self.target.is_fuzzy() {
            return Err(SeekError::InvalidArgs(
                "--regex cannot be combined with --fuzzy".to_string(),
            ));
        }
        if self.global && !self.paths.is_empty() {
            return Err(SeekError::InvalidArgs(
                "--global cannot be combined with PATH arguments".to_string(),
            ));
        }
        if self.context > 0 && self.target != Target::Content {
            return Err(SeekError::InvalidArgs(
                "--context is only supported for content searches".to_string(),
            ));
        }
        if self.target == Target::DirName && !self.ext.is_empty() {
            return Err(SeekError::InvalidArgs(
                "--ext cannot be combined with --dir".to_string(),
            ));
        }
        Ok(())
    }

    /// Effective worker count: `--threads N` or the auto default clamped to 1..=32.
    pub fn effective_threads(&self) -> usize {
        if self.threads > 0 {
            self.threads
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .clamp(1, MAX_AUTO_THREADS)
        }
    }

    /// Walk/scanner filter configuration derived from these options.
    pub fn filter_config(&self) -> FilterConfig {
        FilterConfig {
            hidden: self.hidden,
            no_ignore: self.no_ignore,
            include_sensitive: self.include_sensitive,
            follow_links: self.follow_links,
            max_file_size: self.max_file_size,
            ext: self.ext.clone(),
            threads: self.effective_threads(),
        }
    }
}

fn normalize_ext(token: &str) -> Option<String> {
    let trimmed = token.trim();
    let trimmed = trimmed.strip_prefix('.').unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_lowercase())
    }
}

// ── Query compilation ───────────────────────────────────────────────────────

/// Compiled content matcher used by [`scanner::search_content`].
#[derive(Clone, Debug)]
pub enum ContentMatcher {
    Literal(LiteralMatcher),
    Regex(RegexMatcher),
}

impl ContentMatcher {
    pub fn find_line_matches(&self, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        match self {
            Self::Literal(matcher) => matcher.find_line_matches(content),
            Self::Regex(matcher) => matcher.find_line_matches(content),
        }
    }
}

/// Compiled query: opaque form stored by the planner and index lookup.
#[derive(Clone, Debug)]
pub struct Query {
    raw: String,
    ignore_case: bool,
    matcher: ContentMatcher,
}

impl Query {
    /// Compile a literal content query.
    pub fn literal(needle: &str, ignore_case: bool) -> Result<Self> {
        let matcher = LiteralMatcher::new(needle, ignore_case)?;
        Ok(Self {
            raw: needle.to_string(),
            ignore_case,
            matcher: ContentMatcher::Literal(matcher),
        })
    }

    /// Compile a regex content query.
    pub fn regex(pattern: &str, ignore_case: bool) -> Result<Self> {
        let matcher = RegexMatcher::new(pattern, ignore_case)?;
        Ok(Self {
            raw: pattern.to_string(),
            ignore_case,
            matcher: ContentMatcher::Regex(matcher),
        })
    }

    /// Compile a fuzzy path query. WP1 stub: fuzzy search arrives in WP2.
    pub fn fuzzy(_needle: &str) -> Result<Self> {
        Err(SeekError::NotImplemented("fuzzy search"))
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// The literal bytes usable for trigram index lookup: `Some` iff the query
    /// is a case-sensitive literal of at least 3 bytes.
    pub fn indexed_literal(&self) -> Option<&[u8]> {
        match &self.matcher {
            ContentMatcher::Literal(_) if !self.ignore_case && self.raw.len() >= 3 => {
                Some(self.raw.as_bytes())
            }
            _ => None,
        }
    }

    pub fn content_matcher(&self) -> &ContentMatcher {
        &self.matcher
    }
}

/// Basename matcher for `--file` / `--dir` searches.
///
/// Literal `--ignore-case` matching uses Unicode lowercase on both sides;
/// regex matching uses the `regex` crate with Unicode enabled.
#[derive(Clone, Debug)]
pub enum NameMatcher {
    Literal {
        needle: String,
        needle_lower: String,
        ignore_case: bool,
    },
    Regex(::regex::Regex),
}

impl NameMatcher {
    pub fn new(query: &str, regex: bool, ignore_case: bool) -> Result<Self> {
        if query.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if query.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        if regex {
            let compiled = ::regex::RegexBuilder::new(query)
                .case_insensitive(ignore_case)
                .unicode(true)
                .multi_line(false)
                .dot_matches_new_line(false)
                .crlf(false)
                .build()
                .map_err(|err| SeekError::InvalidRegex(err.to_string()))?;
            Ok(Self::Regex(compiled))
        } else {
            Ok(Self::Literal {
                needle: query.to_string(),
                needle_lower: query.to_lowercase(),
                ignore_case,
            })
        }
    }

    /// True when `basename` matches the query.
    pub fn is_match(&self, basename: &str) -> bool {
        match self {
            Self::Literal {
                needle,
                needle_lower,
                ignore_case,
            } => {
                if *ignore_case {
                    basename.to_lowercase().contains(needle_lower.as_str())
                } else {
                    basename.contains(needle.as_str())
                }
            }
            Self::Regex(regex) => regex.is_match(basename),
        }
    }
}

// ── Event model ─────────────────────────────────────────────────────────────

/// Where a result came from: a live scan or index verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSource {
    Scan,
    Index,
}

impl EventSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Index => "index",
        }
    }
}

/// Display path plus absolute/root context for one item.
#[derive(Clone, Debug)]
pub struct DisplayPath {
    /// Path as shown to the user (lossy; escaped by the output layer).
    pub display: String,
    /// Absolute path on disk.
    pub abs: PathBuf,
    /// Absolute search root this item belongs to.
    pub root: PathBuf,
    /// Enrolled root id when the search root is inside an enrolled root.
    pub root_id: Option<RootId>,
}

/// One matching line (content search).
#[derive(Clone, Debug)]
pub struct MatchEvent {
    pub path: DisplayPath,
    pub line: u64,
    /// 1-based byte column of the first match within the original line.
    pub col: u64,
    /// Byte ranges in `line_bytes`, non-overlapping, leftmost-first.
    pub ranges: Vec<(u32, u32)>,
    /// The line without its `\r\n` terminator.
    pub line_bytes: Vec<u8>,
    pub source: EventSource,
}

/// One context line around matches.
#[derive(Clone, Debug)]
pub struct ContextEvent {
    pub path: DisplayPath,
    pub line: u64,
    pub bytes: Vec<u8>,
}

/// One matching file name.
#[derive(Clone, Debug)]
pub struct FileEvent {
    pub path: DisplayPath,
    pub size: u64,
    pub mtime_ms: i64,
    /// Lowercase extension without the dot, or `None`.
    pub ext: Option<String>,
    pub source: EventSource,
}

/// One matching directory name.
#[derive(Clone, Debug)]
pub struct DirEvent {
    pub path: DisplayPath,
    pub source: EventSource,
}

/// One fuzzy path hit.
#[derive(Clone, Debug)]
pub struct FuzzyEvent {
    pub path: DisplayPath,
    pub score: u32,
    /// Unicode-scalar indices into `path.display`.
    pub positions: Vec<u32>,
    pub is_dir: bool,
}

/// A non-fatal warning (unreadable file, walker error, `--include-sensitive`, ...).
#[derive(Clone, Debug)]
pub struct WarningEvent {
    pub message: String,
    pub path: Option<PathBuf>,
}

/// Event stream produced by the engine and consumed by [`EventSink`]s.
#[derive(Clone, Debug)]
pub enum SearchEvent {
    /// Start of a new context group (text mode prints `--` before it).
    GroupStart,
    Match(MatchEvent),
    Context(ContextEvent),
    File(FileEvent),
    Dir(DirEvent),
    Fuzzy(FuzzyEvent),
    Warning(WarningEvent),
}

/// Consumer of search events. Returning `Break` stops the search promptly
/// (broken pipe, TUI cancellation).
pub trait EventSink {
    fn on_event(&mut self, ev: SearchEvent) -> ControlFlow<()>;
}

// ── Summary model ───────────────────────────────────────────────────────────

/// Freshness of the result set.
#[derive(Clone, Debug)]
pub enum Freshness {
    Live,
    Snapshot(SnapshotInfo),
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

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct SkipCounts {
    pub ext: u64,
    pub too_large: u64,
    pub binary: u64,
    pub unreadable: u64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct PruneCounts {
    pub sensitive: u64,
    pub default_dir: u64,
    pub symlink: u64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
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

// ── Planner (seam for WP2) ──────────────────────────────────────────────────

/// Per-root execution strategy chosen by [`plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Strategy {
    Scan,
    /// Strict snapshot (`reconcile == false`) or `indexed+scan` (`reconcile == true`).
    /// Constructed by the WP2 planner; kept here so the seam is fixed in WP1.
    #[allow(dead_code)]
    Index {
        generation: u64,
        reconcile: bool,
    },
}

/// Resolve search roots and their execution strategies (architecture §6.3).
///
/// WP1: every non-global root resolves to [`Strategy::Scan`]. `--global` and
/// indexed planning are added in WP2.
pub(crate) fn plan(opts: &SearchOptions, _paths: &AppPaths) -> Result<Vec<(SearchRoot, Strategy)>> {
    if opts.global {
        return Err(SeekError::NotImplemented("--global"));
    }
    let default_path = [PathBuf::from(".")];
    let args: &[PathBuf] = if opts.paths.is_empty() {
        &default_path
    } else {
        &opts.paths
    };
    let mut roots: Vec<(SearchRoot, Strategy)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for arg in args {
        let canonical = fs::canonicalize(arg).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => SeekError::PathNotFound { path: arg.clone() },
            _ => SeekError::Io {
                path: arg.clone(),
                source: err,
            },
        })?;
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let root = SearchRoot {
            abs_path: canonical,
            display_prefix: scanner::clean_display_prefix(arg),
            root_id: None,
            enrolled_root: None,
        };
        roots.push((root, Strategy::Scan));
    }
    Ok(roots)
}

// ── Engine ──────────────────────────────────────────────────────────────────

/// A resolved search root (directory or single file).
#[derive(Clone, Debug)]
pub struct SearchRoot {
    /// Canonical absolute path of the root.
    pub abs_path: PathBuf,
    /// Display prefix derived from the `PATH` argument (may be empty for `.`).
    pub display_prefix: String,
    /// Enrolled root id when inside an indexed root.
    pub root_id: Option<RootId>,
    /// Canonical path of the enclosing enrolled root, if any.
    pub enrolled_root: Option<PathBuf>,
}

/// Search engine: holds the data paths and a reusable rayon pool (used by
/// indexed verification and fuzzy scoring in WP2).
pub struct Engine<'a> {
    paths: &'a AppPaths,
    /// Built once per engine for parallel work in indexed/fuzzy execution.
    #[allow(dead_code)]
    pool: rayon::ThreadPool,
}

impl<'a> Engine<'a> {
    pub fn new(paths: &'a AppPaths, threads: usize) -> Self {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads.max(1))
            .thread_name(|index| format!("seek-worker-{index}"))
            .build()
            .expect("failed to build rayon thread pool");
        Self { paths, pool }
    }

    /// Execute a search, streaming events to `sink`.
    pub fn search(&self, opts: &SearchOptions, sink: &mut dyn EventSink) -> Result<RunSummary> {
        let started = Instant::now();
        opts.validate()?;
        if opts.global {
            return Err(SeekError::NotImplemented("--global"));
        }
        if opts.target.is_fuzzy() {
            return Err(SeekError::NotImplemented("fuzzy path search"));
        }
        if opts.mode == SearchMode::Indexed {
            return Err(SeekError::NotImplemented("--mode indexed"));
        }

        // Compile the query before touching the filesystem: invalid regexes fail fast.
        let content_query = if opts.target == Target::Content {
            Some(if opts.regex {
                Query::regex(&opts.query, opts.ignore_case)?
            } else {
                Query::literal(&opts.query, opts.ignore_case)?
            })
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

        let planned = plan(opts, self.paths)?;
        let limit = LimitState::new(opts.limit);
        let mut results = 0u64;
        let mut extra_warnings = 0u64;
        let mut stats = Stats::default();
        let mut root_outcomes: Vec<RootOutcome> = Vec::with_capacity(planned.len());
        let mut stop = false;

        if opts.include_sensitive {
            extra_warnings += 1;
            let warning = SearchEvent::Warning(WarningEvent {
                message: crate::policy::INCLUDE_SENSITIVE_WARNING.to_string(),
                path: None,
            });
            if sink.on_event(warning).is_break() {
                limit.stop();
                stop = true;
            }
        }

        for (root, strategy) in planned {
            if stop || limit.reached() || limit.is_cancelled() {
                break;
            }
            let outcome = match strategy {
                Strategy::Scan => {
                    let mut ctx = ScanContext {
                        matcher,
                        name_matcher: name_matcher.as_ref(),
                        sink: &mut *sink,
                        limit: &limit,
                    };
                    scan_parallel(&root, opts, &mut ctx)
                }
                Strategy::Index { .. } => {
                    return Err(SeekError::NotImplemented("indexed execution"));
                }
            };
            results += outcome.results;
            merge_stats(&mut stats, &outcome.stats);
            root_outcomes.push(RootOutcome {
                root_id: root.root_id,
                path: root.abs_path.clone(),
                strategy: ExecMode::Scan,
                generation: None,
                generation_age_ms: None,
                reconcile: None,
            });
            if outcome.stopped {
                stop = true;
            }
        }

        let elapsed = started.elapsed();
        stats.matches = results;
        stats.elapsed = elapsed;
        stats.threads = opts.effective_threads();
        stats.limit_reached = limit.reached();
        stats.warnings += extra_warnings;

        Ok(RunSummary {
            results,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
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
}

fn merge_stats(total: &mut Stats, part: &Stats) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_indexed_literal_eligibility() {
        let q = Query::literal("abc", false).unwrap();
        assert_eq!(q.indexed_literal(), Some(&b"abc"[..]));
        assert_eq!(q.raw(), "abc");
        assert_eq!(Query::literal("ab", false).unwrap().indexed_literal(), None);
        assert_eq!(Query::literal("abc", true).unwrap().indexed_literal(), None);
        assert_eq!(Query::regex("abc", false).unwrap().indexed_literal(), None);
        assert!(Query::fuzzy("abc").is_err());
    }

    #[test]
    fn name_matcher_literal_unicode_and_regex() {
        let ci = NameMatcher::new("CAFÉ", false, true).unwrap();
        assert!(ci.is_match("café.rs"));
        let cs = NameMatcher::new("Controller", false, false).unwrap();
        assert!(cs.is_match("UserController.php"));
        assert!(!cs.is_match("usercontroller.php"));
        let re = NameMatcher::new("^User.*\\.php$", true, true).unwrap();
        assert!(re.is_match("user_controller.PHP"));
        assert!(!re.is_match("MyUserController.php"));
        assert!(NameMatcher::new("(", true, false).is_err());
    }

    #[test]
    fn options_from_cli_defaults_and_normalization() {
        use crate::cli::Cli;
        use clap::Parser;

        let cli = Cli::parse_from(["seek", "--ext", ".PHP, Ts", "--ext", "php", "needle"]).search;
        let opts = SearchOptions::from_cli(&cli).unwrap();
        assert_eq!(opts.query, "needle");
        assert_eq!(opts.target, Target::Content);
        assert!(!opts.regex && !opts.ignore_case);
        assert_eq!(opts.paths, vec![PathBuf::from(".")]);
        assert!(!opts.global);
        assert_eq!(opts.ext, vec!["php", "ts"]);
        assert_eq!(opts.max_file_size, 4 * 1024 * 1024);
        assert_eq!(opts.threads, 0);
        assert_eq!(opts.limit, 0);
        assert_eq!(opts.context, 0);
        assert_eq!(opts.mode, SearchMode::Auto);
        assert!(!opts.json && !opts.stats);
        assert_eq!(opts.color, ColorMode::Auto);
        opts.validate().unwrap();
        assert!((1..=MAX_AUTO_THREADS).contains(&opts.effective_threads()));
    }

    #[test]
    fn options_from_cli_targets_and_fuzzy_limit() {
        use crate::cli::Cli;
        use clap::Parser;

        let parse = |args: &[&str]| {
            Cli::parse_from(std::iter::once("seek").chain(args.iter().copied())).search
        };
        let fuzzy = SearchOptions::from_cli(&parse(&["--fuzzy", "abc"])).unwrap();
        assert_eq!(fuzzy.target, Target::FuzzyPath);
        assert_eq!(fuzzy.limit, 100);
        let fuzzy_file = SearchOptions::from_cli(&parse(&["--fuzzy", "--file", "abc"])).unwrap();
        assert_eq!(fuzzy_file.target, Target::FuzzyFile);
        assert_eq!(fuzzy_file.limit, 100);
        let fuzzy_dir = SearchOptions::from_cli(&parse(&["--fuzzy", "--dir", "abc"])).unwrap();
        assert_eq!(fuzzy_dir.target, Target::FuzzyDir);

        // --limit 0 with --fuzzy means unlimited; an explicit limit wins.
        let unlimited =
            SearchOptions::from_cli(&parse(&["--fuzzy", "--limit", "0", "abc"])).unwrap();
        assert_eq!(unlimited.limit, 0);
        let limited = SearchOptions::from_cli(&parse(&["--fuzzy", "--limit", "7", "abc"])).unwrap();
        assert_eq!(limited.limit, 7);

        assert_eq!(
            SearchOptions::from_cli(&parse(&["--file", "abc"]))
                .unwrap()
                .target,
            Target::FileName
        );
        assert_eq!(
            SearchOptions::from_cli(&parse(&["--dir", "abc"]))
                .unwrap()
                .target,
            Target::DirName
        );
        assert_eq!(
            SearchOptions::from_cli(&parse(&["--limit", "5", "abc"]))
                .unwrap()
                .limit,
            5
        );
    }

    #[test]
    fn options_filter_config_and_validate() {
        use crate::cli::Cli;
        use clap::Parser;

        let cli = Cli::parse_from([
            "seek",
            "--threads",
            "3",
            "--hidden",
            "--no-ignore",
            "--include-sensitive",
            "--follow",
            "--max-file-size",
            "1K",
            "--ext",
            ".RS",
            "q",
        ])
        .search;
        let opts = SearchOptions::from_cli(&cli).unwrap();
        assert_eq!(opts.effective_threads(), 3);
        let filter = opts.filter_config();
        assert!(
            filter.hidden && filter.no_ignore && filter.include_sensitive && filter.follow_links
        );
        assert_eq!(filter.max_file_size, 1024);
        assert_eq!(filter.ext, vec!["rs"]);
        assert_eq!(filter.threads, 3);

        // --no-color wins over the default color mode; color never is explicit.
        let cli = Cli::parse_from(["seek", "--no-color", "q"]).search;
        assert_eq!(
            SearchOptions::from_cli(&cli).unwrap().color,
            ColorMode::Never
        );
        let cli = Cli::parse_from(["seek", "--color", "always", "q"]).search;
        assert_eq!(
            SearchOptions::from_cli(&cli).unwrap().color,
            ColorMode::Always
        );

        // Programmatic validation catches combinations clap also rejects.
        let mut bad = opts.clone();
        bad.query = String::new();
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.query = "a\nb".to_string();
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::FuzzyFile;
        bad.regex = true;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::FileName;
        bad.context = 1;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.global = true;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::DirName;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn search_mode_parsing_round_trip() {
        assert_eq!(SearchMode::Auto.as_str(), "auto");
        assert_eq!(
            serde_json::to_string(&SearchMode::Indexed).unwrap(),
            "\"indexed\""
        );
        assert_eq!(ExecMode::IndexedScan.as_str(), "indexed+scan");
    }
}
