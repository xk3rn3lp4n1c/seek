//! In-memory index state used by the daemon for incremental updates
//! (architecture §8).
//!
//! The daemon keeps one [`MemoryIndex`] per root: documents keyed by
//! root-relative path with their sorted unique trigram lists, plus the set of
//! indexed directories. Watcher changes are applied to this state and
//! published as a complete new generation using the same storage writers as
//! the CLI build pipeline ([`FilesTable`], [`TrigramIndexBuilder`],
//! `meta.json`, atomic `publish`).
//!
//! Document ids are assigned densely at publish time by sorting documents by
//! root-relative path (`BTreeMap` iteration order), which makes the "dense ID
//! remap" of architecture §8 a natural consequence of the publish path.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ignore::WalkBuilder;

use crate::config::{AppPaths, create_private_dir_all};
use crate::error::{Result, SeekError};
use crate::indexer::LiveEntry;
use crate::policy::{FilterConfig, IndexPolicy, PathFilter};
use crate::scanner::{self, SkipReason, SkipReasonOrIo};
use crate::search::trigram::extract_trigrams;
use crate::storage::files::{DirRecord, DocRecord, FilesTable};
use crate::storage::generation::{
    self, FILES_FILE, Generation, GenerationMeta, TRIGRAMS_FILE, write_meta,
};
use crate::storage::trigrams::{KEYS_OFF, TrigramIndexBuilder};
use crate::storage::{
    RootId, SCHEMA_VERSION, now_unix_ns, path_to_rel_bytes, read_exact_at, rel_bytes_to_path,
    sync_dir, validate_rel_path,
};
use crate::watcher::debounce::ChangeKind;

/// One document in the daemon's in-memory state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveDoc {
    /// Root-relative `/`-separated path bytes.
    pub rel_path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    /// Sorted, unique trigrams (empty when the file has none).
    pub trigrams: Vec<u32>,
}

/// Result of publishing an in-memory state as a new generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedGeneration {
    pub generation: u64,
    pub built_at_unix_ns: u64,
    pub built_at_unix_ms: u64,
    pub doc_count: u64,
    pub dir_count: u64,
    pub trigram_count: u64,
    pub posting_count: u64,
    pub files_bytes: u64,
    pub trigrams_bytes: u64,
    pub duration_ms: u64,
    pub policy: IndexPolicy,
}

/// In-memory index state for one root.
#[derive(Clone, Debug)]
pub struct MemoryIndex {
    policy: IndexPolicy,
    docs: BTreeMap<Vec<u8>, LiveDoc>,
    dirs: BTreeSet<Vec<u8>>,
}

struct LiveWalk {
    files: Vec<LiveEntry>,
    dirs: Vec<Vec<u8>>,
}

fn in_subtree(rel: &[u8], prefix: &[u8]) -> bool {
    rel == prefix
        || (rel.len() > prefix.len() && rel.starts_with(prefix) && rel[prefix.len()] == b'/')
}

impl MemoryIndex {
    /// Empty state with the given index policy.
    pub fn empty(policy: IndexPolicy) -> Self {
        Self {
            policy,
            docs: BTreeMap::new(),
            dirs: BTreeSet::new(),
        }
    }

    /// Load the state of a published generation (docs, dirs and per-doc
    /// trigram lists decoded from the posting lists).
    pub fn from_generation(generation: &Generation, policy: IndexPolicy) -> Result<Self> {
        let files = &generation.files;
        let mut docs_by_id: Vec<LiveDoc> = Vec::with_capacity(files.doc_count() as usize);
        for id in 0..files.doc_count() {
            let meta = files.meta(id);
            docs_by_id.push(LiveDoc {
                rel_path: files.doc_path(id).to_vec(),
                size: meta.size,
                mtime_ns: meta.mtime_ns,
                trigrams: Vec::new(),
            });
        }

        let entry_count = generation.trigrams.entry_count();
        if entry_count > 0 {
            let tri_path = generation.dir.join(TRIGRAMS_FILE);
            let file = File::open(&tri_path).map_err(|source| SeekError::Io {
                path: tri_path.clone(),
                source,
            })?;
            let keys_off = KEYS_OFF;
            let offs_off = keys_off
                .checked_add(entry_count.checked_mul(4).ok_or_else(|| {
                    SeekError::IndexCorrupt("trigrams.bin: key table overflow".into())
                })?)
                .ok_or_else(|| {
                    SeekError::IndexCorrupt("trigrams.bin: offset table overflow".into())
                })?;
            const CHUNK: u64 = 512;
            let mut keys_buf = vec![0u8; CHUNK as usize * 4];
            let mut offs_buf = vec![0u8; (CHUNK as usize + 1) * 8];
            let mut index = 0u64;
            while index < entry_count {
                let n = (entry_count - index).min(CHUNK) as usize;
                read_exact_at(&file, &mut keys_buf[..n * 4], keys_off + index * 4).map_err(
                    |err| SeekError::IndexCorrupt(format!("trigrams.bin: cannot read keys: {err}")),
                )?;
                read_exact_at(&file, &mut offs_buf[..(n + 1) * 8], offs_off + index * 8).map_err(
                    |err| {
                        SeekError::IndexCorrupt(format!("trigrams.bin: cannot read offsets: {err}"))
                    },
                )?;
                for j in 0..n {
                    let tri = u32::from_le_bytes(
                        keys_buf[j * 4..j * 4 + 4]
                            .try_into()
                            .expect("4-byte trigram key"),
                    );
                    let start = u64::from_le_bytes(
                        offs_buf[j * 8..j * 8 + 8]
                            .try_into()
                            .expect("8-byte offset"),
                    );
                    let end = u64::from_le_bytes(
                        offs_buf[(j + 1) * 8..(j + 1) * 8 + 8]
                            .try_into()
                            .expect("8-byte offset"),
                    );
                    let doc_ids = generation.trigrams.decode_range(start, end)?;
                    for doc_id in doc_ids {
                        match docs_by_id.get_mut(doc_id as usize) {
                            Some(doc) => doc.trigrams.push(tri),
                            None => {
                                return Err(SeekError::IndexCorrupt(format!(
                                    "trigrams.bin: posting doc id {doc_id} is out of range"
                                )));
                            }
                        }
                    }
                }
                index += n as u64;
            }
        }

        let mut docs = BTreeMap::new();
        for doc in docs_by_id {
            docs.insert(doc.rel_path.clone(), doc);
        }
        let mut dirs = BTreeSet::new();
        for id in 0..files.dir_count() {
            dirs.insert(files.dir_path(id).to_vec());
        }
        Ok(Self { policy, docs, dirs })
    }

    pub fn policy(&self) -> &IndexPolicy {
        &self.policy
    }

    pub fn doc_count(&self) -> usize {
        self.docs.len()
    }

    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty() && self.dirs.is_empty()
    }

    /// Stored document for `rel` (root-relative path bytes).
    pub fn doc(&self, rel: &[u8]) -> Option<&LiveDoc> {
        self.docs.get(rel)
    }

    /// All document paths in ascending byte order.
    pub fn doc_paths(&self) -> impl Iterator<Item = &[u8]> {
        self.docs.keys().map(Vec::as_slice)
    }

    /// All indexed directory paths in ascending byte order.
    pub fn dir_paths(&self) -> impl Iterator<Item = &[u8]> {
        self.dirs.iter().map(Vec::as_slice)
    }

    /// Apply one debounced batch of changes to the in-memory state.
    ///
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

    /// Write and atomically publish the in-memory state as generation
    /// `generation`. The caller must hold the root writer lock.
    pub fn write_generation(
        &self,
        paths: &AppPaths,
        root_abs: &Path,
        root_id: RootId,
        generation: u64,
        built_by: &str,
    ) -> Result<PublishedGeneration> {
        let started = Instant::now();
        let root_dir = paths.root_dir(&root_id);
        create_private_dir_all(&root_dir)?;
        let tmp_dir = generation::begin_tmp(&root_dir, generation)?;

        let result = (|| -> Result<PublishedGeneration> {
            let doc_records: Vec<DocRecord> = self
                .docs
                .values()
                .map(|doc| DocRecord {
                    rel_path: doc.rel_path.clone(),
                    size: doc.size,
                    mtime_ns: doc.mtime_ns,
                    has_trigrams: !doc.trigrams.is_empty(),
                })
                .collect();
            let dir_records: Vec<DirRecord> = self
                .dirs
                .iter()
                .map(|rel_path| DirRecord {
                    rel_path: rel_path.clone(),
                })
                .collect();

            let files_path = tmp_dir.join(FILES_FILE);
            FilesTable::write(&files_path, &doc_records, &dir_records)?;
            let files_bytes = std::fs::metadata(&files_path)
                .map_err(|source| SeekError::Io {
                    path: files_path.clone(),
                    source,
                })?
                .len();

            let mut builder = TrigramIndexBuilder::new();
            for (doc_id, doc) in self.docs.values().enumerate() {
                if !doc.trigrams.is_empty() {
                    builder.add_doc(doc_id as u32, &doc.trigrams);
                }
            }
            let trigrams_path = tmp_dir.join(TRIGRAMS_FILE);
            let stats = builder.finish(&trigrams_path)?;

            let elapsed = started.elapsed();
            let built_at_ns = now_unix_ns();
            let meta = GenerationMeta {
                schema_version: SCHEMA_VERSION,
                root_id: root_id.to_hex(),
                root_path: root_abs.to_string_lossy().into_owned(),
                generation,
                built_at_unix_ms: built_at_ns / 1_000_000,
                built_at_unix_ns: built_at_ns,
                build_duration_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
                built_by: built_by.to_string(),
                doc_count: doc_records.len() as u64,
                dir_count: dir_records.len() as u64,
                total_bytes: self.docs.values().map(|doc| doc.size).sum(),
                trigram_count: stats.entry_count,
                posting_count: stats.posting_count,
                files_bytes,
                trigrams_bytes: stats.bytes,
                policy: self.policy.clone(),
            };
            write_meta(&tmp_dir, &meta)?;
            let _ = sync_dir(&tmp_dir);
            generation::publish(&root_dir, generation, &tmp_dir)?;
            Ok(PublishedGeneration {
                generation,
                built_at_unix_ns: meta.built_at_unix_ns,
                built_at_unix_ms: meta.built_at_unix_ms,
                doc_count: meta.doc_count,
                dir_count: meta.dir_count,
                trigram_count: meta.trigram_count,
                posting_count: meta.posting_count,
                files_bytes,
                trigrams_bytes: stats.bytes,
                duration_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
                policy: self.policy.clone(),
            })
        })();

        if result.is_err() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        result
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_subtree_respects_component_boundaries() {
        assert!(in_subtree(b"a", b"a"));
        assert!(in_subtree(b"a/b", b"a"));
        assert!(in_subtree(b"a/b/c", b"a"));
        assert!(!in_subtree(b"ab", b"a"));
        assert!(!in_subtree(b"a", b"a/b"));
        assert!(!in_subtree(b"a", b"ab"));
    }
}
