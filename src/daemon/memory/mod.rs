//! In-memory index state used by the daemon for incremental updates
//! (architecture §8).
//!
//! The daemon keeps one [`MemoryIndex`] per root: documents keyed by
//! root-relative path with their sorted unique trigram lists, plus the set of
//! indexed directories. Watcher changes are applied to this state and
//! published as a complete new generation using the same storage writers as
//! the CLI build pipeline ([`FilesTable`](crate::storage::files::FilesTable), [`TrigramIndexBuilder`](crate::storage::trigrams::TrigramIndexBuilder),
//! `meta.json`, atomic `publish`).
//!
//! Document ids are assigned densely at publish time by sorting documents by
//! root-relative path (`BTreeMap` iteration order), which makes the "dense ID
//! remap" of architecture §8 a natural consequence of the publish path.

mod apply;
mod load;
mod publish;
mod state;

pub use state::{LiveDoc, MemoryIndex, PublishedGeneration};

fn in_subtree(rel: &[u8], prefix: &[u8]) -> bool {
    rel == prefix
        || (rel.len() > prefix.len() && rel.starts_with(prefix) && rel[prefix.len()] == b'/')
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
