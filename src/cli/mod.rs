//! Command-line interface (architecture §2.1–§2.2).
//!
//! ```text
//! seek [SEARCH OPTIONS] <QUERY> [PATH]...
//! seek --interactive [SEARCH OPTIONS] [QUERY] [PATH]...
//! seek index add <PATH>... [INDEX POLICY OPTIONS]
//! seek index list [--json]
//! seek index status [PATH] [--json]
//! seek index rebuild [PATH] [INDEX POLICY OPTIONS]
//! seek index remove <PATH>... [--yes]
//! seek index clear [--yes]
//! seek daemon start|status [--json]|stop|run
//! ```
//!
//! If the first token equals `index` or `daemon`, it is parsed as a subcommand.
//! To search for those words use `seek -- index .`.

mod daemon;
mod index;
mod search_args;
#[cfg(test)]
mod tests;

use clap::{Parser, Subcommand};

use crate::config::parse_size;

pub use daemon::DaemonAction;
pub use index::{IndexAction, IndexPolicyArgs};
pub use search_args::{ColorArg, ModeArg, SearchArgs};

/// Top-level CLI: either a subcommand (`index`, `daemon`) or a search.
#[derive(Parser, Debug)]
#[command(
    name = "seek",
    version,
    about = "Fast local developer search: fresh scans, persistent indexes, daemon and TUI",
    args_conflicts_with_subcommands = true,
    arg_required_else_help = true,
    after_help = "Use 'seek -- <QUERY> [PATH]...' to search for the literal words 'index' or 'daemon'.\n\
                  Examples:\n  \
                  seek needle .\n  \
                  seek --file Controller --ext php,ts\n  \
                  seek -- index .\n  \
                  seek index add .\n  \
                  seek --mode indexed needle ."
)]
pub struct Cli {
    /// Subcommand (`index` or `daemon`); omitted for a search.
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Search arguments (default command).
    #[command(flatten)]
    pub search: SearchArgs,
}

/// Top-level subcommands.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Build and manage persistent indexes for enrolled roots
    #[command(subcommand)]
    Index(IndexAction),
    /// Control the background index daemon
    #[command(subcommand)]
    Daemon(DaemonAction),
}

fn parse_size_arg(value: &str) -> Result<u64, String> {
    parse_size(value)
}
