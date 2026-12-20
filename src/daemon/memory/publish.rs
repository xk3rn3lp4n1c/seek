//! Publishing in-memory state as a complete new generation.

use std::path::Path;
use std::time::Instant;

use crate::config::{AppPaths, create_private_dir_all};
use crate::error::{Result, SeekError};
use crate::storage::files::{DirRecord, DocRecord, FilesTable};
use crate::storage::generation::{self, FILES_FILE, GenerationMeta, TRIGRAMS_FILE, write_meta};
use crate::storage::trigrams::TrigramIndexBuilder;
use crate::storage::{RootId, SCHEMA_VERSION, now_unix_ns, sync_dir};

use super::state::{MemoryIndex, PublishedGeneration};

impl MemoryIndex {
    pub fn write_generation(
        &self,
        paths: &AppPaths,
        root_abs: &Path,
        root_id: RootId,
        generation: u64,
        built_by: &str,
    ) -> Result<PublishedGeneration> {
        let started = Instant::now();
        let root_dir = paths.root_dir(&root_id);
        create_private_dir_all(&root_dir)?;
        let tmp_dir = generation::begin_tmp(&root_dir, generation)?;

        let result = (|| -> Result<PublishedGeneration> {
            let doc_records: Vec<DocRecord> = self
                .docs
                .values()
                .map(|doc| DocRecord {
                    rel_path: doc.rel_path.clone(),
                    size: doc.size,
                    mtime_ns: doc.mtime_ns,
                    has_trigrams: !doc.trigrams.is_empty(),
                })
                .collect();
            let dir_records: Vec<DirRecord> = self
                .dirs
                .iter()
                .map(|rel_path| DirRecord {
                    rel_path: rel_path.clone(),
                })
                .collect();

            let files_path = tmp_dir.join(FILES_FILE);
            FilesTable::write(&files_path, &doc_records, &dir_records)?;
            let files_bytes = std::fs::metadata(&files_path)
                .map_err(|source| SeekError::Io {
                    path: files_path.clone(),
                    source,
                })?
                .len();

            let mut builder = TrigramIndexBuilder::new();
            for (doc_id, doc) in self.docs.values().enumerate() {
                if !doc.trigrams.is_empty() {
                    builder.add_doc(doc_id as u32, &doc.trigrams);
                }
            }
            let trigrams_path = tmp_dir.join(TRIGRAMS_FILE);
            let stats = builder.finish(&trigrams_path)?;

            let elapsed = started.elapsed();
            let built_at_ns = now_unix_ns();
            let meta = GenerationMeta {
                schema_version: SCHEMA_VERSION,
                root_id: root_id.to_hex(),
                root_path: root_abs.to_string_lossy().into_owned(),
                generation,
                built_at_unix_ms: built_at_ns / 1_000_000,
                built_at_unix_ns: built_at_ns,
                build_duration_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
                built_by: built_by.to_string(),
                doc_count: doc_records.len() as u64,
                dir_count: dir_records.len() as u64,
                total_bytes: self.docs.values().map(|doc| doc.size).sum(),
                trigram_count: stats.entry_count,
                posting_count: stats.posting_count,
                files_bytes,
                trigrams_bytes: stats.bytes,
                policy: self.policy.clone(),
            };
            write_meta(&tmp_dir, &meta)?;
            let _ = sync_dir(&tmp_dir);
            generation::publish(&root_dir, generation, &tmp_dir)?;
            Ok(PublishedGeneration {
                generation,
                built_at_unix_ns: meta.built_at_unix_ns,
                built_at_unix_ms: meta.built_at_unix_ms,
                doc_count: meta.doc_count,
                dir_count: meta.dir_count,
                trigram_count: meta.trigram_count,
                posting_count: meta.posting_count,
                files_bytes,
                trigrams_bytes: stats.bytes,
                duration_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
                policy: self.policy.clone(),
            })
        })();

        if result.is_err() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        result
    }
}
