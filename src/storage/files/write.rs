//! Writing `files.bin` tables.

use std::io::{BufWriter, Write};
use std::path::Path;

use super::super::{create_private_file, validate_rel_path};
use super::table::{
    DOC_META_LEN, DirRecord, DocRecord, FILES_HEADER_LEN, FILES_MAGIC, FILES_VERSION,
    FLAG_HAS_TRIGRAMS, FilesTable,
};
use crate::error::{Result, SeekError};

impl FilesTable {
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
}
