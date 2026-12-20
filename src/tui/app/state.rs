//! TUI state types, events and application state.

use std::path::PathBuf;

use ratatui::crossterm::event::KeyEvent;

use crate::config::FUZZY_DEFAULT_LIMIT;
use crate::output::{SnippetView, format_snippet};
use crate::search::{
    ColorMode, DirEvent, EventSource, FileEvent, FuzzyEvent, MatchEvent, RunSummary, SearchEvent,
    SearchMode, SearchOptions, Target,
};
use crate::storage::RootId;

use super::helpers::expand_tabs_with_ranges;
use super::input::InputState;

/// Maximum number of result rows kept by the TUI (also caps `opts.limit`).
pub const TUI_RESULT_CAP: usize = 5000;
/// Debounce delay for starting a search after a query edit.
pub const QUERY_DEBOUNCE_MS: u64 = 120;
/// Debounce delay for loading a preview after a selection change.
pub const PREVIEW_DEBOUNCE_MS: u64 = 80;
/// Virtual clock advance per [`AppEvent::Tick`].
pub const TICK_MS: u64 = 30;
/// Rows moved by PgUp/PgDn (and Ctrl+U/Ctrl+D).
pub const PAGE_ROWS: usize = 15;
/// Maximum number of warning messages retained for the warnings overlay.
pub const MAX_WARNINGS: usize = 20;
/// Entries moved by PgUp/PgDn inside the help and warnings overlays.
pub const OVERLAY_PAGE_ENTRIES: usize = 5;
/// Default terminal width assumed before the runtime reports the real size.
pub const DEFAULT_VIEWPORT_WIDTH: u16 = 120;
/// Default terminal height assumed before the runtime reports the real size.
pub const DEFAULT_VIEWPORT_HEIGHT: u16 = 30;
/// Minimum terminal width for the preview pane to be shown.
pub const PREVIEW_MIN_COLS: u16 = 80;

// ── Events, updates, commands ───────────────────────────────────────────────

/// Everything that can wake up the application state machine.
#[allow(clippy::large_enum_variant)] // public contract from architecture §9
#[derive(Debug)]
pub enum AppEvent {
    Key(KeyEvent),
    Paste(String),
    Resize,
    Tick,
    SearchUpdate(Update),
    Preview(PreviewResult),
}

/// A preview result tagged with the `PreviewRequest.seq` it answers; stale
/// results (older than the latest request) are dropped by the state machine.
#[derive(Debug)]
pub struct PreviewResult {
    pub seq: u64,
    pub state: PreviewState,
}

/// Updates produced by the search worker.
#[allow(clippy::large_enum_variant)] // public contract from architecture §9
#[derive(Debug)]
pub enum Update {
    Batch { seq: u64, events: Vec<SearchEvent> },
    Done { seq: u64, summary: RunSummary },
    Failed { seq: u64, message: String },
}

/// Side effects requested by [`App::update`].
#[derive(Debug)]
pub enum Command {
    StartSearch {
        seq: u64,
        opts: SearchOptions,
    },
    CancelSearch,
    LoadPreview {
        seq: u64,
        path: PathBuf,
        line: Option<u64>,
        ranges: Vec<(u32, u32)>,
    },
    OpenEditor {
        abs: PathBuf,
        line: Option<u64>,
        col: Option<u64>,
    },
    SuspendForEditor,
    ResetSearch,
    Quit,
}

/// Active header prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Ext,
}

/// Filter flags and target that can be toggled from the TUI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterState {
    pub target: Target,
    pub regex: bool,
    pub ignore_case: bool,
    pub ext: Vec<String>,
    pub hidden: bool,
    pub no_ignore: bool,
    pub follow: bool,
    pub global: bool,
}

impl FilterState {
    pub fn from_options(opts: &SearchOptions) -> Self {
        Self {
            target: opts.target,
            regex: opts.regex,
            ignore_case: opts.ignore_case,
            ext: opts.ext.clone(),
            hidden: opts.hidden,
            no_ignore: opts.no_ignore,
            follow: opts.follow_links,
            global: opts.global,
        }
    }
}

/// Local search scope (roots/extra paths); global mode ignores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeState {
    pub local_paths: Vec<PathBuf>,
    /// Previous local scopes pushed by scoping into directories (Ctrl+B pops).
    pub history: Vec<Vec<PathBuf>>,
}

impl ScopeState {
    pub fn from_options(opts: &SearchOptions) -> Self {
        Self {
            local_paths: opts.paths.clone(),
            history: Vec::new(),
        }
    }
}

/// Search status shown in the status bar and empty-state panel.
#[allow(clippy::large_enum_variant)] // public contract from architecture §9
#[derive(Clone, Debug, Default)]
pub enum StatusState {
    #[default]
    Idle,
    Searching,
    Done(RunSummary),
    Error(String),
}

/// Result-row kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Content,
    File,
    Dir,
    Fuzzy,
}

/// One rendered result row, derived from a [`SearchEvent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultRow {
    pub kind: RowKind,
    /// Display path as emitted by the engine (raw, escaped at render time).
    pub display: String,
    /// Absolute path on disk.
    pub abs: PathBuf,
    /// Absolute search root.
    pub root: PathBuf,
    pub root_id: Option<RootId>,
    /// 1-based line number (content rows).
    pub line: Option<u64>,
    /// 1-based byte column (content rows).
    pub col: Option<u64>,
    /// Formatted/escaped snippet and match ranges in snippet coordinates.
    pub snippet: Option<SnippetView>,
    /// Raw byte ranges within the original line (content rows; preview highlight).
    pub ranges: Vec<(u32, u32)>,
    /// Matched Unicode-scalar indices into `display` (fuzzy rows).
    pub positions: Vec<u32>,
    /// True for directory rows and fuzzy directory hits.
    pub is_dir: bool,
    pub source: Option<EventSource>,
    pub ext: Option<String>,
    pub size: u64,
    pub score: Option<u32>,
}

impl ResultRow {
    pub fn from_match(ev: MatchEvent) -> Self {
        let (expanded, expanded_ranges) = expand_tabs_with_ranges(&ev.line_bytes, &ev.ranges, 4);
        let snippet = format_snippet(&expanded, &expanded_ranges);
        Self {
            kind: RowKind::Content,
            display: ev.path.display,
            abs: ev.path.abs,
            root: ev.path.root,
            root_id: ev.path.root_id,
            line: Some(ev.line),
            col: Some(ev.col),
            snippet: Some(snippet),
            ranges: ev.ranges,
            positions: Vec::new(),
            is_dir: false,
            source: Some(ev.source),
            ext: None,
            size: 0,
            score: None,
        }
    }

    pub fn from_file(ev: FileEvent) -> Self {
        Self {
            kind: RowKind::File,
            display: ev.path.display,
            abs: ev.path.abs,
            root: ev.path.root,
            root_id: ev.path.root_id,
            line: None,
            col: None,
            snippet: None,
            ranges: Vec::new(),
            positions: Vec::new(),
            is_dir: false,
            source: Some(ev.source),
            ext: ev.ext,
            size: ev.size,
            score: None,
        }
    }

    pub fn from_dir(ev: DirEvent) -> Self {
        Self {
            kind: RowKind::Dir,
            display: ev.path.display,
            abs: ev.path.abs,
            root: ev.path.root,
            root_id: ev.path.root_id,
            line: None,
            col: None,
            snippet: None,
            ranges: Vec::new(),
            positions: Vec::new(),
            is_dir: true,
            source: Some(ev.source),
            ext: None,
            size: 0,
            score: None,
        }
    }

    pub fn from_fuzzy(ev: FuzzyEvent) -> Self {
        Self {
            kind: RowKind::Fuzzy,
            display: ev.path.display,
            abs: ev.path.abs,
            root: ev.path.root,
            root_id: ev.path.root_id,
            line: None,
            col: None,
            snippet: None,
            ranges: Vec::new(),
            positions: ev.positions,
            is_dir: ev.is_dir,
            source: None,
            ext: None,
            size: 0,
            score: Some(ev.score),
        }
    }
}

/// Preview panel state produced by the preview worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewState {
    Empty,
    Loading {
        path: PathBuf,
    },
    File {
        path: PathBuf,
        lines: Vec<String>,
        highlight_line: Option<u64>,
        ranges: Vec<(u32, u32)>,
        truncated: bool,
    },
    Dir {
        path: PathBuf,
        entries: Vec<String>,
    },
    Binary {
        path: PathBuf,
        size: u64,
    },
    Error(String),
}

// ── App ─────────────────────────────────────────────────────────────────────

/// Complete interactive application state.
#[derive(Debug)]
pub struct App {
    pub input: InputState,
    pub results: Vec<ResultRow>,
    pub selected: usize,
    pub scroll: usize,
    pub preview: PreviewState,
    pub preview_enabled: bool,
    pub filters: FilterState,
    pub scope: ScopeState,
    pub status: StatusState,
    pub seq: u64,
    pub show_help: bool,
    pub base: SearchOptions,
    /// Virtual clock (milliseconds) advanced by `Tick`.
    pub clock_ms: u64,
    /// Deadline for the debounced search start.
    pub query_due_ms: Option<u64>,
    /// Deadline for the debounced preview load.
    pub preview_due_ms: Option<u64>,
    /// Monotonic preview request counter.
    pub preview_seq: u64,
    /// Whether unsolicited preview updates belong to the current search.
    pub preview_accepting: bool,
    /// Non-fatal warnings collected from the engine (raw, escaped at render).
    pub warnings: Vec<String>,
    /// Nominal result-list viewport used to adjust `scroll` (default [`PAGE_ROWS`]).
    pub viewport_rows: usize,
    /// Last completed run summary, kept so a transient error does not blank
    /// the strategy/elapsed segments of the status bar.
    pub last_summary: Option<RunSummary>,
    /// Warnings overlay visibility (F2).
    pub show_warnings: bool,
    /// First warning entry shown in the warnings overlay.
    pub warnings_scroll: usize,
    /// First help entry shown in the help overlay.
    pub help_scroll: usize,
    /// Transient status-bar notice (for example a preview width hint).
    pub notice: Option<String>,
    /// Last known terminal width in columns (updated by the runtime).
    pub viewport_width: u16,
    /// Last known terminal height in rows (updated by the runtime).
    pub viewport_height: u16,
}

impl App {
    /// Build the app seeded from the CLI-resolved options.
    pub fn new(base: SearchOptions) -> Self {
        let input = InputState {
            text: base.query.clone(),
            cursor: base.query.len(),
            ..InputState::default()
        };
        let filters = FilterState::from_options(&base);
        let scope = ScopeState::from_options(&base);
        // A non-empty initial query starts searching on the first tick.
        let query_due_ms = if base.query.is_empty() { None } else { Some(0) };
        Self {
            input,
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            preview: PreviewState::Empty,
            preview_enabled: true,
            filters,
            scope,
            status: StatusState::Idle,
            seq: 0,
            show_help: false,
            base,
            clock_ms: 0,
            query_due_ms,
            preview_due_ms: None,
            preview_seq: 0,
            preview_accepting: true,
            warnings: Vec::new(),
            viewport_rows: PAGE_ROWS,
            last_summary: None,
            show_warnings: false,
            warnings_scroll: 0,
            help_scroll: 0,
            notice: None,
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
        }
    }

    /// Record the terminal size (called by the runtime at startup and on resize).
    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.viewport_width = width;
        self.viewport_height = height;
        if !self.preview_visible() {
            self.preview_due_ms = None;
        } else if !self.results.is_empty()
            && matches!(self.preview, PreviewState::Empty)
            && self.preview_due_ms.is_none()
        {
            self.schedule_preview();
        }
    }

    /// Whether the preview pane is both enabled and visible at the current width.
    pub fn preview_visible(&self) -> bool {
        self.preview_enabled && self.viewport_width >= PREVIEW_MIN_COLS
    }

    /// Search options for the current query and filter state.
    pub fn build_options(&self) -> SearchOptions {
        let mut opts = self.base.clone();
        opts.query = self.input.text.clone();
        opts.target = self.filters.target;
        opts.regex = self.filters.regex;
        opts.ignore_case = self.filters.ignore_case;
        opts.ext = if self.filters.target == Target::DirName {
            Vec::new()
        } else {
            self.filters.ext.clone()
        };
        opts.hidden = self.filters.hidden;
        opts.no_ignore = self.filters.no_ignore;
        opts.follow_links = self.filters.follow;
        opts.global = self.filters.global;
        opts.paths = if self.filters.global {
            Vec::new()
        } else if self.scope.local_paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            self.scope.local_paths.clone()
        };
        opts.context = if self.filters.target == Target::Content {
            self.base.context
        } else {
            0
        };
        opts.mode = SearchMode::Auto;
        opts.json = false;
        opts.stats = false;
        opts.color = ColorMode::Never;
        // Cycling into fuzzy mid-session uses the same default limit as
        // `--fuzzy` on the CLI (100); an explicit `--limit` wins, capped by the
        // TUI result cap.
        let default_limit = if self.filters.target.is_fuzzy() {
            FUZZY_DEFAULT_LIMIT
        } else {
            TUI_RESULT_CAP
        };
        opts.limit = if self.base.limit == 0 {
            default_limit.min(TUI_RESULT_CAP)
        } else {
            self.base.limit.min(TUI_RESULT_CAP)
        };
        opts.threads = opts.effective_threads();
        opts
    }

    /// Record a non-fatal/status error (for example an editor launch failure).
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.status = StatusState::Error(message.into());
    }

    /// Immediately schedule a preview reload for the current selection.
    pub fn reload_preview(&mut self) -> Vec<Command> {
        self.preview_due_ms = None;
        self.make_preview_command().into_iter().collect()
    }
}
