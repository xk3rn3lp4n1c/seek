//! Traversal policy: sensitive paths, default-skip directories, ignore/extension
//! filters and candidate re-filtering without walking (`PathFilter`).
//!
//! Classification precedence (architecture §4, first hit wins):
//!
//! 1. `Sensitive` — sensitive directory (prunes) or sensitive file basename,
//!    unless `include_sensitive`.
//! 2. hidden — handled by the `ignore` crate (`hidden(!hidden)`).
//! 3. `DefaultDir` — directory basename in the default-skip list, unless `no_ignore`.
//! 4. ignore files — `.seekignore` (highest) > `.ignore` > `.gitignore` >
//!    `.git/info/exclude` > global gitignore (handled by the `ignore` crate).
//! 5. `Symlink` — entry is a symlink and `!follow_links`.
//! 6. `NonRegular` — not a regular file or directory (FIFO, socket, device).
//! 7. `Ext` — files only, when an extension filter is active.
//! 8. `TooLarge` — file length exceeds `max_file_size` (when non-zero).

use std::path::Path;

use ignore::{IncrementalIgnore, WalkBuilder};
use serde::{Deserialize, Serialize};

use crate::cli::IndexPolicyArgs;
use crate::config::DEFAULT_MAX_FILE_SIZE;
use crate::error::{Result, SeekError};

/// Warning printed once on stderr when `--include-sensitive` is active.
pub const INCLUDE_SENSITIVE_WARNING: &str = "--include-sensitive: searching files normally excluded (.env*, *.pem, *.key, id_rsa*, .ssh/, …); results may contain secrets";

/// Sensitive directory names (case-sensitive basename match). Pruned even with
/// `--hidden` / `--no-ignore`; re-enabled only by `--include-sensitive`.
pub const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".1password",
    ".secrets",
    ".pki",
    ".terraform.d",
    "Keychains",
];

/// Sensitive file basenames (exact match).
pub const SENSITIVE_FILE_NAMES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".htpasswd",
    ".pgpass",
    ".my.cnf",
    ".git-credentials",
    ".bash_history",
    ".zsh_history",
    ".python_history",
    ".history",
    "credentials",
    "credentials.json",
    "credentials.yml",
    "credentials.yaml",
    "secrets.yml",
    "secrets.yaml",
    "secrets.json",
    "service-account.json",
];

/// Sensitive file suffixes (`*.pem`, `*.key`, ...).
pub const SENSITIVE_FILE_SUFFIXES: &[&str] = &[
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".kdbx",
    ".ppk",
];

/// Sensitive key basename prefixes (`id_rsa*`, ...), except `*.pub`.
pub const SENSITIVE_KEY_PREFIXES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];

/// `.env.*` suffixes that are templates and therefore not sensitive.
pub const ENV_ALLOWED_SUFFIXES: &[&str] = &["example", "sample", "template", "dist", "defaults"];

/// Default-skip directories (VCS, build output, dependencies). Disabled by `--no-ignore`.
pub const DEFAULT_SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".idea",
    ".vscode",
    "node_modules",
    "bower_components",
    "vendor",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".output",
    ".cache",
    ".parcel-cache",
    ".turbo",
    ".gradle",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".terraform",
    "Pods",
    "DerivedData",
    ".dart_tool",
    "coverage",
    ".nyc_output",
    "obj",
    "_build",
    "deps",
    "elm-stuff",
    ".elixir_ls",
];

/// True when `name` is a sensitive directory basename (case-sensitive).
pub fn is_sensitive_dir_name(name: &str) -> bool {
    SENSITIVE_DIRS.contains(&name)
}

/// True when `name` is a sensitive file basename.
///
/// Rules: `.env` and `.env.*` except template suffixes; `*.pem`, `*.key`,
/// `*.p12`, `*.pfx`, `*.jks`, `*.keystore`, `*.kdbx`, `*.ppk`; `id_rsa*`,
/// `id_dsa*`, `id_ecdsa*`, `id_ed25519*` except `*.pub`; and an explicit list
/// of credential/history files (see [`SENSITIVE_FILE_NAMES`]).
pub fn is_sensitive_file_name(name: &str) -> bool {
    if name == ".env" {
        return true;
    }
    if let Some(rest) = name.strip_prefix(".env.") {
        return !ENV_ALLOWED_SUFFIXES.contains(&rest);
    }
    if SENSITIVE_FILE_NAMES.contains(&name) {
        return true;
    }
    if SENSITIVE_FILE_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix))
    {
        return true;
    }
    if SENSITIVE_KEY_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        && !name.ends_with(".pub")
    {
        return true;
    }
    false
}

/// True when `name` is a default-skip directory basename (case-sensitive).
pub fn is_default_skip_dir_name(name: &str) -> bool {
    DEFAULT_SKIP_DIRS.contains(&name)
}

/// True when any component of `rel` names a sensitive directory, or the final
/// component names a sensitive file (when `!is_dir`).
pub fn is_sensitive_rel(rel: &Path, is_dir: bool) -> bool {
    let mut components = rel.components().peekable();
    while let Some(component) = components.next() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let Some(name) = name.to_str() else {
            continue;
        };
        if components.peek().is_some() {
            // Every non-final component is a directory.
            if is_sensitive_dir_name(name) {
                return true;
            }
        } else if is_dir {
            if is_sensitive_dir_name(name) {
                return true;
            }
        } else if is_sensitive_file_name(name) {
            return true;
        }
    }
    false
}

/// True when any component of `rel` is a default-skip directory name (the final
/// component only counts when it is a directory).
pub fn is_default_skip_rel(rel: &Path, is_dir: bool) -> bool {
    let mut components = rel.components().peekable();
    while let Some(component) = components.next() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let Some(name) = name.to_str() else {
            continue;
        };
        let is_directory_component = components.peek().is_some() || is_dir;
        if is_directory_component && is_default_skip_dir_name(name) {
            return true;
        }
    }
    false
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_file_rules() {
        for name in [
            ".env",
            ".env.local",
            ".env.production",
            "server.pem",
            "tls.key",
            "bundle.p12",
            "bundle.pfx",
            "store.jks",
            "store.keystore",
            "vault.kdbx",
            "putty.ppk",
            "id_rsa",
            "id_rsa_old",
            "id_ed25519",
            "id_ecdsa",
            "id_dsa",
            ".netrc",
            "_netrc",
            ".npmrc",
            ".pypirc",
            ".htpasswd",
            ".pgpass",
            ".my.cnf",
            ".git-credentials",
            ".bash_history",
            ".zsh_history",
            ".python_history",
            ".history",
            "credentials",
            "credentials.json",
            "credentials.yml",
            "credentials.yaml",
            "secrets.yml",
            "secrets.yaml",
            "secrets.json",
            "service-account.json",
        ] {
            assert!(is_sensitive_file_name(name), "{name} should be sensitive");
        }
    }

    #[test]
    fn sensitive_file_exceptions() {
        for name in [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".env.dist",
            ".env.defaults",
            "id_rsa.pub",
            "id_ed25519.pub",
            "id_dsa.pub",
            "id_ecdsa.pub",
            "credentials.txt",
            "secrets.txt",
            "main.rs",
            "env",
        ] {
            assert!(
                !is_sensitive_file_name(name),
                "{name} should not be sensitive"
            );
        }
        assert!(is_sensitive_file_name(".env.example.local"));
    }

    #[test]
    fn sensitive_dir_rules() {
        for name in [".ssh", ".gnupg", ".aws", ".kube", ".docker", "Keychains"] {
            assert!(is_sensitive_dir_name(name), "{name} should be sensitive");
        }
        assert!(!is_sensitive_dir_name("keychains"));
        assert!(!is_sensitive_dir_name(".SSH"));
    }

    #[test]
    fn sensitive_rel_checks_every_component() {
        assert!(is_sensitive_rel(Path::new(".ssh/id_rsa"), false));
        assert!(is_sensitive_rel(Path::new("home/.aws/credentials"), false));
        assert!(is_sensitive_rel(Path::new("proj/.ssh"), true));
        assert!(is_sensitive_rel(Path::new(".env"), false));
        assert!(!is_sensitive_rel(Path::new("src/.env.example"), false));
        assert!(!is_sensitive_rel(Path::new("src/main.rs"), false));
        // A file (not a directory) named like a sensitive directory is allowed.
        assert!(!is_sensitive_rel(Path::new(".ssh"), false));
    }

    #[test]
    fn default_skip_applies_to_directories_only() {
        assert!(is_default_skip_rel(Path::new("node_modules"), true));
        assert!(is_default_skip_rel(Path::new("a/node_modules/b.js"), false));
        assert!(!is_default_skip_rel(Path::new("node_modules"), false));
        assert!(!is_default_skip_rel(Path::new("src/target.rs"), false));
    }

    #[test]
    fn default_skip_lists_expected_entries() {
        for name in [
            ".git",
            ".hg",
            ".svn",
            "node_modules",
            "vendor",
            "target",
            "dist",
            "build",
            "__pycache__",
            "Pods",
            "DerivedData",
        ] {
            assert!(is_default_skip_dir_name(name), "{name} should be skipped");
        }
        assert!(!is_default_skip_dir_name("src"));
    }
}
