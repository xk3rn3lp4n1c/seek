//! `seek index ...` command implementations.

use crate::cli::IndexAction;
use crate::config::AppPaths;
use crate::error::Result;

mod add;
mod clear;
mod list;
mod rebuild;
mod remove;
mod status;

use add::index_add;
use clear::index_clear;
use list::index_list;
use rebuild::index_rebuild;
use remove::index_remove;
use status::index_status;

/// Execute a `seek index ...` subcommand and return the process exit code.
pub fn run_command(action: &IndexAction) -> Result<i32> {
    let result = match action {
        IndexAction::Add { paths, policy } => index_add(paths, policy),
        IndexAction::List { json } => index_list(*json),
        IndexAction::Status { path, json } => index_status(path.as_deref(), *json),
        IndexAction::Rebuild { path, policy } => index_rebuild(path.as_deref(), policy),
        IndexAction::Remove { paths, yes } => index_remove(paths, *yes),
        IndexAction::Clear { yes } => index_clear(*yes),
    };
    // Mutating commands notify a running daemon best-effort (architecture §2.6,
    // §8: `reload` after add/rebuild/remove/clear). Failures are ignored.
    if result.is_ok()
        && matches!(
            action,
            IndexAction::Add { .. }
                | IndexAction::Rebuild { .. }
                | IndexAction::Remove { .. }
                | IndexAction::Clear { .. }
        )
        && let Ok(paths) = AppPaths::resolve()
    {
        crate::daemon::notify_reload(&paths);
    }
    result
}
