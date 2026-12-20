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

mod builder;
mod reader;
#[cfg(test)]
mod tests;
mod varint;

pub use builder::{
    DIRECTORY_OFF, KEYS_OFF, MAX_TRIGRAM, TRIGRAM_BUCKETS, TRIGRAMS_HEADER_LEN, TRIGRAMS_MAGIC,
    TRIGRAMS_VERSION, TrigramIndexBuilder, TrigramStats,
};
pub use reader::{Candidates, PostingDecoder, TrigramIndexReader};
pub use varint::{decode_uleb128, encode_uleb128};
