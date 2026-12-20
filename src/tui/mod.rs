//! Interactive terminal UI (architecture §9).
//!
//! Entry point: [`run`] validates that stdin/stdout are TTYs and `TERM` is
//! usable, then runs the ratatui event loop over the pure state machine in
//! [`app`], the search/preview workers in [`worker`] and the editor table in
//! [`editor`]. All rendering lives in [`ui`].

pub mod app;
pub mod editor;
pub mod ui;
pub mod worker;

use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};

use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::search::SearchOptions;

use app::{App, AppEvent, Command, TICK_MS};
use worker::{PreviewWorker, SearchWorker};

/// Run the interactive TUI. Returns the process exit code (0 on quit).
pub fn run(paths: &AppPaths, initial: SearchOptions) -> Result<i32> {
    if let Some(message) = terminal_check_error(
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
        std::env::var("TERM").ok().as_deref(),
    ) {
        return Err(SeekError::InvalidArgs(message));
    }
    let terminal = ratatui::init();
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let mut runtime = Runtime::new(paths, initial, terminal);
    let result = runtime.run();
    runtime.guard.restore();
    result
}

/// Validate the terminal requirements for `--interactive`.
///
/// Returns an error message when stdin/stdout are not TTYs or `TERM` is unset,
/// empty or `dumb`.
pub fn terminal_check_error(
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    term: Option<&str>,
) -> Option<String> {
    if !stdin_is_tty || !stdout_is_tty {
        return Some(
            "--interactive requires an interactive terminal (stdin and stdout must be TTYs)"
                .to_string(),
        );
    }
    match term {
        Some(value) if !value.is_empty() && value != "dumb" => None,
        _ => Some(
            "--interactive requires TERM to be set to a supported terminal (not empty or 'dumb')"
                .to_string(),
        ),
    }
}

/// Restores the terminal on drop (including on errors and unwinding).
pub struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    pub fn new() -> Self {
        Self { active: true }
    }

    /// Restore the cursor/alternate screen/raw mode exactly once.
    pub fn restore(&mut self) {
        if self.active {
            let _ = execute!(io::stdout(), DisableBracketedPaste);
            ratatui::restore();
            self.active = false;
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Re-enter raw mode + alternate screen after a suspension (editor).
    ///
    /// The guard is marked active before touching the terminal and restored on
    /// any failure, so a partial reactivation never leaves the guard inactive
    /// while the terminal is (partly) in raw mode / on the alternate screen.
    pub fn reactivate(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        self.active = true;
        let result = (|| -> io::Result<()> {
            enable_raw_mode()?;
            execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
            terminal.clear()?;
            Ok(())
        })();
        if result.is_err() {
            self.restore();
        }
        result
    }
}

impl Default for TerminalGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Event loop owning the terminal, application, and workers.
struct Runtime {
    app: App,
    search: SearchWorker,
    preview: PreviewWorker,
    terminal: DefaultTerminal,
    guard: TerminalGuard,
    suspended: bool,
    quit: bool,
    dirty: bool,
}

impl Runtime {
    fn new(paths: &AppPaths, initial: SearchOptions, terminal: DefaultTerminal) -> Self {
        let mut app = App::new(initial);
        if let Ok(size) = terminal.size() {
            app.set_viewport(size.width, size.height);
        }
        Self {
            app,
            search: SearchWorker::spawn(paths.clone()),
            preview: PreviewWorker::spawn(),
            terminal,
            guard: TerminalGuard::new(),
            suspended: false,
            quit: false,
            dirty: true,
        }
    }

    fn dispatch(&mut self, ev: AppEvent) {
        let cmds = self.app.update(ev);
        self.dirty = true;
        self.execute(cmds);
    }

    fn execute(&mut self, cmds: Vec<Command>) {
        for cmd in cmds {
            match cmd {
                Command::StartSearch { seq, opts } => self.search.start(seq, opts),
                Command::CancelSearch | Command::ResetSearch => self.search.cancel(),
                Command::LoadPreview {
                    seq,
                    path,
                    line,
                    ranges,
                } => self.preview.load(seq, path, line, ranges),
                Command::SuspendForEditor => {
                    if !self.suspended {
                        self.guard.restore();
                        self.suspended = true;
                    }
                }
                Command::OpenEditor { abs, line, col } => {
                    if !self.suspended {
                        self.guard.restore();
                        self.suspended = true;
                    }
                    let status = editor::run_editor(&abs, line, col);
                    if let Err(err) = self.guard.reactivate(&mut self.terminal) {
                        // The guard already restored what it could; abort the
                        // TUI instead of drawing into a non-raw terminal.
                        let message = format!("failed to restore terminal: {err}");
                        self.app.set_error(message.clone());
                        eprintln!("error: {}", crate::output::escape_text(&message));
                        self.quit = true;
                    }
                    self.suspended = false;
                    if self.quit {
                        return;
                    }
                    if let Err(err) = status {
                        self.app
                            .set_error(format!("failed to launch editor: {err}"));
                    }
                    self.dirty = true;
                    let cmds = self.app.reload_preview();
                    self.execute(cmds);
                }
                Command::Quit => {
                    self.search.cancel();
                    self.quit = true;
                }
            }
            if self.quit {
                break;
            }
        }
    }

    fn run(&mut self) -> Result<i32> {
        let interval = Duration::from_millis(TICK_MS);
        let mut last_tick = Instant::now();
        loop {
            while let Some(update) = self.search.try_recv() {
                self.dispatch(AppEvent::SearchUpdate(update));
                if self.quit {
                    break;
                }
            }
            if self.quit {
                break;
            }
            while let Some(result) = self.preview.try_recv() {
                self.dispatch(AppEvent::Preview(result));
                if self.quit {
                    break;
                }
            }
            if self.quit {
                break;
            }
            if self.dirty {
                self.terminal
                    .draw(|frame| ui::render(frame, &self.app))
                    .map_err(SeekError::Output)?;
                self.dirty = false;
            }

            let elapsed = last_tick.elapsed();
            if elapsed >= interval {
                last_tick = Instant::now();
                let cmds = self.app.update(AppEvent::Tick);
                if !cmds.is_empty() {
                    self.dirty = true;
                    self.execute(cmds);
                }
                if self.quit {
                    break;
                }
                if self.dirty {
                    continue;
                }
            }

            let timeout = interval.saturating_sub(last_tick.elapsed());
            if event::poll(timeout).map_err(SeekError::Output)? {
                match event::read().map_err(SeekError::Output)? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        self.dispatch(AppEvent::Key(key));
                    }
                    Event::Paste(text) => self.dispatch(AppEvent::Paste(text)),
                    Event::Resize(cols, rows) => {
                        self.app.set_viewport(cols, rows);
                        self.dispatch(AppEvent::Resize);
                    }
                    _ => {}
                }
            }
            if self.quit {
                break;
            }
        }
        Ok(0)
    }
}
