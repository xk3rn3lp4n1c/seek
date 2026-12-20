//! Sensitive-name lists, default-skip directories and basename predicates.

use std::path::Path;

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
