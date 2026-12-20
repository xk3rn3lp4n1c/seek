//! Index building, reconciliation and `seek index ...` management commands
//! (architecture §2.6, §5, §6.1, §6.3).
//!
//! Contract consumed by WP3 (daemon) and WP4 (TUI):
//! - [`build_index`] / [`IndexBuildOptions`] / [`BuildReport`]
//! - [`mod@reconcile`] / [`ReconcileDiff`] / [`LiveEntry`] / [`Scope`]
//! - [`run_command`] implementing `index add|list|status|rebuild|remove|clear`

pub mod build;
mod commands;
mod inspect;
pub mod reconcile;
mod scope;
mod shared;

pub use crate::policy::IndexPolicy;
pub use build::{BuildProgress, BuildReport, IndexBuildOptions, build_index};
pub use commands::run_command;
pub use reconcile::{LiveEntry, RACY_MARGIN_NS, ReconcileDiff, reconcile};
pub use scope::{Scope, scope_for_path};
pub use shared::{build_enrolled_root, format_indexed_line};
