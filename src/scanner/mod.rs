//! Filesystem traversal, candidate classification and the shared content-matching routine.
//!
//! One walker configuration is used by direct scans, index builds and reconcile.
//! The `ignore` crate applies hidden filtering and ignore files (`.seekignore` >
//! `.ignore` > `.gitignore` > `.git/info/exclude` > global gitignore); our
//! `filter_entry` predicate prunes policy-level entries (sensitive paths,
//! default-skip directories, symlinks, non-regular files, extension mismatches,
//! oversized files). Everything else (binary probe, unreadable files) is handled
//! when opening a candidate in [`read_candidate`].

pub mod content;
pub mod scan;
pub mod walk;

pub use content::{FileItem, FileSearchOutcome, search_content};
pub use scan::{LimitState, ScanContext, ScanOutcome, scan_parallel};
pub use walk::{
    BINARY_PROBE_LEN, FileContent, SkipReason, SkipReasonOrIo, WalkCounters, classify_entry,
    file_ext, mtime_ns, read_candidate, walk_builder, walk_builder_counted,
};

pub(crate) use walk::configure_walk_builder;
pub(crate) use walk::{clean_display_prefix, join_display};
