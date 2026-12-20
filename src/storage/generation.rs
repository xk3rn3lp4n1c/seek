//! Generation lifecycle: immutable `gen-N` directories, the `current` pointer,
//! atomic publish, garbage collection and recovery (architecture §5.4).
//!
//! Only the `current` file points at the active generation. A build writes into
//! `gen-NNNNNNNNNN.tmp/`, fsyncs every file and the directory, renames it to
//! `gen-NNNNNNNNNN/`, then atomically replaces `current`. Readers never take a
//! lock; a reader that loses a GC race simply retries once from `current`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::files::FilesTable;
use super::trigrams::TrigramIndexReader;
use super::{RootId, SCHEMA_VERSION, now_unix_ms, rename_retry, write_atomic};
use crate::config::create_private_dir_all;
use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;

pub const CURRENT_FILE: &str = "current";
pub const META_FILE: &str = "meta.json";
pub const FILES_FILE: &str = "files.bin";
pub const TRIGRAMS_FILE: &str = "trigrams.bin";
const GEN_PREFIX: &str = "gen-";

/// `meta.json`: metadata and summary counters of one generation (§5.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationMeta {
    pub schema_version: u32,
    pub root_id: String,
    pub root_path: String,
    pub generation: u64,
    pub built_at_unix_ms: u64,
    pub built_at_unix_ns: u64,
    pub build_duration_ms: u64,
    pub built_by: String,
    pub doc_count: u64,
    pub dir_count: u64,
    pub total_bytes: u64,
    pub trigram_count: u64,
    pub posting_count: u64,
    pub files_bytes: u64,
    pub trigrams_bytes: u64,
    pub policy: IndexPolicy,
}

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

/// `gen-0000000007` directory name.
pub fn gen_dir_name(generation: u64) -> String {
    format!("{GEN_PREFIX}{generation:010}")
}

/// `gen-0000000007.tmp` in-progress directory name.
pub fn gen_tmp_dir_name(generation: u64) -> String {
    format!("{GEN_PREFIX}{generation:010}.tmp")
}

/// Parse a generation from a `gen-NNNNNNNNNN` entry name (not `.tmp`).
fn parse_gen_dir_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(GEN_PREFIX)?;
    if digits.len() != 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Read `current`; `Ok(None)` when the file is absent.
fn read_current_lenient(root_dir: &Path) -> std::result::Result<Option<u64>, String> {
    let path = root_dir.join(CURRENT_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot read current pointer: {err}")),
    };
    let trimmed = text.trim();
    let generation = trimmed
        .parse::<u64>()
        .map_err(|_| format!("invalid current pointer {trimmed:?}"))?;
    Ok(Some(generation))
}

/// Best-effort read of the active generation number (ignores invalid content).
pub fn read_current(root_dir: &Path) -> Option<u64> {
    read_current_lenient(root_dir).ok().flatten()
}

/// Next generation number: `max(current, highest existing gen-*) + 1`.
///
/// An unparseable or missing `current` pointer is treated as 0 so a writer
/// (which holds the root lock) can always rebuild over a corrupt pointer
/// (architecture §5.4). Readers still report the corruption via
/// [`Generation::open_current`].
pub fn next_generation(root_dir: &Path) -> Result<u64> {
    let mut max_gen = read_current_lenient(root_dir).ok().flatten().unwrap_or(0);
    if let Ok(entries) = fs::read_dir(root_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && let Some(generation) = parse_gen_dir_name(name)
            {
                max_gen = max_gen.max(generation);
            }
        }
    }
    max_gen
        .checked_add(1)
        .ok_or_else(|| SeekError::Other("generation number overflow".to_string()))
}

/// Remove stale `*.tmp` entries left behind by crashed builds.
pub fn cleanup_tmp(root_dir: &Path) -> usize {
    let mut removed = 0usize;
    let Ok(entries) = fs::read_dir(root_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".tmp") {
            let path = entry.path();
            let ok = match entry.file_type() {
                Ok(ty) if ty.is_dir() => fs::remove_dir_all(&path).is_ok(),
                _ => fs::remove_file(&path).is_ok(),
            };
            if ok {
                removed += 1;
            }
        }
    }
    removed
}

/// Create the private temporary directory for building `generation`.
///
/// Stale `*.tmp` siblings are removed first (the caller holds the root lock).
pub fn begin_tmp(root_dir: &Path, generation: u64) -> Result<PathBuf> {
    create_private_dir_all(root_dir)?;
    cleanup_tmp(root_dir);
    let tmp = root_dir.join(gen_tmp_dir_name(generation));
    if tmp.exists() {
        let _ = remove_path(&tmp);
    }
    create_private_dir_all(&tmp)?;
    Ok(tmp)
}

/// Publish a fully written temporary generation and update `current`.
///
/// The caller must hold the root writer lock. Steps: fsync the tmp directory,
/// rename to `gen-N`, atomically replace `current`, then garbage-collect old
/// generations (keeping the new current and the previous one).
pub fn publish(root_dir: &Path, generation: u64, tmp_dir: &Path) -> Result<()> {
    let final_dir = root_dir.join(gen_dir_name(generation));
    if final_dir.exists() {
        let _ = remove_path(&final_dir);
    }
    // Files were synced by their writers; make the directory entries durable too.
    let _ = super::sync_dir(tmp_dir);
    rename_retry(tmp_dir, &final_dir)?;
    let _ = super::sync_dir(root_dir);

    // Atomically update the `current` pointer (`current.tmp` -> `current`).
    write_atomic(
        &root_dir.join(CURRENT_FILE),
        format!("{generation}\n").as_bytes(),
    )?;

    gc(root_dir, generation);
    Ok(())
}

/// Garbage-collect generations, keeping `current` and the previous one.
pub fn gc(root_dir: &Path, current: u64) {
    let Ok(entries) = fs::read_dir(root_dir) else {
        return;
    };
    let mut previous: Option<u64> = None;
    let mut generations: Vec<u64> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(generation) = parse_gen_dir_name(name) {
            generations.push(generation);
        }
    }
    for &generation in &generations {
        if generation < current && previous.is_none_or(|prev| generation > prev) {
            previous = Some(generation);
        }
    }
    for entry in fs::read_dir(root_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(generation) = parse_gen_dir_name(name) {
            if generation == current || Some(generation) == previous {
                continue;
            }
            let _ = remove_path(&entry.path());
        } else if name.starts_with(GEN_PREFIX) && name.ends_with(".tmp") {
            let _ = remove_path(&entry.path());
        }
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Write `meta.json` into a generation directory (0600, fsynced).
pub fn write_meta(gen_dir: &Path, meta: &GenerationMeta) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(meta)
        .map_err(|err| SeekError::Other(format!("cannot serialize meta.json: {err}")))?;
    bytes.push(b'\n');
    let path = gen_dir.join(META_FILE);
    let mut file = super::create_private_file(&path)?;
    use std::io::Write as _;
    file.write_all(&bytes).map_err(|source| SeekError::Io {
        path: path.clone(),
        source,
    })?;
    file.sync_all().map_err(|source| SeekError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::files::{DirRecord, DocRecord};
    use crate::storage::trigrams::TrigramIndexBuilder;

    fn sample_meta(root_id: RootId, generation: u64, built_at_ns: u64) -> GenerationMeta {
        GenerationMeta {
            schema_version: SCHEMA_VERSION,
            root_id: root_id.to_hex(),
            root_path: "/tmp/root".to_string(),
            generation,
            built_at_unix_ms: built_at_ns / 1_000_000,
            built_at_unix_ns: built_at_ns,
            build_duration_ms: 3,
            built_by: "test".to_string(),
            doc_count: 1,
            dir_count: 1,
            total_bytes: 5,
            trigram_count: 2,
            posting_count: 3,
            files_bytes: 0,
            trigrams_bytes: 0,
            policy: IndexPolicy::default(),
        }
    }

    fn write_generation(root_dir: &Path, root_id: RootId, generation: u64, built_at_ns: u64) {
        let tmp = begin_tmp(root_dir, generation).unwrap();
        let docs = vec![DocRecord {
            rel_path: b"a.txt".to_vec(),
            size: 5,
            mtime_ns: 1,
            has_trigrams: true,
        }];
        let dirs = vec![DirRecord {
            rel_path: b"sub".to_vec(),
        }];
        let files_path = tmp.join(FILES_FILE);
        FilesTable::write(&files_path, &docs, &dirs).unwrap();
        let mut builder = TrigramIndexBuilder::new();
        builder.add_doc(0, &[0x414243, 0x424344]);
        let tri_path = tmp.join(TRIGRAMS_FILE);
        let stats = builder.finish(&tri_path).unwrap();
        let mut meta = sample_meta(root_id, generation, built_at_ns);
        meta.files_bytes = fs::metadata(&files_path).unwrap().len();
        meta.trigrams_bytes = stats.bytes;
        meta.trigram_count = stats.entry_count;
        meta.posting_count = stats.posting_count;
        write_meta(&tmp, &meta).unwrap();
        publish(root_dir, generation, &tmp).unwrap();
    }

    #[test]
    fn publish_open_and_gc() {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("root");
        let root_id = RootId([7u8; 8]);
        // No generation yet.
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Missing
        ));
        assert_eq!(next_generation(&root_dir).unwrap(), 1);

        write_generation(&root_dir, root_id, 1, 1_000_000_000);
        assert_eq!(read_current(&root_dir), Some(1));
        let generation = match Generation::open_current(&root_dir, root_id).unwrap() {
            OpenOutcome::Valid(generation) => generation,
            other => panic!("expected valid, got {other:?}"),
        };
        assert_eq!(generation.generation, 1);
        assert_eq!(generation.files.doc_count(), 1);
        assert_eq!(generation.trigrams.entry_count(), 2);
        drop(generation);

        // Second and third generations: GC keeps current + previous.
        write_generation(&root_dir, root_id, 2, 2_000_000_000);
        write_generation(&root_dir, root_id, 3, 3_000_000_000);
        assert_eq!(next_generation(&root_dir).unwrap(), 4);
        assert!(root_dir.join(gen_dir_name(3)).is_dir());
        assert!(root_dir.join(gen_dir_name(2)).is_dir());
        assert!(!root_dir.join(gen_dir_name(1)).exists());
        assert_eq!(read_current(&root_dir), Some(3));

        // Stale tmp dirs are removed by the next build.
        let stale = root_dir.join("gen-0000000099.tmp");
        fs::create_dir_all(stale.join("nested")).unwrap();
        assert_eq!(cleanup_tmp(&root_dir), 1);
        assert!(!stale.exists());
    }

    #[test]
    fn open_reports_incompatible_and_corrupt() {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("root");
        let root_id = RootId([9u8; 8]);
        write_generation(&root_dir, root_id, 1, 1_000_000_000);

        // Incompatible schema version in meta.json.
        let meta_path = root_dir.join(gen_dir_name(1)).join(META_FILE);
        let mut meta: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        meta["schema_version"] = serde_json::json!(2);
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
        match Generation::open_current(&root_dir, root_id).unwrap() {
            OpenOutcome::Incompatible { found, expected } => {
                assert_eq!(found, 2);
                assert_eq!(expected, 1);
            }
            other => panic!("expected incompatible, got {other:?}"),
        }
    }

    #[test]
    fn open_reports_corrupt_current_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("root");
        let root_id = RootId([1u8; 8]);
        write_generation(&root_dir, root_id, 1, 1_000_000_000);

        // Invalid current pointer.
        fs::write(root_dir.join(CURRENT_FILE), b"not-a-number\n").unwrap();
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Corrupt(_)
        ));

        // Pointing at a missing generation directory.
        fs::write(root_dir.join(CURRENT_FILE), b"42\n").unwrap();
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Corrupt(_)
        ));

        // Restore pointer and corrupt files.bin magic.
        fs::write(root_dir.join(CURRENT_FILE), b"1\n").unwrap();
        let files_path = root_dir.join(gen_dir_name(1)).join(FILES_FILE);
        let mut bytes = fs::read(&files_path).unwrap();
        bytes[0] = b'Z';
        fs::write(&files_path, bytes).unwrap();
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Corrupt(_)
        ));

        // Missing current file → Missing.
        fs::remove_file(root_dir.join(CURRENT_FILE)).unwrap();
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Missing
        ));
    }

    #[test]
    fn next_generation_treats_corrupt_or_missing_current_as_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("root");
        let root_id = RootId([3u8; 8]);
        fs::create_dir_all(&root_dir).unwrap();
        // No current and no gen dirs.
        assert_eq!(next_generation(&root_dir).unwrap(), 1);
        write_generation(&root_dir, root_id, 1, 1_000_000_000);
        write_generation(&root_dir, root_id, 2, 2_000_000_000);
        // Corrupt pointer: readers still report corruption, writers take the
        // max existing generation + 1.
        fs::write(root_dir.join(CURRENT_FILE), b"not-a-generation\n").unwrap();
        assert!(matches!(
            Generation::open_current(&root_dir, root_id).unwrap(),
            OpenOutcome::Corrupt(_)
        ));
        assert_eq!(next_generation(&root_dir).unwrap(), 3);
        // Empty pointer file behaves the same.
        fs::write(root_dir.join(CURRENT_FILE), b"").unwrap();
        assert_eq!(next_generation(&root_dir).unwrap(), 3);
        // Missing pointer behaves the same.
        fs::remove_file(root_dir.join(CURRENT_FILE)).unwrap();
        assert_eq!(next_generation(&root_dir).unwrap(), 3);
    }

    #[test]
    fn gen_dir_names_are_ten_digits() {
        assert_eq!(gen_dir_name(7), "gen-0000000007");
        assert_eq!(gen_tmp_dir_name(7), "gen-0000000007.tmp");
        assert_eq!(parse_gen_dir_name("gen-0000000007"), Some(7));
        assert_eq!(parse_gen_dir_name("gen-0000000007.tmp"), None);
        assert_eq!(parse_gen_dir_name("gen-7"), None);
    }
}
