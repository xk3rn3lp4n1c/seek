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

mod filter;
mod lists;
#[cfg(test)]
mod tests;

pub use filter::{FilterConfig, IndexPolicy, PathFilter};
pub use lists::{
    DEFAULT_SKIP_DIRS, ENV_ALLOWED_SUFFIXES, INCLUDE_SENSITIVE_WARNING, SENSITIVE_DIRS,
    SENSITIVE_FILE_NAMES, SENSITIVE_FILE_SUFFIXES, SENSITIVE_KEY_PREFIXES,
    is_default_skip_dir_name, is_default_skip_rel, is_sensitive_dir_name, is_sensitive_file_name,
    is_sensitive_rel,
};
