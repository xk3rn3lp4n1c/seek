//! Temporary directories, atomic publish and garbage collection.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::create_private_dir_all;
use crate::error::Result;

use super::super::{rename_retry, sync_dir, write_atomic};
use super::meta::{CURRENT_FILE, GEN_PREFIX, gen_dir_name, gen_tmp_dir_name, parse_gen_dir_name};

/// Remove stale `*.tmp` entries left behind by crashed builds.
pub fn cleanup_tmp(root_dir: &Path) -> usize {
    let mut removed = 0usize;
    let Ok(entries) = fs::read_dir(root_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".tmp") {
            let path = entry.path();
            let ok = match entry.file_type() {
                Ok(ty) if ty.is_dir() => fs::remove_dir_all(&path).is_ok(),
                _ => fs::remove_file(&path).is_ok(),
            };
            if ok {
                removed += 1;
            }
        }
    }
    removed
}

/// Create the private temporary directory for building `generation`.
///
/// Stale `*.tmp` siblings are removed first (the caller holds the root lock).
pub fn begin_tmp(root_dir: &Path, generation: u64) -> Result<PathBuf> {
    create_private_dir_all(root_dir)?;
    cleanup_tmp(root_dir);
    let tmp = root_dir.join(gen_tmp_dir_name(generation));
    if tmp.exists() {
        let _ = remove_path(&tmp);
    }
    create_private_dir_all(&tmp)?;
    Ok(tmp)
}

/// Publish a fully written temporary generation and update `current`.
///
/// The caller must hold the root writer lock. Steps: fsync the tmp directory,
/// rename to `gen-N`, atomically replace `current`, then garbage-collect old
/// generations (keeping the new current and the previous one).
pub fn publish(root_dir: &Path, generation: u64, tmp_dir: &Path) -> Result<()> {
    let final_dir = root_dir.join(gen_dir_name(generation));
    if final_dir.exists() {
        let _ = remove_path(&final_dir);
    }
    // Files were synced by their writers; make the directory entries durable too.
    let _ = sync_dir(tmp_dir);
    rename_retry(tmp_dir, &final_dir)?;
    let _ = sync_dir(root_dir);

    // Atomically update the `current` pointer (`current.tmp` -> `current`).
    write_atomic(
        &root_dir.join(CURRENT_FILE),
        format!("{generation}\n").as_bytes(),
    )?;

    gc(root_dir, generation);
    Ok(())
}

/// Garbage-collect generations, keeping `current` and the previous one.
pub fn gc(root_dir: &Path, current: u64) {
    let Ok(entries) = fs::read_dir(root_dir) else {
        return;
    };
    let mut previous: Option<u64> = None;
    let mut generations: Vec<u64> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(generation) = parse_gen_dir_name(name) {
            generations.push(generation);
        }
    }
    for &generation in &generations {
        if generation < current && previous.is_none_or(|prev| generation > prev) {
            previous = Some(generation);
        }
    }
    for entry in fs::read_dir(root_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(generation) = parse_gen_dir_name(name) {
            if generation == current || Some(generation) == previous {
                continue;
            }
            let _ = remove_path(&entry.path());
        } else if name.starts_with(GEN_PREFIX) && name.ends_with(".tmp") {
            let _ = remove_path(&entry.path());
        }
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}
