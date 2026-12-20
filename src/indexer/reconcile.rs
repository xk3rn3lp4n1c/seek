//! Metadata reconciliation between an indexed generation and the live tree
//! (architecture §6.3).
//!
//! Used by `--mode auto` (to exclude changed/removed documents from index
//! verification and live-scan added/changed files) and by `index status` drift
//! checks. The walk uses the supplied [`FilterConfig`] (the query's policy in
//! auto mode, the index policy for drift), metadata only — contents are never
//! read here.
//!
//! A document is *unchanged* only when path, size and mtime match **and**
//! `mtime_ns + RACY_MARGIN_NS < built_at_unix_ns` (git-style racy window).
//! Everything else is changed, added or removed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkState};

use super::Scope;
use crate::error::Result;
use crate::policy::FilterConfig;
use crate::scanner::{self, SkipReason, mtime_ns};
use crate::search::{PruneCounts, ReconcileCounts, SkipCounts};
use crate::storage::generation::Generation;
use crate::storage::path_to_rel_bytes;

/// Files modified within this window of the build time are considered racy and
/// re-checked on every reconcile (git-style).
pub const RACY_MARGIN_NS: i64 = 1_000_000_000;

/// A file (or directory marker) observed on the live filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEntry {
    pub rel_path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
}

/// Result of one reconcile pass.
#[derive(Clone, Debug, Default)]
pub struct ReconcileDiff {
    /// Doc ids whose metadata changed or that are inside the racy window.
    pub changed: Vec<u32>,
    /// Live files not present in the index.
    pub added: Vec<LiveEntry>,
    /// Doc ids that no longer exist or no longer pass the filter.
    pub removed: Vec<u32>,
    /// File counts (changed + added + removed + unchanged).
    pub counts: ReconcileCounts,
    /// Live directories not present in the index (names only, size/mtime zero).
    pub added_dirs: Vec<LiveEntry>,
    /// Dir ids that no longer exist or no longer pass the filter.
    pub removed_dirs: Vec<u32>,
    /// Live files visited in scope (for stats).
    pub files_visited: u64,
    /// Live directories visited in scope (for stats).
    pub dirs_visited: u64,
    pub skipped: SkipCounts,
    pub pruned: PruneCounts,
}

#[derive(Default)]
struct LiveCollector {
    files: Vec<LiveEntry>,
    dirs: Vec<Vec<u8>>,
    errors: u64,
}

struct LiveVisitor {
    /// Enrolled root: live entries are reported relative to this path.
    root: PathBuf,
    scope: Scope,
    collector: Arc<Mutex<LiveCollector>>,
}

impl ParallelVisitor for LiveVisitor {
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
        let Ok(rel) = entry.path().strip_prefix(&self.root) else {
            return WalkState::Continue;
        };
        let rel = path_to_rel_bytes(rel);
        if rel.is_empty() {
            return WalkState::Continue;
        }
        if file_type.is_dir() {
            if self.scope.contains_dir(&rel)
                && let Ok(mut guard) = self.collector.lock()
            {
                guard.dirs.push(rel);
            }
            return WalkState::Continue;
        }
        if !file_type.is_file() || !self.scope.contains_path(&rel) {
            return WalkState::Continue;
        }
        match entry.metadata() {
            Ok(metadata) => {
                let size = metadata.len();
                let mtime = mtime_ns(&metadata);
                if let Ok(mut guard) = self.collector.lock() {
                    guard.files.push(LiveEntry {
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

struct LiveVisitorBuilder {
    root: PathBuf,
    scope: Scope,
    collector: Arc<Mutex<LiveCollector>>,
}

impl<'s> ParallelVisitorBuilder<'s> for LiveVisitorBuilder {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(LiveVisitor {
            root: self.root.clone(),
            scope: self.scope.clone(),
            collector: self.collector.clone(),
        })
    }
}

enum SingleFileOutcome {
    Live(LiveEntry),
    Skip(SkipReason),
    Missing,
}

/// Classify and stat an explicit single-file scope root like a depth-0 walk
/// entry: sensitive basename, symlink, non-regular, extension and size checks
/// apply; hidden/ignore/default-skip rules and ancestor components do not
/// (matching `seek --mode scan` on an explicit file PATH).
fn live_single_file(rel: &[u8], root_abs: &Path, cfg: &FilterConfig) -> SingleFileOutcome {
    let basename = rel.rsplit(|&byte| byte == b'/').next().unwrap_or(rel);
    let name = String::from_utf8_lossy(basename);
    if !cfg.include_sensitive && crate::policy::is_sensitive_file_name(&name) {
        return SingleFileOutcome::Skip(SkipReason::Sensitive);
    }
    let abs = root_abs.join(crate::storage::rel_bytes_to_path(rel));
    let link_meta = match std::fs::symlink_metadata(&abs) {
        Ok(meta) => meta,
        Err(_) => return SingleFileOutcome::Missing,
    };
    let is_symlink = link_meta.file_type().is_symlink();
    if is_symlink && !cfg.follow_links {
        return SingleFileOutcome::Skip(SkipReason::Symlink);
    }
    let metadata = if is_symlink {
        match std::fs::metadata(&abs) {
            Ok(meta) => meta,
            Err(_) => return SingleFileOutcome::Missing,
        }
    } else {
        link_meta
    };
    if !metadata.is_file() {
        return SingleFileOutcome::Skip(SkipReason::NonRegular);
    }
    if !cfg.ext.is_empty() {
        let ext = scanner::file_ext(&abs);
        if !ext.is_some_and(|ext| cfg.ext.iter().any(|allowed| allowed == &ext)) {
            return SingleFileOutcome::Skip(SkipReason::Ext);
        }
    }
    let size = metadata.len();
    if cfg.max_file_size > 0 && size > cfg.max_file_size {
        return SingleFileOutcome::Skip(SkipReason::TooLarge);
    }
    SingleFileOutcome::Live(LiveEntry {
        rel_path: rel.to_vec(),
        size,
        mtime_ns: mtime_ns(&metadata),
    })
}

/// Compare a generation's `files.bin` with the live filesystem under `scope`.
///
/// The walk starts at the scope root (the explicit `PATH` inside `root_abs`)
/// and applies the query's filters relative to that root, matching direct-scan
/// semantics: ancestors above the scope root (hidden, gitignored, default-skip
/// or sensitive directories) never reject scoped results. Live entries and doc
/// ids are still expressed relative to the enrolled `root_abs`.
pub fn reconcile(
    generation: &Generation,
    root_abs: &Path,
    scope: &Scope,
    cfg: &FilterConfig,
    threads: usize,
) -> Result<ReconcileDiff> {
    let mut walk_cfg = cfg.clone();
    walk_cfg.threads = threads.max(1);

    let mut live = LiveCollector::default();
    let (skipped, pruned) = if scope.file_only {
        let mut skipped = SkipCounts::default();
        let mut pruned = PruneCounts::default();
        match live_single_file(&scope.rel_path, root_abs, &walk_cfg) {
            SingleFileOutcome::Live(entry) => live.files.push(entry),
            SingleFileOutcome::Skip(reason) => match reason {
                SkipReason::Sensitive => pruned.sensitive += 1,
                SkipReason::Symlink => pruned.symlink += 1,
                SkipReason::Ext => skipped.ext += 1,
                SkipReason::TooLarge => skipped.too_large += 1,
                SkipReason::Binary
                | SkipReason::Unreadable
                | SkipReason::DefaultDir
                | SkipReason::NonRegular => {}
            },
            SingleFileOutcome::Missing => {}
        }
        (skipped, pruned)
    } else {
        let root_rel = scope.root_rel();
        let walk_root = if root_rel.is_empty() {
            root_abs.to_path_buf()
        } else {
            root_abs.join(crate::storage::rel_bytes_to_path(root_rel))
        };
        let collector = Arc::new(Mutex::new(LiveCollector::default()));
        let (builder, counters) = scanner::walk_builder_counted(&walk_root, &walk_cfg);
        let mut visitor_builder = LiveVisitorBuilder {
            root: root_abs.to_path_buf(),
            scope: scope.clone(),
            collector: collector.clone(),
        };
        builder.build_parallel().visit(&mut visitor_builder);
        let collected = {
            let mut guard = collector.lock().expect("reconcile collector lock");
            std::mem::take(&mut *guard)
        };
        let mut skipped = counters.skipped();
        skipped.unreadable += collected.errors;
        let pruned = counters.pruned();
        live = collected;
        (skipped, pruned)
    };
    live.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    live.files.dedup_by(|a, b| a.rel_path == b.rel_path);
    live.dirs.sort();
    live.dirs.dedup();

    let files = &generation.files;
    let built_at_ns = i64::try_from(generation.meta.built_at_unix_ns).unwrap_or(i64::MAX);
    let scope_bytes = &scope.rel_path[..];

    // Collect in-scope docs (ids ascending). The raw scope range may contain a
    // few lexicographic neighbours, so confirm membership per path.
    let doc_range = files.doc_range_for_scope_bytes(scope_bytes);
    let doc_ids: Vec<u32> = doc_range
        .filter(|&id| scope.contains_path(files.doc_path(id)))
        .collect();

    let mut diff = ReconcileDiff {
        files_visited: live.files.len() as u64,
        dirs_visited: live.dirs.len() as u64,
        skipped,
        pruned,
        ..ReconcileDiff::default()
    };

    // Merge-join docs and live files.
    let mut di = 0usize;
    let mut li = 0usize;
    let mut unchanged: u64 = 0;
    while di < doc_ids.len() && li < live.files.len() {
        let doc_id = doc_ids[di];
        let doc_path = files.doc_path(doc_id);
        let live_entry = &live.files[li];
        match doc_path.cmp(live_entry.rel_path.as_slice()) {
            std::cmp::Ordering::Less => {
                diff.removed.push(doc_id);
                di += 1;
            }
            std::cmp::Ordering::Greater => {
                diff.added.push(live_entry.clone());
                li += 1;
            }
            std::cmp::Ordering::Equal => {
                let meta = files.meta(doc_id);
                let same_metadata =
                    meta.size == live_entry.size && meta.mtime_ns == live_entry.mtime_ns;
                let racy = meta.mtime_ns.saturating_add(RACY_MARGIN_NS) >= built_at_ns;
                if same_metadata && !racy {
                    unchanged += 1;
                } else {
                    diff.changed.push(doc_id);
                }
                di += 1;
                li += 1;
            }
        }
    }
    while di < doc_ids.len() {
        diff.removed.push(doc_ids[di]);
        di += 1;
    }
    while li < live.files.len() {
        diff.added.push(live.files[li].clone());
        li += 1;
    }
    diff.counts = ReconcileCounts {
        changed: diff.changed.len() as u64,
        added: diff.added.len() as u64,
        removed: diff.removed.len() as u64,
        unchanged,
    };

    // Merge-join directories (names only; no racy window).
    if !scope.file_only {
        let dir_range = files.dir_range_for_scope_bytes(scope_bytes);
        let dir_ids: Vec<u32> = dir_range
            .filter(|&id| scope.contains_dir(files.dir_path(id)))
            .collect();
        let mut ti = 0usize;
        let mut ldi = 0usize;
        while ti < dir_ids.len() && ldi < live.dirs.len() {
            let dir_id = dir_ids[ti];
            let dir_path = files.dir_path(dir_id);
            let live_dir = &live.dirs[ldi];
            match dir_path.cmp(live_dir.as_slice()) {
                std::cmp::Ordering::Less => {
                    diff.removed_dirs.push(dir_id);
                    ti += 1;
                }
                std::cmp::Ordering::Greater => {
                    diff.added_dirs.push(LiveEntry {
                        rel_path: live_dir.clone(),
                        size: 0,
                        mtime_ns: 0,
                    });
                    ldi += 1;
                }
                std::cmp::Ordering::Equal => {
                    ti += 1;
                    ldi += 1;
                }
            }
        }
        while ti < dir_ids.len() {
            diff.removed_dirs.push(dir_ids[ti]);
            ti += 1;
        }
        while ldi < live.dirs.len() {
            diff.added_dirs.push(LiveEntry {
                rel_path: live.dirs[ldi].clone(),
                size: 0,
                mtime_ns: 0,
            });
            ldi += 1;
        }
    }

    Ok(diff)
}

/// Convenience: index of changed/removed doc ids for exclusion lookups.
pub fn excluded_doc_ids(diff: &ReconcileDiff) -> std::collections::HashSet<u32> {
    diff.changed
        .iter()
        .chain(diff.removed.iter())
        .copied()
        .collect()
}

/// Convenience: set of removed dir ids.
pub fn removed_dir_ids(diff: &ReconcileDiff) -> std::collections::HashSet<u32> {
    diff.removed_dirs.iter().copied().collect()
}

/// Sorted map view used by callers that need to look up added entries by path.
pub fn added_by_path(diff: &ReconcileDiff) -> BTreeMap<&[u8], &LiveEntry> {
    diff.added
        .iter()
        .map(|entry| (entry.rel_path.as_slice(), entry))
        .collect()
}
