//! Index build pipeline (architecture §6.1).
//!
//! - **Phase A**: parallel metadata walk with the index policy → sorted docs
//!   and dirs.
//! - **Phase B**: bounded parallel content extraction (readable, non-binary,
//!   within size limit), producing sorted unique trigrams per document; an
//!   ordered aggregator feeds [`TrigramIndexBuilder`] in ascending doc-id order.
//! - **Phase C**: write `files.bin`, `trigrams.bin`, `meta.json` into
//!   `gen-N.tmp/` and publish via [`crate::storage::generation::publish`].
//!
//! The caller must hold the root writer lock and pass the target generation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::bounded;
use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkState};
use rayon::prelude::*;

use crate::config::{AppPaths, MAX_THREADS, create_private_dir_all};
use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;
use crate::scanner::{self, SkipReason, SkipReasonOrIo, mtime_ns};
use crate::search::trigram::extract_trigrams;
use crate::search::{PruneCounts, SkipCounts};
use crate::storage::files::{DirRecord, DocRecord, FilesTable};
use crate::storage::generation::{self, FILES_FILE, GenerationMeta, TRIGRAMS_FILE, write_meta};
use crate::storage::path_to_rel_bytes;
use crate::storage::trigrams::TrigramIndexBuilder;
use crate::storage::{RootId, SCHEMA_VERSION, now_unix_ns, sync_dir};

/// Progress snapshot passed to the optional build callback (main thread only).
#[derive(Clone, Copy, Debug, Default)]
pub struct BuildProgress {
    pub phase: &'static str,
    pub visited: u64,
    pub total: u64,
}

/// Options for one [`build_index`] run.
pub struct IndexBuildOptions<'a> {
    pub paths: &'a AppPaths,
    /// Canonical absolute root directory.
    pub root_abs: &'a Path,
    pub root_id: RootId,
    /// Target generation number (must be greater than existing generations).
    pub generation: u64,
    pub policy: IndexPolicy,
    pub threads: usize,
    /// `meta.json` `built_by` value (`"cli"`, `"daemon"`, `"test"`, ...).
    pub built_by: &'a str,
    pub progress: Option<&'a (dyn Fn(BuildProgress) + Sync)>,
}

/// Summary of one published build.
#[derive(Clone, Debug)]
pub struct BuildReport {
    pub generation: u64,
    pub doc_count: u64,
    pub dir_count: u64,
    pub trigram_count: u64,
    pub posting_count: u64,
    /// Sum of indexed file sizes (Phase A metadata).
    pub text_bytes: u64,
    pub files_bytes: u64,
    pub trigrams_bytes: u64,
    pub duration: Duration,
    pub skipped: SkipCounts,
    pub pruned: PruneCounts,
    pub policy: IndexPolicy,
}

impl BuildReport {
    /// Total on-disk size of the generation (`files.bin` + `trigrams.bin`).
    pub fn index_bytes(&self) -> u64 {
        self.files_bytes + self.trigrams_bytes
    }
}

struct RawFile {
    rel_path: Vec<u8>,
    size: u64,
    mtime_ns: i64,
}

#[derive(Default)]
struct WalkCollector {
    files: Vec<RawFile>,
    dirs: Vec<Vec<u8>>,
    errors: u64,
}

struct CollectorVisitor {
    root: PathBuf,
    collector: Arc<Mutex<WalkCollector>>,
}

impl ParallelVisitor for CollectorVisitor {
    fn visit(&mut self, entry: std::result::Result<DirEntry, ignore::Error>) -> WalkState {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                if let Ok(mut guard) = self.collector.lock() {
                    guard.errors += 1;
                }
                return WalkState::Continue;
            }
        };
        if entry.depth() == 0 {
            return WalkState::Continue;
        }
        let Some(file_type) = entry.file_type() else {
            return WalkState::Continue;
        };
        if file_type.is_dir() {
            if let Ok(rel) = entry.path().strip_prefix(&self.root) {
                let rel = path_to_rel_bytes(rel);
                if !rel.is_empty()
                    && let Ok(mut guard) = self.collector.lock()
                {
                    guard.dirs.push(rel);
                }
            }
            return WalkState::Continue;
        }
        if !file_type.is_file() {
            return WalkState::Continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&self.root) else {
            return WalkState::Continue;
        };
        let rel = path_to_rel_bytes(rel);
        if rel.is_empty() {
            return WalkState::Continue;
        }
        match entry.metadata() {
            Ok(metadata) => {
                let size = metadata.len();
                let mtime = mtime_ns(&metadata);
                if let Ok(mut guard) = self.collector.lock() {
                    guard.files.push(RawFile {
                        rel_path: rel,
                        size,
                        mtime_ns: mtime,
                    });
                }
            }
            Err(_) => {
                if let Ok(mut guard) = self.collector.lock() {
                    guard.errors += 1;
                }
            }
        }
        WalkState::Continue
    }
}

struct CollectorBuilder {
    root: PathBuf,
    collector: Arc<Mutex<WalkCollector>>,
}

impl<'s> ParallelVisitorBuilder<'s> for CollectorBuilder {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(CollectorVisitor {
            root: self.root.clone(),
            collector: self.collector.clone(),
        })
    }
}

struct ExtractResult {
    doc: u32,
    trigrams: Vec<u32>,
    bytes: u64,
    skip: Option<SkipReason>,
}

fn extract_one(doc: u32, root_abs: &Path, file: &RawFile, max_file_size: u64) -> ExtractResult {
    let abs = root_abs.join(crate::storage::rel_bytes_to_path(&file.rel_path));
    match scanner::read_candidate(&abs, max_file_size) {
        Ok(content) => {
            let bytes = content.bytes.len() as u64;
            let trigrams = extract_trigrams(&content.bytes);
            ExtractResult {
                doc,
                trigrams,
                bytes,
                skip: None,
            }
        }
        Err(SkipReasonOrIo::Skip(reason)) => ExtractResult {
            doc,
            trigrams: Vec::new(),
            bytes: 0,
            skip: Some(reason),
        },
        Err(SkipReasonOrIo::Io(_)) => ExtractResult {
            doc,
            trigrams: Vec::new(),
            bytes: 0,
            skip: Some(SkipReason::Unreadable),
        },
    }
}

/// Build and publish one index generation.
///
/// Caller holds the root writer lock. On failure the temporary directory is
/// removed and the previously published generation is left untouched.
pub fn build_index(opts: &IndexBuildOptions<'_>) -> Result<BuildReport> {
    let started = Instant::now();
    let threads = opts.threads.clamp(1, MAX_THREADS);
    let progress = opts.progress;
    let report_progress = |phase: &'static str, visited: u64, total: u64| {
        if let Some(callback) = progress {
            callback(BuildProgress {
                phase,
                visited,
                total,
            });
        }
    };

    report_progress("walk", 0, 0);
    let cfg = opts.policy.filter_config(threads);

    // ── Phase A: metadata walk ──────────────────────────────────────────
    let collector = Arc::new(Mutex::new(WalkCollector::default()));
    let (builder, counters) = scanner::walk_builder_counted(opts.root_abs, &cfg);
    let mut visitor_builder = CollectorBuilder {
        root: opts.root_abs.to_path_buf(),
        collector: collector.clone(),
    };
    builder.build_parallel().visit(&mut visitor_builder);
    let mut collected = {
        let mut guard = collector.lock().expect("walk collector lock");
        std::mem::take(&mut *guard)
    };
    collected.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    collected.files.dedup_by(|a, b| a.rel_path == b.rel_path);
    collected.dirs.sort();
    collected.dirs.dedup();

    let files = collected.files;
    let dirs = collected.dirs;
    let total_docs = files.len();
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();

    let mut skipped = counters.skipped();
    skipped.unreadable += collected.errors;
    let pruned = counters.pruned();
    report_progress("read", 0, total_docs as u64);

    // ── Phase B: bounded parallel extraction + ordered aggregation ──────
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|index| format!("seek-build-{index}"))
        .build()
        .map_err(|err| SeekError::Other(format!("cannot create build thread pool: {err}")))?;

    let mut trigram_builder = TrigramIndexBuilder::new();
    let mut doc_records: Vec<DocRecord> = Vec::with_capacity(total_docs);
    let mut processed = 0u32;

    let channel_cap = threads.saturating_mul(2).max(2);
    let (tx, rx) = bounded::<ExtractResult>(channel_cap);

    std::thread::scope(|scope| -> Result<()> {
        let files_ref = &files;
        let root_abs = opts.root_abs;
        let max_file_size = opts.policy.max_file_size;
        let pool_ref = &pool;
        let sender = tx;
        let handle = scope.spawn(move || {
            pool_ref.install(|| {
                files_ref
                    .par_iter()
                    .enumerate()
                    .for_each_with(sender, |tx, (i, file)| {
                        let result = extract_one(i as u32, root_abs, file, max_file_size);
                        let _ = tx.send(result);
                    });
            });
        });

        let mut pending: BTreeMap<u32, ExtractResult> = BTreeMap::new();
        let mut next_expected: u32 = 0;
        while let Ok(result) = rx.recv() {
            pending.insert(result.doc, result);
            while let Some(ready) = pending.remove(&next_expected) {
                if let Some(reason) = ready.skip {
                    match reason {
                        SkipReason::Ext => skipped.ext += 1,
                        SkipReason::TooLarge => skipped.too_large += 1,
                        SkipReason::Binary => skipped.binary += 1,
                        SkipReason::Unreadable => skipped.unreadable += 1,
                        SkipReason::Sensitive
                        | SkipReason::DefaultDir
                        | SkipReason::Symlink
                        | SkipReason::NonRegular => {}
                    }
                }
                let has_trigrams = !ready.trigrams.is_empty();
                let file = &files[ready.doc as usize];
                if has_trigrams {
                    trigram_builder.add_doc(ready.doc, &ready.trigrams);
                }
                doc_records.push(DocRecord {
                    rel_path: file.rel_path.clone(),
                    size: file.size,
                    mtime_ns: file.mtime_ns,
                    has_trigrams,
                });
                let _ = ready.bytes;
                next_expected += 1;
                processed += 1;
                if processed.is_multiple_of(128) {
                    report_progress("read", processed as u64, total_docs as u64);
                }
            }
        }
        if let Err(payload) = handle.join() {
            std::panic::resume_unwind(payload);
        }
        if next_expected as usize != total_docs {
            return Err(SeekError::Other(format!(
                "build aggregation stopped early: {next_expected} of {total_docs} documents processed"
            )));
        }
        Ok(())
    })?;

    report_progress("read", total_docs as u64, total_docs as u64);

    // ── Phase C: write files and publish ────────────────────────────────
    let dir_records: Vec<DirRecord> = dirs
        .into_iter()
        .map(|rel_path| DirRecord { rel_path })
        .collect();

    let root_dir = opts.paths.root_dir(&opts.root_id);
    create_private_dir_all(&root_dir)?;
    let tmp_dir = generation::begin_tmp(&root_dir, opts.generation)?;

    let write_result = (|| -> Result<(u64, u64, u64, u64)> {
        let files_path = tmp_dir.join(FILES_FILE);
        FilesTable::write(&files_path, &doc_records, &dir_records)?;
        let files_bytes = std::fs::metadata(&files_path)
            .map_err(|source| SeekError::Io {
                path: files_path.clone(),
                source,
            })?
            .len();
        let trigrams_path = tmp_dir.join(TRIGRAMS_FILE);
        let tri_stats = trigram_builder.finish(&trigrams_path)?;
        Ok((
            files_bytes,
            tri_stats.bytes,
            tri_stats.entry_count,
            tri_stats.posting_count,
        ))
    })();

    let (files_bytes, trigrams_bytes, trigram_count, posting_count) = match write_result {
        Ok(values) => values,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }
    };

    let elapsed = started.elapsed();
    let built_at_ns = now_unix_ns();
    let meta = GenerationMeta {
        schema_version: SCHEMA_VERSION,
        root_id: opts.root_id.to_hex(),
        root_path: opts.root_abs.to_string_lossy().into_owned(),
        generation: opts.generation,
        built_at_unix_ms: built_at_ns / 1_000_000,
        built_at_unix_ns: built_at_ns,
        build_duration_ms: elapsed.as_millis().min(u64::MAX as u128) as u64,
        built_by: opts.built_by.to_string(),
        doc_count: doc_records.len() as u64,
        dir_count: dir_records.len() as u64,
        total_bytes,
        trigram_count,
        posting_count,
        files_bytes,
        trigrams_bytes,
        policy: opts.policy.clone(),
    };

    let publish_result = (|| -> Result<()> {
        write_meta(&tmp_dir, &meta)?;
        let _ = sync_dir(&tmp_dir);
        generation::publish(&root_dir, opts.generation, &tmp_dir)
    })();
    if let Err(err) = publish_result {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }

    report_progress("publish", 1, 1);
    Ok(BuildReport {
        generation: opts.generation,
        doc_count: meta.doc_count,
        dir_count: meta.dir_count,
        trigram_count: meta.trigram_count,
        posting_count: meta.posting_count,
        text_bytes: total_bytes,
        files_bytes,
        trigrams_bytes,
        duration: elapsed,
        skipped,
        pruned,
        policy: opts.policy.clone(),
    })
}
