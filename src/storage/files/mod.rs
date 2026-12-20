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

mod parse;
mod table;
#[cfg(test)]
mod tests;
mod write;

pub use table::{
    DOC_META_LEN, DirRecord, DocMeta, DocRecord, DocRef, FILES_HEADER_LEN, FILES_MAGIC,
    FILES_VERSION, FLAG_HAS_TRIGRAMS, FilesTable, scope_contains, scope_contains_dir,
};
