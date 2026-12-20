//! `trigrams.bin`: sorted sparse trigram index with delta-varint postings
//! (architecture §5.3).
//!
//! ```text
//! [0..64) Header
//!    0..8   magic "SEEKTRG1"
//!    8..12  version u32 = 1
//!   12..16  reserved u32 = 0
//!   16..24  entry_count u64
//!   24..32  posting_count u64
//!   32..40  dir_off u64 (= 64)
//!   40..48  keys_off u64 (= 64 + 257*8)
//!   48..56  offs_off u64 (= keys_off + 4*entry_count)
//!   56..64  postings_off u64 (= align8(offs_off + 8*(entry_count+1)))
//! directory : [u64; 257], dir[b] = first key index whose top byte >= b
//! keys      : [u32; entry_count] ascending, every key < 2^24
//! offsets   : [u64; entry_count + 1] absolute offsets; offsets[n] = file length
//! postings  : per entry, doc ids ascending, delta ULEB128 (first = doc id)
//! ```
//!
//! Lookups use `pread`-style reads only: header and directory at open, then a
//! bounded binary search over one bucket of keys per query trigram.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use super::{create_private_file, read_exact_at};
use crate::error::{Result, SeekError};

pub const TRIGRAMS_MAGIC: &[u8; 8] = b"SEEKTRG1";
pub const TRIGRAMS_VERSION: u32 = 1;
pub const TRIGRAMS_HEADER_LEN: usize = 64;
pub const TRIGRAM_BUCKETS: usize = 257;
pub const DIRECTORY_OFF: u64 = 64;
pub const KEYS_OFF: u64 = DIRECTORY_OFF + (TRIGRAM_BUCKETS as u64) * 8; // 2120
/// Highest 24-bit trigram key.
pub const MAX_TRIGRAM: u32 = (1 << 24) - 1;

/// Encode one unsigned LEB128 varint.
pub fn encode_uleb128(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Decode one unsigned LEB128 varint from `bytes[*pos..]`, advancing `*pos`.
pub fn decode_uleb128(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;
    loop {
        let byte = *bytes.get(*pos)?;
        *pos += 1;
        if shift >= 64 {
            return None;
        }
        let low = (byte & 0x7F) as u64;
        if shift == 63 && low > 1 {
            return None;
        }
        value |= low << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

/// Statistics returned when a trigram index file is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrigramStats {
    pub entry_count: u64,
    pub posting_count: u64,
    pub bytes: u64,
}

struct PostingList {
    last_doc: u32,
    bytes: Vec<u8>,
}

/// Streaming builder for `trigrams.bin`.
///
/// Documents must be added in strictly increasing doc-id order with sorted,
/// unique trigram keys (`< 2^24`). The aggregator in the build pipeline and the
/// daemon both guarantee this ordering.
#[derive(Default)]
pub struct TrigramIndexBuilder {
    entries: HashMap<u32, PostingList>,
    posting_count: u64,
}

impl TrigramIndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one document's sorted unique trigrams.
    pub fn add_doc(&mut self, doc: u32, sorted_unique_trigrams: &[u32]) {
        for &tri in sorted_unique_trigrams {
            assert!(tri <= MAX_TRIGRAM, "trigram key out of range: {tri:#x}");
            match self.entries.get_mut(&tri) {
                Some(list) => {
                    assert!(
                        doc > list.last_doc,
                        "doc ids must be added in strictly increasing order ({doc} after {})",
                        list.last_doc
                    );
                    encode_uleb128((doc - list.last_doc) as u64, &mut list.bytes);
                    list.last_doc = doc;
                }
                None => {
                    let mut bytes = Vec::with_capacity(2);
                    encode_uleb128(doc as u64, &mut bytes);
                    self.entries.insert(
                        tri,
                        PostingList {
                            last_doc: doc,
                            bytes,
                        },
                    );
                }
            }
            self.posting_count += 1;
        }
    }

    pub fn entry_count(&self) -> u64 {
        self.entries.len() as u64
    }

    pub fn posting_count(&self) -> u64 {
        self.posting_count
    }

    /// Write the index to `path` (0600), sorted by key, and fsync it.
    pub fn finish(self, path: &Path) -> Result<TrigramStats> {
        let mut keys: Vec<u32> = self.entries.keys().copied().collect();
        keys.sort_unstable();
        let entry_count = keys.len() as u64;
        let posting_count = self.posting_count;

        // Directory: first key index whose top byte is >= b.
        let mut directory = [0u64; TRIGRAM_BUCKETS];
        let mut idx = 0usize;
        for (b, slot) in directory.iter_mut().enumerate() {
            while idx < keys.len() && ((keys[idx] >> 16) as usize) < b {
                idx += 1;
            }
            *slot = idx as u64;
        }

        let keys_off = KEYS_OFF;
        let offs_off = keys_off + 4 * entry_count;
        let postings_off = align8(offs_off + 8 * (entry_count + 1));
        let mut offsets = Vec::with_capacity(keys.len() + 1);
        let mut cursor = postings_off;
        for key in &keys {
            offsets.push(cursor);
            cursor += self.entries[key].bytes.len() as u64;
        }
        offsets.push(cursor);
        let total_len = cursor;

        let file = create_private_file(path)?;
        let mut out = BufWriter::new(file);
        let io_err = |source: std::io::Error| SeekError::Io {
            path: path.to_path_buf(),
            source,
        };

        let mut header = [0u8; TRIGRAMS_HEADER_LEN];
        header[0..8].copy_from_slice(TRIGRAMS_MAGIC);
        header[8..12].copy_from_slice(&TRIGRAMS_VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&0u32.to_le_bytes());
        header[16..24].copy_from_slice(&entry_count.to_le_bytes());
        header[24..32].copy_from_slice(&posting_count.to_le_bytes());
        header[32..40].copy_from_slice(&DIRECTORY_OFF.to_le_bytes());
        header[40..48].copy_from_slice(&keys_off.to_le_bytes());
        header[48..56].copy_from_slice(&offs_off.to_le_bytes());
        header[56..64].copy_from_slice(&postings_off.to_le_bytes());
        out.write_all(&header).map_err(io_err)?;

        for entry in directory {
            out.write_all(&entry.to_le_bytes()).map_err(io_err)?;
        }
        for key in &keys {
            out.write_all(&key.to_le_bytes()).map_err(io_err)?;
        }
        for offset in &offsets {
            out.write_all(&offset.to_le_bytes()).map_err(io_err)?;
        }
        // Zero padding up to `postings_off`.
        let written = HEADER_AND_META_LEN
            .checked_add(entry_count * 4)
            .and_then(|v| v.checked_add((entry_count + 1) * 8));
        let metadata_written = TRIGRAMS_HEADER_LEN as u64
            + (TRIGRAM_BUCKETS as u64) * 8
            + entry_count * 4
            + (entry_count + 1) * 8;
        debug_assert_eq!(written, Some(metadata_written));
        for _ in metadata_written..postings_off {
            out.write_all(&[0u8]).map_err(io_err)?;
        }
        for key in &keys {
            out.write_all(&self.entries[key].bytes).map_err(io_err)?;
        }
        out.flush().map_err(io_err)?;
        let file = out.into_inner().map_err(|err| io_err(err.into_error()))?;
        file.sync_all().map_err(io_err)?;
        let actual_len = file.metadata().map_err(io_err)?.len();
        debug_assert_eq!(actual_len, total_len);
        Ok(TrigramStats {
            entry_count,
            posting_count,
            bytes: actual_len,
        })
    }
}

const HEADER_AND_META_LEN: u64 = TRIGRAMS_HEADER_LEN as u64 + (TRIGRAM_BUCKETS as u64) * 8;

fn align8(value: u64) -> u64 {
    value.div_ceil(8) * 8
}

/// Result of intersecting posting lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidates {
    /// No document can contain the query trigrams.
    Empty,
    /// Candidate document ids in ascending order.
    Docs(Vec<u32>),
    /// The smallest posting list exceeded the candidate cap; callers fall back
    /// to scanning. `smallest` is that list's doc count.
    TooMany { smallest: u64 },
}

/// Reader for a published `trigrams.bin` file.
pub struct TrigramIndexReader {
    file: File,
    entry_count: u64,
    posting_count: u64,
    directory: [u64; TRIGRAM_BUCKETS],
    keys_off: u64,
    offs_off: u64,
    postings_off: u64,
    file_len: u64,
}

impl TrigramIndexReader {
    /// Open and validate the header and directory of `path`.
    pub fn open(path: &Path, expected_entries: Option<u64>) -> Result<Self> {
        let file = File::open(path).map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let file_len = file
            .metadata()
            .map_err(|source| SeekError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        let corrupt = |detail: String| SeekError::IndexCorrupt(format!("trigrams.bin: {detail}"));

        if file_len < TRIGRAMS_HEADER_LEN as u64 {
            return Err(corrupt(
                "file is shorter than the 64-byte header".to_string(),
            ));
        }
        let mut header = [0u8; TRIGRAMS_HEADER_LEN];
        read_exact_at(&file, &mut header, 0)
            .map_err(|err| corrupt(format!("cannot read header: {err}")))?;
        if &header[0..8] != TRIGRAMS_MAGIC {
            return Err(corrupt("bad magic".to_string()));
        }
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if version != TRIGRAMS_VERSION {
            return Err(corrupt(format!(
                "unsupported version {version} (expected {TRIGRAMS_VERSION})"
            )));
        }
        let reserved = u32::from_le_bytes(header[12..16].try_into().unwrap());
        if reserved != 0 {
            return Err(corrupt("nonzero reserved header field".to_string()));
        }
        let entry_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let posting_count = u64::from_le_bytes(header[24..32].try_into().unwrap());
        let dir_off = u64::from_le_bytes(header[32..40].try_into().unwrap());
        let keys_off = u64::from_le_bytes(header[40..48].try_into().unwrap());
        let offs_off = u64::from_le_bytes(header[48..56].try_into().unwrap());
        let postings_off = u64::from_le_bytes(header[56..64].try_into().unwrap());

        if dir_off != DIRECTORY_OFF {
            return Err(corrupt(format!("invalid directory offset {dir_off}")));
        }
        if keys_off != KEYS_OFF {
            return Err(corrupt(format!("invalid keys offset {keys_off}")));
        }
        let expected_offs_off = keys_off
            .checked_add(
                entry_count
                    .checked_mul(4)
                    .ok_or_else(|| corrupt("entry count overflow".into()))?,
            )
            .ok_or_else(|| corrupt("keys region overflow".into()))?;
        if offs_off != expected_offs_off {
            return Err(corrupt(format!(
                "offsets offset {offs_off} does not follow keys ({expected_offs_off})"
            )));
        }
        let offs_end = offs_off
            .checked_add(
                entry_count
                    .checked_add(1)
                    .ok_or_else(|| corrupt("entry count overflow".into()))?
                    .checked_mul(8)
                    .ok_or_else(|| corrupt("offset table overflow".into()))?,
            )
            .ok_or_else(|| corrupt("offset table overflow".into()))?;
        let expected_postings_off = offs_end
            .checked_add(7)
            .map(|value| value / 8 * 8)
            .ok_or_else(|| corrupt("postings offset overflow".into()))?;
        if postings_off != expected_postings_off {
            return Err(corrupt(format!(
                "postings offset {postings_off} does not match alignment ({expected_postings_off})"
            )));
        }
        if postings_off > file_len {
            return Err(corrupt(format!(
                "postings offset {postings_off} is past end of file ({file_len})"
            )));
        }
        if let Some(expected) = expected_entries
            && expected != entry_count
        {
            return Err(corrupt(format!(
                "entry count {entry_count} does not match meta ({expected})"
            )));
        }

        let mut dir_bytes = [0u8; TRIGRAM_BUCKETS * 8];
        read_exact_at(&file, &mut dir_bytes, DIRECTORY_OFF)
            .map_err(|err| corrupt(format!("cannot read directory: {err}")))?;
        let mut directory = [0u64; TRIGRAM_BUCKETS];
        for (i, slot) in directory.iter_mut().enumerate() {
            *slot = u64::from_le_bytes(dir_bytes[i * 8..i * 8 + 8].try_into().unwrap());
        }
        if directory[0] != 0 || directory[TRIGRAM_BUCKETS - 1] != entry_count {
            return Err(corrupt(
                "directory bounds do not match entry count".to_string(),
            ));
        }
        for pair in directory.windows(2) {
            if pair[0] > pair[1] || pair[1] > entry_count {
                return Err(corrupt(
                    "directory is not monotonic or exceeds entry count".to_string(),
                ));
            }
        }

        Ok(Self {
            file,
            entry_count,
            posting_count,
            directory,
            keys_off,
            offs_off,
            postings_off,
            file_len,
        })
    }

    pub fn entry_count(&self) -> u64 {
        self.entry_count
    }

    pub fn posting_count(&self) -> u64 {
        self.posting_count
    }

    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    fn corrupt(&self, detail: impl Into<String>) -> SeekError {
        SeekError::IndexCorrupt(format!("trigrams.bin: {}", detail.into()))
    }

    fn read_key(&self, index: u64) -> Result<u32> {
        debug_assert!(index < self.entry_count);
        let mut buf = [0u8; 4];
        read_exact_at(&self.file, &mut buf, self.keys_off + index * 4)
            .map_err(|err| self.corrupt(format!("cannot read key {index}: {err}")))?;
        Ok(u32::from_le_bytes(buf))
    }

    fn read_offsets(&self, index: u64) -> Result<(u64, u64)> {
        let mut buf = [0u8; 16];
        read_exact_at(&self.file, &mut buf, self.offs_off + index * 8)
            .map_err(|err| self.corrupt(format!("cannot read offsets {index}: {err}")))?;
        let start = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let end = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        Ok((start, end))
    }

    /// Byte range `[start, end)` of the posting list for `tri`.
    pub fn posting_range(&self, tri: u32) -> Result<Option<(u64, u64)>> {
        if tri > MAX_TRIGRAM {
            return Ok(None);
        }
        let bucket = (tri >> 16) as usize;
        let mut lo = self.directory[bucket];
        let mut hi = self.directory[bucket + 1];
        // Binary search for the first key >= tri inside the bucket.
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let key = self.read_key(mid)?;
            if key < tri {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= self.directory[bucket + 1] {
            return Ok(None);
        }
        if self.read_key(lo)? != tri {
            return Ok(None);
        }
        let (start, end) = self.read_offsets(lo)?;
        if start < self.postings_off || end < start || end > self.file_len {
            return Err(self.corrupt(format!(
                "posting range [{start}, {end}) out of bounds (postings start {}, file length {})",
                self.postings_off, self.file_len
            )));
        }
        Ok(Some((start, end)))
    }

    fn read_posting_bytes(&self, start: u64, end: u64) -> Result<Vec<u8>> {
        let len_u64 = end
            .checked_sub(start)
            .ok_or_else(|| self.corrupt("reversed posting range"))?;
        if end > self.file_len {
            return Err(self.corrupt("posting range past end of file"));
        }
        let len = usize::try_from(len_u64)
            .map_err(|_| self.corrupt("posting range too large for memory"))?;
        let mut bytes = vec![0u8; len];
        read_exact_at(&self.file, &mut bytes, start)
            .map_err(|err| self.corrupt(format!("cannot read postings: {err}")))?;
        Ok(bytes)
    }

    /// Intersect posting lists for unique query trigrams, ascending doc ids.
    pub fn candidates(&self, tris: &[u32], max_candidates: usize) -> Result<Candidates> {
        self.candidates_impl(tris, max_candidates, None)
    }

    /// Like [`TrigramIndexReader::candidates`] but rejects decoded doc ids
    /// `>= doc_count` as [`SeekError::IndexCorrupt`] (a corrupt posting list
    /// must not reach callers that index into `files.bin`).
    pub fn candidates_bounded(
        &self,
        tris: &[u32],
        max_candidates: usize,
        doc_count: u32,
    ) -> Result<Candidates> {
        self.candidates_impl(tris, max_candidates, Some(doc_count))
    }

    fn check_doc(&self, doc: u32, doc_count: Option<u32>) -> Result<()> {
        if let Some(count) = doc_count
            && doc >= count
        {
            return Err(self.corrupt(format!(
                "posting doc id {doc} is out of range (doc count {count})"
            )));
        }
        Ok(())
    }

    fn candidates_impl(
        &self,
        tris: &[u32],
        max_candidates: usize,
        doc_count: Option<u32>,
    ) -> Result<Candidates> {
        if tris.is_empty() {
            // Never produced by a ≥3-byte query; signal "cannot use index".
            return Ok(Candidates::TooMany { smallest: u64::MAX });
        }
        let mut unique: Vec<u32> = tris.to_vec();
        unique.sort_unstable();
        unique.dedup();

        let mut ranges: Vec<(u64, u64)> = Vec::with_capacity(unique.len());
        for tri in unique {
            match self.posting_range(tri)? {
                Some(range) => ranges.push(range),
                None => return Ok(Candidates::Empty),
            }
        }
        // Decode the shortest posting list first.
        ranges.sort_by_key(|&(start, end)| end - start);
        let (start, end) = ranges[0];
        let smallest_bytes = self.read_posting_bytes(start, end)?;
        let mut decoder = PostingDecoder::new(&smallest_bytes);
        let mut candidates: Vec<u32> = Vec::new();
        let mut count: u64 = 0;
        let mut too_many = false;
        while let Some(doc) = decoder.next_doc().map_err(|e| self.corrupt(e))? {
            self.check_doc(doc, doc_count)?;
            count += 1;
            if count <= max_candidates as u64 {
                candidates.push(doc);
            } else {
                too_many = true;
            }
        }
        if too_many {
            return Ok(Candidates::TooMany { smallest: count });
        }
        if candidates.is_empty() {
            return Ok(Candidates::Empty);
        }

        // Merge the remaining lists against the candidate vector.
        let mut next: Vec<u32> = Vec::new();
        for &(start, end) in &ranges[1..] {
            let bytes = self.read_posting_bytes(start, end)?;
            let mut decoder = PostingDecoder::new(&bytes);
            next.clear();
            let mut i = 0usize;
            while let Some(doc) = decoder.next_doc().map_err(|e| self.corrupt(e))? {
                self.check_doc(doc, doc_count)?;
                while i < candidates.len() && candidates[i] < doc {
                    i += 1;
                }
                if i >= candidates.len() {
                    break;
                }
                if candidates[i] == doc {
                    next.push(doc);
                    i += 1;
                    if i >= candidates.len() {
                        break;
                    }
                }
            }
            std::mem::swap(&mut candidates, &mut next);
            if candidates.is_empty() {
                return Ok(Candidates::Empty);
            }
        }
        Ok(Candidates::Docs(candidates))
    }

    /// Decode one posting list range into doc ids (used by tests/tools).
    pub fn decode_range(&self, start: u64, end: u64) -> Result<Vec<u32>> {
        let bytes = self.read_posting_bytes(start, end)?;
        let mut decoder = PostingDecoder::new(&bytes);
        let mut out = Vec::new();
        while let Some(doc) = decoder.next_doc().map_err(|e| self.corrupt(e))? {
            out.push(doc);
        }
        Ok(out)
    }
}

/// Streaming delta-varint doc-id decoder.
pub struct PostingDecoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    prev: u64,
    first: bool,
}

impl<'a> PostingDecoder<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            prev: 0,
            first: true,
        }
    }

    /// Next doc id, or `Err(detail)` on malformed postings.
    pub fn next_doc(&mut self) -> std::result::Result<Option<u32>, String> {
        if self.pos >= self.bytes.len() {
            if self.first && !self.bytes.is_empty() {
                return Err("truncated posting list".to_string());
            }
            if self.bytes.is_empty() && self.first {
                return Err("empty posting list".to_string());
            }
            return Ok(None);
        }
        let value = decode_uleb128(self.bytes, &mut self.pos)
            .ok_or_else(|| "invalid varint in posting list".to_string())?;
        let doc = if self.first {
            self.first = false;
            value
        } else {
            if value == 0 {
                return Err("posting deltas must be positive".to_string());
            }
            self.prev
                .checked_add(value)
                .ok_or_else(|| "posting doc id overflow".to_string())?
        };
        if doc > u32::MAX as u64 {
            return Err("posting doc id exceeds u32".to_string());
        }
        self.prev = doc;
        Ok(Some(doc as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(path: &Path, docs: &[&[u32]]) -> TrigramStats {
        let mut builder = TrigramIndexBuilder::new();
        for (i, tris) in docs.iter().enumerate() {
            builder.add_doc(i as u32, tris);
        }
        builder.finish(path).unwrap()
    }

    #[test]
    fn varint_round_trip() {
        for value in [
            0u64,
            1,
            127,
            128,
            255,
            300,
            16_383,
            16_384,
            u32::MAX as u64,
            u64::MAX,
        ] {
            let mut buf = Vec::new();
            encode_uleb128(value, &mut buf);
            let mut pos = 0;
            assert_eq!(decode_uleb128(&buf, &mut pos), Some(value));
            assert_eq!(pos, buf.len());
            if value <= u32::MAX as u64 {
                assert!(buf.len() <= 5, "u32 varint should be ≤ 5 bytes");
            }
        }
        // Truncated / overflowing encodings fail cleanly.
        assert_eq!(decode_uleb128(&[0x80], &mut 0), None);
        let mut pos = 0;
        assert_eq!(decode_uleb128(&[0xFF; 11], &mut pos), None);
        let mut pos = 0;
        assert_eq!(decode_uleb128(&[], &mut pos), None);
    }

    #[test]
    fn empty_index_and_header_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trigrams.bin");
        let stats = build(&path, &[]);
        assert_eq!(stats.entry_count, 0);
        assert_eq!(stats.posting_count, 0);
        // 64 header + 2056 directory + 0 keys + 8 offsets, aligned to 8 => 2128.
        assert_eq!(stats.bytes, 2128);
        let reader = TrigramIndexReader::open(&path, Some(0)).unwrap();
        assert_eq!(reader.entry_count(), 0);
        assert_eq!(reader.posting_count(), 0);
        assert_eq!(reader.posting_range(0x414243).unwrap(), None);
        assert_eq!(
            reader.candidates(&[0x414243], 100).unwrap(),
            Candidates::Empty
        );
    }

    #[test]
    fn postings_round_trip_and_intersection() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trigrams.bin");
        let tri_a = 0x010203;
        let tri_b = 0xA0B0C0;
        let tri_c = 0xFFFFFF;
        // Doc 0: a,b ; Doc 1: a ; Doc 2: b,c ; Doc 3: a,b,c ; Doc 5: c
        let docs: Vec<Vec<u32>> = vec![
            vec![tri_a, tri_b],
            vec![tri_a],
            vec![tri_b, tri_c],
            vec![tri_a, tri_b, tri_c],
            vec![],
            vec![tri_c],
        ];
        let refs: Vec<&[u32]> = docs.iter().map(|d| d.as_slice()).collect();
        let stats = build(&path, &refs);
        assert_eq!(stats.entry_count, 3);
        assert_eq!(stats.posting_count, 9);

        let reader = TrigramIndexReader::open(&path, Some(3)).unwrap();
        assert_eq!(reader.posting_count(), 9);
        for (tri, expected) in [
            (tri_a, vec![0u32, 1, 3]),
            (tri_b, vec![0, 2, 3]),
            (tri_c, vec![2, 3, 5]),
        ] {
            let (start, end) = reader.posting_range(tri).unwrap().unwrap();
            assert_eq!(reader.decode_range(start, end).unwrap(), expected);
        }
        assert_eq!(reader.posting_range(0x010204).unwrap(), None);
        assert_eq!(reader.posting_range(0xFFFFFFFF).unwrap(), None);

        assert_eq!(
            reader.candidates(&[tri_a], 100).unwrap(),
            Candidates::Docs(vec![0, 1, 3])
        );
        assert_eq!(
            reader.candidates(&[tri_a, tri_b], 100).unwrap(),
            Candidates::Docs(vec![0, 3])
        );
        assert_eq!(
            reader.candidates(&[tri_a, tri_b, tri_c], 100).unwrap(),
            Candidates::Docs(vec![3])
        );
        assert_eq!(
            reader.candidates(&[tri_b, tri_c], 100).unwrap(),
            Candidates::Docs(vec![2, 3])
        );
        assert_eq!(
            reader.candidates(&[tri_a, tri_c], 100).unwrap(),
            Candidates::Docs(vec![3])
        );
        // No doc contains both 0x010203 and a missing trigram.
        assert_eq!(
            reader.candidates(&[tri_a, 0x010204], 100).unwrap(),
            Candidates::Empty
        );
        // Duplicate query trigrams are deduplicated.
        assert_eq!(
            reader.candidates(&[tri_a, tri_a], 100).unwrap(),
            Candidates::Docs(vec![0, 1, 3])
        );
        // Candidate cap → TooMany with the smallest list's count.
        assert_eq!(
            reader.candidates(&[tri_a, tri_b], 2).unwrap(),
            Candidates::TooMany { smallest: 3 }
        );
        assert_eq!(
            reader.candidates(&[tri_a, tri_b], 3).unwrap(),
            Candidates::Docs(vec![0, 3])
        );
    }

    #[test]
    fn many_docs_across_buckets() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trigrams.bin");
        let mut builder = TrigramIndexBuilder::new();
        let mut keys = Vec::new();
        for i in 0..500u32 {
            // Spread keys across all 256 buckets by top byte.
            let tri = ((i % 256) << 16) | (i << 4) | (i & 0xF);
            keys.push((tri, i));
        }
        for (doc, (tri, _)) in keys.iter().enumerate() {
            builder.add_doc(doc as u32, &[*tri]);
        }
        builder.finish(&path).unwrap();
        let reader = TrigramIndexReader::open(&path, None).unwrap();
        for (doc, (tri, _)) in keys.iter().enumerate() {
            let range = reader.posting_range(*tri).unwrap().unwrap();
            assert_eq!(
                reader.decode_range(range.0, range.1).unwrap(),
                vec![doc as u32]
            );
        }
        // Key that falls between stored keys in a bucket resolves to None.
        assert_eq!(reader.posting_range(0xFF0000).unwrap(), None);
    }

    #[test]
    fn reader_rejects_corrupt_headers_and_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trigrams.bin");
        let docs: [&[u32]; 2] = [&[0x111111, 0x222222], &[0x111111]];
        build(&path, &docs);
        let good = std::fs::read(&path).unwrap();

        assert!(TrigramIndexReader::open(&path, Some(99)).is_err());

        let tmp2 = tempfile::tempdir().unwrap();
        let check = |name: &str, mutate: &dyn Fn(&mut Vec<u8>)| {
            let p = tmp2.path().join(name);
            let mut bytes = good.clone();
            mutate(&mut bytes);
            std::fs::write(&p, &bytes).unwrap();
            assert!(
                TrigramIndexReader::open(&p, None).is_err(),
                "{name} should be rejected"
            );
        };
        check("bad_magic", &|b| b[0] = b'X');
        check("bad_version", &|b| {
            b[8..12].copy_from_slice(&2u32.to_le_bytes())
        });
        check("reserved", &|b| {
            b[12..16].copy_from_slice(&1u32.to_le_bytes())
        });
        check("dir_off", &|b| {
            b[32..40].copy_from_slice(&128u64.to_le_bytes())
        });
        check("keys_off", &|b| {
            b[40..48].copy_from_slice(&64u64.to_le_bytes())
        });
        check("offs_off", &|b| {
            b[48..56].copy_from_slice(&64u64.to_le_bytes())
        });
        check("postings_off", &|b| {
            b[56..64].copy_from_slice(&8u64.to_le_bytes())
        });
        check("truncated", &|b| b.truncate(100));
        check("dir_last", &|b| {
            let at = 64 + 256 * 8;
            b[at..at + 8].copy_from_slice(&99u64.to_le_bytes());
        });
        check("dir_non_monotonic", &|b| {
            let at = 64 + 8;
            b[at..at + 8].copy_from_slice(&99u64.to_le_bytes());
        });

        // A posting offset that points past the file is detected at lookup time.
        let p = tmp2.path().join("bad_offset");
        let mut bytes = good.clone();
        let offs_off = u64::from_le_bytes(bytes[48..56].try_into().unwrap()) as usize;
        bytes[offs_off + 8..offs_off + 16].copy_from_slice(&999_999u64.to_le_bytes());
        std::fs::write(&p, &bytes).unwrap();
        let reader = TrigramIndexReader::open(&p, None).unwrap();
        assert!(reader.posting_range(0x111111).is_err());
    }

    #[test]
    fn decoder_rejects_malformed_postings() {
        // Empty range is malformed for an existing key.
        let mut dec = PostingDecoder::new(&[]);
        assert!(dec.next_doc().is_err());
        // Truncated varint.
        let mut dec = PostingDecoder::new(&[0x80]);
        assert!(dec.next_doc().is_err());
        // Zero delta.
        let mut dec = PostingDecoder::new(&[1, 0]);
        assert!(dec.next_doc().unwrap() == Some(1));
        assert!(dec.next_doc().is_err());
        // Doc id beyond u32::MAX.
        let mut v = Vec::new();
        encode_uleb128(u32::MAX as u64 + 1, &mut v);
        let mut dec = PostingDecoder::new(&v);
        assert!(dec.next_doc().is_err());
    }

    #[test]
    fn builder_rejects_out_of_order_docs() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.bin");
        let mut builder = TrigramIndexBuilder::new();
        builder.add_doc(5, &[0x010203]);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            builder.add_doc(3, &[0x010203]);
        }));
        assert!(result.is_err());
        let _ = path;
    }

    #[test]
    fn crafted_headers_are_rejected_without_panic_or_oom() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trigrams.bin");
        let cases = [
            // Overflowing entry count (formerly panicked at entry_count + 1).
            (u64::MAX, 0, KEYS_OFF, KEYS_OFF, KEYS_OFF),
            (u64::MAX, u64::MAX, KEYS_OFF, u64::MAX, u64::MAX),
            // keys region overflow.
            (1u64 << 62, 0, KEYS_OFF, KEYS_OFF + 4, KEYS_OFF),
            // Offsets not matching the computed layout.
            (1, 0, KEYS_OFF, KEYS_OFF + 4, KEYS_OFF),
            (1, 0, KEYS_OFF, KEYS_OFF, 0),
            // Postings offset past end of the 64-byte file.
            (0, 0, KEYS_OFF, KEYS_OFF, 1 << 32),
        ];
        for (entry_count, posting_count, keys_off, offs_off, postings_off) in cases {
            let mut bytes = vec![0u8; TRIGRAMS_HEADER_LEN];
            bytes[0..8].copy_from_slice(TRIGRAMS_MAGIC);
            bytes[8..12].copy_from_slice(&TRIGRAMS_VERSION.to_le_bytes());
            bytes[16..24].copy_from_slice(&entry_count.to_le_bytes());
            bytes[24..32].copy_from_slice(&posting_count.to_le_bytes());
            bytes[32..40].copy_from_slice(&DIRECTORY_OFF.to_le_bytes());
            bytes[40..48].copy_from_slice(&keys_off.to_le_bytes());
            bytes[48..56].copy_from_slice(&offs_off.to_le_bytes());
            bytes[56..64].copy_from_slice(&postings_off.to_le_bytes());
            std::fs::write(&path, &bytes).unwrap();
            match TrigramIndexReader::open(&path, None) {
                Err(err) => assert!(
                    matches!(err, SeekError::IndexCorrupt(_)),
                    "expected IndexCorrupt, got {err:?}"
                ),
                Ok(_) => panic!("crafted header must be rejected"),
            }
        }
    }
}
