//! Search command arguments and value enums.

use std::path::PathBuf;

use clap::{Args, ValueEnum};

use super::parse_size_arg;

/// `--mode` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    /// Direct filesystem scan
    Scan,
    /// Strict snapshot from a valid index
    Indexed,
    /// Index when valid, reconciled with a live scan
    Auto,
}

/// `--color` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ColorArg {
    /// Color when stdout is a terminal (and NO_COLOR is unset, TERM != dumb)
    Auto,
    /// Always color (never in JSON mode)
    Always,
    /// Never color
    Never,
}

/// `seek <QUERY> [PATH]...` search arguments.
#[derive(Args, Debug, Clone)]
pub struct SearchArgs {
    /// Text or regex pattern to search for
    #[arg(value_name = "QUERY", required_unless_present = "interactive")]
    pub query: Option<String>,

    /// Files or directories to search (default: current directory)
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Treat QUERY as a regular expression
    #[arg(long)]
    pub regex: bool,

    /// Match file names instead of file contents
    #[arg(long, conflicts_with_all = ["dir", "context"])]
    pub file: bool,

    /// Match directory names instead of file contents
    #[arg(long, conflicts_with_all = ["file", "context", "ext"])]
    pub dir: bool,

    /// Fuzzy-match paths (combine with --file for basenames or --dir for directory names)
    #[arg(long, conflicts_with_all = ["regex", "context"])]
    pub fuzzy: bool,

    /// Case-insensitive matching (ASCII-only folding for literal content)
    #[arg(long, short = 'i')]
    pub ignore_case: bool,

    /// Only search files with these extensions (comma-separated, repeatable; e.g. php,ts)
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    pub ext: Vec<String>,

    /// Stop after N results (0 = unlimited; fuzzy defaults to 100)
    #[arg(long, short = 'm', value_name = "N")]
    pub limit: Option<usize>,

    /// Show N lines of context around content matches
    #[arg(long, short = 'C', value_name = "N", default_value_t = 0)]
    pub context: usize,

    /// Include hidden files and directories
    #[arg(long, short = 'H')]
    pub hidden: bool,

    /// Do not respect ignore files (.gitignore, .ignore, .seekignore) or default-skip directories
    #[arg(long)]
    pub no_ignore: bool,

    /// Disable the sensitive-path denylist (searches .env*, *.pem, id_rsa*, .ssh/, ...; prints a warning)
    #[arg(long)]
    pub include_sensitive: bool,

    /// Follow symbolic links
    #[arg(long)]
    pub follow: bool,

    /// Skip files larger than SIZE (e.g. 1024, 4K, 4M, 1G; 0 = unlimited)
    #[arg(long, value_name = "SIZE", value_parser = parse_size_arg, default_value = "4M")]
    pub max_file_size: u64,

    /// Number of worker threads (0 = auto)
    #[arg(long, short = 'j', value_name = "N", default_value_t = 0)]
    pub threads: usize,

    /// Execution strategy: scan, indexed, or auto
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        default_value = "auto",
        conflicts_with = "interactive"
    )]
    pub mode: ModeArg,

    /// Search across all enrolled roots (global scope)
    #[arg(long, conflicts_with = "paths")]
    pub global: bool,

    /// Emit newline-delimited JSON records on stdout
    #[arg(long, conflicts_with = "interactive")]
    pub json: bool,

    /// Print search statistics (stderr in text mode; a "stats" object in JSON mode)
    #[arg(long)]
    pub stats: bool,

    /// Colorize output: auto, always, or never
    #[arg(
        long,
        value_name = "WHEN",
        value_enum,
        default_value = "auto",
        conflicts_with = "no_color"
    )]
    pub color: ColorArg,

    /// Disable colored output (alias for --color never)
    #[arg(long)]
    pub no_color: bool,

    /// Open the interactive terminal UI
    #[arg(long)]
    pub interactive: bool,
}
