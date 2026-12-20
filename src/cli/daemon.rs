//! `seek daemon ...` subcommands.

use clap::Subcommand;

/// `seek daemon ...` subcommands.
#[derive(Subcommand, Debug)]
pub enum DaemonAction {
    /// Start the background index daemon (idempotent)
    Start,
    /// Show daemon status and per-root state
    Status {
        /// Emit JSON (`StatusPayload`)
        #[arg(long)]
        json: bool,
    },
    /// Stop the background daemon
    Stop,
    /// Run the daemon in the foreground (internal; hidden)
    #[command(hide = true)]
    Run,
}
