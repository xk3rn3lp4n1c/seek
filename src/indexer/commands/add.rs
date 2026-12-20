//! `seek index add` implementation.

use std::path::{Path, PathBuf};

use crate::cli::IndexPolicyArgs;
use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;
use crate::storage::RootId;
use crate::storage::lock::{DEFAULT_LOCK_TIMEOUT, RegistryLock, RootLock};
use crate::storage::registry::{EnrolledRoot, Registry};

use super::super::build::BuildProgress;
use super::super::shared::{
    ProgressLine, build_enrolled_root, canonicalize_arg, effective_threads, format_indexed_line,
    report_error, warn_include_sensitive,
};

// ── index add ───────────────────────────────────────────────────────────────

pub(super) fn index_add(args: &[PathBuf], policy_args: &IndexPolicyArgs) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    paths.ensure_layout()?;
    let policy = IndexPolicy::from_args(policy_args);
    let threads = effective_threads(policy_args.threads);
    warn_include_sensitive(&policy);

    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let mut failed = false;

    for arg in args {
        match add_one(&paths, &mut registry, arg, &policy, threads) {
            Ok(line) => println!("{line}"),
            Err(err) => {
                report_error(&err);
                failed = true;
            }
        }
    }
    drop(registry_lock);
    Ok(if failed { 2 } else { 0 })
}

fn add_one(
    paths: &AppPaths,
    registry: &mut Registry,
    arg: &Path,
    policy: &IndexPolicy,
    threads: usize,
) -> Result<String> {
    let canonical = canonicalize_arg(arg)?;
    let metadata = std::fs::metadata(&canonical).map_err(|source| SeekError::Io {
        path: arg.to_path_buf(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(SeekError::InvalidArgs(format!(
            "not a directory: {}",
            canonical.display()
        )));
    }
    if let Some(conflict) = registry.conflict_with(&canonical) {
        return Err(SeekError::InvalidArgs(format!(
            "root '{}' conflicts with enrolled root '{}' (roots must not be equal, nested, or containing)",
            canonical.display(),
            conflict.path
        )));
    }
    let id = RootId::from_path(&canonical);
    if registry.find_by_id(id).is_some() {
        return Err(SeekError::InvalidArgs(format!(
            "root '{}' is already enrolled",
            canonical.display()
        )));
    }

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

    // Register only after the first generation has been published successfully.
    registry.roots.push(EnrolledRoot {
        id: id.to_hex(),
        path: canonical.to_string_lossy().into_owned(),
        name: Registry::name_for_path(&canonical),
        added_at_unix_ms: crate::storage::now_unix_ms(),
    });
    registry.save(paths)?;
    drop(lock);
    Ok(format_indexed_line(&canonical, id, &report))
}
