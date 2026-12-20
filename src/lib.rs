//! Seek — local developer search engine: direct scanning, persistent index,
//! optional background daemon and interactive TUI.
//!
//! Module ownership follows `docs/architecture.md` §12. WP1 provides the CLI,
//! configuration, policy, direct-scan engine, output writer and compiling stubs
//! for the modules implemented by later work packages.

pub mod cli;
pub mod config;
pub mod daemon;
pub mod error;
pub mod indexer;
pub mod output;
pub mod policy;
pub mod scanner;
pub mod search;
pub mod storage;
pub mod tui;
pub mod watcher;

use cli::{Cli, Command};
use config::AppPaths;
use error::Result;
use output::Writer;
use search::{Engine, SearchOptions};

/// Run the parsed CLI and return the process exit code.
///
/// `0` = at least one result, `1` = no results and no fatal error, `2` = fatal
/// error (bad arguments, invalid regex, missing path, unimplemented stage, ...).
pub fn run(cli: Cli) -> i32 {
    match run_inner(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {}", output::escape_text(&err.to_string()));
            err.exit_code()
        }
    }
}

fn run_inner(cli: Cli) -> Result<i32> {
    let Cli { command, search } = cli;
    if let Some(command) = command {
        return match command {
            Command::Index(action) => indexer::run_command(&action),
            Command::Daemon(action) => daemon::run_command(&action),
        };
    }
    let paths = AppPaths::resolve()?;
    let opts = SearchOptions::from_cli(&search)?;
    if search.interactive {
        return tui::run(&paths, opts);
    }
    let engine = Engine::try_new(&paths, opts.effective_threads())?;
    let mut writer = Writer::stdio(&opts);
    let summary = engine.search(&opts, &mut writer)?;
    writer.finish(&summary)?;
    Ok(if summary.results > 0 { 0 } else { 1 })
}
