//! Query compilation, search options, the event model, the execution planner
//! and the search engine (architecture §2, §3, §6.2–§6.5, §7).
//!
//! Strategies:
//! - [`Strategy::Scan`] — direct filesystem scan via [`scanner::scan_parallel`]
//!   (or a path-only walk for fuzzy targets).
//! - [`Strategy::Index`] with `reconcile == false` — strict snapshot
//!   (`--mode indexed`, or fuzzy using the path table): trigram/name candidates
//!   are verified against live bytes; results are reported as `snapshot`.
//! - [`Strategy::Index`] with `reconcile == true` — `--mode auto`:
//!   `indexed+scan`. Reconcile metadata first, verify unchanged candidates,
//!   then live-scan added/changed files. Never reports duplicates and never
//!   misses unchanged results.

pub mod fuzzy;
pub mod literal;
pub mod regex;
pub mod trigram;

use std::collections::HashSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use rayon::prelude::*;

use self::fuzzy::{FuzzyCandidate, FuzzyQuery, fuzzy_rank_with_pool};
use self::literal::LiteralMatcher;
use self::regex::RegexMatcher;
use crate::cli::{ColorArg, ModeArg, SearchArgs};
use crate::config::{AppPaths, FUZZY_DEFAULT_LIMIT, MAX_AUTO_THREADS, MAX_THREADS};
use crate::daemon;
use crate::error::{Result, SeekError};
use crate::indexer::Scope;
use crate::indexer::reconcile::{self, ReconcileDiff, excluded_doc_ids, removed_dir_ids};
use crate::policy::{FilterConfig, IndexPolicy, PathFilter, is_sensitive_file_name};
use crate::scanner::{
    self, FileItem, LimitState, ScanContext, SkipReason, SkipReasonOrIo, scan_parallel,
    search_content,
};
use crate::storage::generation::{Generation, OpenOutcome};
use crate::storage::registry::{EnrolledRoot, Registry};
use crate::storage::trigrams::Candidates;
use crate::storage::{RootId, path_to_rel_bytes, rel_bytes_to_path};

// ── Options ─────────────────────────────────────────────────────────────────

/// `--mode` value: requested execution strategy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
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

    /// Effective worker count: `--threads N` clamped to 1..=256, or the auto
    /// default clamped to 1..=32.
    pub fn effective_threads(&self) -> usize {
        if self.threads > 0 {
            self.threads.clamp(1, MAX_THREADS)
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

    /// True when the query can be answered by the persistent index (§2.7).
    ///
    /// Content queries must be case-sensitive literals of at least 3 bytes;
    /// name queries are always eligible; fuzzy path queries use the path table.
    fn index_query_eligible(&self) -> bool {
        match self.target {
            Target::Content => !self.regex && !self.ignore_case && self.query.len() >= 3,
            Target::FileName | Target::DirName => true,
            Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => true,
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
pub enum Query {
    Content {
        raw: String,
        ignore_case: bool,
        regex: bool,
        matcher: ContentMatcher,
    },
    Fuzzy(FuzzyQuery),
}

impl Query {
    /// Compile a literal content query.
    pub fn literal(needle: &str, ignore_case: bool) -> Result<Self> {
        let matcher = LiteralMatcher::new(needle, ignore_case)?;
        Ok(Self::Content {
            raw: needle.to_string(),
            ignore_case,
            regex: false,
            matcher: ContentMatcher::Literal(matcher),
        })
    }

    /// Compile a regex content query.
    pub fn regex(pattern: &str, ignore_case: bool) -> Result<Self> {
        let matcher = RegexMatcher::new(pattern, ignore_case)?;
        Ok(Self::Content {
            raw: pattern.to_string(),
            ignore_case,
            regex: true,
            matcher: ContentMatcher::Regex(matcher),
        })
    }

    /// Compile a fuzzy path query.
    pub fn fuzzy(needle: &str) -> Result<Self> {
        Ok(Self::Fuzzy(FuzzyQuery::new(needle)?))
    }

    pub fn raw(&self) -> &str {
        match self {
            Self::Content { raw, .. } => raw,
            Self::Fuzzy(query) => query.raw(),
        }
    }

    /// The literal bytes usable for trigram index lookup: `Some` iff the query
    /// is a case-sensitive literal of at least 3 bytes.
    pub fn indexed_literal(&self) -> Option<&[u8]> {
        match self {
            Self::Content {
                raw,
                ignore_case,
                regex,
                ..
            } if !*ignore_case && !*regex && raw.len() >= 3 => Some(raw.as_bytes()),
            _ => None,
        }
    }

    pub fn content_matcher(&self) -> &ContentMatcher {
        match self {
            Self::Content { matcher, .. } => matcher,
            Self::Fuzzy(_) => panic!("fuzzy query has no content matcher"),
        }
    }

    pub fn fuzzy_query(&self) -> Option<&FuzzyQuery> {
        match self {
            Self::Fuzzy(query) => Some(query),
            Self::Content { .. } => None,
        }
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

// ── Planner (architecture §2.7, §6.3, §6.4) ────────────────────────────────

/// Per-root execution strategy chosen by the planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Strategy {
    Scan,
    /// Strict snapshot (`reconcile == false`) or `indexed+scan`
    /// (`reconcile == true`).
    Index {
        generation: u64,
        reconcile: bool,
    },
}

/// A resolved search root plus its planned strategy and (when indexed) the
/// already-opened generation.
pub(crate) struct PlannedRoot {
    pub root: SearchRoot,
    pub scope: Scope,
    pub strategy: Strategy,
    pub generation: Option<Generation>,
}

impl PlannedRoot {
    fn scan(root: SearchRoot, scope: Scope) -> Self {
        Self {
            root,
            scope,
            strategy: Strategy::Scan,
            generation: None,
        }
    }
}

struct PlanResult {
    roots: Vec<PlannedRoot>,
    warnings: Vec<String>,
}

/// Resolve search roots and their execution strategies (architecture §6.3).
#[allow(dead_code)]
pub(crate) fn plan(opts: &SearchOptions, paths: &AppPaths) -> Result<Vec<(SearchRoot, Strategy)>> {
    let planned = plan_detailed(opts, paths)?;
    Ok(planned
        .roots
        .into_iter()
        .map(|entry| (entry.root, entry.strategy))
        .collect())
}

fn plan_detailed(opts: &SearchOptions, paths: &AppPaths) -> Result<PlanResult> {
    let registry = Registry::load(paths)?;
    let mut warnings: Vec<String> = Vec::new();
    let mut search_roots: Vec<(SearchRoot, Scope)> = Vec::new();

    if opts.global {
        let enrolled = registry.sorted_by_path();
        let prefixes = compute_root_prefixes(&enrolled);
        for (entry, prefix) in enrolled.iter().zip(prefixes) {
            let Some(id) = entry.root_id() else {
                continue;
            };
            let abs = entry.path_buf();
            search_roots.push((
                SearchRoot {
                    abs_path: abs.clone(),
                    display_prefix: prefix,
                    root_id: Some(id),
                    enrolled_root: Some(abs),
                },
                Scope::all(),
            ));
        }
    } else {
        let default_path = [PathBuf::from(".")];
        let args: &[PathBuf] = if opts.paths.is_empty() {
            &default_path
        } else {
            &opts.paths
        };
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
            let file_only = fs::metadata(&canonical)
                .map(|m| m.is_file())
                .unwrap_or(false);
            let (root_id, enrolled_root, scope) = match registry.enrolled_ancestor(&canonical) {
                Some(enrolled) => match enrolled.root_id() {
                    Some(id) => {
                        let enrolled_path = enrolled.path_buf();
                        let scope =
                            crate::indexer::scope_for_path(&enrolled_path, &canonical, file_only);
                        (Some(id), Some(enrolled_path), scope)
                    }
                    None => (None, None, Scope::all()),
                },
                None => (None, None, Scope::all()),
            };
            search_roots.push((
                SearchRoot {
                    abs_path: canonical,
                    display_prefix: scanner::clean_display_prefix(arg),
                    root_id,
                    enrolled_root,
                },
                scope,
            ));
        }
    }

    let query_eligible = opts.index_query_eligible();
    let mut planned: Vec<PlannedRoot> = Vec::with_capacity(search_roots.len());
    let mut strict_errors: Vec<String> = Vec::new();

    for (root, scope) in search_roots {
        match opts.mode {
            SearchMode::Scan => planned.push(PlannedRoot::scan(root, scope)),
            SearchMode::Indexed => {
                match plan_strict_root(opts, paths, root, scope, query_eligible) {
                    Ok(entry) => planned.push(entry),
                    Err(err) => {
                        if opts.global {
                            strict_errors.push(err.to_string());
                        } else {
                            return Err(err);
                        }
                    }
                }
            }
            SearchMode::Auto => {
                let entry =
                    plan_auto_root(opts, paths, root, scope, query_eligible, &mut warnings)?;
                planned.push(entry);
            }
        }
    }

    if !strict_errors.is_empty() {
        return Err(SeekError::Other(strict_errors.join("; ")));
    }
    Ok(PlanResult {
        roots: planned,
        warnings,
    })
}

fn open_outcome_for(paths: &AppPaths, root_id: RootId) -> Result<OpenOutcome> {
    Generation::open_current(&paths.root_dir(&root_id), root_id)
}

fn plan_strict_root(
    opts: &SearchOptions,
    paths: &AppPaths,
    root: SearchRoot,
    scope: Scope,
    query_eligible: bool,
) -> Result<PlannedRoot> {
    let Some(id) = root.root_id else {
        return Err(SeekError::NotEnrolled {
            path: root.abs_path.clone(),
        });
    };
    if !query_eligible {
        return Err(SeekError::QueryNotEligible);
    }
    match open_outcome_for(paths, id)? {
        OpenOutcome::Valid(generation) => {
            if let Some((detail, flag)) = policy_incompatibility(&generation.meta.policy, opts) {
                return Err(SeekError::PolicyIncompatible {
                    root: root.abs_path.clone(),
                    detail,
                    flag,
                });
            }
            let gen_number = generation.generation;
            Ok(PlannedRoot {
                root,
                scope,
                strategy: Strategy::Index {
                    generation: gen_number,
                    reconcile: false,
                },
                generation: Some(generation),
            })
        }
        OpenOutcome::Missing => Err(SeekError::IndexUnavailable {
            root: root.abs_path.clone(),
            state: "missing a published generation".to_string(),
        }),
        OpenOutcome::Corrupt(detail) => Err(SeekError::IndexUnavailable {
            root: root.abs_path.clone(),
            state: format!("corrupt ({detail})"),
        }),
        OpenOutcome::Incompatible { found, expected } => Err(SeekError::IncompatibleIndex {
            root: root.abs_path.clone(),
            found,
            expected,
        }),
    }
}

fn plan_auto_root(
    opts: &SearchOptions,
    paths: &AppPaths,
    root: SearchRoot,
    scope: Scope,
    query_eligible: bool,
    warnings: &mut Vec<String>,
) -> Result<PlannedRoot> {
    let Some(id) = root.root_id else {
        return Ok(PlannedRoot::scan(root, scope));
    };
    if !query_eligible {
        return Ok(PlannedRoot::scan(root, scope));
    }
    match open_outcome_for(paths, id)? {
        OpenOutcome::Valid(generation) => {
            let gen_number = generation.generation;
            let fuzzy = opts.target.is_fuzzy();
            Ok(PlannedRoot {
                root,
                scope,
                strategy: Strategy::Index {
                    generation: gen_number,
                    // Fuzzy auto uses the path table without reconcile (§7).
                    reconcile: !fuzzy,
                },
                generation: Some(generation),
            })
        }
        OpenOutcome::Missing => Ok(PlannedRoot::scan(root, scope)),
        OpenOutcome::Corrupt(detail) => {
            warnings.push(format!(
                "index for {} is corrupt ({detail}); falling back to direct scan",
                root.abs_path.display()
            ));
            Ok(PlannedRoot::scan(root, scope))
        }
        OpenOutcome::Incompatible { found, expected } => {
            warnings.push(format!(
                "index for {} has incompatible schema version {} (expected {}); falling back to direct scan",
                root.abs_path.display(),
                found,
                expected
            ));
            Ok(PlannedRoot::scan(root, scope))
        }
    }
}

/// Strict-indexed subset rule (architecture §6.4).
///
/// Returns `(detail, rebuild flag)` when the query's policy is looser than the
/// index policy (the strict snapshot could miss allowed files).
fn policy_incompatibility(policy: &IndexPolicy, opts: &SearchOptions) -> Option<(String, String)> {
    if opts.hidden && !policy.hidden {
        return Some(("without hidden files".to_string(), "--hidden".to_string()));
    }
    if opts.no_ignore && !policy.no_ignore {
        return Some((
            "with ignore rules enabled".to_string(),
            "--no-ignore".to_string(),
        ));
    }
    if opts.include_sensitive && !policy.include_sensitive {
        return Some((
            "without sensitive paths".to_string(),
            "--include-sensitive".to_string(),
        ));
    }
    if opts.follow_links && !policy.follow_links {
        return Some((
            "without following symlinks".to_string(),
            "--follow".to_string(),
        ));
    }
    if opts.max_file_size == 0 && policy.max_file_size != 0 {
        return Some((
            format!(
                "with a maximum file size of {}",
                crate::config::human_bytes(policy.max_file_size)
            ),
            "--max-file-size 0".to_string(),
        ));
    }
    if opts.max_file_size > 0
        && policy.max_file_size > 0
        && opts.max_file_size > policy.max_file_size
    {
        return Some((
            format!(
                "with a smaller maximum file size ({})",
                crate::config::human_bytes(policy.max_file_size)
            ),
            format!("--max-file-size {}", opts.max_file_size),
        ));
    }
    None
}

/// Display prefixes for `--global`: unique basename, else shortest unique
/// trailing component sequence, else the full path.
fn compute_root_prefixes(roots: &[&EnrolledRoot]) -> Vec<String> {
    let components: Vec<Vec<String>> = roots
        .iter()
        .map(|root| {
            Path::new(&root.path)
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut out = Vec::with_capacity(roots.len());
    for (index, comps) in components.iter().enumerate() {
        if comps.is_empty() {
            out.push(roots[index].path.clone());
            continue;
        }
        let mut chosen: Option<String> = None;
        for k in 1..=comps.len() {
            let candidate = comps[comps.len() - k..].join("/");
            let unique = components.iter().enumerate().all(|(other_index, other)| {
                if other_index == index {
                    return true;
                }
                let other_candidate = if other.len() >= k {
                    other[other.len() - k..].join("/")
                } else {
                    other.join("/")
                };
                other_candidate != candidate
            });
            if unique {
                chosen = Some(candidate);
                break;
            }
        }
        out.push(chosen.unwrap_or_else(|| roots[index].path.clone()));
    }
    out
}

// ── Engine ──────────────────────────────────────────────────────────────────

/// A resolved search root (directory or single file).
#[derive(Clone, Debug)]
pub struct SearchRoot {
    /// Canonical absolute path of the root.
    pub abs_path: PathBuf,
    /// Display prefix derived from the `PATH` argument (or the unique global
    /// root prefix for `--global`).
    pub display_prefix: String,
    /// Enrolled root id when inside an indexed root.
    pub root_id: Option<RootId>,
    /// Canonical path of the enclosing enrolled root, if any.
    pub enrolled_root: Option<PathBuf>,
}

/// Per-root execution result returned by the execution helpers.
struct RootExec {
    stats: Stats,
    results: u64,
    stopped: bool,
    strategy: ExecMode,
    generation: Option<u64>,
    generation_age_ms: Option<u64>,
    reconcile: Option<ReconcileCounts>,
    snapshot_info: Option<SnapshotInfo>,
}

impl RootExec {
    fn empty_scan() -> Self {
        Self {
            stats: Stats::default(),
            results: 0,
            stopped: false,
            strategy: ExecMode::Scan,
            generation: None,
            generation_age_ms: None,
            reconcile: None,
            snapshot_info: None,
        }
    }
}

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

// ── Shared helpers ──────────────────────────────────────────────────────────

fn root_is_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

fn emit_warning(
    sink: &mut dyn EventSink,
    limit: &LimitState,
    extra_warnings: &mut u64,
    message: String,
) -> bool {
    *extra_warnings += 1;
    let event = SearchEvent::Warning(WarningEvent {
        message,
        path: None,
    });
    if sink.on_event(event).is_break() {
        limit.stop();
        return false;
    }
    true
}

/// Emit one result event with `--limit` reservation. Returns `false` when the
/// caller must stop (a result was suppressed by the limit, cancellation, or
/// sink break). When the last allowed result is emitted the call returns
/// `true`; a later result attempt marks `limit_reached`.
fn emit_result_event(sink: &mut dyn EventSink, limit: &LimitState, event: SearchEvent) -> bool {
    if limit.is_cancelled() {
        return false;
    }
    if !limit.try_reserve() {
        return false;
    }
    if sink.on_event(event).is_break() {
        limit.stop();
        return false;
    }
    !limit.is_cancelled()
}

fn basename_bytes(rel: &[u8]) -> &[u8] {
    match rel.iter().rposition(|&byte| byte == b'/') {
        Some(index) => &rel[index + 1..],
        None => rel,
    }
}

fn basename_str(rel: &[u8]) -> String {
    String::from_utf8_lossy(basename_bytes(rel)).into_owned()
}

fn ext_allowed(rel: &[u8], ext: &[String]) -> bool {
    if ext.is_empty() {
        return true;
    }
    let path = rel_bytes_to_path(rel);
    scanner::file_ext(&path).is_some_and(|found| ext.iter().any(|allowed| allowed == &found))
}

fn size_allowed(size: u64, max_file_size: u64) -> bool {
    max_file_size == 0 || size <= max_file_size
}

/// Live metadata for a regular file, honouring the symlink policy. `None` when
/// the path is missing, not a regular file, or a symlink that is not followed.
fn live_file_metadata(path: &Path, follow_links: bool) -> Option<fs::Metadata> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    if link_meta.file_type().is_symlink() {
        if !follow_links {
            return None;
        }
        let target = fs::metadata(path).ok()?;
        target.is_file().then_some(target)
    } else {
        link_meta.is_file().then_some(link_meta)
    }
}

/// True when `path` currently resolves to a directory under the symlink policy.
fn live_dir_exists(path: &Path, follow_links: bool) -> bool {
    let Ok(link_meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if link_meta.file_type().is_symlink() {
        if !follow_links {
            return false;
        }
        fs::metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
    } else {
        link_meta.is_dir()
    }
}

/// True when every ancestor directory of `rel` (all components before the
/// final one) under `root` is a real directory and not a symbolic link.
///
/// The final component's own link status is checked separately by callers
/// (e.g. [`live_file_metadata`]). Used when `--follow` is off so candidates
/// from a `--follow`-built index cannot reach files through a symlinked
/// ancestor directory. A missing or non-directory ancestor is also rejected.
fn ancestors_are_real_dirs(root: &Path, rel: &[u8]) -> bool {
    let components: Vec<&[u8]> = rel.split(|&b| b == b'/').collect();
    if components.len() <= 1 {
        return true;
    }
    let mut current = root.to_path_buf();
    for component in &components[..components.len() - 1] {
        if component.is_empty() || *component == b"." || *component == b".." {
            return false;
        }
        current.push(rel_bytes_to_path(component));
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            _ => return false,
        }
    }
    true
}

/// Build the display path / absolute path for an enrolled-root-relative path.
fn indexed_display(
    root: &SearchRoot,
    scope: &Scope,
    enrolled_root: &Path,
    rel: &[u8],
) -> DisplayPath {
    let rel_from_search = scope.strip_for_display(rel);
    let rel_string = String::from_utf8_lossy(rel_from_search);
    DisplayPath {
        display: scanner::join_display(&root.display_prefix, &rel_string),
        abs: enrolled_root.join(rel_bytes_to_path(rel)),
        root: root.abs_path.clone(),
        root_id: root.root_id,
    }
}

/// Absolute directory that acts as the filtering root for an explicit PATH
/// inside an enrolled root: the enrolled root itself for a full-root scope,
/// the scoped directory, or the parent directory of a single-file scope.
fn scope_root_abs(scope: &Scope, enrolled_root: &Path) -> PathBuf {
    let root_rel = scope.root_rel();
    if root_rel.is_empty() {
        enrolled_root.to_path_buf()
    } else {
        enrolled_root.join(rel_bytes_to_path(root_rel))
    }
}

/// True when every ancestor of `rel` below the scope root is a real directory
/// (not a symlink). Components above the scope root are not part of the walk
/// when the user passes an explicit PATH, so they are not checked. For a
/// single-file scope there are no intermediate components; the file itself is
/// checked separately.
fn scope_ancestors_are_real_dirs(scope: &Scope, enrolled_root: &Path, rel: &[u8]) -> bool {
    if scope.file_only {
        return true;
    }
    let root = scope_root_abs(scope, enrolled_root);
    ancestors_are_real_dirs(&root, scope.path_from_root(rel))
}

/// True when `rel` is not a symlink and has no symlinked ancestors below the
/// scope root (used for fuzzy candidates from a `--follow`-built table).
fn entry_not_symlinked_in_scope(scope: &Scope, enrolled_root: &Path, rel: &[u8]) -> bool {
    if !scope_ancestors_are_real_dirs(scope, enrolled_root, rel) {
        return false;
    }
    let abs = enrolled_root.join(rel_bytes_to_path(rel));
    !matches!(fs::symlink_metadata(&abs), Ok(meta) if meta.file_type().is_symlink())
}

/// Candidate re-filter rooted at the scope root (explicit PATH), matching the
/// direct-scan semantics: directory roots bypass classification of the root
/// itself (hidden/ignored/default-skip ancestors above the scope root do not
/// reject candidates), while a single-file root is still classified like a
/// depth-0 walk entry (sensitive basename etc.).
struct ScopeFilter {
    scope_rel_root: Vec<u8>,
    file_only: bool,
    include_sensitive: bool,
    filter: Option<PathFilter>,
}

impl ScopeFilter {
    fn new(scope: &Scope, enrolled_root: &Path, cfg: &FilterConfig) -> Result<Self> {
        let scope_root = scope_root_abs(scope, enrolled_root);
        let filter = if scope.file_only {
            None
        } else {
            Some(PathFilter::new(&scope_root, cfg)?)
        };
        Ok(Self {
            scope_rel_root: scope.root_rel().to_vec(),
            file_only: scope.file_only,
            include_sensitive: cfg.include_sensitive,
            filter,
        })
    }

    /// True when `rel` (enrolled-root-relative) passes the query's filter.
    fn allows(&mut self, rel: &[u8], is_dir: bool) -> bool {
        if self.file_only {
            // Depth-0 classification for an explicit single-file root: only the
            // basename is checked (ignore/hidden/default-dir rules never apply
            // to a root entry, and ancestor components are not walked).
            return self.include_sensitive || is_dir || !is_sensitive_file_name(&basename_str(rel));
        }
        let relative = if self.scope_rel_root.is_empty() {
            rel
        } else if rel.len() > self.scope_rel_root.len()
            && rel.starts_with(&self.scope_rel_root)
            && rel[self.scope_rel_root.len()] == b'/'
        {
            &rel[self.scope_rel_root.len() + 1..]
        } else {
            rel
        };
        self.filter
            .as_mut()
            .expect("directory scopes build a PathFilter")
            .allows(&rel_bytes_to_path(relative), is_dir)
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
fn run_file_targets(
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

fn reconcile_for_query(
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

#[allow(clippy::too_many_arguments)]
fn execute_indexed_content(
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

// ── Indexed name execution (`--file` / `--dir`) ─────────────────────────────

fn name_matches_rel(name_matcher: &NameMatcher, rel: &[u8]) -> bool {
    name_matcher.is_match(&basename_str(rel))
}

#[allow(clippy::too_many_arguments)]
fn execute_indexed_names(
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

// ── Fuzzy candidate collection ──────────────────────────────────────────────

fn make_fuzzy_candidate(
    target: Target,
    root: &SearchRoot,
    abs: PathBuf,
    display_rel: &[u8],
    basename_rel: &[u8],
    is_dir: bool,
) -> FuzzyCandidate {
    let display =
        scanner::join_display(&root.display_prefix, &String::from_utf8_lossy(display_rel));
    let (haystack, position_offset) = match target {
        Target::FuzzyPath => (display.clone(), 0u32),
        _ => {
            let raw_base = basename_bytes(basename_rel);
            let base = if raw_base.is_empty() {
                display.rsplit('/').next().unwrap_or("").to_string()
            } else {
                String::from_utf8_lossy(raw_base).into_owned()
            };
            let start = display.rfind('/').map_or(0, |index| index + 1);
            let offset = display[..start].chars().count() as u32;
            (base, offset)
        }
    };
    FuzzyCandidate {
        haystack,
        display,
        abs,
        root: root.abs_path.clone(),
        root_id: root.root_id,
        is_dir,
        position_offset,
    }
}

fn fuzzy_candidates_from_table(
    opts: &SearchOptions,
    root: &SearchRoot,
    scope: &Scope,
    generation: &Generation,
) -> Result<Vec<FuzzyCandidate>> {
    let enrolled_root = root.enrolled_root.as_deref().ok_or_else(|| {
        SeekError::Other("internal error: indexed root without enrolled path".to_string())
    })?;
    let scope_bytes = &scope.rel_path;
    let mut filter = ScopeFilter::new(scope, enrolled_root, &opts.filter_config())?;
    let mut out: Vec<FuzzyCandidate> = Vec::new();
    let want_files = matches!(opts.target, Target::FuzzyPath | Target::FuzzyFile);
    let want_dirs = matches!(opts.target, Target::FuzzyPath | Target::FuzzyDir);

    // A `--follow`-built index can contain paths through symlinked ancestor
    // directories (or symlink entries themselves). Without `--follow` the live
    // walk would skip them, so filter the path table the same way.
    let filter_symlinks = generation.meta.policy.follow_links && !opts.follow_links;
    if want_files {
        for doc in generation.files.doc_range_for_scope_bytes(scope_bytes) {
            let rel = generation.files.try_doc_path(doc)?;
            if !scope.contains_path(rel) {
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
            if filter_symlinks && !entry_not_symlinked_in_scope(scope, enrolled_root, rel) {
                continue;
            }
            let display_rel = scope.strip_for_display(rel);
            let abs = enrolled_root.join(rel_bytes_to_path(rel));
            out.push(make_fuzzy_candidate(
                opts.target,
                root,
                abs,
                display_rel,
                rel,
                false,
            ));
        }
    }
    if want_dirs {
        for dir in generation.files.dir_range_for_scope_bytes(scope_bytes) {
            let rel = generation.files.try_dir_path(dir)?;
            if !scope.contains_dir(rel) {
                continue;
            }
            if !filter.allows(rel, true) {
                continue;
            }
            if filter_symlinks && !entry_not_symlinked_in_scope(scope, enrolled_root, rel) {
                continue;
            }
            let display_rel = scope.strip_for_display(rel);
            let abs = enrolled_root.join(rel_bytes_to_path(rel));
            out.push(make_fuzzy_candidate(
                opts.target,
                root,
                abs,
                display_rel,
                rel,
                true,
            ));
        }
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn fuzzy_candidates_from_walk(
    opts: &SearchOptions,
    root: &SearchRoot,
) -> Result<(Vec<FuzzyCandidate>, Stats, Vec<String>)> {
    let walk_started = Instant::now();
    let cfg = opts.filter_config();
    let (builder, counters) = scanner::walk_builder_counted(&root.abs_path, &cfg);
    let want_files = matches!(opts.target, Target::FuzzyPath | Target::FuzzyFile);
    let want_dirs = matches!(opts.target, Target::FuzzyPath | Target::FuzzyDir);
    let mut stats = Stats::default();
    let mut candidates: Vec<FuzzyCandidate> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut skipped = counters.skipped();
    let mut pruned = counters.pruned();
    let mut manual_pruned = crate::search::PruneCounts::default();

    for result in builder.build() {
        let entry = match result {
            Ok(entry) => entry,
            Err(err) => {
                warnings.push(err.to_string());
                continue;
            }
        };
        let depth = entry.depth();
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth == 0 {
                continue;
            }
            stats.dirs_visited += 1;
            if want_dirs && let Ok(rel_path) = entry.path().strip_prefix(&root.abs_path) {
                let rel = path_to_rel_bytes(rel_path);
                if !rel.is_empty() {
                    candidates.push(make_fuzzy_candidate(
                        opts.target,
                        root,
                        entry.path().to_path_buf(),
                        &rel,
                        &rel,
                        true,
                    ));
                }
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if depth == 0
            && let Some(reason) = scanner::classify_entry(&entry, &cfg)
        {
            record_manual_skip(&mut skipped, &mut manual_pruned, reason);
            continue;
        }
        stats.files_visited += 1;
        if want_files {
            let rel = entry
                .path()
                .strip_prefix(&root.abs_path)
                .map(path_to_rel_bytes)
                .unwrap_or_default();
            candidates.push(make_fuzzy_candidate(
                opts.target,
                root,
                entry.path().to_path_buf(),
                &rel,
                &rel,
                false,
            ));
        }
    }
    skipped.ext += 0;
    pruned.sensitive += manual_pruned.sensitive;
    pruned.default_dir += manual_pruned.default_dir;
    pruned.symlink += manual_pruned.symlink;
    stats.skipped = skipped;
    stats.pruned = pruned;
    stats.elapsed_walk = walk_started.elapsed();
    Ok((candidates, stats, warnings))
}

fn record_manual_skip(
    skipped: &mut SkipCounts,
    pruned: &mut crate::search::PruneCounts,
    reason: SkipReason,
) {
    match reason {
        SkipReason::Sensitive => pruned.sensitive += 1,
        SkipReason::DefaultDir => pruned.default_dir += 1,
        SkipReason::Symlink => pruned.symlink += 1,
        SkipReason::Ext => skipped.ext += 1,
        SkipReason::TooLarge => skipped.too_large += 1,
        SkipReason::Binary => skipped.binary += 1,
        SkipReason::Unreadable => skipped.unreadable += 1,
        SkipReason::NonRegular => {}
    }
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
        let fuzzy = Query::fuzzy("abc").unwrap();
        assert_eq!(fuzzy.indexed_literal(), None);
        assert!(fuzzy.fuzzy_query().is_some());
        assert!(Query::fuzzy("").is_err());
        assert!(Query::fuzzy("a\nb").is_err());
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

    #[test]
    fn policy_subset_checks() {
        let policy = IndexPolicy::default();
        let mut opts = SearchOptions {
            query: "needle".to_string(),
            target: Target::Content,
            regex: false,
            ignore_case: false,
            paths: vec![PathBuf::from(".")],
            global: false,
            ext: Vec::new(),
            hidden: false,
            no_ignore: false,
            include_sensitive: false,
            follow_links: false,
            max_file_size: 4 * 1024 * 1024,
            threads: 1,
            limit: 0,
            context: 0,
            mode: SearchMode::Indexed,
            json: false,
            color: ColorMode::Never,
            stats: false,
        };
        assert!(policy_incompatibility(&policy, &opts).is_none());
        // Stricter query policy is fine.
        opts.max_file_size = 1024;
        assert!(policy_incompatibility(&policy, &opts).is_none());
        opts.ext = vec!["rs".to_string()];
        assert!(policy_incompatibility(&policy, &opts).is_none());
        // Looser query policy is rejected with the flag to rebuild with.
        opts.hidden = true;
        let (detail, flag) = policy_incompatibility(&policy, &opts).unwrap();
        assert!(detail.contains("hidden"));
        assert_eq!(flag, "--hidden");
        opts.hidden = false;
        opts.no_ignore = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--no-ignore"
        );
        opts.no_ignore = false;
        opts.include_sensitive = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--include-sensitive"
        );
        opts.include_sensitive = false;
        opts.follow_links = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--follow"
        );
        opts.follow_links = false;
        opts.max_file_size = 0;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--max-file-size 0"
        );
        opts.max_file_size = 8 * 1024 * 1024;
        assert!(
            policy_incompatibility(&policy, &opts)
                .unwrap()
                .1
                .contains("--max-file-size")
        );
    }

    #[test]
    fn root_prefixes_basename_then_trailing_components() {
        let make = |path: &str, name: &str| EnrolledRoot {
            id: "0123456789abcdef".to_string(),
            path: path.to_string(),
            name: name.to_string(),
            added_at_unix_ms: 0,
        };
        let roots = [
            make("/x/alpha/app", "app"),
            make("/y/beta/app", "app"),
            make("/x/alpha/other", "other"),
        ];
        let refs: Vec<&EnrolledRoot> = roots.iter().collect();
        let prefixes = compute_root_prefixes(&refs);
        assert_eq!(prefixes, vec!["alpha/app", "beta/app", "other"]);

        let unique = [make("/x/app", "app"), make("/y/lib", "lib")];
        let refs: Vec<&EnrolledRoot> = unique.iter().collect();
        assert_eq!(compute_root_prefixes(&refs), vec!["app", "lib"]);
    }
}
