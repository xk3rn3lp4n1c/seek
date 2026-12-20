//! Streaming builder for `trigrams.bin`.

use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::Path;

use super::super::create_private_file;
use super::varint::encode_uleb128;
use crate::error::{Result, SeekError};

pub const TRIGRAMS_MAGIC: &[u8; 8] = b"SEEKTRG1";
pub const TRIGRAMS_VERSION: u32 = 1;
pub const TRIGRAMS_HEADER_LEN: usize = 64;
pub const TRIGRAM_BUCKETS: usize = 257;
pub const DIRECTORY_OFF: u64 = 64;
pub const KEYS_OFF: u64 = DIRECTORY_OFF + (TRIGRAM_BUCKETS as u64) * 8; // 2120
/// Highest 24-bit trigram key.
pub const MAX_TRIGRAM: u32 = (1 << 24) - 1;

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
