//! Shared index inspection for `index list` and `index status`.

use std::time::Instant;

use crate::config::AppPaths;
use crate::search::{DaemonFreshness, ReconcileCounts};
use crate::storage::generation::{Generation, GenerationMeta, OpenOutcome};
use crate::storage::registry::EnrolledRoot;

use super::reconcile::reconcile;
use super::scope::Scope;
use super::shared::effective_threads;

pub(super) struct RootInspection {
    pub(super) root: EnrolledRoot,
    pub(super) state: &'static str,
    pub(super) detail: Option<String>,
    pub(super) generation: Option<u64>,
    pub(super) meta: Option<GenerationMeta>,
    pub(super) index_bytes: Option<u64>,
    pub(super) drift: Option<ReconcileCounts>,
    pub(super) drift_ms: Option<u64>,
    pub(super) daemon: Option<DaemonFreshness>,
}

pub(super) fn inspect_root(
    paths: &AppPaths,
    root: &EnrolledRoot,
    compute_drift: bool,
) -> RootInspection {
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
