//! `files.bin`: the document/directory metadata table (architecture §5.2).
//!
//! Little-endian layout:
//!
//! ```text
//! [0..64) Header
//!    0..8   magic "SEEKFIL1"
//!    8..12  version u32 = 1
//!   12..16  doc_count u32
//!   16..20  dir_count u32
//!   20..24  flags u32 = 0
//!   24..32  path_blob_off u64 (= 64)
//!   32..40  path_index_off u64
//!   40..48  meta_off u64
//!   48..56  total_len u64 (== file length)
//!   56..64  reserved u64 = 0
//! path blob : docs then dirs concatenated, each list ascending by rel_path bytes
//! path index: [u32; doc_count + dir_count + 1] cumulative offsets into the blob
//! doc meta  : doc_count × 24 bytes: size u64, mtime_ns i64, flags u32, reserved u32
//! ```
//!
//! Doc ids are positions in the docs array (0..doc_count) and dir ids are
//! positions in the dirs array (0..dir_count). Paths are raw bytes on Unix and
//! UTF-8 on Windows; relative paths use `/` separators.

use std::fs;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::Path;

use super::{create_private_file, validate_rel_path};
use crate::error::{Result, SeekError};

pub const FILES_MAGIC: &[u8; 8] = b"SEEKFIL1";
pub const FILES_VERSION: u32 = 1;
pub const FILES_HEADER_LEN: usize = 64;
pub const DOC_META_LEN: usize = 24;
/// Document meta flag: content trigrams were extracted and are in `trigrams.bin`.
pub const FLAG_HAS_TRIGRAMS: u32 = 1 << 0;
/// All flag bits currently defined.
const KNOWN_FLAGS: u32 = FLAG_HAS_TRIGRAMS;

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
    blob: Vec<u8>,
    /// `doc_count + dir_count + 1` cumulative offsets into `blob`.
    offsets: Vec<u32>,
    metas: Vec<DocMeta>,
    doc_count: u32,
    dir_count: u32,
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

    /// Parse and validate a `files.bin` byte image.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let corrupt = |detail: String| SeekError::IndexCorrupt(detail);
        if bytes.len() < FILES_HEADER_LEN {
            return Err(corrupt(format!(
                "files.bin truncated: {} bytes is shorter than the 64-byte header",
                bytes.len()
            )));
        }
        if &bytes[0..8] != FILES_MAGIC {
            return Err(corrupt("bad files.bin magic".to_string()));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if version != FILES_VERSION {
            return Err(corrupt(format!(
                "unsupported files.bin version {version} (expected {FILES_VERSION})"
            )));
        }
        let doc_count = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        let dir_count = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        let flags = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        if flags != 0 {
            return Err(corrupt(format!("unsupported files.bin flags {flags:#x}")));
        }
        let path_blob_off = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
        let path_index_off = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
        let meta_off = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
        let total_len = u64::from_le_bytes(bytes[48..56].try_into().unwrap());
        let reserved = u64::from_le_bytes(bytes[56..64].try_into().unwrap());
        if reserved != 0 {
            return Err(corrupt("nonzero reserved header field".to_string()));
        }
        if path_blob_off != FILES_HEADER_LEN as u64 {
            return Err(corrupt(format!("invalid path blob offset {path_blob_off}")));
        }
        if total_len != bytes.len() as u64 {
            return Err(corrupt(format!(
                "files.bin length mismatch: header says {total_len}, file is {}",
                bytes.len()
            )));
        }

        let total_paths = u64::from(doc_count)
            .checked_add(u64::from(dir_count))
            .ok_or_else(|| corrupt("path count overflow".to_string()))?;
        let index_entries = total_paths
            .checked_add(1)
            .ok_or_else(|| corrupt("path index count overflow".to_string()))?;
        let index_bytes = index_entries
            .checked_mul(4)
            .ok_or_else(|| corrupt("path index size overflow".to_string()))?;
        if path_index_off < path_blob_off {
            return Err(corrupt("path index overlaps header".to_string()));
        }
        // Every region must fit in the file before any allocation or slicing.
        let file_len = bytes.len() as u64;
        if index_entries > file_len / 4 {
            return Err(corrupt(format!(
                "path index needs {index_entries} entries, file has only {file_len} bytes"
            )));
        }
        let expected_meta_off = path_index_off
            .checked_add(index_bytes)
            .ok_or_else(|| corrupt("meta offset overflow".to_string()))?;
        if meta_off != expected_meta_off {
            return Err(corrupt(format!(
                "meta offset {meta_off} does not follow path index ({path_index_off} + {index_bytes})"
            )));
        }
        let meta_bytes = u64::from(doc_count)
            .checked_mul(DOC_META_LEN as u64)
            .ok_or_else(|| corrupt("doc meta size overflow".to_string()))?;
        let expected_total = meta_off
            .checked_add(meta_bytes)
            .ok_or_else(|| corrupt("total length overflow".to_string()))?;
        if total_len != expected_total {
            return Err(corrupt(format!(
                "total length {total_len} does not match header layout ({meta_off} + {meta_bytes})"
            )));
        }
        if meta_off > total_len || index_bytes > total_len {
            return Err(corrupt(
                "header offsets exceed total file length".to_string(),
            ));
        }
        let path_index_off = usize::try_from(path_index_off)
            .map_err(|_| corrupt("path index offset exceeds addressable memory".to_string()))?;
        let meta_off = usize::try_from(meta_off)
            .map_err(|_| corrupt("meta offset exceeds addressable memory".to_string()))?;
        let blob_len = path_index_off
            .checked_sub(FILES_HEADER_LEN)
            .ok_or_else(|| corrupt("path index overlaps header".to_string()))?;
        if meta_off > bytes.len() {
            return Err(corrupt("meta offset is past end of file".to_string()));
        }

        let mut offsets: Vec<u32> = Vec::with_capacity(index_entries as usize);
        for i in 0..index_entries as usize {
            let at = path_index_off + i * 4;
            offsets.push(u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()));
        }
        if offsets.first().copied() != Some(0) {
            return Err(corrupt("path index must start at 0".to_string()));
        }
        let last = *offsets.last().unwrap();
        if last as usize != blob_len {
            return Err(corrupt(format!(
                "path index end {last} does not match path blob length {blob_len}"
            )));
        }
        let blob = bytes[FILES_HEADER_LEN..path_index_off].to_vec();

        // Offsets must be non-decreasing (non-empty paths imply strictly increasing).
        for pair in offsets.windows(2) {
            if pair[1] <= pair[0] {
                return Err(corrupt(
                    "path index offsets are not strictly increasing".to_string(),
                ));
            }
        }

        // Validate each path and sort order within docs and dirs.
        let doc_count_usize = doc_count as usize;
        let dir_count_usize = dir_count as usize;
        for i in 0..doc_count_usize + dir_count_usize {
            let start = offsets[i] as usize;
            let end = offsets[i + 1] as usize;
            let rel = &blob[start..end];
            if let Err(reason) = validate_rel_path(rel) {
                return Err(corrupt(format!(
                    "invalid stored path at index {i}: {reason}"
                )));
            }
            if i > 0 {
                let prev_start = offsets[i - 1] as usize;
                let prev_end = offsets[i] as usize;
                let prev = &blob[prev_start..prev_end];
                let same_list = i != doc_count_usize;
                if same_list && prev >= rel {
                    return Err(corrupt(format!(
                        "stored paths are not strictly sorted at index {i}"
                    )));
                }
            }
        }

        let mut metas = Vec::with_capacity(doc_count_usize);
        for i in 0..doc_count_usize {
            let at = meta_off + i * DOC_META_LEN;
            let size = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            let mtime_ns = i64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap());
            let doc_flags = u32::from_le_bytes(bytes[at + 16..at + 20].try_into().unwrap());
            let doc_reserved = u32::from_le_bytes(bytes[at + 20..at + 24].try_into().unwrap());
            if doc_reserved != 0 {
                return Err(corrupt(format!("nonzero reserved field in doc meta {i}")));
            }
            if doc_flags & !KNOWN_FLAGS != 0 {
                return Err(corrupt(format!("unknown doc meta flags {doc_flags:#x}")));
            }
            metas.push(DocMeta {
                size,
                mtime_ns,
                flags: doc_flags,
            });
        }

        let table = Self {
            blob,
            offsets,
            metas,
            doc_count,
            dir_count,
        };
        table.validate()?;
        Ok(table)
    }

    /// Write a sorted document/directory table to `path` (0600, fsynced).
    pub fn write(path: &Path, docs: &[DocRecord], dirs: &[DirRecord]) -> Result<()> {
        let doc_count = u32::try_from(docs.len())
            .map_err(|_| SeekError::Other("too many documents for files.bin".to_string()))?;
        let dir_count = u32::try_from(dirs.len())
            .map_err(|_| SeekError::Other("too many directories for files.bin".to_string()))?;

        // Validate sorting and relative-path safety before writing anything.
        let mut prev: Option<&[u8]> = None;
        for (i, doc) in docs.iter().enumerate() {
            validate_rel_path(&doc.rel_path).map_err(|reason| {
                SeekError::IndexCorrupt(format!("doc {i} has invalid path: {reason}"))
            })?;
            if let Some(prev) = prev
                && prev >= doc.rel_path.as_slice()
            {
                return Err(SeekError::IndexCorrupt(format!(
                    "documents are not strictly sorted at index {i}"
                )));
            }
            prev = Some(&doc.rel_path);
        }
        let mut prev: Option<&[u8]> = None;
        for (i, dir) in dirs.iter().enumerate() {
            validate_rel_path(&dir.rel_path).map_err(|reason| {
                SeekError::IndexCorrupt(format!("dir {i} has invalid path: {reason}"))
            })?;
            if let Some(prev) = prev
                && prev >= dir.rel_path.as_slice()
            {
                return Err(SeekError::IndexCorrupt(format!(
                    "directories are not strictly sorted at index {i}"
                )));
            }
            prev = Some(&dir.rel_path);
        }

        // Build the path blob and cumulative offsets.
        let total_paths = docs.len() + dirs.len();
        let mut blob: Vec<u8> = Vec::new();
        let mut offsets: Vec<u32> = Vec::with_capacity(total_paths + 1);
        offsets.push(0);
        let push_path = |rel: &[u8], offsets: &mut Vec<u32>, blob: &mut Vec<u8>| -> Result<()> {
            blob.extend_from_slice(rel);
            let end = u32::try_from(blob.len())
                .map_err(|_| SeekError::Other("path blob exceeds 4 GiB".to_string()))?;
            offsets.push(end);
            Ok(())
        };
        for doc in docs {
            push_path(&doc.rel_path, &mut offsets, &mut blob)?;
        }
        for dir in dirs {
            push_path(&dir.rel_path, &mut offsets, &mut blob)?;
        }

        let blob_len = blob.len() as u64;
        let path_blob_off = FILES_HEADER_LEN as u64;
        let path_index_off = path_blob_off + blob_len;
        let index_bytes = (offsets.len() as u64) * 4;
        let meta_off = path_index_off + index_bytes;
        let meta_bytes = (docs.len() as u64) * DOC_META_LEN as u64;
        let total_len = meta_off + meta_bytes;

        let file = create_private_file(path)?;
        let mut out = BufWriter::new(file);

        // Header (64 bytes).
        let mut header = [0u8; FILES_HEADER_LEN];
        header[0..8].copy_from_slice(FILES_MAGIC);
        header[8..12].copy_from_slice(&FILES_VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&doc_count.to_le_bytes());
        header[16..20].copy_from_slice(&dir_count.to_le_bytes());
        header[20..24].copy_from_slice(&0u32.to_le_bytes());
        header[24..32].copy_from_slice(&path_blob_off.to_le_bytes());
        header[32..40].copy_from_slice(&path_index_off.to_le_bytes());
        header[40..48].copy_from_slice(&meta_off.to_le_bytes());
        header[48..56].copy_from_slice(&total_len.to_le_bytes());
        header[56..64].copy_from_slice(&0u64.to_le_bytes());
        out.write_all(&header).map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        out.write_all(&blob).map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        for offset in &offsets {
            out.write_all(&offset.to_le_bytes())
                .map_err(|source| SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        for doc in docs {
            let flags = if doc.has_trigrams {
                FLAG_HAS_TRIGRAMS
            } else {
                0
            };
            out.write_all(&doc.size.to_le_bytes())
                .map_err(|source| SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            out.write_all(&doc.mtime_ns.to_le_bytes())
                .map_err(|source| SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            out.write_all(&flags.to_le_bytes())
                .map_err(|source| SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            out.write_all(&0u32.to_le_bytes())
                .map_err(|source| SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        out.flush().map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let file = out.into_inner().map_err(|err| SeekError::Io {
            path: path.to_path_buf(),
            source: err.into_error(),
        })?;
        file.sync_all().map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(path: &str, size: u64, mtime_ns: i64, has_trigrams: bool) -> DocRecord {
        DocRecord {
            rel_path: path.as_bytes().to_vec(),
            size,
            mtime_ns,
            has_trigrams,
        }
    }

    fn dir(path: &str) -> DirRecord {
        DirRecord {
            rel_path: path.as_bytes().to_vec(),
        }
    }

    fn sample() -> (Vec<DocRecord>, Vec<DirRecord>) {
        let docs = vec![
            doc("a.txt", 10, 100, true),
            doc("src-old/x.rs", 30, 300, false),
            doc("src/main.rs", 20, 200, true),
            doc("src/sub/lib.rs", 40, 400, true),
            doc("z.txt", 50, 500, true),
        ];
        let dirs = vec![dir("docs"), dir("src"), dir("src-old"), dir("src/sub")];
        (docs, dirs)
    }

    #[test]
    fn write_load_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        let (docs, dirs) = sample();
        FilesTable::write(&path, &docs, &dirs).unwrap();
        let table = FilesTable::load(&path).unwrap();
        assert_eq!(table.doc_count(), 5);
        assert_eq!(table.dir_count(), 4);
        for (i, d) in docs.iter().enumerate() {
            let id = i as u32;
            assert_eq!(table.doc_path(id), d.rel_path.as_slice());
            let got = table.doc(id);
            assert_eq!(got.size, d.size);
            assert_eq!(got.mtime_ns, d.mtime_ns);
            assert_eq!(got.has_trigrams(), d.has_trigrams);
        }
        for (i, d) in dirs.iter().enumerate() {
            assert_eq!(table.dir_path(i as u32), d.rel_path.as_slice());
        }
        assert_eq!(table.lookup_doc(b"src/main.rs"), Some(2));
        assert_eq!(table.lookup_doc(b"missing"), None);
        assert_eq!(table.lookup_dir(b"src/sub"), Some(3));
        assert_eq!(table.lookup_dir(b"nope"), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn empty_table_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        FilesTable::write(&path, &[], &[]).unwrap();
        let table = FilesTable::load(&path).unwrap();
        assert_eq!(table.doc_count(), 0);
        assert_eq!(table.dir_count(), 0);
        assert_eq!(table.doc_range_for_scope(""), 0..0);
        assert_eq!(table.dir_range_for_scope(""), 0..0);
        assert_eq!(table.lookup_doc(b"x"), None);
    }

    #[test]
    fn scope_ranges_and_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        let (docs, dirs) = sample();
        FilesTable::write(&path, &docs, &dirs).unwrap();
        let table = FilesTable::load(&path).unwrap();

        // "src" range includes the sibling "src-old/x.rs" (guard rejects it).
        let range = table.doc_range_for_scope("src");
        let docs_in: Vec<u32> = range
            .clone()
            .filter(|&id| scope_contains("src", table.doc_path(id)))
            .collect();
        assert_eq!(docs_in, vec![2, 3]);
        assert!(range.contains(&1));
        assert!(!scope_contains("src", b"src-old/x.rs"));

        // Exact file scope.
        let file_range = table.doc_range_for_scope("src/main.rs");
        let found: Vec<u32> = file_range
            .filter(|&id| scope_contains("src/main.rs", table.doc_path(id)))
            .collect();
        // "src/main.rs" exact plus nothing else (src/main.rs0 upper bound
        // excludes src/sub/...).
        assert_eq!(found, vec![2]);

        // Directory ranges exclude the scope dir itself and any sibling.
        let dir_range = table.dir_range_for_scope("src");
        let dirs_in: Vec<u32> = dir_range.collect();
        assert_eq!(dirs_in, vec![3]);
        assert!(scope_contains_dir("src", b"src/sub"));
        assert!(!scope_contains_dir("src", b"src"));
        assert!(!scope_contains_dir("src", b"src-old"));
        assert_eq!(table.dir_range_for_scope("").count(), 4);
        assert_eq!(table.dir_range_for_scope("src/sub").count(), 0);
        assert_eq!(table.doc_range_for_scope("").count(), 5);
    }

    #[test]
    fn rejects_corrupt_images() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        let (docs, dirs) = sample();
        FilesTable::write(&path, &docs, &dirs).unwrap();
        let good = fs::read(&path).unwrap();

        // Truncated.
        assert!(FilesTable::from_bytes(&good[..10]).is_err());
        assert!(FilesTable::from_bytes(&good[..good.len() - 1]).is_err());
        // Bad magic.
        let mut bad = good.clone();
        bad[0] = b'X';
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Bad version.
        let mut bad = good.clone();
        bad[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Nonzero header flags.
        let mut bad = good.clone();
        bad[20..24].copy_from_slice(&1u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Flipped total length.
        let mut bad = good.clone();
        bad[48..56].copy_from_slice(&(good.len() as u64 + 1).to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Non-monotonic path offset.
        let mut bad = good.clone();
        let path_index_off = u64::from_le_bytes(good[32..40].try_into().unwrap()) as usize;
        bad[path_index_off + 4..path_index_off + 8].copy_from_slice(&0u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Nonzero reserved doc meta field.
        let mut bad = good.clone();
        let meta_off = u64::from_le_bytes(good[40..48].try_into().unwrap()) as usize;
        bad[meta_off + 20..meta_off + 24].copy_from_slice(&7u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
        // Unknown doc flags.
        let mut bad = good.clone();
        bad[meta_off + 16..meta_off + 20].copy_from_slice(&2u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bad).is_err());
    }

    #[test]
    fn rejects_traversal_paths_written_in_blob() {
        // Build a valid image, then patch a path to "../evil" of the same length.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        let docs = vec![doc("ab/cd", 1, 1, false)];
        FilesTable::write(&path, &docs, &[]).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let blob_off = FILES_HEADER_LEN;
        bytes[blob_off..blob_off + 5].copy_from_slice(b"../cd");
        let err = FilesTable::from_bytes(&bytes).unwrap_err();
        assert!(err.to_string().contains("corrupt"), "{err}");

        // Same for an absolute path.
        let mut bytes = fs::read(&path).unwrap();
        bytes[blob_off..blob_off + 5].copy_from_slice(b"/ab/c");
        assert!(FilesTable::from_bytes(&bytes).is_err());

        // Empty path via patched offsets is rejected too.
        let mut bytes = fs::read(&path).unwrap();
        let path_index_off = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
        bytes[path_index_off + 4..path_index_off + 8].copy_from_slice(&0u32.to_le_bytes());
        assert!(FilesTable::from_bytes(&bytes).is_err());
    }

    #[test]
    fn write_rejects_unsorted_or_invalid_records() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        let unsorted = vec![doc("b", 1, 1, false), doc("a", 1, 1, false)];
        assert!(FilesTable::write(&path, &unsorted, &[]).is_err());
        let traversal = vec![doc("../x", 1, 1, false)];
        assert!(FilesTable::write(&path, &traversal, &[]).is_err());
        let absolute = vec![doc("/x", 1, 1, false)];
        assert!(FilesTable::write(&path, &absolute, &[]).is_err());
        let dup = vec![doc("a", 1, 1, false), doc("a", 1, 1, false)];
        assert!(FilesTable::write(&path, &dup, &[]).is_err());
    }

    #[test]
    fn crafted_headers_are_rejected_without_panic_or_oom() {
        fn header(
            doc_count: u32,
            dir_count: u32,
            path_blob_off: u64,
            path_index_off: u64,
            meta_off: u64,
            total_len: u64,
        ) -> Vec<u8> {
            let mut bytes = vec![0u8; FILES_HEADER_LEN];
            bytes[0..8].copy_from_slice(FILES_MAGIC);
            bytes[8..12].copy_from_slice(&FILES_VERSION.to_le_bytes());
            bytes[12..16].copy_from_slice(&doc_count.to_le_bytes());
            bytes[16..20].copy_from_slice(&dir_count.to_le_bytes());
            bytes[24..32].copy_from_slice(&path_blob_off.to_le_bytes());
            bytes[32..40].copy_from_slice(&path_index_off.to_le_bytes());
            bytes[40..48].copy_from_slice(&meta_off.to_le_bytes());
            bytes[48..56].copy_from_slice(&total_len.to_le_bytes());
            bytes
        }
        let cases = [
            // Original repro: path_index_off = 2^64 - 4, meta_off = 64.
            header(0, 16, 64, u64::MAX - 4, 64, 64),
            // Saturating offsets.
            header(0, 16, 64, u64::MAX, u64::MAX, 64),
            header(0, 16, 64, u64::MAX - 3, 64, 64),
            header(0, 16, 64, 64, u64::MAX, 64),
            // Huge doc/dir counts with a tiny file.
            header(u32::MAX, u32::MAX, 64, 64, 64, 64),
            header(64, 64, 64, 64, 64, 64),
            header(1000, 0, 64, 64, 64, 64),
            // Offsets out of order.
            header(0, 0, 64, 0, 0, 64),
            header(1, 0, 64, 76, 68, 92),
            header(1, 0, 32, 64, 68, 92),
            // Length mismatches.
            header(0, 0, 64, 68, 68, u64::MAX),
            header(0, 0, 64, 68, 68, 67),
        ];
        for bytes in cases {
            let err = FilesTable::from_bytes(&bytes).unwrap_err();
            assert!(
                matches!(err, SeekError::IndexCorrupt(_)),
                "expected IndexCorrupt, got {err:?}"
            );
        }
        assert!(matches!(
            FilesTable::from_bytes(&[0u8; 8]).unwrap_err(),
            SeekError::IndexCorrupt(_)
        ));
        // A valid empty table still loads.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        FilesTable::write(&path, &[], &[]).unwrap();
        let table = FilesTable::load(&path).unwrap();
        assert_eq!(table.doc_count(), 0);
    }
}
