//! Index building, reconciliation and `seek index ...` management commands
//! (architecture §2.6, §5, §6.1, §6.3).
//!
//! Contract consumed by WP3 (daemon) and WP4 (TUI):
//! - [`build_index`] / [`IndexBuildOptions`] / [`BuildReport`]
//! - [`reconcile`] / [`ReconcileDiff`] / [`LiveEntry`] / [`Scope`]
//! - [`run_command`] implementing `index add|list|status|rebuild|remove|clear`

pub mod build;
pub mod reconcile;

pub use crate::policy::IndexPolicy;
pub use build::{BuildProgress, BuildReport, IndexBuildOptions, build_index};
pub use reconcile::{LiveEntry, RACY_MARGIN_NS, ReconcileDiff, reconcile};

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::cli::{IndexAction, IndexPolicyArgs};
use crate::config::{AppPaths, MAX_AUTO_THREADS, MAX_THREADS, format_unix_ms, human_bytes};
use crate::error::{Result, SeekError};
use crate::output::{escape_path, escape_text};
use crate::search::{DaemonFreshness, ReconcileCounts};
use crate::storage::RootId;
use crate::storage::generation::{Generation, GenerationMeta, OpenOutcome, next_generation};
use crate::storage::lock::{DEFAULT_LOCK_TIMEOUT, RegistryLock, RootLock};
use crate::storage::registry::{EnrolledRoot, Registry};

// ── Scope ───────────────────────────────────────────────────────────────────

/// Root-relative search scope inside an enrolled root.
///
/// `rel_path` is `/`-separated raw bytes relative to the enrolled root; empty
/// means the whole root. `file_only` is set when the `PATH` argument resolved
/// to a single file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub rel_path: Vec<u8>,
    pub file_only: bool,
}

impl Scope {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn from_rel(rel_path: Vec<u8>, file_only: bool) -> Self {
        Self {
            rel_path,
            file_only,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rel_path.is_empty()
    }

    /// True when `rel` (enrolled-root-relative bytes) is in this scope.
    pub fn contains_path(&self, rel: &[u8]) -> bool {
        if self.rel_path.is_empty() {
            return true;
        }
        if self.file_only {
            return rel == self.rel_path.as_slice();
        }
        contains_scope(&self.rel_path, rel)
    }

    /// True when directory `rel` is strictly below the scope (the search root
    /// directory itself is never reported, matching walker depth-0 semantics).
    pub fn contains_dir(&self, rel: &[u8]) -> bool {
        if self.file_only || rel.is_empty() {
            return false;
        }
        if self.rel_path.is_empty() {
            return true;
        }
        rel.len() > self.rel_path.len()
            && rel.starts_with(&self.rel_path)
            && rel[self.rel_path.len()] == b'/'
    }

    /// Enrolled-root-relative path of the scope's root directory. For a
    /// single-file scope this is the file's parent directory (empty when the
    /// file sits directly in the enrolled root).
    pub fn root_rel(&self) -> &[u8] {
        if !self.file_only {
            return &self.rel_path;
        }
        match self.rel_path.iter().rposition(|&byte| byte == b'/') {
            Some(index) => &self.rel_path[..index],
            None => b"",
        }
    }

    /// Path relative to the scope root directory (the explicit `PATH` root
    /// used for filtering): for an ordinary directory scope this strips
    /// `root_rel()`, and for a single-file scope it yields the file's basename.
    pub fn path_from_root<'a>(&self, rel: &'a [u8]) -> &'a [u8] {
        let root = self.root_rel();
        if root.is_empty() {
            rel
        } else if rel.len() > root.len() && rel.starts_with(root) && rel[root.len()] == b'/' {
            &rel[root.len() + 1..]
        } else {
            rel
        }
    }

    /// Strip the scope prefix, yielding a path relative to the search root
    /// (the `PATH` argument) for display.
    pub fn strip_for_display<'a>(&self, rel: &'a [u8]) -> &'a [u8] {
        if self.rel_path.is_empty() {
            return rel;
        }
        if rel == self.rel_path.as_slice() {
            return b"";
        }
        if rel.len() > self.rel_path.len()
            && rel.starts_with(&self.rel_path)
            && rel[self.rel_path.len()] == b'/'
        {
            return &rel[self.rel_path.len() + 1..];
        }
        rel
    }
}

fn contains_scope(scope: &[u8], rel: &[u8]) -> bool {
    if scope.is_empty() {
        return true;
    }
    if rel == scope {
        return true;
    }
    rel.len() > scope.len() && rel.starts_with(scope) && rel[scope.len()] == b'/'
}

/// Compute the scope of `canonical` inside `enrolled_root`.
pub fn scope_for_path(enrolled_root: &Path, canonical: &Path, file_only: bool) -> Scope {
    match canonical.strip_prefix(enrolled_root) {
        Ok(rel) => Scope::from_rel(crate::storage::path_to_rel_bytes(rel), file_only),
        Err(_) => Scope::all(),
    }
}

// ── Command entry point ─────────────────────────────────────────────────────

/// Execute a `seek index ...` subcommand and return the process exit code.
pub fn run_command(action: &IndexAction) -> Result<i32> {
    let result = match action {
        IndexAction::Add { paths, policy } => index_add(paths, policy),
        IndexAction::List { json } => index_list(*json),
        IndexAction::Status { path, json } => index_status(path.as_deref(), *json),
        IndexAction::Rebuild { path, policy } => index_rebuild(path.as_deref(), policy),
        IndexAction::Remove { paths, yes } => index_remove(paths, *yes),
        IndexAction::Clear { yes } => index_clear(*yes),
    };
    // Mutating commands notify a running daemon best-effort (architecture §2.6,
    // §8: `reload` after add/rebuild/remove/clear). Failures are ignored.
    if result.is_ok()
        && matches!(
            action,
            IndexAction::Add { .. }
                | IndexAction::Rebuild { .. }
                | IndexAction::Remove { .. }
                | IndexAction::Clear { .. }
        )
        && let Ok(paths) = AppPaths::resolve()
    {
        crate::daemon::notify_reload(&paths);
    }
    result
}

fn effective_threads(requested: usize) -> usize {
    if requested > 0 {
        requested.clamp(1, MAX_THREADS)
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, MAX_AUTO_THREADS)
    }
}

fn canonicalize_arg(arg: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(arg).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => SeekError::PathNotFound {
            path: arg.to_path_buf(),
        },
        _ => SeekError::Io {
            path: arg.to_path_buf(),
            source: err,
        },
    })
}

/// Build a fresh generation for an enrolled root.
///
/// Caller holds the root writer lock. Computes the next generation number, runs
/// [`build_index`] and returns the report. Does not modify the registry.
pub fn build_enrolled_root(
    paths: &AppPaths,
    root_abs: &Path,
    root_id: RootId,
    policy: &IndexPolicy,
    threads: usize,
    built_by: &str,
    progress: Option<&(dyn Fn(BuildProgress) + Sync)>,
) -> Result<BuildReport> {
    let root_dir = paths.root_dir(&root_id);
    let generation = next_generation(&root_dir)?;
    let options = IndexBuildOptions {
        paths,
        root_abs,
        root_id,
        generation,
        policy: policy.clone(),
        threads,
        built_by,
        progress,
    };
    build_index(&options)
}

/// Format the one-line result printed by `index add` and `index rebuild`.
pub fn format_indexed_line(path: &Path, id: RootId, report: &BuildReport) -> String {
    format!(
        "Indexed {} (id {}) — {} files, {} trigrams, {}, {:.2} s",
        escape_path(path),
        id.to_hex(),
        report.doc_count,
        report.trigram_count,
        human_bytes(report.index_bytes()),
        report.duration.as_secs_f64()
    )
}

/// Print a fatal error to stderr with dynamic text escaped for terminals.
fn report_error(err: &SeekError) {
    eprintln!("error: {}", escape_text(&err.to_string()));
}

/// Print the `--include-sensitive` warning once before an index build.
fn warn_include_sensitive(policy: &IndexPolicy) {
    if policy.include_sensitive {
        eprintln!(
            "seek: warning: {}",
            escape_text(crate::policy::INCLUDE_SENSITIVE_WARNING)
        );
    }
}

// ── Progress display (TTY only, ≤ 4 Hz) ─────────────────────────────────────

struct ProgressLine {
    active: bool,
    last: std::sync::Mutex<Instant>,
    label: String,
}

impl ProgressLine {
    fn new(label: String) -> Self {
        let active = std::io::stderr().is_terminal();
        Self {
            active,
            last: std::sync::Mutex::new(Instant::now() - Duration::from_secs(10)),
            label: escape_text(&label),
        }
    }

    fn update(&self, progress: BuildProgress) {
        if !self.active {
            return;
        }
        let Ok(mut last) = self.last.lock() else {
            return;
        };
        if last.elapsed() < Duration::from_millis(250) {
            return;
        }
        *last = Instant::now();
        let mut err = std::io::stderr().lock();
        let _ = write!(
            err,
            "\rseek: indexing {}: {} {}/{}",
            self.label, progress.phase, progress.visited, progress.total
        );
        let _ = err.flush();
    }
}

impl Drop for ProgressLine {
    fn drop(&mut self) {
        if self.active {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[K");
            let _ = err.flush();
        }
    }
}

// ── index add ───────────────────────────────────────────────────────────────

fn index_add(args: &[PathBuf], policy_args: &IndexPolicyArgs) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    paths.ensure_layout()?;
    let policy = IndexPolicy::from_args(policy_args);
    let threads = effective_threads(policy_args.threads);
    warn_include_sensitive(&policy);

    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let mut failed = false;

    for arg in args {
        match add_one(&paths, &mut registry, arg, &policy, threads) {
            Ok(line) => println!("{line}"),
            Err(err) => {
                report_error(&err);
                failed = true;
            }
        }
    }
    drop(registry_lock);
    Ok(if failed { 2 } else { 0 })
}

fn add_one(
    paths: &AppPaths,
    registry: &mut Registry,
    arg: &Path,
    policy: &IndexPolicy,
    threads: usize,
) -> Result<String> {
    let canonical = canonicalize_arg(arg)?;
    let metadata = std::fs::metadata(&canonical).map_err(|source| SeekError::Io {
        path: arg.to_path_buf(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(SeekError::InvalidArgs(format!(
            "not a directory: {}",
            canonical.display()
        )));
    }
    if let Some(conflict) = registry.conflict_with(&canonical) {
        return Err(SeekError::InvalidArgs(format!(
            "root '{}' conflicts with enrolled root '{}' (roots must not be equal, nested, or containing)",
            canonical.display(),
            conflict.path
        )));
    }
    let id = RootId::from_path(&canonical);
    if registry.find_by_id(id).is_some() {
        return Err(SeekError::InvalidArgs(format!(
            "root '{}' is already enrolled",
            canonical.display()
        )));
    }

    let lock = RootLock::acquire_for(paths, id, &canonical, DEFAULT_LOCK_TIMEOUT)?;
    let progress = ProgressLine::new(canonical.display().to_string());
    let report = {
        let callback = |update: BuildProgress| progress.update(update);
        build_enrolled_root(
            paths,
            &canonical,
            id,
            policy,
            threads,
            "cli",
            Some(&callback),
        )?
    };
    drop(progress);

    // Register only after the first generation has been published successfully.
    registry.roots.push(EnrolledRoot {
        id: id.to_hex(),
        path: canonical.to_string_lossy().into_owned(),
        name: Registry::name_for_path(&canonical),
        added_at_unix_ms: crate::storage::now_unix_ms(),
    });
    registry.save(paths)?;
    drop(lock);
    Ok(format_indexed_line(&canonical, id, &report))
}

// ── Inspection shared by list / status ──────────────────────────────────────

struct RootInspection {
    root: EnrolledRoot,
    state: &'static str,
    detail: Option<String>,
    generation: Option<u64>,
    meta: Option<GenerationMeta>,
    index_bytes: Option<u64>,
    drift: Option<ReconcileCounts>,
    drift_ms: Option<u64>,
    daemon: Option<DaemonFreshness>,
}

fn inspect_root(paths: &AppPaths, root: &EnrolledRoot, compute_drift: bool) -> RootInspection {
    let daemon = crate::daemon::snapshot(paths);
    let base = RootInspection {
        root: root.clone(),
        state: "missing",
        detail: None,
        generation: None,
        meta: None,
        index_bytes: None,
        drift: None,
        drift_ms: None,
        daemon,
    };
    let Some(id) = root.root_id() else {
        return RootInspection {
            state: "corrupt",
            detail: Some("invalid root id".to_string()),
            ..base
        };
    };
    let root_dir = paths.root_dir(&id);
    match Generation::open_current(&root_dir, id) {
        Ok(OpenOutcome::Valid(generation)) => {
            let meta = generation.meta.clone();
            let index_bytes = meta.files_bytes + meta.trigrams_bytes;
            let mut drift = None;
            let mut drift_ms = None;
            if compute_drift {
                let threads = effective_threads(0);
                let cfg = meta.policy.filter_config(threads);
                let started = Instant::now();
                if let Ok(diff) =
                    reconcile(&generation, &root.path_buf(), &Scope::all(), &cfg, threads)
                {
                    drift = Some(diff.counts);
                    drift_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
                }
            }
            RootInspection {
                state: "ok",
                generation: Some(generation.generation),
                meta: Some(meta),
                index_bytes: Some(index_bytes),
                drift,
                drift_ms,
                ..base
            }
        }
        Ok(OpenOutcome::Missing) => RootInspection {
            state: "missing",
            ..base
        },
        Ok(OpenOutcome::Corrupt(detail)) => RootInspection {
            state: "corrupt",
            detail: Some(detail),
            ..base
        },
        Ok(OpenOutcome::Incompatible { found, expected }) => RootInspection {
            state: "incompatible",
            detail: Some(format!("schema version {found}, expected {expected}")),
            ..base
        },
        Err(err) => RootInspection {
            state: "corrupt",
            detail: Some(err.to_string()),
            ..base
        },
    }
}

// ── index list ──────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct ListRootJson {
    id: String,
    name: String,
    path: String,
    doc_count: Option<u64>,
    index_bytes: Option<u64>,
    generation: Option<u64>,
    built_at_unix_ms: Option<u64>,
    status: &'static str,
}

#[derive(Serialize)]
struct ListJson {
    roots: Vec<ListRootJson>,
}

fn index_list(json: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    let registry = Registry::load(&paths)?;
    let inspections: Vec<RootInspection> = registry
        .sorted_by_path()
        .iter()
        .map(|root| inspect_root(&paths, root, false))
        .collect();

    if json {
        let records: Vec<ListRootJson> = inspections
            .iter()
            .map(|info| {
                let meta = info.meta.as_ref();
                ListRootJson {
                    id: info.root.id.clone(),
                    name: info.root.name.clone(),
                    path: info.root.path.clone(),
                    doc_count: meta.map(|m| m.doc_count),
                    index_bytes: info.index_bytes,
                    generation: info.generation,
                    built_at_unix_ms: meta.map(|m| m.built_at_unix_ms),
                    status: info.state,
                }
            })
            .collect();
        let doc = ListJson { roots: records };
        let line = serde_json::to_string(&doc)
            .map_err(|err| SeekError::Other(format!("cannot serialize JSON: {err}")))?;
        println!("{line}");
    } else {
        let header: Vec<String> = [
            "ID",
            "NAME",
            "PATH",
            "FILES",
            "SIZE",
            "GENERATION",
            "UPDATED",
            "STATUS",
        ]
        .iter()
        .map(|cell| cell.to_string())
        .collect();
        let rows: Vec<Vec<String>> = inspections
            .iter()
            .map(|info| {
                let meta = info.meta.as_ref();
                vec![
                    escape_text(&info.root.id),
                    escape_text(&info.root.name),
                    escape_text(&info.root.path),
                    meta.map(|m| m.doc_count.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    info.index_bytes
                        .map(human_bytes)
                        .unwrap_or_else(|| "-".to_string()),
                    info.generation
                        .map(|g| g.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    meta.map(|m| format_unix_ms(m.built_at_unix_ms))
                        .unwrap_or_else(|| "-".to_string()),
                    info.state.to_string(),
                ]
            })
            .collect();
        let mut widths = vec![0usize; header.len()];
        for (i, cell) in header.iter().enumerate() {
            widths[i] = cell.len();
        }
        for row in &rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
        let mut out = String::new();
        print_table_row(&header, &widths, &mut out);
        for row in &rows {
            print_table_row(row, &widths, &mut out);
        }
        print!("{out}");
    }
    Ok(0)
}

fn print_table_row(cells: &[String], widths: &[usize], out: &mut String) {
    for (i, cell) in cells.iter().enumerate() {
        if i + 1 == cells.len() {
            out.push_str(cell);
        } else {
            out.push_str(cell);
            let pad = widths[i].saturating_sub(cell.chars().count());
            for _ in 0..pad {
                out.push(' ');
            }
            out.push_str("  ");
        }
    }
    out.push('\n');
}

// ── index status ────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct DriftJson {
    changed: u64,
    added: u64,
    removed: u64,
    unchanged: u64,
}

impl From<ReconcileCounts> for DriftJson {
    fn from(counts: ReconcileCounts) -> Self {
        Self {
            changed: counts.changed,
            added: counts.added,
            removed: counts.removed,
            unchanged: counts.unchanged,
        }
    }
}

#[derive(Serialize)]
struct DaemonJson {
    running: bool,
    pending_changes: u64,
    generation: Option<u64>,
}

fn daemon_json(daemon: &DaemonFreshness) -> DaemonJson {
    DaemonJson {
        running: daemon.running,
        pending_changes: daemon.pending_changes,
        generation: daemon.generation,
    }
}

#[derive(Serialize)]
struct StatusRootJson {
    root_id: String,
    name: String,
    path: String,
    state: &'static str,
    generation: Option<u64>,
    meta: Option<GenerationMeta>,
    index_bytes: Option<u64>,
    drift: Option<DriftJson>,
    daemon: Option<DaemonJson>,
}

#[derive(Serialize)]
struct StatusJson {
    roots: Vec<StatusRootJson>,
    data_dir: String,
}

fn format_max_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    if bytes == 0 {
        "0".to_string()
    } else if bytes.is_multiple_of(MIB) {
        format!("{}M", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) {
        format!("{}K", bytes / KIB)
    } else {
        bytes.to_string()
    }
}

fn format_age(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else if seconds < 86_400 {
        format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60)
    } else {
        format!("{}d {}h", seconds / 86_400, (seconds % 86_400) / 3600)
    }
}

fn status_text(paths: &AppPaths, inspections: &[RootInspection]) {
    let now_ms = crate::storage::now_unix_ms();
    let daemon_pid: Option<u32> = std::fs::read_to_string(paths.daemon_pid_path())
        .ok()
        .and_then(|text| text.trim().parse().ok());
    for (index, info) in inspections.iter().enumerate() {
        if index > 0 {
            println!();
        }
        println!(
            "root:       {} (id {}, name {})",
            escape_text(&info.root.path),
            escape_text(&info.root.id),
            escape_text(&info.root.name)
        );
        match info.state {
            "ok" => {
                println!("state:      ok");
                if let (Some(meta), Some(generation)) = (&info.meta, info.generation) {
                    let age_secs = now_ms.saturating_sub(meta.built_at_unix_ms) / 1000;
                    println!(
                        "generation: {} (built {}, {} ago, by {}, {:.2}s)",
                        generation,
                        format_unix_ms(meta.built_at_unix_ms),
                        format_age(age_secs),
                        escape_text(&meta.built_by),
                        meta.build_duration_ms as f64 / 1000.0
                    );
                    println!(
                        "documents:  {} files, {} dirs, {} text",
                        meta.doc_count,
                        meta.dir_count,
                        human_bytes(meta.total_bytes)
                    );
                    println!(
                        "trigrams:   {} distinct, {} posting entries",
                        meta.trigram_count, meta.posting_count
                    );
                    if let Some(index_bytes) = info.index_bytes {
                        println!(
                            "index:      {} (files.bin {}, trigrams.bin {})",
                            human_bytes(index_bytes),
                            human_bytes(meta.files_bytes),
                            human_bytes(meta.trigrams_bytes)
                        );
                    }
                    println!(
                        "policy:     hidden={} no_ignore={} include_sensitive={} follow_links={} max_file_size={}",
                        meta.policy.hidden,
                        meta.policy.no_ignore,
                        meta.policy.include_sensitive,
                        meta.policy.follow_links,
                        format_max_size(meta.policy.max_file_size)
                    );
                    if let Some(drift) = info.drift {
                        println!(
                            "drift:      changed={} new={} removed={} (metadata check {} ms) — run 'seek index rebuild' or start the daemon",
                            drift.changed,
                            drift.added,
                            drift.removed,
                            info.drift_ms.unwrap_or(0)
                        );
                    }
                }
            }
            other => match &info.detail {
                Some(detail) => println!("state:      {other} ({})", escape_text(detail)),
                None => println!("state:      {other}"),
            },
        }
        match &info.daemon {
            Some(daemon) if daemon.running => match daemon_pid {
                Some(pid) => println!(
                    "daemon:     running (pid {pid}, pending {})",
                    daemon.pending_changes
                ),
                None => println!("daemon:     running (pending {})", daemon.pending_changes),
            },
            _ => println!("daemon:     not running"),
        }
    }
    println!("data dir:   {}", escape_path(paths.data_dir()));
}

fn index_status(path: Option<&Path>, json: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    let registry = Registry::load(&paths)?;
    let selected: Vec<EnrolledRoot> = match path {
        Some(selector) => vec![registry.resolve_selector(selector)?.clone()],
        None => registry.sorted_by_path().into_iter().cloned().collect(),
    };
    let inspections: Vec<RootInspection> = selected
        .iter()
        .map(|root| inspect_root(&paths, root, true))
        .collect();

    if json {
        let roots: Vec<StatusRootJson> = inspections
            .iter()
            .map(|info| StatusRootJson {
                root_id: info.root.id.clone(),
                name: info.root.name.clone(),
                path: info.root.path.clone(),
                state: info.state,
                generation: info.generation,
                meta: info.meta.clone(),
                index_bytes: info.index_bytes,
                drift: info.drift.map(DriftJson::from),
                daemon: info.daemon.as_ref().map(daemon_json),
            })
            .collect();
        let doc = StatusJson {
            roots,
            data_dir: paths.data_dir().to_string_lossy().into_owned(),
        };
        let line = serde_json::to_string(&doc)
            .map_err(|err| SeekError::Other(format!("cannot serialize JSON: {err}")))?;
        println!("{line}");
    } else {
        status_text(&paths, &inspections);
    }

    let all_ok = inspections.iter().all(|info| info.state == "ok");
    Ok(if all_ok { 0 } else { 1 })
}

// ── index rebuild ───────────────────────────────────────────────────────────

fn index_rebuild(path: Option<&Path>, policy_args: &IndexPolicyArgs) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    paths.ensure_layout()?;
    let registry = Registry::load(&paths)?;
    let selected: Vec<EnrolledRoot> = match path {
        Some(selector) => vec![registry.resolve_selector(selector)?.clone()],
        None => registry.sorted_by_path().into_iter().cloned().collect(),
    };
    let policy = IndexPolicy::from_args(policy_args);
    let threads = effective_threads(policy_args.threads);
    warn_include_sensitive(&policy);
    let mut failed = false;
    for root in selected {
        match rebuild_one(&paths, &root, &policy, threads) {
            Ok(line) => println!("{line}"),
            Err(err) => {
                report_error(&err);
                failed = true;
            }
        }
    }
    Ok(if failed { 2 } else { 0 })
}

fn rebuild_one(
    paths: &AppPaths,
    root: &EnrolledRoot,
    policy: &IndexPolicy,
    threads: usize,
) -> Result<String> {
    let id = root
        .root_id()
        .ok_or_else(|| SeekError::Other(format!("invalid root id {}", root.id)))?;
    let canonical = root.path_buf();
    let lock = RootLock::acquire_for(paths, id, &canonical, DEFAULT_LOCK_TIMEOUT)?;
    let progress = ProgressLine::new(canonical.display().to_string());
    let report = {
        let callback = |update: BuildProgress| progress.update(update);
        build_enrolled_root(
            paths,
            &canonical,
            id,
            policy,
            threads,
            "cli",
            Some(&callback),
        )?
    };
    drop(progress);
    drop(lock);
    Ok(format_indexed_line(&canonical, id, &report))
}

// ── index remove / clear ────────────────────────────────────────────────────

fn confirm(prompt: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(SeekError::InvalidArgs(
            "--yes is required when stdin is not a terminal".to_string(),
        ));
    }
    eprint!("{prompt} ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|source| SeekError::Io {
            path: PathBuf::from("<stdin>"),
            source,
        })?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn remove_dir_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn index_remove(selectors: &[PathBuf], yes: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    if !yes && !std::io::stdin().is_terminal() {
        return Err(SeekError::InvalidArgs(
            "--yes is required when stdin is not a terminal".to_string(),
        ));
    }
    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let mut failed = false;
    let mut declined = false;
    let mut removed_any = false;

    for selector in selectors {
        let root = match registry.resolve_selector(selector) {
            Ok(root) => root.clone(),
            Err(err) => {
                report_error(&err);
                failed = true;
                continue;
            }
        };
        if !yes {
            let prompt = format!(
                "Remove index for {} (id {})? [y/N]",
                escape_text(&root.path),
                escape_text(&root.id)
            );
            match confirm(&prompt) {
                Ok(true) => {}
                Ok(false) => {
                    declined = true;
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        let Some(id) = root.root_id() else {
            eprintln!("error: invalid root id {}", escape_text(&root.id));
            failed = true;
            continue;
        };
        let lock = match RootLock::acquire_for(&paths, id, &root.path_buf(), DEFAULT_LOCK_TIMEOUT) {
            Ok(lock) => lock,
            Err(err) => {
                report_error(&err);
                failed = true;
                continue;
            }
        };
        let root_dir = paths.root_dir(&id);
        let removal = remove_dir_if_exists(&root_dir);
        drop(lock);
        if let Err(source) = removal {
            // Keep the registry entry when its index directory could not be
            // removed so the registry still reflects the root.
            report_error(&SeekError::Io {
                path: root_dir,
                source,
            });
            failed = true;
            continue;
        }
        // Remove from memory only after the directory is gone; persisted once
        // after the loop so a failed removal never drops an entry.
        registry.roots.retain(|entry| entry.id != root.id);
        removed_any = true;
        println!(
            "Removed {} (id {})",
            escape_text(&root.path),
            escape_text(&root.id)
        );
    }
    if removed_any && let Err(err) = registry.save(&paths) {
        report_error(&err);
        failed = true;
    }
    drop(registry_lock);
    Ok(if failed {
        2
    } else if declined {
        1
    } else {
        0
    })
}

fn index_clear(yes: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    if !yes && !std::io::stdin().is_terminal() {
        return Err(SeekError::InvalidArgs(
            "--yes is required when stdin is not a terminal".to_string(),
        ));
    }
    let registry_lock = RegistryLock::acquire(&paths, DEFAULT_LOCK_TIMEOUT)?;
    let mut registry = Registry::load(&paths)?;
    let roots: Vec<EnrolledRoot> = registry.sorted_by_path().into_iter().cloned().collect();
    if roots.is_empty() {
        return Ok(0);
    }
    if !yes {
        let prompt = format!(
            "Remove all {} enrolled roots and their indexes? [y/N]",
            roots.len()
        );
        if !confirm(&prompt)? {
            return Ok(1);
        }
    }
    let mut failed = false;
    let mut removed = 0usize;
    // Roots whose lock could not be taken or whose directory could not be
    // removed stay enrolled (and are persisted) so the registry never loses
    // entries whose index still exists.
    let mut kept: Vec<EnrolledRoot> = Vec::new();
    for root in &roots {
        let Some(id) = root.root_id() else {
            failed = true;
            kept.push(root.clone());
            continue;
        };
        let lock = match RootLock::acquire_for(&paths, id, &root.path_buf(), DEFAULT_LOCK_TIMEOUT) {
            Ok(lock) => lock,
            Err(err) => {
                report_error(&err);
                failed = true;
                kept.push(root.clone());
                continue;
            }
        };
        let root_dir = paths.root_dir(&id);
        let removal = remove_dir_if_exists(&root_dir);
        drop(lock);
        match removal {
            Ok(()) => removed += 1,
            Err(source) => {
                report_error(&SeekError::Io {
                    path: root_dir,
                    source,
                });
                failed = true;
                kept.push(root.clone());
            }
        }
    }
    registry.roots = kept;
    if let Err(err) = registry.save(&paths) {
        report_error(&err);
        failed = true;
    }
    drop(registry_lock);
    println!("Cleared {removed} enrolled roots");
    Ok(if failed { 2 } else { 0 })
}
