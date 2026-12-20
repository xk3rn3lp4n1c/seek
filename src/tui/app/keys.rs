//! Key handling and input editing actions.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::tui::ui::HELP_ENTRY_COUNT;

use super::helpers::parse_ext_list;
use super::state::{App, Command, OVERLAY_PAGE_ENTRIES, PAGE_ROWS, QUERY_DEBOUNCE_MS, StatusState};

impl App {
    pub(super) fn handle_key(&mut self, key: KeyEvent, cmds: &mut Vec<Command>) {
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

    pub(super) fn on_input_edited(&mut self, cmds: &mut Vec<Command>) {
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

    pub(super) fn cancel_prompt(&mut self) {
        self.input.prompt = None;
        self.input.prompt_text.clear();
        self.input.prompt_cursor = 0;
    }
}
