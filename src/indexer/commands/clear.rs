//! `seek index clear` implementation.

use std::io::IsTerminal;

use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::storage::lock::{DEFAULT_LOCK_TIMEOUT, RegistryLock, RootLock};
use crate::storage::registry::{EnrolledRoot, Registry};

use super::super::shared::{confirm, remove_dir_if_exists, report_error};

pub(super) fn index_clear(yes: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    if !yes && !std::io::stdin().is_terminal() {
        return Err(SeekError::InvalidArgs(
            "--yes is required when stdin is not a terminal".to_string(),
        ));
    }
    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let roots: Vec<EnrolledRoot> = registry.sorted_by_path().into_iter().cloned().collect();
    if roots.is_empty() {
        return Ok(0);
    }
    if !yes {
        let prompt = format!(
            "Remove all {} enrolled roots and their indexes? [y/N]",
            roots.len()
        );
        if !confirm(&prompt)? {
            return Ok(1);
        }
    }
    let mut failed = false;
    let mut removed = 0usize;
    // Roots whose lock could not be taken or whose directory could not be
    // removed stay enrolled (and are persisted) so the registry never loses
    // entries whose index still exists.
    let mut kept: Vec<EnrolledRoot> = Vec::new();
    for root in &roots {
        let Some(id) = root.root_id() else {
            failed = true;
            kept.push(root.clone());
            continue;
        };
        let lock = match RootLock::acquire_for(&paths, id, &root.path_buf(), DEFAULT_LOCK_TIMEOUT) {
            Ok(lock) => lock,
            Err(err) => {
                report_error(&err);
                failed = true;
                kept.push(root.clone());
                continue;
            }
        };
        let root_dir = paths.root_dir(&id);
        let removal = remove_dir_if_exists(&root_dir);
        drop(lock);
        match removal {
            Ok(()) => removed += 1,
            Err(source) => {
                report_error(&SeekError::Io {
                    path: root_dir,
                    source,
                });
                failed = true;
                kept.push(root.clone());
            }
        }
    }
    registry.roots = kept;
    if let Err(err) = registry.save(&paths) {
        report_error(&err);
        failed = true;
    }
    drop(registry_lock);
    println!("Cleared {removed} enrolled roots");
    Ok(if failed { 2 } else { 0 })
}
