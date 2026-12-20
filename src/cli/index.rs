//! `seek index ...` subcommands and policy arguments.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use super::parse_size_arg;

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
