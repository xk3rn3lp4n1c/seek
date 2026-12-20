//! Applying debounced changes and rescoping to the live filesystem.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::error::Result;
use crate::indexer::LiveEntry;
use crate::policy::{FilterConfig, PathFilter};
use crate::scanner::{self, SkipReason, SkipReasonOrIo};
use crate::search::trigram::extract_trigrams;
use crate::storage::{path_to_rel_bytes, rel_bytes_to_path, validate_rel_path};
use crate::watcher::debounce::ChangeKind;

use super::in_subtree;
use super::state::{LiveDoc, MemoryIndex};

struct LiveWalk {
    files: Vec<LiveEntry>,
    dirs: Vec<Vec<u8>>,
}

impl MemoryIndex {
    /// Returns the number of document/directory mutations performed (0 when
    /// the batch had no effect on the index).
    pub fn apply_changes(
        &mut self,
        root_abs: &Path,
        changes: &[(PathBuf, ChangeKind)],
    ) -> Result<u64> {
        if changes
            .iter()
            .any(|(_, kind)| matches!(kind, ChangeKind::RescanRoot))
        {
            return self.rescan_scope(root_abs, None);
        }
        let cfg = self.policy.filter_config(1);
        let mut applied = 0u64;
        let mut rescan_prefixes: Vec<Vec<u8>> = Vec::new();

        for (_, kind) in changes {
            if let ChangeKind::RescanDir(dir) = kind {
                let prefix = path_to_rel_bytes(dir);
                if prefix.is_empty() {
                    return self.rescan_scope(root_abs, None);
                }
                applied += self.rescan_scope(root_abs, Some(&prefix))?;
                rescan_prefixes.push(prefix);
            }
        }

        let mut filter = PathFilter::new(root_abs, &cfg)?;
        for (rel, kind) in changes {
            match kind {
                ChangeKind::RescanDir(_) | ChangeKind::RescanRoot => continue,
                ChangeKind::Upsert | ChangeKind::Remove => {}
            }
            let rel_bytes = path_to_rel_bytes(rel);
            if rel_bytes.is_empty() {
                applied += self.rescan_scope(root_abs, None)?;
                continue;
            }
            if rescan_prefixes
                .iter()
                .any(|prefix| in_subtree(&rel_bytes, prefix))
            {
                continue;
            }
            match kind {
                ChangeKind::Upsert => {
                    applied += self.upsert_rel_bytes(root_abs, &rel_bytes, &mut filter);
                }
                ChangeKind::Remove => {
                    applied += self.remove_subtree(&rel_bytes);
                }
                ChangeKind::RescanDir(_) | ChangeKind::RescanRoot => {}
            }
        }
        Ok(applied)
    }

    /// Remove a document by path (does not touch sub-paths).
    pub(crate) fn remove_exact(&mut self, rel: &[u8]) -> bool {
        self.docs.remove(rel).is_some()
    }

    /// Remove a document and any documents/directories at or below `rel`.
    /// Returns the number of removed documents plus directories.
    pub(crate) fn remove_subtree(&mut self, rel: &[u8]) -> u64 {
        let mut removed = 0u64;
        let stale_docs: Vec<Vec<u8>> = self
            .docs
            .keys()
            .filter(|path| in_subtree(path, rel))
            .cloned()
            .collect();
        for path in stale_docs {
            if self.docs.remove(&path).is_some() {
                removed += 1;
            }
        }
        let stale_dirs: Vec<Vec<u8>> = self
            .dirs
            .iter()
            .filter(|path| in_subtree(path, rel))
            .cloned()
            .collect();
        for path in stale_dirs {
            if self.dirs.remove(&path) {
                removed += 1;
            }
        }
        removed
    }

    /// Remove one directory entry (used when applying a reconcile diff).
    pub(crate) fn remove_dir(&mut self, rel: &[u8]) -> bool {
        self.dirs.remove(rel)
    }

    /// Insert one directory entry (used when applying a reconcile diff).
    pub(crate) fn insert_dir(&mut self, rel: &[u8]) -> bool {
        self.dirs.insert(rel.to_vec())
    }

    /// Insert or replace a document from `rel` bytes, reading the file via the
    /// index policy and `filter`. Returns 0 or 1 document mutations.
    pub(crate) fn upsert_rel_bytes(
        &mut self,
        root_abs: &Path,
        rel_bytes: &[u8],
        filter: &mut PathFilter,
    ) -> u64 {
        if validate_rel_path(rel_bytes).is_err() {
            return self.remove_subtree(rel_bytes);
        }
        let rel_path = rel_bytes_to_path(rel_bytes);
        if !filter.allows(&rel_path, false) {
            return self.remove_exact(rel_bytes) as u64;
        }
        let abs = root_abs.join(&rel_path);
        let symlink_meta = match std::fs::symlink_metadata(&abs) {
            Ok(meta) => meta,
            Err(_) => return self.remove_exact(rel_bytes) as u64,
        };
        let meta = if symlink_meta.file_type().is_symlink() {
            if !self.policy.follow_links {
                return self.remove_exact(rel_bytes) as u64;
            }
            match std::fs::metadata(&abs) {
                Ok(meta) => meta,
                Err(_) => return self.remove_exact(rel_bytes) as u64,
            }
        } else {
            symlink_meta
        };
        if !meta.is_file() {
            return self.remove_exact(rel_bytes) as u64;
        }
        if self.policy.max_file_size > 0 && meta.len() > self.policy.max_file_size {
            return self.remove_exact(rel_bytes) as u64;
        }
        let fallback = || LiveDoc {
            rel_path: rel_bytes.to_vec(),
            size: meta.len(),
            mtime_ns: scanner::mtime_ns(&meta),
            trigrams: Vec::new(),
        };
        match scanner::read_candidate(&abs, self.policy.max_file_size) {
            Ok(content) => {
                let trigrams = extract_trigrams(&content.bytes);
                let doc = LiveDoc {
                    rel_path: rel_bytes.to_vec(),
                    size: content.size,
                    mtime_ns: content.mtime_ns,
                    trigrams,
                };
                self.docs.insert(rel_bytes.to_vec(), doc);
                1
            }
            // Binary and unreadable files stay in the files table without
            // trigrams, matching the build pipeline.
            Err(SkipReasonOrIo::Skip(SkipReason::Binary)) => {
                self.docs.insert(rel_bytes.to_vec(), fallback());
                1
            }
            Err(SkipReasonOrIo::Io(err)) if err.kind() != std::io::ErrorKind::NotFound => {
                self.docs.insert(rel_bytes.to_vec(), fallback());
                1
            }
            Err(_) => self.remove_exact(rel_bytes) as u64,
        }
    }

    /// Reconcile the whole root (`prefix == None`) or one directory subtree
    /// (`prefix == Some(dir_rel_bytes)`) against the live filesystem using the
    /// index policy. Returns document + directory mutations.
    pub(crate) fn rescan_scope(&mut self, root_abs: &Path, prefix: Option<&[u8]>) -> Result<u64> {
        let cfg = self.policy.filter_config(1);
        let live = walk_live(root_abs, &cfg, prefix)?;
        let mut filter = PathFilter::new(root_abs, &cfg)?;
        let scope_matches = |rel: &[u8]| -> bool {
            match prefix {
                None => true,
                Some(prefix) => in_subtree(rel, prefix),
            }
        };

        let live_files: BTreeMap<&[u8], &LiveEntry> = live
            .files
            .iter()
            .map(|entry| (entry.rel_path.as_slice(), entry))
            .collect();
        let live_dirs: BTreeSet<&[u8]> = live.dirs.iter().map(Vec::as_slice).collect();

        let mut applied = 0u64;

        // Documents in scope that no longer exist on disk (or are now filtered).
        let stale_docs: Vec<Vec<u8>> = self
            .docs
            .keys()
            .filter(|path| scope_matches(path) && !live_files.contains_key(path.as_slice()))
            .cloned()
            .collect();
        for path in stale_docs {
            if self.docs.remove(&path).is_some() {
                applied += 1;
            }
        }

        // Added or metadata-changed live files.
        let mut upserts: Vec<Vec<u8>> = Vec::new();
        for (path, entry) in &live_files {
            let needs_upsert = match self.docs.get(*path) {
                Some(doc) => doc.size != entry.size || doc.mtime_ns != entry.mtime_ns,
                None => true,
            };
            if needs_upsert {
                upserts.push(path.to_vec());
            }
        }
        for path in upserts {
            applied += self.upsert_rel_bytes(root_abs, &path, &mut filter);
        }

        // Directory entries.
        let stale_dirs: Vec<Vec<u8>> = self
            .dirs
            .iter()
            .filter(|path| scope_matches(path) && !live_dirs.contains(path.as_slice()))
            .cloned()
            .collect();
        for path in stale_dirs {
            if self.dirs.remove(&path) {
                applied += 1;
            }
        }
        for path in &live.dirs {
            if self.dirs.insert(path.clone()) {
                applied += 1;
            }
        }

        Ok(applied)
    }
}

/// Walk the live tree under `root_abs` with the index policy, restricted to
/// `prefix` (a root-relative directory) when given.
/// Walk the live tree under `root_abs` with the index policy, restricted to
/// `prefix` (a root-relative directory) when given.
fn walk_live(root_abs: &Path, cfg: &FilterConfig, prefix: Option<&[u8]>) -> Result<LiveWalk> {
    let mut builder = WalkBuilder::new(root_abs);
    scanner::configure_walk_builder(&mut builder, root_abs, cfg);
    let cfg_filter = cfg.clone();
    let prefix_owned = prefix.map(|bytes| bytes.to_vec());
    let root_owned = root_abs.to_path_buf();
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        let Ok(rel) = entry.path().strip_prefix(&root_owned) else {
            return false;
        };
        let rel_bytes = path_to_rel_bytes(rel);
        if let Some(prefix) = &prefix_owned {
            let is_ancestor = prefix.len() > rel_bytes.len()
                && prefix.starts_with(&rel_bytes)
                && prefix[rel_bytes.len()] == b'/';
            let in_scope = in_subtree(&rel_bytes, prefix);
            if !is_ancestor && !in_scope {
                return false;
            }
        }
        scanner::classify_entry(entry, &cfg_filter).is_none()
    });

    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for result in builder.build() {
        let Ok(entry) = result else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root_abs) else {
            continue;
        };
        let rel_bytes = path_to_rel_bytes(rel);
        if rel_bytes.is_empty() {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            dirs.push(rel_bytes);
        } else if file_type.is_file()
            && let Ok(metadata) = entry.metadata()
        {
            files.push(LiveEntry {
                rel_path: rel_bytes,
                size: metadata.len(),
                mtime_ns: scanner::mtime_ns(&metadata),
            });
        }
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files.dedup_by(|a, b| a.rel_path == b.rel_path);
    dirs.sort();
    dirs.dedup();
    Ok(LiveWalk { files, dirs })
}
