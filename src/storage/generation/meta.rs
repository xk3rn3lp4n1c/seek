//! Generation metadata, directory naming and the `current` pointer.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;

pub const CURRENT_FILE: &str = "current";
pub const META_FILE: &str = "meta.json";
pub const FILES_FILE: &str = "files.bin";
pub const TRIGRAMS_FILE: &str = "trigrams.bin";
pub(super) const GEN_PREFIX: &str = "gen-";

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

/// `gen-0000000007` directory name.
pub fn gen_dir_name(generation: u64) -> String {
    format!("{GEN_PREFIX}{generation:010}")
}

/// `gen-0000000007.tmp` in-progress directory name.
pub fn gen_tmp_dir_name(generation: u64) -> String {
    format!("{GEN_PREFIX}{generation:010}.tmp")
}

/// Parse a generation from a `gen-NNNNNNNNNN` entry name (not `.tmp`).
pub(super) fn parse_gen_dir_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(GEN_PREFIX)?;
    if digits.len() != 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Read `current`; `Ok(None)` when the file is absent.
pub(super) fn read_current_lenient(root_dir: &Path) -> std::result::Result<Option<u64>, String> {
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
/// [`Generation::open_current`](crate::storage::generation::Generation::open_current).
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

/// Write `meta.json` into a generation directory (0600, fsynced).
pub fn write_meta(gen_dir: &Path, meta: &GenerationMeta) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(meta)
        .map_err(|err| SeekError::Other(format!("cannot serialize meta.json: {err}")))?;
    bytes.push(b'\n');
    let path = gen_dir.join(META_FILE);
    let mut file = super::super::create_private_file(&path)?;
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
