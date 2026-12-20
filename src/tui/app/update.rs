//! Application update loop: navigation, search lifecycle, ticks and worker updates.

use std::path::PathBuf;

use crate::search::{SearchEvent, Target};

use super::helpers::PreviewTarget;
use super::state::{
    App, AppEvent, Command, FilterState, MAX_WARNINGS, PREVIEW_DEBOUNCE_MS, PREVIEW_MIN_COLS,
    PreviewState, PromptKind, ResultRow, RowKind, ScopeState, StatusState, TICK_MS, TUI_RESULT_CAP,
    Update,
};

impl App {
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

    // ── Navigation and preview scheduling ──────────────────────────────────

    pub(super) fn move_selection(&mut self, delta: isize) {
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

    pub(super) fn adjust_scroll(&mut self) {
        let rows = self.viewport_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
    }

    pub(super) fn schedule_preview(&mut self) {
        if self.preview_visible() && !self.results.is_empty() {
            self.preview_due_ms = Some(self.clock_ms.saturating_add(PREVIEW_DEBOUNCE_MS));
        }
    }

    pub(super) fn toggle_preview(&mut self) {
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

    pub(super) fn selected_preview_request(&self) -> Option<PreviewTarget> {
        let row = self.results.get(self.selected)?;
        let (line, ranges) = if row.kind == RowKind::Content {
            (row.line, row.ranges.clone())
        } else {
            (None, Vec::new())
        };
        Some((row.abs.clone(), line, ranges))
    }

    pub(super) fn make_preview_command(&mut self) -> Option<Command> {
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

    pub(super) fn start_search_immediate(&mut self, cmds: &mut Vec<Command>) {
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

    pub(super) fn begin_search(&mut self) -> Option<Command> {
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

    pub(super) fn clear_search(&mut self) -> Option<Command> {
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

    pub(super) fn cycle_target(&mut self, cmds: &mut Vec<Command>) {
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

    pub(super) fn toggle_regex(&mut self, cmds: &mut Vec<Command>) {
        if self.filters.target.is_fuzzy() {
            self.filters.target = Target::Content;
            self.filters.regex = true;
        } else {
            self.filters.regex = !self.filters.regex;
        }
        self.start_search_immediate(cmds);
    }

    pub(super) fn toggle_ignore_case(&mut self, cmds: &mut Vec<Command>) {
        self.filters.ignore_case = !self.filters.ignore_case;
        self.start_search_immediate(cmds);
    }

    pub(super) fn toggle_global(&mut self, cmds: &mut Vec<Command>) {
        self.filters.global = !self.filters.global;
        self.start_search_immediate(cmds);
    }

    pub(super) fn toggle_hidden(&mut self, cmds: &mut Vec<Command>) {
        self.filters.hidden = !self.filters.hidden;
        self.start_search_immediate(cmds);
    }

    /// Ctrl+B: leave global mode and restore the previous (or CLI base) local
    /// scope without touching the other filters.
    pub(super) fn scope_back(&mut self, cmds: &mut Vec<Command>) {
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

    pub(super) fn open_ext_prompt(&mut self) {
        self.input.prompt = Some(PromptKind::Ext);
        self.input.prompt_text = self.filters.ext.join(",");
        self.input.prompt_cursor = self.input.prompt_text.len();
    }

    pub(super) fn refresh(&mut self, cmds: &mut Vec<Command>) {
        self.start_search_immediate(cmds);
    }

    pub(super) fn reset_filters(&mut self, cmds: &mut Vec<Command>) {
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
