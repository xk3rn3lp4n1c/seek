//! Parsing and validation of `files.bin` byte images.

use super::super::validate_rel_path;
use super::table::{
    DOC_META_LEN, DocMeta, FILES_HEADER_LEN, FILES_MAGIC, FILES_VERSION, FilesTable, KNOWN_FLAGS,
};
use crate::error::{Result, SeekError};

impl FilesTable {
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
}
