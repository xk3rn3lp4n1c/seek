//! Search event model and search root descriptor.

use std::ops::ControlFlow;
use std::path::PathBuf;

use crate::storage::RootId;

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
