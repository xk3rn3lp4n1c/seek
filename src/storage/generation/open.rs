//! Opening and validating published generations.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::files::FilesTable;
use super::super::trigrams::TrigramIndexReader;
use super::super::{RootId, SCHEMA_VERSION, now_unix_ms};
use super::meta::{
    FILES_FILE, GenerationMeta, META_FILE, TRIGRAMS_FILE, gen_dir_name, read_current_lenient,
};
use crate::error::Result;

/// Result of opening the current generation of a root.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum OpenOutcome {
    Valid(Generation),
    Missing,
    Corrupt(String),
    Incompatible { found: u32, expected: u32 },
}

impl OpenOutcome {
    /// Short state token used by `index list` / `index status`.
    pub fn state_str(&self) -> &'static str {
        match self {
            Self::Valid(_) => "ok",
            Self::Missing => "missing",
            Self::Corrupt(_) => "corrupt",
            Self::Incompatible { .. } => "incompatible",
        }
    }
}

/// A validated, open generation (files table + trigram reader).
pub struct Generation {
    pub root_id: RootId,
    pub generation: u64,
    pub dir: PathBuf,
    pub meta: GenerationMeta,
    pub files: FilesTable,
    pub trigrams: TrigramIndexReader,
    /// Wall-clock time when this generation was opened.
    pub opened_at_unix_ms: u64,
}

impl std::fmt::Debug for Generation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Generation")
            .field("root_id", &self.root_id)
            .field("generation", &self.generation)
            .field("dir", &self.dir)
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

impl Generation {
    /// Open the generation referenced by `current` for `root_id`.
    pub fn open_current(root_dir: &Path, root_id: RootId) -> Result<OpenOutcome> {
        let first = match read_current_lenient(root_dir) {
            Ok(Some(generation)) => generation,
            Ok(None) => return Ok(OpenOutcome::Missing),
            Err(detail) => return Ok(OpenOutcome::Corrupt(detail)),
        };
        let outcome = Self::load(root_dir, first, root_id)?;
        if matches!(outcome, OpenOutcome::Corrupt(_)) {
            // A concurrent publish may have garbage-collected the generation
            // between reading `current` and opening its files. Retry once when
            // `current` moved on.
            match read_current_lenient(root_dir) {
                Ok(Some(second)) if second != first => {
                    return Self::load(root_dir, second, root_id);
                }
                Ok(None) => return Ok(OpenOutcome::Missing),
                Err(detail) => return Ok(OpenOutcome::Corrupt(detail)),
                _ => {}
            }
        }
        Ok(outcome)
    }

    /// Load and validate an explicit generation number.
    pub fn load(root_dir: &Path, generation: u64, root_id: RootId) -> Result<OpenOutcome> {
        let dir = root_dir.join(gen_dir_name(generation));
        if !dir.is_dir() {
            return Ok(OpenOutcome::Corrupt(format!(
                "generation directory {} is missing",
                dir.display()
            )));
        }
        let meta_path = dir.join(META_FILE);
        let meta_bytes = match fs::read(&meta_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(OpenOutcome::Corrupt(format!(
                    "generation {generation} has no meta.json"
                )));
            }
            Err(err) => {
                return Ok(OpenOutcome::Corrupt(format!(
                    "cannot read meta.json: {err}"
                )));
            }
        };
        let meta: GenerationMeta = match serde_json::from_slice(&meta_bytes) {
            Ok(meta) => meta,
            Err(err) => {
                return Ok(OpenOutcome::Corrupt(format!("invalid meta.json: {err}")));
            }
        };
        if meta.schema_version != SCHEMA_VERSION {
            return Ok(OpenOutcome::Incompatible {
                found: meta.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        if meta.root_id != root_id.to_hex() {
            return Ok(OpenOutcome::Corrupt(format!(
                "meta root_id {} does not match requested root {}",
                meta.root_id,
                root_id.to_hex()
            )));
        }
        if meta.generation != generation {
            return Ok(OpenOutcome::Corrupt(format!(
                "meta generation {} does not match directory generation {generation}",
                meta.generation
            )));
        }

        let files_path = dir.join(FILES_FILE);
        let files_len = match fs::metadata(&files_path) {
            Ok(metadata) => metadata.len(),
            Err(err) => {
                return Ok(OpenOutcome::Corrupt(format!(
                    "cannot stat files.bin: {err}"
                )));
            }
        };
        if files_len != meta.files_bytes {
            return Ok(OpenOutcome::Corrupt(format!(
                "files.bin is {files_len} bytes, meta says {}",
                meta.files_bytes
            )));
        }
        let files = match FilesTable::load(&files_path) {
            Ok(files) => files,
            Err(err) => return Ok(OpenOutcome::Corrupt(err.to_string())),
        };
        if files.doc_count() as u64 != meta.doc_count || files.dir_count() as u64 != meta.dir_count
        {
            return Ok(OpenOutcome::Corrupt(format!(
                "files.bin has {} docs / {} dirs, meta says {} / {}",
                files.doc_count(),
                files.dir_count(),
                meta.doc_count,
                meta.dir_count
            )));
        }

        let trigrams_path = dir.join(TRIGRAMS_FILE);
        let trigrams_len = match fs::metadata(&trigrams_path) {
            Ok(metadata) => metadata.len(),
            Err(err) => {
                return Ok(OpenOutcome::Corrupt(format!(
                    "cannot stat trigrams.bin: {err}"
                )));
            }
        };
        if trigrams_len != meta.trigrams_bytes {
            return Ok(OpenOutcome::Corrupt(format!(
                "trigrams.bin is {trigrams_len} bytes, meta says {}",
                meta.trigrams_bytes
            )));
        }
        let trigrams = match TrigramIndexReader::open(&trigrams_path, Some(meta.trigram_count)) {
            Ok(reader) => reader,
            Err(err) => return Ok(OpenOutcome::Corrupt(err.to_string())),
        };
        if trigrams.posting_count() != meta.posting_count {
            return Ok(OpenOutcome::Corrupt(format!(
                "trigrams.bin has {} posting entries, meta says {}",
                trigrams.posting_count(),
                meta.posting_count
            )));
        }

        Ok(OpenOutcome::Valid(Generation {
            root_id,
            generation,
            dir,
            meta,
            files,
            trigrams,
            opened_at_unix_ms: now_unix_ms(),
        }))
    }

    /// Age in milliseconds since the generation was built.
    pub fn age_ms(&self) -> u64 {
        self.opened_at_unix_ms
            .saturating_sub(self.meta.built_at_unix_ms)
    }

    /// Age as a duration.
    pub fn age(&self) -> Duration {
        Duration::from_millis(self.age_ms())
    }
}
