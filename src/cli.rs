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

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::parse_size;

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

/// Index policy options accepted by `index add` and `index rebuild`.
#[derive(Args, Debug, Clone)]
pub struct IndexPolicyArgs {
    /// Include hidden files and directories in the index
    #[arg(long)]
    pub hidden: bool,

    /// Do not respect ignore files or default-skip directories while indexing
    #[arg(long)]
    pub no_ignore: bool,

    /// Index paths normally excluded as sensitive (.env*, *.pem, id_rsa*, .ssh/, ...)
    #[arg(long)]
    pub include_sensitive: bool,

    /// Follow symbolic links while indexing
    #[arg(long)]
    pub follow: bool,

    /// Skip files larger than SIZE when indexing (e.g. 1024, 4K, 4M, 1G; 0 = unlimited)
    #[arg(long, value_name = "SIZE", value_parser = parse_size_arg, default_value = "4M")]
    pub max_file_size: u64,

    /// Number of worker threads (0 = auto)
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub threads: usize,
}

/// `seek index ...` subcommands.
#[derive(Subcommand, Debug)]
pub enum IndexAction {
    /// Enroll and index one or more directories
    Add {
        /// Directories to enroll and index
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        policy: IndexPolicyArgs,
    },
    /// List enrolled roots and their index status
    List {
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Show detailed index status and metadata drift for one or all roots
    Status {
        /// Path, root id, or unique root name (default: all roots)
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Rebuild indexes from current filesystem contents
    Rebuild {
        /// Path inside an enrolled root (default: all roots)
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        #[command(flatten)]
        policy: IndexPolicyArgs,
    },
    /// Remove one or more enrolled roots and delete their index data
    Remove {
        /// Root path, root id, or unique root name
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<PathBuf>,
        /// Skip the confirmation prompt (required when stdin is not a terminal)
        #[arg(long)]
        yes: bool,
    },
    /// Remove every enrolled root
    Clear {
        /// Skip the confirmation prompt (required when stdin is not a terminal)
        #[arg(long)]
        yes: bool,
    },
}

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

fn parse_size_arg(value: &str) -> Result<u64, String> {
    parse_size(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cli {
        Cli::parse_from(std::iter::once("seek").chain(args.iter().copied()))
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn search_defaults() {
        let cli = parse(&["needle"]);
        assert!(cli.command.is_none());
        let s = &cli.search;
        assert_eq!(s.query.as_deref(), Some("needle"));
        assert!(s.paths.is_empty());
        assert_eq!(s.max_file_size, 4 * 1024 * 1024);
        assert_eq!(s.threads, 0);
        assert_eq!(s.context, 0);
        assert_eq!(s.limit, None);
        assert!(matches!(s.mode, ModeArg::Auto));
        assert!(matches!(s.color, ColorArg::Auto));
    }

    #[test]
    fn search_flags_and_value_parsers() {
        let cli = parse(&[
            "--regex",
            "-i",
            "--ext",
            "php,.TS",
            "--ext",
            "rs",
            "--limit",
            "5",
            "--context",
            "2",
            "--hidden",
            "--no-ignore",
            "--include-sensitive",
            "--follow",
            "--max-file-size",
            "2k",
            "--threads",
            "3",
            "--mode",
            "scan",
            "--stats",
            "--color",
            "always",
            "needle",
            "src",
            "tests",
        ]);
        let s = &cli.search;
        assert!(s.regex && s.ignore_case && s.hidden && s.no_ignore);
        assert!(s.include_sensitive && s.follow && s.stats);
        assert_eq!(s.ext, vec!["php", ".TS", "rs"]);
        assert_eq!(s.limit, Some(5));
        assert_eq!(s.context, 2);
        assert_eq!(s.max_file_size, 2048);
        assert_eq!(s.threads, 3);
        assert!(matches!(s.mode, ModeArg::Scan));
        assert!(matches!(s.color, ColorArg::Always));
        assert_eq!(s.paths.len(), 2);
    }

    #[test]
    fn double_dash_escapes_query() {
        let cli = parse(&["--", "index", "."]);
        assert!(cli.command.is_none());
        assert_eq!(cli.search.query.as_deref(), Some("index"));
        assert_eq!(cli.search.paths, vec![PathBuf::from(".")]);
        let cli = parse(&["--", "-needle"]);
        assert_eq!(cli.search.query.as_deref(), Some("-needle"));
    }

    #[test]
    fn subcommands_parse() {
        let cli = parse(&["index", "add", ".", "--hidden", "--max-file-size", "8M"]);
        // Exercised through try_parse to keep the test independent of path existence.
        assert!(cli.command.is_some());
        let _ = cli;

        let err = Cli::try_parse_from(["seek", "index", "add", "."]).unwrap();
        match err.command {
            Some(Command::Index(IndexAction::Add { paths, policy })) => {
                assert_eq!(paths, vec![PathBuf::from(".")]);
                assert!(!policy.hidden);
                assert_eq!(policy.max_file_size, 4 * 1024 * 1024);
            }
            other => panic!("unexpected parse: {other:?}"),
        }

        let cli = Cli::try_parse_from(["seek", "index", "list", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Index(IndexAction::List { json: true }))
        ));
        let cli = Cli::try_parse_from(["seek", "index", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Index(IndexAction::Status {
                path: None,
                json: true
            }))
        ));
        let cli = Cli::try_parse_from(["seek", "index", "remove", "/tmp/x", "--yes"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Index(IndexAction::Remove { yes: true, .. }))
        ));
        let cli = Cli::try_parse_from(["seek", "index", "clear", "--yes"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Index(IndexAction::Clear { yes: true }))
        ));
        let cli = Cli::try_parse_from(["seek", "daemon", "start"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Daemon(DaemonAction::Start))
        ));
        let cli = Cli::try_parse_from(["seek", "daemon", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Daemon(DaemonAction::Status { json: true }))
        ));
        let cli = Cli::try_parse_from(["seek", "daemon", "run"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Daemon(DaemonAction::Run))
        ));
    }

    #[test]
    fn conflicting_flags_are_rejected() {
        for args in [
            vec!["--file", "--dir", "q"],
            vec!["--file", "--context", "2", "q"],
            vec!["--dir", "--ext", "rs", "q"],
            vec!["--regex", "--fuzzy", "q"],
            vec!["--fuzzy", "--context", "1", "q"],
            vec!["--global", "q", "."],
            vec!["--color", "always", "--no-color", "q"],
            vec!["--json", "--interactive"],
            vec!["--mode", "scan", "--interactive"],
            vec!["--fuzzy", "--dir", "--ext", "rs", "q"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("seek").chain(args.iter().copied())).is_err(),
                "{args:?} should conflict"
            );
        }
    }

    #[test]
    fn interactive_without_query_parses() {
        let cli = Cli::try_parse_from(["seek", "--interactive"]).unwrap();
        assert!(cli.search.interactive);
        assert_eq!(cli.search.query, None);
    }

    #[test]
    fn invalid_values_are_rejected() {
        assert!(Cli::try_parse_from(["seek", "--max-file-size", "4X", "q"]).is_err());
        assert!(Cli::try_parse_from(["seek", "--threads", "many", "q"]).is_err());
        assert!(Cli::try_parse_from(["seek", "--limit", "-1", "q"]).is_err());
        assert!(Cli::try_parse_from(["seek", "--mode", "bogus", "q"]).is_err());
        assert!(Cli::try_parse_from(["seek", "--color", "sometimes", "q"]).is_err());
        assert!(Cli::try_parse_from(["seek"]).is_err());
        assert!(Cli::try_parse_from(["seek", "index"]).is_err());
    }
}
