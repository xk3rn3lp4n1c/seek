//! Interactive terminal UI (owned by WP4).
//!
//! WP1 stub: `seek --interactive` fails with a clear "not implemented yet"
//! error (exit code 2). WP4 replaces this module with the ratatui app, search
//! worker, preview loader and editor integration.

use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::search::SearchOptions;

/// Run the interactive TUI. Returns the process exit code on exit.
pub fn run(_paths: &AppPaths, _initial: SearchOptions) -> Result<i32> {
    Err(SeekError::NotImplemented("interactive TUI"))
}
