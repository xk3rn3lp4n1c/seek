//! Search options, targets and execution mode enums.

use std::path::PathBuf;

use crate::cli::{ColorArg, ModeArg, SearchArgs};
use crate::config::{FUZZY_DEFAULT_LIMIT, MAX_AUTO_THREADS, MAX_THREADS};
use crate::error::{Result, SeekError};
use crate::policy::FilterConfig;

/// `--mode` value: requested execution strategy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Scan,
    Indexed,
    Auto,
}

impl SearchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Indexed => "indexed",
            Self::Auto => "auto",
        }
    }
}

impl From<ModeArg> for SearchMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Scan => Self::Scan,
            ModeArg::Indexed => Self::Indexed,
            ModeArg::Auto => Self::Auto,
        }
    }
}

/// Strategy actually executed for a root (reported in summaries).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExecMode {
    Scan,
    Indexed,
    IndexedScan,
}

impl ExecMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Indexed => "indexed",
            Self::IndexedScan => "indexed+scan",
        }
    }
}

impl std::fmt::Display for ExecMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What is being searched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Content,
    FileName,
    DirName,
    FuzzyPath,
    FuzzyFile,
    FuzzyDir,
}

impl Target {
    pub fn is_fuzzy(self) -> bool {
        matches!(self, Self::FuzzyPath | Self::FuzzyFile | Self::FuzzyDir)
    }

    /// Short name used in JSON summaries (`query.target`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::FileName => "file",
            Self::DirName => "dir",
            Self::FuzzyPath => "fuzzy",
            Self::FuzzyFile => "fuzzy_file",
            Self::FuzzyDir => "fuzzy_dir",
        }
    }
}

/// Requested color policy (`--color` / `--no-color`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

impl From<ColorArg> for ColorMode {
    fn from(value: ColorArg) -> Self {
        match value {
            ColorArg::Auto => Self::Auto,
            ColorArg::Always => Self::Always,
            ColorArg::Never => Self::Never,
        }
    }
}

/// Fully resolved search options (a normalized [`SearchArgs`]).
#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub query: String,
    pub target: Target,
    pub regex: bool,
    pub ignore_case: bool,
    /// Search paths; empty with `!global` means `["."]`.
    pub paths: Vec<PathBuf>,
    pub global: bool,
    /// Normalized extensions (lowercase, no leading dot, deduplicated).
    pub ext: Vec<String>,
    pub hidden: bool,
    pub no_ignore: bool,
    pub include_sensitive: bool,
    pub follow_links: bool,
    /// Maximum file size in bytes; `0` = unlimited.
    pub max_file_size: u64,
    /// Worker threads; `0` = auto.
    pub threads: usize,
    /// Result limit; `0` = unlimited (fuzzy default 100 resolved from the CLI).
    pub limit: usize,
    pub context: usize,
    pub mode: SearchMode,
    pub json: bool,
    pub color: ColorMode,
    pub stats: bool,
}

impl SearchOptions {
    /// Resolve CLI arguments into normalized search options.
    pub fn from_cli(args: &SearchArgs) -> Result<Self> {
        let target = if args.fuzzy {
            if args.file {
                Target::FuzzyFile
            } else if args.dir {
                Target::FuzzyDir
            } else {
                Target::FuzzyPath
            }
        } else if args.file {
            Target::FileName
        } else if args.dir {
            Target::DirName
        } else {
            Target::Content
        };

        let limit = match (args.limit, target.is_fuzzy()) {
            (Some(limit), _) => limit,
            (None, true) => FUZZY_DEFAULT_LIMIT,
            (None, false) => 0,
        };

        let mut ext: Vec<String> = Vec::new();
        for raw in &args.ext {
            for part in raw.split(',') {
                if let Some(normalized) = normalize_ext(part)
                    && !ext.contains(&normalized)
                {
                    ext.push(normalized);
                }
            }
        }

        let paths = if args.global {
            Vec::new()
        } else if args.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            args.paths.clone()
        };

        let color = if args.no_color {
            ColorMode::Never
        } else {
            ColorMode::from(args.color)
        };

        Ok(Self {
            query: args.query.clone().unwrap_or_default(),
            target,
            regex: args.regex,
            ignore_case: args.ignore_case,
            paths,
            global: args.global,
            ext,
            hidden: args.hidden,
            no_ignore: args.no_ignore,
            include_sensitive: args.include_sensitive,
            follow_links: args.follow,
            max_file_size: args.max_file_size,
            threads: args.threads,
            limit,
            context: args.context,
            mode: SearchMode::from(args.mode),
            json: args.json,
            color,
            stats: args.stats,
        })
    }

    /// Validate option combinations that the CLI also enforces via clap.
    pub fn validate(&self) -> Result<()> {
        if self.query.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if self.query.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        if self.regex && self.target.is_fuzzy() {
            return Err(SeekError::InvalidArgs(
                "--regex cannot be combined with --fuzzy".to_string(),
            ));
        }
        if self.global && !self.paths.is_empty() {
            return Err(SeekError::InvalidArgs(
                "--global cannot be combined with PATH arguments".to_string(),
            ));
        }
        if self.context > 0 && self.target != Target::Content {
            return Err(SeekError::InvalidArgs(
                "--context is only supported for content searches".to_string(),
            ));
        }
        if self.target == Target::DirName && !self.ext.is_empty() {
            return Err(SeekError::InvalidArgs(
                "--ext cannot be combined with --dir".to_string(),
            ));
        }
        Ok(())
    }

    /// Effective worker count: `--threads N` clamped to 1..=256, or the auto
    /// default clamped to 1..=32.
    pub fn effective_threads(&self) -> usize {
        if self.threads > 0 {
            self.threads.clamp(1, MAX_THREADS)
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .clamp(1, MAX_AUTO_THREADS)
        }
    }

    /// Walk/scanner filter configuration derived from these options.
    pub fn filter_config(&self) -> FilterConfig {
        FilterConfig {
            hidden: self.hidden,
            no_ignore: self.no_ignore,
            include_sensitive: self.include_sensitive,
            follow_links: self.follow_links,
            max_file_size: self.max_file_size,
            ext: self.ext.clone(),
            threads: self.effective_threads(),
        }
    }

    /// True when the query can be answered by the persistent index (§2.7).
    ///
    /// Content queries must be case-sensitive literals of at least 3 bytes;
    /// name queries are always eligible; fuzzy path queries use the path table.
    pub(super) fn index_query_eligible(&self) -> bool {
        match self.target {
            Target::Content => !self.regex && !self.ignore_case && self.query.len() >= 3,
            Target::FileName | Target::DirName => true,
            Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => true,
        }
    }
}

fn normalize_ext(token: &str) -> Option<String> {
    let trimmed = token.trim();
    let trimmed = trimmed.strip_prefix('.').unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_from_cli_defaults_and_normalization() {
        use crate::cli::Cli;
        use clap::Parser;

        let cli = Cli::parse_from(["seek", "--ext", ".PHP, Ts", "--ext", "php", "needle"]).search;
        let opts = SearchOptions::from_cli(&cli).unwrap();
        assert_eq!(opts.query, "needle");
        assert_eq!(opts.target, Target::Content);
        assert!(!opts.regex && !opts.ignore_case);
        assert_eq!(opts.paths, vec![PathBuf::from(".")]);
        assert!(!opts.global);
        assert_eq!(opts.ext, vec!["php", "ts"]);
        assert_eq!(opts.max_file_size, 4 * 1024 * 1024);
        assert_eq!(opts.threads, 0);
        assert_eq!(opts.limit, 0);
        assert_eq!(opts.context, 0);
        assert_eq!(opts.mode, SearchMode::Auto);
        assert!(!opts.json && !opts.stats);
        assert_eq!(opts.color, ColorMode::Auto);
        opts.validate().unwrap();
        assert!((1..=MAX_AUTO_THREADS).contains(&opts.effective_threads()));
    }

    #[test]
    fn options_from_cli_targets_and_fuzzy_limit() {
        use crate::cli::Cli;
        use clap::Parser;

        let parse = |args: &[&str]| {
            Cli::parse_from(std::iter::once("seek").chain(args.iter().copied())).search
        };
        let fuzzy = SearchOptions::from_cli(&parse(&["--fuzzy", "abc"])).unwrap();
        assert_eq!(fuzzy.target, Target::FuzzyPath);
        assert_eq!(fuzzy.limit, 100);
        let fuzzy_file = SearchOptions::from_cli(&parse(&["--fuzzy", "--file", "abc"])).unwrap();
        assert_eq!(fuzzy_file.target, Target::FuzzyFile);
        assert_eq!(fuzzy_file.limit, 100);
        let fuzzy_dir = SearchOptions::from_cli(&parse(&["--fuzzy", "--dir", "abc"])).unwrap();
        assert_eq!(fuzzy_dir.target, Target::FuzzyDir);

        // --limit 0 with --fuzzy means unlimited; an explicit limit wins.
        let unlimited =
            SearchOptions::from_cli(&parse(&["--fuzzy", "--limit", "0", "abc"])).unwrap();
        assert_eq!(unlimited.limit, 0);
        let limited = SearchOptions::from_cli(&parse(&["--fuzzy", "--limit", "7", "abc"])).unwrap();
        assert_eq!(limited.limit, 7);

        assert_eq!(
            SearchOptions::from_cli(&parse(&["--file", "abc"]))
                .unwrap()
                .target,
            Target::FileName
        );
        assert_eq!(
            SearchOptions::from_cli(&parse(&["--dir", "abc"]))
                .unwrap()
                .target,
            Target::DirName
        );
        assert_eq!(
            SearchOptions::from_cli(&parse(&["--limit", "5", "abc"]))
                .unwrap()
                .limit,
            5
        );
    }

    #[test]
    fn options_filter_config_and_validate() {
        use crate::cli::Cli;
        use clap::Parser;

        let cli = Cli::parse_from([
            "seek",
            "--threads",
            "3",
            "--hidden",
            "--no-ignore",
            "--include-sensitive",
            "--follow",
            "--max-file-size",
            "1K",
            "--ext",
            ".RS",
            "q",
        ])
        .search;
        let opts = SearchOptions::from_cli(&cli).unwrap();
        assert_eq!(opts.effective_threads(), 3);
        let filter = opts.filter_config();
        assert!(
            filter.hidden && filter.no_ignore && filter.include_sensitive && filter.follow_links
        );
        assert_eq!(filter.max_file_size, 1024);
        assert_eq!(filter.ext, vec!["rs"]);
        assert_eq!(filter.threads, 3);

        // --no-color wins over the default color mode; color never is explicit.
        let cli = Cli::parse_from(["seek", "--no-color", "q"]).search;
        assert_eq!(
            SearchOptions::from_cli(&cli).unwrap().color,
            ColorMode::Never
        );
        let cli = Cli::parse_from(["seek", "--color", "always", "q"]).search;
        assert_eq!(
            SearchOptions::from_cli(&cli).unwrap().color,
            ColorMode::Always
        );

        // Programmatic validation catches combinations clap also rejects.
        let mut bad = opts.clone();
        bad.query = String::new();
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.query = "a\nb".to_string();
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::FuzzyFile;
        bad.regex = true;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::FileName;
        bad.context = 1;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.global = true;
        assert!(bad.validate().is_err());
        let mut bad = opts.clone();
        bad.target = Target::DirName;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn search_mode_parsing_round_trip() {
        assert_eq!(SearchMode::Auto.as_str(), "auto");
        assert_eq!(
            serde_json::to_string(&SearchMode::Indexed).unwrap(),
            "\"indexed\""
        );
        assert_eq!(ExecMode::IndexedScan.as_str(), "indexed+scan");
    }
}
