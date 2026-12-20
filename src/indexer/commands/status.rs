//! `seek index status` implementation.

use std::path::Path;

use serde::Serialize;

use crate::config::{AppPaths, format_unix_ms, human_bytes};
use crate::error::{Result, SeekError};
use crate::output::{escape_path, escape_text};
use crate::search::{DaemonFreshness, ReconcileCounts};
use crate::storage::generation::GenerationMeta;
use crate::storage::registry::{EnrolledRoot, Registry};

use super::super::inspect::{RootInspection, inspect_root};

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

pub(super) fn index_status(path: Option<&Path>, json: bool) -> Result<i32> {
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
