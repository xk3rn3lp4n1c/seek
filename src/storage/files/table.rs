//! `files.bin` table types, in-memory layout, validation and lookups.

use std::fs;
use std::ops::Range;
use std::path::Path;

use super::super::validate_rel_path;
use crate::error::{Result, SeekError};

pub const FILES_MAGIC: &[u8; 8] = b"SEEKFIL1";
pub const FILES_VERSION: u32 = 1;
pub const FILES_HEADER_LEN: usize = 64;
pub const DOC_META_LEN: usize = 24;
/// Document meta flag: content trigrams were extracted and are in `trigrams.bin`.
pub const FLAG_HAS_TRIGRAMS: u32 = 1 << 0;
/// All flag bits currently defined.
pub(super) const KNOWN_FLAGS: u32 = FLAG_HAS_TRIGRAMS;

/// Input record for writing a document row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocRecord {
    pub rel_path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    pub has_trigrams: bool,
}

/// Input record for writing a directory row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirRecord {
    pub rel_path: Vec<u8>,
}

/// Per-document metadata stored in `files.bin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocMeta {
    pub size: u64,
    pub mtime_ns: i64,
    pub flags: u32,
}

impl DocMeta {
    pub fn has_trigrams(&self) -> bool {
        self.flags & FLAG_HAS_TRIGRAMS != 0
    }
}

/// Borrowed view of one document row.
#[derive(Clone, Copy, Debug)]
pub struct DocRef<'a> {
    pub path: &'a [u8],
    pub size: u64,
    pub mtime_ns: i64,
    pub flags: u32,
}

impl DocRef<'_> {
    pub fn has_trigrams(&self) -> bool {
        self.flags & FLAG_HAS_TRIGRAMS != 0
    }
}

/// Loaded `files.bin` table.
#[derive(Clone, Debug)]
pub struct FilesTable {
    pub(super) blob: Vec<u8>,
    /// `doc_count + dir_count + 1` cumulative offsets into `blob`.
    pub(super) offsets: Vec<u32>,
    pub(super) metas: Vec<DocMeta>,
    pub(super) doc_count: u32,
    pub(super) dir_count: u32,
}

impl FilesTable {
    /// Load and validate a `files.bin` file.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_bytes(&bytes)
    }
}

impl FilesTable {
    /// Re-check in-memory invariants (used after loading).
    pub fn validate(&self) -> Result<()> {
        let total = self.doc_count as usize + self.dir_count as usize;
        if self.offsets.len() != total + 1 {
            return Err(SeekError::IndexCorrupt(format!(
                "path index has {} entries, expected {}",
                self.offsets.len(),
                total + 1
            )));
        }
        if self.metas.len() != self.doc_count as usize {
            return Err(SeekError::IndexCorrupt(
                "doc meta count does not match doc count".to_string(),
            ));
        }
        if self.offsets.first().copied() != Some(0)
            || self.offsets.last().copied() != Some(self.blob.len() as u32)
        {
            return Err(SeekError::IndexCorrupt(
                "path index bounds do not match path blob".to_string(),
            ));
        }
        for pair in self.offsets.windows(2) {
            if pair[1] <= pair[0] || pair[1] as usize > self.blob.len() {
                return Err(SeekError::IndexCorrupt(
                    "path index offsets are not strictly increasing".to_string(),
                ));
            }
        }
        for i in 0..total {
            let rel = self.path_at(i as u32);
            validate_rel_path(rel).map_err(|reason| {
                SeekError::IndexCorrupt(format!("invalid stored path at index {i}: {reason}"))
            })?;
        }
        Ok(())
    }

    pub fn doc_count(&self) -> u32 {
        self.doc_count
    }

    pub fn dir_count(&self) -> u32 {
        self.dir_count
    }

    fn path_at(&self, path_id: u32) -> &[u8] {
        let i = path_id as usize;
        let start = self.offsets[i] as usize;
        let end = self.offsets[i + 1] as usize;
        &self.blob[start..end]
    }

    fn corrupt_id(kind: &str, id: u32, count: u32) -> SeekError {
        SeekError::IndexCorrupt(format!(
            "files.bin: {kind} id {id} is out of range (count {count})"
        ))
    }

    /// Checked variant of [`FilesTable::doc_path`]: a corrupt id yields
    /// [`SeekError::IndexCorrupt`] instead of panicking.
    pub fn try_doc_path(&self, doc: u32) -> Result<&[u8]> {
        if doc >= self.doc_count {
            return Err(Self::corrupt_id("doc", doc, self.doc_count));
        }
        Ok(self.path_at(doc))
    }

    /// Checked variant of [`FilesTable::dir_path`].
    pub fn try_dir_path(&self, dir: u32) -> Result<&[u8]> {
        if dir >= self.dir_count {
            return Err(Self::corrupt_id("dir", dir, self.dir_count));
        }
        Ok(self.path_at(self.doc_count + dir))
    }

    /// Checked variant of [`FilesTable::meta`].
    pub fn try_meta(&self, doc: u32) -> Result<DocMeta> {
        if doc >= self.doc_count {
            return Err(Self::corrupt_id("doc", doc, self.doc_count));
        }
        Ok(self.metas[doc as usize])
    }

    /// Checked variant of [`FilesTable::doc`].
    pub fn try_doc(&self, doc: u32) -> Result<DocRef<'_>> {
        let meta = self.try_meta(doc)?;
        Ok(DocRef {
            path: self.try_doc_path(doc)?,
            size: meta.size,
            mtime_ns: meta.mtime_ns,
            flags: meta.flags,
        })
    }

    /// Stored relative path bytes of document `doc`.
    ///
    /// Never panics: an out-of-range id (corrupt posting list) yields an empty
    /// slice in release builds and trips a debug assertion in tests. Callers
    /// handling untrusted ids should use [`FilesTable::try_doc_path`].
    pub fn doc_path(&self, doc: u32) -> &[u8] {
        if doc >= self.doc_count {
            debug_assert!(false, "doc id {doc} out of range");
            return &[];
        }
        self.path_at(doc)
    }

    /// Stored relative path bytes of directory `dir` (empty for bad ids).
    pub fn dir_path(&self, dir: u32) -> &[u8] {
        if dir >= self.dir_count {
            debug_assert!(false, "dir id {dir} out of range");
            return &[];
        }
        self.path_at(self.doc_count + dir)
    }

    /// Metadata of document `doc` (zeroed for bad ids).
    pub fn meta(&self, doc: u32) -> DocMeta {
        if doc >= self.doc_count {
            debug_assert!(false, "doc id {doc} out of range");
            return DocMeta {
                size: 0,
                mtime_ns: 0,
                flags: 0,
            };
        }
        self.metas[doc as usize]
    }

    /// Path plus metadata for document `doc`.
    pub fn doc(&self, doc: u32) -> DocRef<'_> {
        let meta = self.meta(doc);
        DocRef {
            path: self.doc_path(doc),
            size: meta.size,
            mtime_ns: meta.mtime_ns,
            flags: meta.flags,
        }
    }

    /// Iterate all document ids in ascending order.
    pub fn doc_ids(&self) -> impl Iterator<Item = u32> {
        0..self.doc_count
    }

    /// Iterate all directory ids in ascending order.
    pub fn dir_ids(&self) -> impl Iterator<Item = u32> {
        0..self.dir_count
    }

    fn lower_bound(&self, base: u32, count: u32, key: &[u8]) -> u32 {
        let mut lo = 0u32;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.path_at(base + mid) < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Find a document by exact relative path bytes.
    pub fn lookup_doc(&self, rel_path: &[u8]) -> Option<u32> {
        let idx = self.lower_bound(0, self.doc_count, rel_path);
        if idx < self.doc_count && self.path_at(idx) == rel_path {
            Some(idx)
        } else {
            None
        }
    }

    /// Find a directory by exact relative path bytes.
    pub fn lookup_dir(&self, rel_path: &[u8]) -> Option<u32> {
        let idx = self.lower_bound(self.doc_count, self.dir_count, rel_path);
        if idx < self.dir_count && self.path_at(self.doc_count + idx) == rel_path {
            Some(idx)
        } else {
            None
        }
    }

    /// Candidate doc-id range covering `scope` and paths below `scope/`.
    ///
    /// The range may include a few lexicographic neighbours (for example a
    /// sibling file named `src-old/x` when `scope` is `src`); callers must
    /// confirm [`scope_contains`] before accepting a candidate.
    pub fn doc_range_for_scope(&self, scope: &str) -> Range<u32> {
        self.doc_range_for_scope_bytes(scope.as_bytes())
    }

    /// Byte-path variant of [`FilesTable::doc_range_for_scope`].
    pub fn doc_range_for_scope_bytes(&self, scope: &[u8]) -> Range<u32> {
        if scope.is_empty() {
            return 0..self.doc_count;
        }
        let lo = self.lower_bound(0, self.doc_count, scope);
        let hi = match scope_successor(scope) {
            Some(upper) => self.lower_bound(0, self.doc_count, &upper),
            None => self.doc_count,
        };
        lo..hi.max(lo)
    }

    /// Exact contiguous dir-id range for directories strictly below `scope/`.
    ///
    /// For an empty scope this is every directory; the search root itself is
    /// never included (mirrors the walker's depth-0 rule).
    pub fn dir_range_for_scope(&self, scope: &str) -> Range<u32> {
        self.dir_range_for_scope_bytes(scope.as_bytes())
    }

    /// Byte-path variant of [`FilesTable::dir_range_for_scope`].
    pub fn dir_range_for_scope_bytes(&self, scope: &[u8]) -> Range<u32> {
        if scope.is_empty() {
            return 0..self.dir_count;
        }
        let mut prefix = scope.to_vec();
        prefix.push(b'/');
        let lo = self.lower_bound(self.doc_count, self.dir_count, &prefix);
        let hi = match prefix_successor(&prefix) {
            Some(upper) => self.lower_bound(self.doc_count, self.dir_count, &upper),
            None => self.dir_count,
        };
        lo..hi.max(lo)
    }
}

/// True when `rel` equals `scope` or lies below `scope/` (empty scope matches all).
pub fn scope_contains(scope: &str, rel: &[u8]) -> bool {
    if scope.is_empty() {
        return true;
    }
    let scope_bytes = scope.as_bytes();
    if rel == scope_bytes {
        return true;
    }
    rel.len() > scope_bytes.len() && rel.starts_with(scope_bytes) && rel[scope_bytes.len()] == b'/'
}

/// True when `rel` lies strictly below `scope/` (or anywhere when scope empty
/// and `rel` is non-empty). Used for directory results, which never include the
/// search root itself.
pub fn scope_contains_dir(scope: &str, rel: &[u8]) -> bool {
    if rel.is_empty() {
        return false;
    }
    if scope.is_empty() {
        return true;
    }
    let scope_bytes = scope.as_bytes();
    rel.len() > scope_bytes.len() && rel.starts_with(scope_bytes) && rel[scope_bytes.len()] == b'/'
}

/// Smallest byte string greater than every string with prefix `scope + "/"`.
fn scope_successor(scope: &[u8]) -> Option<Vec<u8>> {
    let mut prefix = scope.to_vec();
    prefix.push(b'/');
    prefix_successor(&prefix)
}

/// Smallest byte string greater than every string that starts with `prefix`.
fn prefix_successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut upper = prefix.to_vec();
    while let Some(last) = upper.last_mut() {
        if *last < u8::MAX {
            *last += 1;
            return Some(upper);
        }
        upper.pop();
    }
    None
}
