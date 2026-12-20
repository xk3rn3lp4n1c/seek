//! Helpers shared by index management commands.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{AppPaths, MAX_AUTO_THREADS, MAX_THREADS, human_bytes};
use crate::error::{Result, SeekError};
use crate::output::{escape_path, escape_text};
use crate::policy::IndexPolicy;
use crate::storage::RootId;
use crate::storage::generation::next_generation;

use super::build::{BuildProgress, BuildReport, IndexBuildOptions, build_index};

pub(super) fn effective_threads(requested: usize) -> usize {
    if requested > 0 {
        requested.clamp(1, MAX_THREADS)
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, MAX_AUTO_THREADS)
    }
}

pub(super) fn canonicalize_arg(arg: &Path) -> Result<PathBuf> {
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
pub(super) fn report_error(err: &SeekError) {
    eprintln!("error: {}", escape_text(&err.to_string()));
}

/// Print the `--include-sensitive` warning once before an index build.
pub(super) fn warn_include_sensitive(policy: &IndexPolicy) {
    if policy.include_sensitive {
        eprintln!(
            "seek: warning: {}",
            escape_text(crate::policy::INCLUDE_SENSITIVE_WARNING)
        );
    }
}

// ── Progress display (TTY only, ≤ 4 Hz) ─────────────────────────────────────

pub(super) struct ProgressLine {
    active: bool,
    last: std::sync::Mutex<Instant>,
    label: String,
}

impl ProgressLine {
    pub(super) fn new(label: String) -> Self {
        let active = std::io::stderr().is_terminal();
        Self {
            active,
            last: std::sync::Mutex::new(Instant::now() - Duration::from_secs(10)),
            label: escape_text(&label),
        }
    }

    pub(super) fn update(&self, progress: BuildProgress) {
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

pub(super) fn confirm(prompt: &str) -> Result<bool> {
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

pub(super) fn remove_dir_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}
