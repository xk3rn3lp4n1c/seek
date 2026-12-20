//! In-memory index state types.

use std::collections::{BTreeMap, BTreeSet};

use crate::policy::IndexPolicy;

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
    pub(super) policy: IndexPolicy,
    pub(super) docs: BTreeMap<Vec<u8>, LiveDoc>,
    pub(super) dirs: BTreeSet<Vec<u8>>,
}

impl MemoryIndex {
    pub fn empty(policy: IndexPolicy) -> Self {
        Self {
            policy,
            docs: BTreeMap::new(),
            dirs: BTreeSet::new(),
        }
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
}
