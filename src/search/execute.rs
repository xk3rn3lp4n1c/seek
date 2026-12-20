//! Shared execution helpers: metadata checks, scope filtering and fuzzy candidates.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::error::{Result, SeekError};
use crate::indexer::Scope;
use crate::policy::{FilterConfig, PathFilter, is_sensitive_file_name};
use crate::scanner::{self, LimitState, SkipReason};
use crate::storage::generation::Generation;
use crate::storage::{path_to_rel_bytes, rel_bytes_to_path};

use super::events::{DisplayPath, EventSink, SearchEvent, SearchRoot, WarningEvent};
use super::fuzzy::FuzzyCandidate;
use super::options::{ExecMode, SearchOptions, Target};
use super::summary::{ReconcileCounts, SkipCounts, SnapshotInfo, Stats};

/// Per-root execution result returned by the execution helpers.
pub(super) struct RootExec {
    pub(super) stats: Stats,
    pub(super) results: u64,
    pub(super) stopped: bool,
    pub(super) strategy: ExecMode,
    pub(super) generation: Option<u64>,
    pub(super) generation_age_ms: Option<u64>,
    pub(super) reconcile: Option<ReconcileCounts>,
    pub(super) snapshot_info: Option<SnapshotInfo>,
}

impl RootExec {
    pub(super) fn empty_scan() -> Self {
        Self {
            stats: Stats::default(),
            results: 0,
            stopped: false,
            strategy: ExecMode::Scan,
            generation: None,
            generation_age_ms: None,
            reconcile: None,
            snapshot_info: None,
        }
    }
}

pub(super) fn root_is_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

pub(super) fn emit_warning(
    sink: &mut dyn EventSink,
    limit: &LimitState,
    extra_warnings: &mut u64,
    message: String,
) -> bool {
    *extra_warnings += 1;
    let event = SearchEvent::Warning(WarningEvent {
        message,
        path: None,
    });
    if sink.on_event(event).is_break() {
        limit.stop();
        return false;
    }
    true
}

/// Emit one result event with `--limit` reservation. Returns `false` when the
/// caller must stop (a result was suppressed by the limit, cancellation, or
/// sink break). When the last allowed result is emitted the call returns
/// `true`; a later result attempt marks `limit_reached`.
pub(super) fn emit_result_event(
    sink: &mut dyn EventSink,
    limit: &LimitState,
    event: SearchEvent,
) -> bool {
    if limit.is_cancelled() {
        return false;
    }
    if !limit.try_reserve() {
        return false;
    }
    if sink.on_event(event).is_break() {
        limit.stop();
        return false;
    }
    !limit.is_cancelled()
}

pub(super) fn basename_bytes(rel: &[u8]) -> &[u8] {
    match rel.iter().rposition(|&byte| byte == b'/') {
        Some(index) => &rel[index + 1..],
        None => rel,
    }
}

pub(super) fn basename_str(rel: &[u8]) -> String {
    String::from_utf8_lossy(basename_bytes(rel)).into_owned()
}

pub(super) fn ext_allowed(rel: &[u8], ext: &[String]) -> bool {
    if ext.is_empty() {
        return true;
    }
    let path = rel_bytes_to_path(rel);
    scanner::file_ext(&path).is_some_and(|found| ext.iter().any(|allowed| allowed == &found))
}

pub(super) fn size_allowed(size: u64, max_file_size: u64) -> bool {
    max_file_size == 0 || size <= max_file_size
}

/// Live metadata for a regular file, honouring the symlink policy. `None` when
/// the path is missing, not a regular file, or a symlink that is not followed.
pub(super) fn live_file_metadata(path: &Path, follow_links: bool) -> Option<fs::Metadata> {
    let link_meta = fs::symlink_metadata(path).ok()?;
    if link_meta.file_type().is_symlink() {
        if !follow_links {
            return None;
        }
        let target = fs::metadata(path).ok()?;
        target.is_file().then_some(target)
    } else {
        link_meta.is_file().then_some(link_meta)
    }
}

/// True when `path` currently resolves to a directory under the symlink policy.
pub(super) fn live_dir_exists(path: &Path, follow_links: bool) -> bool {
    let Ok(link_meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if link_meta.file_type().is_symlink() {
        if !follow_links {
            return false;
        }
        fs::metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
    } else {
        link_meta.is_dir()
    }
}

/// True when every ancestor directory of `rel` (all components before the
/// final one) under `root` is a real directory and not a symbolic link.
///
/// The final component's own link status is checked separately by callers
/// (e.g. [`live_file_metadata`]). Used when `--follow` is off so candidates
/// from a `--follow`-built index cannot reach files through a symlinked
/// ancestor directory. A missing or non-directory ancestor is also rejected.
pub(super) fn ancestors_are_real_dirs(root: &Path, rel: &[u8]) -> bool {
    let components: Vec<&[u8]> = rel.split(|&b| b == b'/').collect();
    if components.len() <= 1 {
        return true;
    }
    let mut current = root.to_path_buf();
    for component in &components[..components.len() - 1] {
        if component.is_empty() || *component == b"." || *component == b".." {
            return false;
        }
        current.push(rel_bytes_to_path(component));
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            _ => return false,
        }
    }
    true
}

/// Build the display path / absolute path for an enrolled-root-relative path.
pub(super) fn indexed_display(
    root: &SearchRoot,
    scope: &Scope,
    enrolled_root: &Path,
    rel: &[u8],
) -> DisplayPath {
    let rel_from_search = scope.strip_for_display(rel);
    let rel_string = String::from_utf8_lossy(rel_from_search);
    DisplayPath {
        display: scanner::join_display(&root.display_prefix, &rel_string),
        abs: enrolled_root.join(rel_bytes_to_path(rel)),
        root: root.abs_path.clone(),
        root_id: root.root_id,
    }
}

/// Absolute directory that acts as the filtering root for an explicit PATH
/// inside an enrolled root: the enrolled root itself for a full-root scope,
/// the scoped directory, or the parent directory of a single-file scope.
pub(super) fn scope_root_abs(scope: &Scope, enrolled_root: &Path) -> PathBuf {
    let root_rel = scope.root_rel();
    if root_rel.is_empty() {
        enrolled_root.to_path_buf()
    } else {
        enrolled_root.join(rel_bytes_to_path(root_rel))
    }
}

/// True when every ancestor of `rel` below the scope root is a real directory
/// (not a symlink). Components above the scope root are not part of the walk
/// when the user passes an explicit PATH, so they are not checked. For a
/// single-file scope there are no intermediate components; the file itself is
/// checked separately.
pub(super) fn scope_ancestors_are_real_dirs(
    scope: &Scope,
    enrolled_root: &Path,
    rel: &[u8],
) -> bool {
    if scope.file_only {
        return true;
    }
    let root = scope_root_abs(scope, enrolled_root);
    ancestors_are_real_dirs(&root, scope.path_from_root(rel))
}

/// True when `rel` is not a symlink and has no symlinked ancestors below the
/// scope root (used for fuzzy candidates from a `--follow`-built table).
pub(super) fn entry_not_symlinked_in_scope(
    scope: &Scope,
    enrolled_root: &Path,
    rel: &[u8],
) -> bool {
    if !scope_ancestors_are_real_dirs(scope, enrolled_root, rel) {
        return false;
    }
    let abs = enrolled_root.join(rel_bytes_to_path(rel));
    !matches!(fs::symlink_metadata(&abs), Ok(meta) if meta.file_type().is_symlink())
}

/// Candidate re-filter rooted at the scope root (explicit PATH), matching the
/// direct-scan semantics: directory roots bypass classification of the root
/// itself (hidden/ignored/default-skip ancestors above the scope root do not
/// reject candidates), while a single-file root is still classified like a
/// depth-0 walk entry (sensitive basename etc.).
pub(super) struct ScopeFilter {
    scope_rel_root: Vec<u8>,
    file_only: bool,
    include_sensitive: bool,
    filter: Option<PathFilter>,
}

impl ScopeFilter {
    pub(super) fn new(scope: &Scope, enrolled_root: &Path, cfg: &FilterConfig) -> Result<Self> {
        let scope_root = scope_root_abs(scope, enrolled_root);
        let filter = if scope.file_only {
            None
        } else {
            Some(PathFilter::new(&scope_root, cfg)?)
        };
        Ok(Self {
            scope_rel_root: scope.root_rel().to_vec(),
            file_only: scope.file_only,
            include_sensitive: cfg.include_sensitive,
            filter,
        })
    }

    /// True when `rel` (enrolled-root-relative) passes the query's filter.
    pub(super) fn allows(&mut self, rel: &[u8], is_dir: bool) -> bool {
        if self.file_only {
            // Depth-0 classification for an explicit single-file root: only the
            // basename is checked (ignore/hidden/default-dir rules never apply
            // to a root entry, and ancestor components are not walked).
            return self.include_sensitive || is_dir || !is_sensitive_file_name(&basename_str(rel));
        }
        let relative = if self.scope_rel_root.is_empty() {
            rel
        } else if rel.len() > self.scope_rel_root.len()
            && rel.starts_with(&self.scope_rel_root)
            && rel[self.scope_rel_root.len()] == b'/'
        {
            &rel[self.scope_rel_root.len() + 1..]
        } else {
            rel
        };
        self.filter
            .as_mut()
            .expect("directory scopes build a PathFilter")
            .allows(&rel_bytes_to_path(relative), is_dir)
    }
}

pub(super) fn make_fuzzy_candidate(
    target: Target,
    root: &SearchRoot,
    abs: PathBuf,
    display_rel: &[u8],
    basename_rel: &[u8],
    is_dir: bool,
) -> FuzzyCandidate {
    let display =
        scanner::join_display(&root.display_prefix, &String::from_utf8_lossy(display_rel));
    let (haystack, position_offset) = match target {
        Target::FuzzyPath => (display.clone(), 0u32),
        _ => {
            let raw_base = basename_bytes(basename_rel);
            let base = if raw_base.is_empty() {
                display.rsplit('/').next().unwrap_or("").to_string()
            } else {
                String::from_utf8_lossy(raw_base).into_owned()
            };
            let start = display.rfind('/').map_or(0, |index| index + 1);
            let offset = display[..start].chars().count() as u32;
            (base, offset)
        }
    };
    FuzzyCandidate {
        haystack,
        display,
        abs,
        root: root.abs_path.clone(),
        root_id: root.root_id,
        is_dir,
        position_offset,
    }
}

pub(super) fn fuzzy_candidates_from_table(
    opts: &SearchOptions,
    root: &SearchRoot,
    scope: &Scope,
    generation: &Generation,
) -> Result<Vec<FuzzyCandidate>> {
    let enrolled_root = root.enrolled_root.as_deref().ok_or_else(|| {
        SeekError::Other("internal error: indexed root without enrolled path".to_string())
    })?;
    let scope_bytes = &scope.rel_path;
    let mut filter = ScopeFilter::new(scope, enrolled_root, &opts.filter_config())?;
    let mut out: Vec<FuzzyCandidate> = Vec::new();
    let want_files = matches!(opts.target, Target::FuzzyPath | Target::FuzzyFile);
    let want_dirs = matches!(opts.target, Target::FuzzyPath | Target::FuzzyDir);

    // A `--follow`-built index can contain paths through symlinked ancestor
    // directories (or symlink entries themselves). Without `--follow` the live
    // walk would skip them, so filter the path table the same way.
    let filter_symlinks = generation.meta.policy.follow_links && !opts.follow_links;
    if want_files {
        for doc in generation.files.doc_range_for_scope_bytes(scope_bytes) {
            let rel = generation.files.try_doc_path(doc)?;
            if !scope.contains_path(rel) {
                continue;
            }
            if !ext_allowed(rel, &opts.ext) {
                continue;
            }
            if !size_allowed(generation.files.try_meta(doc)?.size, opts.max_file_size) {
                continue;
            }
            if !filter.allows(rel, false) {
                continue;
            }
            if filter_symlinks && !entry_not_symlinked_in_scope(scope, enrolled_root, rel) {
                continue;
            }
            let display_rel = scope.strip_for_display(rel);
            let abs = enrolled_root.join(rel_bytes_to_path(rel));
            out.push(make_fuzzy_candidate(
                opts.target,
                root,
                abs,
                display_rel,
                rel,
                false,
            ));
        }
    }
    if want_dirs {
        for dir in generation.files.dir_range_for_scope_bytes(scope_bytes) {
            let rel = generation.files.try_dir_path(dir)?;
            if !scope.contains_dir(rel) {
                continue;
            }
            if !filter.allows(rel, true) {
                continue;
            }
            if filter_symlinks && !entry_not_symlinked_in_scope(scope, enrolled_root, rel) {
                continue;
            }
            let display_rel = scope.strip_for_display(rel);
            let abs = enrolled_root.join(rel_bytes_to_path(rel));
            out.push(make_fuzzy_candidate(
                opts.target,
                root,
                abs,
                display_rel,
                rel,
                true,
            ));
        }
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
pub(super) fn fuzzy_candidates_from_walk(
    opts: &SearchOptions,
    root: &SearchRoot,
) -> Result<(Vec<FuzzyCandidate>, Stats, Vec<String>)> {
    let walk_started = Instant::now();
    let cfg = opts.filter_config();
    let (builder, counters) = scanner::walk_builder_counted(&root.abs_path, &cfg);
    let want_files = matches!(opts.target, Target::FuzzyPath | Target::FuzzyFile);
    let want_dirs = matches!(opts.target, Target::FuzzyPath | Target::FuzzyDir);
    let mut stats = Stats::default();
    let mut candidates: Vec<FuzzyCandidate> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut skipped = counters.skipped();
    let mut pruned = counters.pruned();
    let mut manual_pruned = crate::search::PruneCounts::default();

    for result in builder.build() {
        let entry = match result {
            Ok(entry) => entry,
            Err(err) => {
                warnings.push(err.to_string());
                continue;
            }
        };
        let depth = entry.depth();
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth == 0 {
                continue;
            }
            stats.dirs_visited += 1;
            if want_dirs && let Ok(rel_path) = entry.path().strip_prefix(&root.abs_path) {
                let rel = path_to_rel_bytes(rel_path);
                if !rel.is_empty() {
                    candidates.push(make_fuzzy_candidate(
                        opts.target,
                        root,
                        entry.path().to_path_buf(),
                        &rel,
                        &rel,
                        true,
                    ));
                }
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if depth == 0
            && let Some(reason) = scanner::classify_entry(&entry, &cfg)
        {
            record_manual_skip(&mut skipped, &mut manual_pruned, reason);
            continue;
        }
        stats.files_visited += 1;
        if want_files {
            let rel = entry
                .path()
                .strip_prefix(&root.abs_path)
                .map(path_to_rel_bytes)
                .unwrap_or_default();
            candidates.push(make_fuzzy_candidate(
                opts.target,
                root,
                entry.path().to_path_buf(),
                &rel,
                &rel,
                false,
            ));
        }
    }
    skipped.ext += 0;
    pruned.sensitive += manual_pruned.sensitive;
    pruned.default_dir += manual_pruned.default_dir;
    pruned.symlink += manual_pruned.symlink;
    stats.skipped = skipped;
    stats.pruned = pruned;
    stats.elapsed_walk = walk_started.elapsed();
    Ok((candidates, stats, warnings))
}

pub(super) fn record_manual_skip(
    skipped: &mut SkipCounts,
    pruned: &mut crate::search::PruneCounts,
    reason: SkipReason,
) {
    match reason {
        SkipReason::Sensitive => pruned.sensitive += 1,
        SkipReason::DefaultDir => pruned.default_dir += 1,
        SkipReason::Symlink => pruned.symlink += 1,
        SkipReason::Ext => skipped.ext += 1,
        SkipReason::TooLarge => skipped.too_large += 1,
        SkipReason::Binary => skipped.binary += 1,
        SkipReason::Unreadable => skipped.unreadable += 1,
        SkipReason::NonRegular => {}
    }
}
