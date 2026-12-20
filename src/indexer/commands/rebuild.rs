//! `seek index rebuild` implementation.

use std::path::Path;

use crate::cli::IndexPolicyArgs;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;
use crate::storage::lock::{DEFAULT_LOCK_TIMEOUT, RootLock};
use crate::storage::registry::{EnrolledRoot, Registry};

use super::super::build::BuildProgress;
use super::super::shared::{
    ProgressLine, build_enrolled_root, effective_threads, format_indexed_line, report_error,
    warn_include_sensitive,
};

// ── index rebuild ───────────────────────────────────────────────────────────

pub(super) fn index_rebuild(path: Option<&Path>, policy_args: &IndexPolicyArgs) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    paths.ensure_layout()?;
    let registry = Registry::load(&paths)?;
    let selected: Vec<EnrolledRoot> = match path {
        Some(selector) => vec![registry.resolve_selector(selector)?.clone()],
        None => registry.sorted_by_path().into_iter().cloned().collect(),
    };
    let policy = IndexPolicy::from_args(policy_args);
    let threads = effective_threads(policy_args.threads);
    warn_include_sensitive(&policy);
    let mut failed = false;
    for root in selected {
        match rebuild_one(&paths, &root, &policy, threads) {
            Ok(line) => println!("{line}"),
            Err(err) => {
                report_error(&err);
                failed = true;
            }
        }
    }
    Ok(if failed { 2 } else { 0 })
}

fn rebuild_one(
    paths: &AppPaths,
    root: &EnrolledRoot,
    policy: &IndexPolicy,
    threads: usize,
) -> Result<String> {
    let id = root
        .root_id()
        .ok_or_else(|| SeekError::Other(format!("invalid root id {}", root.id)))?;
    let canonical = root.path_buf();
    let lock = RootLock::acquire_for(paths, id, &canonical, DEFAULT_LOCK_TIMEOUT)?;
    let progress = ProgressLine::new(canonical.display().to_string());
    let report = {
        let callback = |update: BuildProgress| progress.update(update);
        build_enrolled_root(
            paths,
            &canonical,
            id,
            policy,
            threads,
            "cli",
            Some(&callback),
        )?
    };
    drop(progress);
    drop(lock);
    Ok(format_indexed_line(&canonical, id, &report))
}
