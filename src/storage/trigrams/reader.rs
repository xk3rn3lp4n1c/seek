//! Reader and candidate intersection for `trigrams.bin`.

use std::fs::File;
use std::path::Path;

use super::super::read_exact_at;
use super::builder::{
    DIRECTORY_OFF, KEYS_OFF, MAX_TRIGRAM, TRIGRAM_BUCKETS, TRIGRAMS_HEADER_LEN, TRIGRAMS_MAGIC,
    TRIGRAMS_VERSION,
};
use super::varint::decode_uleb128;
use crate::error::{Result, SeekError};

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
