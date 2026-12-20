//! `seek index remove` implementation.

use std::io::IsTerminal;
use std::path::PathBuf;

use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::output::escape_text;
use crate::storage::lock::{DEFAULT_LOCK_TIMEOUT, RegistryLock, RootLock};
use crate::storage::registry::Registry;

use super::super::shared::{confirm, remove_dir_if_exists, report_error};

pub(super) fn index_remove(selectors: &[PathBuf], yes: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    if !yes && !std::io::stdin().is_terminal() {
        return Err(SeekError::InvalidArgs(
            "--yes is required when stdin is not a terminal".to_string(),
        ));
    }
    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let mut failed = false;
    let mut declined = false;
    let mut removed_any = false;

    for selector in selectors {
        let root = match registry.resolve_selector(selector) {
            Ok(root) => root.clone(),
            Err(err) => {
                report_error(&err);
                failed = true;
                continue;
            }
        };
        if !yes {
            let prompt = format!(
                "Remove index for {} (id {})? [y/N]",
                escape_text(&root.path),
                escape_text(&root.id)
            );
            match confirm(&prompt) {
                Ok(true) => {}
                Ok(false) => {
                    declined = true;
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        let Some(id) = root.root_id() else {
            eprintln!("error: invalid root id {}", escape_text(&root.id));
            failed = true;
            continue;
        };
        let lock = match RootLock::acquire_for(&paths, id, &root.path_buf(), DEFAULT_LOCK_TIMEOUT) {
            Ok(lock) => lock,
            Err(err) => {
                report_error(&err);
                failed = true;
                continue;
            }
        };
        let root_dir = paths.root_dir(&id);
        let removal = remove_dir_if_exists(&root_dir);
        drop(lock);
        if let Err(source) = removal {
            // Keep the registry entry when its index directory could not be
            // removed so the registry still reflects the root.
            report_error(&SeekError::Io {
                path: root_dir,
                source,
            });
            failed = true;
            continue;
        }
        // Remove from memory only after the directory is gone; persisted once
        // after the loop so a failed removal never drops an entry.
        registry.roots.retain(|entry| entry.id != root.id);
        removed_any = true;
        println!(
            "Removed {} (id {})",
            escape_text(&root.path),
            escape_text(&root.id)
        );
    }
    if removed_any && let Err(err) = registry.save(&paths) {
        report_error(&err);
        failed = true;
    }
    drop(registry_lock);
    Ok(if failed {
        2
    } else if declined {
        1
    } else {
        0
    })
}
