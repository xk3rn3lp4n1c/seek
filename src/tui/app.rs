//! Pure TUI state machine (architecture §9).
//!
//! [`App::update`] maps an [`AppEvent`] to zero or more [`Command`]s and has no
//! terminal, thread or hidden-timer side effects. Debounced work (search start
//! after 120 ms, preview load after 80 ms) is driven by [`AppEvent::Tick`]
//! advancing a virtual clock, so tests can script time deterministically.

use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::config::FUZZY_DEFAULT_LIMIT;
use crate::output::{SnippetView, format_snippet};
use crate::search::{
    ColorMode, DirEvent, EventSource, FileEvent, FuzzyEvent, MatchEvent, RunSummary, SearchEvent,
    SearchMode, SearchOptions, Target,
};
use crate::storage::RootId;

use super::ui::HELP_ENTRY_COUNT;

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

// ── State types ─────────────────────────────────────────────────────────────

/// Active header prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Ext,
}

/// Query input line (or the active prompt input).
#[derive(Clone, Debug, Default)]
pub struct InputState {
    /// Query text.
    pub text: String,
    /// Cursor byte offset into `text` (always on a char boundary).
    pub cursor: usize,
    /// Active prompt, if any.
    pub prompt: Option<PromptKind>,
    /// Prompt input text (used while `prompt` is `Some`).
    pub prompt_text: String,
    /// Cursor byte offset into `prompt_text`.
    pub prompt_cursor: usize,
}

impl InputState {
    fn active_mut(&mut self) -> (&mut String, &mut usize) {
        if self.prompt.is_some() {
            (&mut self.prompt_text, &mut self.prompt_cursor)
        } else {
            (&mut self.text, &mut self.cursor)
        }
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        let (text, cursor) = self.active_mut();
        text.insert(*cursor, ch);
        *cursor += ch.len_utf8();
        true
    }

    /// Insert pasted text: newlines (including CRLF) become a single space and
    /// other control characters are dropped.
    pub fn insert_str(&mut self, input: &str) -> bool {
        let mut filtered = String::with_capacity(input.len());
        let mut pending_space = false;
        for ch in input.chars() {
            if ch == '\n' || ch == '\r' {
                pending_space = !filtered.is_empty();
                continue;
            }
            if ch.is_control() {
                continue;
            }
            if pending_space {
                filtered.push(' ');
                pending_space = false;
            }
            filtered.push(ch);
        }
        if filtered.is_empty() {
            return false;
        }
        let (text, cursor) = self.active_mut();
        text.insert_str(*cursor, &filtered);
        *cursor += filtered.len();
        true
    }

    pub fn backspace(&mut self) -> bool {
        let (text, cursor) = self.active_mut();
        if *cursor == 0 {
            return false;
        }
        let prev = text[..*cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx);
        text.remove(prev);
        *cursor = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        let (text, cursor) = self.active_mut();
        if *cursor >= text.len() {
            return false;
        }
        text.remove(*cursor);
        true
    }

    pub fn move_left(&mut self) {
        let (text, cursor) = self.active_mut();
        if *cursor > 0 {
            *cursor = text[..*cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(idx, _)| idx);
        }
    }

    pub fn move_right(&mut self) {
        let (text, cursor) = self.active_mut();
        if *cursor < text.len()
            && let Some(ch) = text[*cursor..].chars().next()
        {
            *cursor += ch.len_utf8();
        }
    }

    pub fn home(&mut self) {
        let (_text, cursor) = self.active_mut();
        *cursor = 0;
    }

    pub fn end(&mut self) {
        let (text, cursor) = self.active_mut();
        *cursor = text.len();
    }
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

    /// Apply one event and return the commands the runtime must execute.
    pub fn update(&mut self, ev: AppEvent) -> Vec<Command> {
        let mut cmds = Vec::new();
        match ev {
            AppEvent::Key(key) => self.handle_key(key, &mut cmds),
            AppEvent::Paste(text) => {
                self.notice = None;
                if self.show_help || self.show_warnings {
                    return cmds;
                }
                if self.input.insert_str(&text) {
                    self.on_input_edited(&mut cmds);
                }
            }
            AppEvent::Resize => {}
            AppEvent::Tick => self.on_tick(&mut cmds),
            AppEvent::SearchUpdate(update) => self.on_update(update),
            AppEvent::Preview(result) => {
                if self.preview_accepting
                    && self.preview_visible()
                    && result.seq == self.preview_seq
                {
                    self.preview = result.state;
                }
            }
        }
        cmds
    }

    // ── Key handling ────────────────────────────────────────────────────────

    fn handle_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        self.notice = None;

        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.query_due_ms = None;
            cmds.push(Command::CancelSearch);
            cmds.push(Command::Quit);
            return;
        }
        if key.code == KeyCode::F(1) {
            self.show_help = !self.show_help;
            if self.show_help {
                self.help_scroll = 0;
            }
            return;
        }
        if self.show_help {
            let max = HELP_ENTRY_COUNT.saturating_sub(1);
            match key.code {
                KeyCode::Esc => self.show_help = false,
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                KeyCode::Down => self.help_scroll = (self.help_scroll + 1).min(max),
                KeyCode::PageUp => {
                    self.help_scroll = self.help_scroll.saturating_sub(OVERLAY_PAGE_ENTRIES);
                }
                KeyCode::PageDown => {
                    self.help_scroll = (self.help_scroll + OVERLAY_PAGE_ENTRIES).min(max);
                }
                _ => {}
            }
            return;
        }
        if key.code == KeyCode::F(2) {
            self.show_warnings = !self.show_warnings;
            if self.show_warnings {
                self.warnings_scroll = 0;
            }
            return;
        }
        if self.show_warnings {
            let max = self.warnings.len().saturating_sub(1);
            match key.code {
                KeyCode::Esc => self.show_warnings = false,
                KeyCode::Up => self.warnings_scroll = self.warnings_scroll.saturating_sub(1),
                KeyCode::Down => self.warnings_scroll = (self.warnings_scroll + 1).min(max),
                KeyCode::PageUp => {
                    self.warnings_scroll =
                        self.warnings_scroll.saturating_sub(OVERLAY_PAGE_ENTRIES);
                }
                KeyCode::PageDown => {
                    self.warnings_scroll = (self.warnings_scroll + OVERLAY_PAGE_ENTRIES).min(max);
                }
                _ => {}
            }
            return;
        }
        if ctrl && !alt {
            match key.code {
                KeyCode::Char('p') | KeyCode::Char('P') => self.move_selection(-1),
                KeyCode::Char('n') | KeyCode::Char('N') => self.move_selection(1),
                KeyCode::Char('u') | KeyCode::Char('U') => {
                    self.move_selection(-(PAGE_ROWS as isize));
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    self.move_selection(PAGE_ROWS as isize);
                }
                KeyCode::Char('f') | KeyCode::Char('F') => self.cycle_target(cmds),
                KeyCode::Char('r') | KeyCode::Char('R') => self.toggle_regex(cmds),
                KeyCode::Char('t') | KeyCode::Char('T') => self.toggle_ignore_case(cmds),
                KeyCode::Char('g') | KeyCode::Char('G') => self.toggle_global(cmds),
                KeyCode::Char('b') | KeyCode::Char('B') => self.scope_back(cmds),
                KeyCode::Char('e') | KeyCode::Char('E') => self.open_ext_prompt(),
                KeyCode::Char('k') | KeyCode::Char('K') => self.toggle_hidden(cmds),
                KeyCode::Char('o') | KeyCode::Char('O') => self.refresh(cmds),
                KeyCode::Char('w') | KeyCode::Char('W') => self.reset_filters(cmds),
                _ => {}
            }
            return;
        }
        if alt {
            return;
        }

        match key.code {
            KeyCode::Char(ch) => {
                if ch.is_control() {
                    return;
                }
                if self.input.insert_char(ch) {
                    self.on_input_edited(cmds);
                }
            }
            KeyCode::Backspace => {
                if self.input.backspace() {
                    self.on_input_edited(cmds);
                }
            }
            KeyCode::Delete => {
                if self.input.delete() {
                    self.on_input_edited(cmds);
                }
            }
            KeyCode::Left => self.input.move_left(),
            KeyCode::Right => self.input.move_right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Esc => self.on_escape(cmds),
            KeyCode::Enter => self.on_enter(cmds),
            KeyCode::Tab => self.toggle_preview(),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-(PAGE_ROWS as isize)),
            KeyCode::PageDown => self.move_selection(PAGE_ROWS as isize),
            _ => {}
        }
    }

    fn on_input_edited(&mut self, cmds: &mut Vec<Command>) {
        if self.input.prompt.is_some() {
            return;
        }
        if self.input.text.is_empty() {
            self.query_due_ms = None;
            if let Some(cmd) = self.clear_search() {
                cmds.push(cmd);
            }
        } else {
            self.query_due_ms = Some(self.clock_ms.saturating_add(QUERY_DEBOUNCE_MS));
            // Show the searching state from the moment the debounce starts.
            self.status = StatusState::Searching;
        }
    }

    fn on_escape(&mut self, cmds: &mut Vec<Command>) {
        if self.input.prompt.is_some() {
            self.cancel_prompt();
            return;
        }
        if !self.input.text.is_empty() {
            self.input.text.clear();
            self.input.cursor = 0;
            self.query_due_ms = None;
            if let Some(cmd) = self.clear_search() {
                cmds.push(cmd);
            }
        }
    }

    fn on_enter(&mut self, cmds: &mut Vec<Command>) {
        if self.input.prompt.is_some() {
            let text = self.input.prompt_text.clone();
            self.cancel_prompt();
            self.filters.ext = parse_ext_list(&text);
            self.start_search_immediate(cmds);
            return;
        }
        let Some(row) = self.results.get(self.selected).cloned() else {
            return;
        };
        if row.is_dir {
            let current = self.scope.local_paths.clone();
            if self.scope.history.last() != Some(&current) {
                self.scope.history.push(current);
            }
            self.scope.local_paths = vec![row.abs.clone()];
            self.filters.global = false;
            self.start_search_immediate(cmds);
        } else {
            cmds.push(Command::OpenEditor {
                abs: row.abs.clone(),
                line: row.line,
                col: row.col,
            });
        }
    }

    fn cancel_prompt(&mut self) {
        self.input.prompt = None;
        self.input.prompt_text.clear();
        self.input.prompt_cursor = 0;
    }

    // ── Navigation and preview scheduling ──────────────────────────────────

    fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() - 1;
        let new = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected.saturating_add(delta as usize).min(last)
        };
        if new == self.selected {
            return;
        }
        self.selected = new;
        self.adjust_scroll();
        self.schedule_preview();
    }

    fn adjust_scroll(&mut self) {
        let rows = self.viewport_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
    }

    fn schedule_preview(&mut self) {
        if self.preview_visible() && !self.results.is_empty() {
            self.preview_due_ms = Some(self.clock_ms.saturating_add(PREVIEW_DEBOUNCE_MS));
        }
    }

    fn toggle_preview(&mut self) {
        if self.viewport_width < PREVIEW_MIN_COLS {
            self.notice = Some(format!(
                "preview needs ≥{PREVIEW_MIN_COLS} cols (widen the terminal)"
            ));
            return;
        }
        self.preview_enabled = !self.preview_enabled;
        if self.preview_enabled {
            self.preview_accepting = false;
            self.schedule_preview();
        } else {
            self.preview_due_ms = None;
        }
    }

    fn selected_preview_request(&self) -> Option<PreviewTarget> {
        let row = self.results.get(self.selected)?;
        let (line, ranges) = if row.kind == RowKind::Content {
            (row.line, row.ranges.clone())
        } else {
            (None, Vec::new())
        };
        Some((row.abs.clone(), line, ranges))
    }

    fn make_preview_command(&mut self) -> Option<Command> {
        if !self.preview_visible() {
            return None;
        }
        let Some((path, line, ranges)) = self.selected_preview_request() else {
            self.preview = PreviewState::Empty;
            return None;
        };
        self.preview_seq += 1;
        let seq = self.preview_seq;
        self.preview = PreviewState::Loading { path: path.clone() };
        self.preview_accepting = true;
        Some(Command::LoadPreview {
            seq,
            path,
            line,
            ranges,
        })
    }

    // ── Search lifecycle ───────────────────────────────────────────────────

    fn start_search_immediate(&mut self, cmds: &mut Vec<Command>) {
        self.query_due_ms = None;
        if self.input.text.is_empty() {
            if let Some(cmd) = self.clear_search() {
                cmds.push(cmd);
            }
            return;
        }
        if let Some(cmd) = self.begin_search() {
            cmds.push(cmd);
        }
    }

    fn begin_search(&mut self) -> Option<Command> {
        if self.input.text.is_empty() {
            return None;
        }
        self.seq += 1;
        let seq = self.seq;
        let opts = self.build_options();
        self.query_due_ms = None;
        self.preview_due_ms = None;
        self.results.clear();
        self.selected = 0;
        self.scroll = 0;
        self.warnings.clear();
        self.warnings_scroll = 0;
        self.last_summary = None;
        self.preview = PreviewState::Empty;
        self.preview_accepting = false;
        self.status = StatusState::Searching;
        Some(Command::StartSearch { seq, opts })
    }

    fn clear_search(&mut self) -> Option<Command> {
        self.query_due_ms = None;
        self.preview_due_ms = None;
        let was_active = !matches!(self.status, StatusState::Idle) || !self.results.is_empty();
        self.seq += 1;
        self.results.clear();
        self.selected = 0;
        self.scroll = 0;
        self.warnings.clear();
        self.warnings_scroll = 0;
        self.last_summary = None;
        self.preview = PreviewState::Empty;
        self.preview_accepting = false;
        self.status = StatusState::Idle;
        was_active.then_some(Command::CancelSearch)
    }

    fn cycle_target(&mut self, cmds: &mut Vec<Command>) {
        self.filters.target = match self.filters.target {
            Target::Content => Target::FileName,
            Target::FileName => Target::DirName,
            Target::DirName => Target::FuzzyPath,
            Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => Target::Content,
        };
        if self.filters.target.is_fuzzy() {
            self.filters.regex = false;
        }
        self.start_search_immediate(cmds);
    }

    fn toggle_regex(&mut self, cmds: &mut Vec<Command>) {
        if self.filters.target.is_fuzzy() {
            self.filters.target = Target::Content;
            self.filters.regex = true;
        } else {
            self.filters.regex = !self.filters.regex;
        }
        self.start_search_immediate(cmds);
    }

    fn toggle_ignore_case(&mut self, cmds: &mut Vec<Command>) {
        self.filters.ignore_case = !self.filters.ignore_case;
        self.start_search_immediate(cmds);
    }

    fn toggle_global(&mut self, cmds: &mut Vec<Command>) {
        self.filters.global = !self.filters.global;
        self.start_search_immediate(cmds);
    }

    fn toggle_hidden(&mut self, cmds: &mut Vec<Command>) {
        self.filters.hidden = !self.filters.hidden;
        self.start_search_immediate(cmds);
    }

    /// Ctrl+B: leave global mode and restore the previous (or CLI base) local
    /// scope without touching the other filters.
    fn scope_back(&mut self, cmds: &mut Vec<Command>) {
        let base_paths = if self.base.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            self.base.paths.clone()
        };
        let current_effective = if self.scope.local_paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            self.scope.local_paths.clone()
        };
        let mut changed = false;
        if self.filters.global {
            self.filters.global = false;
            changed = true;
        }
        if let Some(previous) = self.scope.history.pop() {
            if previous != self.scope.local_paths {
                self.scope.local_paths = previous;
                changed = true;
            }
        } else if current_effective != base_paths {
            self.scope.local_paths = base_paths;
            changed = true;
        }
        if changed {
            self.start_search_immediate(cmds);
        }
    }

    fn open_ext_prompt(&mut self) {
        self.input.prompt = Some(PromptKind::Ext);
        self.input.prompt_text = self.filters.ext.join(",");
        self.input.prompt_cursor = self.input.prompt_text.len();
    }

    fn refresh(&mut self, cmds: &mut Vec<Command>) {
        self.start_search_immediate(cmds);
    }

    fn reset_filters(&mut self, cmds: &mut Vec<Command>) {
        self.filters = FilterState::from_options(&self.base);
        self.scope = ScopeState::from_options(&self.base);
        self.cancel_prompt();
        self.query_due_ms = None;
        cmds.push(Command::ResetSearch);
        if self.input.text.is_empty() {
            if let Some(cmd) = self.clear_search() {
                cmds.push(cmd);
            }
            return;
        }
        if let Some(cmd) = self.begin_search() {
            cmds.push(cmd);
        }
    }

    // ── Tick and worker updates ────────────────────────────────────────────

    fn on_tick(&mut self, cmds: &mut Vec<Command>) {
        self.clock_ms = self.clock_ms.saturating_add(TICK_MS);
        if let Some(due) = self.query_due_ms
            && self.clock_ms >= due
        {
            self.query_due_ms = None;
            if let Some(cmd) = self.begin_search() {
                cmds.push(cmd);
            }
        }
        if self.preview_due_ms.is_some_and(|due| self.clock_ms >= due) {
            self.preview_due_ms = None;
            if let Some(cmd) = self.make_preview_command() {
                cmds.push(cmd);
            }
        }
    }

    fn on_update(&mut self, update: Update) {
        match update {
            Update::Batch { seq, events } => {
                if seq != self.seq {
                    return;
                }
                let was_empty = self.results.is_empty();
                self.apply_events(events);
                if was_empty && !self.results.is_empty() {
                    self.selected = 0;
                    self.scroll = 0;
                    self.schedule_preview();
                }
            }
            Update::Done { seq, summary } => {
                if seq != self.seq {
                    return;
                }
                self.last_summary = Some(summary.clone());
                self.status = StatusState::Done(summary);
                if self.results.is_empty() {
                    self.preview = PreviewState::Empty;
                    self.preview_due_ms = None;
                } else if matches!(self.preview, PreviewState::Empty)
                    && self.preview_due_ms.is_none()
                    && self.preview_visible()
                {
                    self.schedule_preview();
                }
            }
            Update::Failed { seq, message } => {
                if seq != self.seq {
                    return;
                }
                self.status = StatusState::Error(message);
                self.last_summary = None;
                self.results.clear();
                self.selected = 0;
                self.scroll = 0;
                self.preview = PreviewState::Empty;
                self.preview_due_ms = None;
                self.preview_accepting = false;
            }
        }
    }

    fn apply_events(&mut self, events: Vec<SearchEvent>) {
        for event in events {
            match event {
                SearchEvent::Match(ev) => self.push_row(ResultRow::from_match(ev)),
                SearchEvent::File(ev) => self.push_row(ResultRow::from_file(ev)),
                SearchEvent::Dir(ev) => self.push_row(ResultRow::from_dir(ev)),
                SearchEvent::Fuzzy(ev) => self.push_row(ResultRow::from_fuzzy(ev)),
                SearchEvent::Warning(ev) => {
                    if self.warnings.len() < MAX_WARNINGS {
                        self.warnings.push(ev.message);
                    }
                }
                SearchEvent::GroupStart | SearchEvent::Context(_) => {}
            }
        }
        if self.selected >= self.results.len() {
            self.selected = self.results.len().saturating_sub(1);
        }
    }

    fn push_row(&mut self, row: ResultRow) {
        if self.results.len() < TUI_RESULT_CAP {
            self.results.push(row);
        }
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// `(path, line, ranges)` describing the preview for the selected row.
pub type PreviewTarget = (PathBuf, Option<u64>, Vec<(u32, u32)>);

/// Parse the ext prompt input (`php,ts` / `.PHP, ts` / `php ts`) like `--ext`.
/// Tokens may be separated by commas and/or whitespace.
pub fn parse_ext_list(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let trimmed = part.trim();
        let trimmed = trimmed.strip_prefix('.').unwrap_or(trimmed).trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.to_lowercase();
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    out
}

/// Expand tabs in `line` to spaces and remap byte `ranges` to the expanded
/// buffer so highlights stay aligned.
pub fn expand_tabs_with_ranges(
    line: &[u8],
    ranges: &[(u32, u32)],
    tab_width: usize,
) -> (Vec<u8>, Vec<(u32, u32)>) {
    if !line.contains(&b'\t') {
        return (line.to_vec(), ranges.to_vec());
    }
    let width = tab_width.max(1);
    let mut map = vec![0usize; line.len() + 1];
    let mut out = Vec::with_capacity(line.len() + width);
    for (idx, &byte) in line.iter().enumerate() {
        map[idx] = out.len();
        if byte == b'\t' {
            out.extend(std::iter::repeat_n(b' ', width));
        } else {
            out.push(byte);
        }
    }
    map[line.len()] = out.len();
    let remapped = ranges
        .iter()
        .map(|&(start, end)| {
            let start = (start as usize).min(line.len());
            let end = (end as usize).min(line.len());
            (map[start] as u32, map[end] as u32)
        })
        .collect();
    (out, remapped)
}
