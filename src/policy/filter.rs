//! Traversal-filter configuration, index policy and candidate path filter.

use std::path::Path;

use ignore::{IncrementalIgnore, WalkBuilder};
use serde::{Deserialize, Serialize};

use crate::cli::IndexPolicyArgs;
use crate::config::DEFAULT_MAX_FILE_SIZE;
use crate::error::{Result, SeekError};

use super::lists::{is_default_skip_rel, is_sensitive_rel};

/// Traversal-filter configuration shared by scans, indexing and reconcile.
///
/// Mirrors the filter-relevant fields of [`crate::search::SearchOptions`] (and
/// [`IndexPolicy`]). `ext` entries are lowercase without a leading dot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterConfig {
    pub hidden: bool,
    pub no_ignore: bool,
    pub include_sensitive: bool,
    pub follow_links: bool,
    pub max_file_size: u64,
    pub ext: Vec<String>,
    pub threads: usize,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            hidden: false,
            no_ignore: false,
            include_sensitive: false,
            follow_links: false,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            ext: Vec::new(),
            threads: 1,
        }
    }
}

/// Index policy options stored in `meta.json` (architecture §2.2 / §5.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPolicy {
    pub hidden: bool,
    pub no_ignore: bool,
    pub include_sensitive: bool,
    pub follow_links: bool,
    pub max_file_size: u64,
}

impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            hidden: false,
            no_ignore: false,
            include_sensitive: false,
            follow_links: false,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
        }
    }
}

impl IndexPolicy {
    /// Build a policy from the `index add` / `index rebuild` CLI flags.
    pub fn from_args(args: &IndexPolicyArgs) -> Self {
        Self {
            hidden: args.hidden,
            no_ignore: args.no_ignore,
            include_sensitive: args.include_sensitive,
            follow_links: args.follow,
            max_file_size: args.max_file_size,
        }
    }

    /// Convert to a walk filter configuration (extension filter empty for indexes).
    pub fn filter_config(&self, threads: usize) -> FilterConfig {
        FilterConfig {
            hidden: self.hidden,
            no_ignore: self.no_ignore,
            include_sensitive: self.include_sensitive,
            follow_links: self.follow_links,
            max_file_size: self.max_file_size,
            ext: Vec::new(),
            threads,
        }
    }
}

/// Re-filter a known root-relative candidate path without walking the filesystem.
///
/// Used by indexed execution and daemon batches: policy checks on the relative
/// path components (sensitive, default-skip dirs) run first, then the `ignore`
/// matchers loaded by [`ignore::IncrementalIgnore`] apply hidden detection and
/// `.seekignore` / `.ignore` / `.gitignore` / excludes in the same precedence
/// order as a traversal.
///
/// The ignore matchers are a snapshot at directory granularity: ignore files
/// loaded once are cached for the lifetime of the filter and are not re-read.
pub struct PathFilter {
    matcher: IncrementalIgnore,
    cfg: FilterConfig,
}

impl PathFilter {
    /// Build a filter for `root` (a directory) with the given filter config.
    pub fn new(root: &Path, cfg: &FilterConfig) -> Result<Self> {
        let mut builder = WalkBuilder::new(root);
        crate::scanner::configure_walk_builder(&mut builder, root, cfg);
        let mut matchers = builder.build_matchers().into_iter();
        let matcher = matchers.next().ok_or_else(|| {
            SeekError::Other("failed to build ignore matchers for root".to_string())
        })?;
        Ok(Self {
            matcher,
            cfg: cfg.clone(),
        })
    }

    /// Cheap per-thread clone (the incremental matcher is cloneable).
    pub fn clone_for_thread(&self) -> Self {
        Self {
            matcher: self.matcher.clone(),
            cfg: self.cfg.clone(),
        }
    }

    /// True when `rel` (root-relative) is allowed by the policy.
    pub fn allows(&mut self, rel: &Path, is_dir: bool) -> bool {
        if !self.cfg.include_sensitive && is_sensitive_rel(rel, is_dir) {
            return false;
        }
        if !self.cfg.no_ignore && is_default_skip_rel(rel, is_dir) {
            return false;
        }
        !self.matcher.matched(rel, is_dir).is_ignore()
    }
}
