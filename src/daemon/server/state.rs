//! Shared daemon state: constants, status, root runtime state and indexer commands.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crossbeam_channel::Sender;

use crate::config::AppPaths;
use crate::daemon::memory::MemoryIndex;
use crate::daemon::protocol::{
    ErrorPayload, FlushResult, ReloadResult, RootStatus, StateRoot, StatusPayload,
};
use crate::policy::IndexPolicy;
use crate::storage::RootId;
use crate::storage::now_unix_ms;
use crate::storage::registry::EnrolledRoot;
use crate::watcher::WatchMessage;
use crate::watcher::debounce::Debouncer;

/// Default idle timeout (30 minutes) when `SEEK_DAEMON_IDLE_SECS` is unset.
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1800;
/// Environment variable overriding the idle timeout; `0` disables idle shutdown.
pub const IDLE_TIMEOUT_ENV: &str = "SEEK_DAEMON_IDLE_SECS";
/// Minimum full-rebuild threshold for a startup reconcile batch.
pub const FULL_REBUILD_MIN_THRESHOLD: u64 = 2000;

pub(super) const HOUSEKEEPING_MS: u64 = 500;
pub(super) const HEARTBEAT_MS: u64 = 5000;
pub(super) const ERROR_RETRY_MS: u64 = 5000;
pub(super) const WATCHER_FALLBACK_MS: u64 = 60_000;
pub(super) const MISSING_RETRY_MS: u64 = 2000;
pub(super) const PUBLISH_RETRY_MS: u64 = 250;
pub(super) const PUBLISH_LOCK_TIMEOUT: Duration = Duration::from_millis(200);
pub(super) const REBUILD_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const WATCHER_ACK_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const INDEXER_ACK_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const CONTROL_POLL_MS: u64 = 20;
pub(super) const SERVER_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Resolve the idle timeout in seconds from `SEEK_DAEMON_IDLE_SECS`.
pub fn resolve_idle_timeout_secs() -> u64 {
    match std::env::var(IDLE_TIMEOUT_ENV) {
        Ok(value) => value
            .trim()
            .parse::<u64>()
            .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS),
        Err(_) => DEFAULT_IDLE_TIMEOUT_SECS,
    }
}

pub(super) struct BusyGuard {
    shared: Arc<Shared>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.shared.building.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) struct Shared {
    pub(super) pid: u32,
    pub(super) version: String,
    pub(super) started_at_unix_ms: u64,
    pub(super) socket: PathBuf,
    pub(super) idle_timeout_secs: u64,
    pub(super) roots: std::sync::Mutex<Vec<RootStatus>>,
    pub(super) pending_total: AtomicU64,
    pub(super) building: AtomicU64,
    pub(super) last_activity_ms: AtomicU64,
}

impl Shared {
    pub(super) fn new(
        pid: u32,
        socket: PathBuf,
        started_at_unix_ms: u64,
        idle_timeout_secs: u64,
    ) -> Self {
        Self {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at_unix_ms,
            socket,
            idle_timeout_secs,
            roots: std::sync::Mutex::new(Vec::new()),
            pending_total: AtomicU64::new(0),
            building: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(started_at_unix_ms),
        }
    }

    pub(super) fn touch(&self) {
        self.last_activity_ms.store(now_unix_ms(), Ordering::SeqCst);
    }

    pub(super) fn last_activity(&self) -> u64 {
        self.last_activity_ms.load(Ordering::SeqCst)
    }

    pub(super) fn busy(self: &Arc<Self>) -> BusyGuard {
        self.building.fetch_add(1, Ordering::SeqCst);
        BusyGuard {
            shared: self.clone(),
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.building.load(Ordering::SeqCst) > 0 || self.pending_total.load(Ordering::SeqCst) > 0
    }

    pub(super) fn status_payload(&self) -> StatusPayload {
        let roots = self
            .roots
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        let pending_total: u64 = roots.iter().map(|root| root.pending).sum();
        let now = now_unix_ms();
        StatusPayload {
            pid: self.pid,
            version: self.version.clone(),
            started_at_unix_ms: self.started_at_unix_ms,
            uptime_ms: now.saturating_sub(self.started_at_unix_ms),
            socket: self.socket.to_string_lossy().into_owned(),
            idle_timeout_secs: self.idle_timeout_secs,
            roots,
            pending_total,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum RootPhase {
    Watching,
    Building,
    Error,
    Missing,
}

impl RootPhase {
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            Self::Watching => "watching",
            Self::Building => "building",
            Self::Error => "error",
            Self::Missing => "missing",
        }
    }
}

pub(super) struct RootRuntime {
    pub(super) root: EnrolledRoot,
    pub(super) root_id: RootId,
    pub(super) root_abs: PathBuf,
    pub(super) policy: IndexPolicy,
    pub(super) phase: RootPhase,
    pub(super) memory: Option<MemoryIndex>,
    pub(super) generation: Option<u64>,
    pub(super) baseline_built_at_ns: u64,
    pub(super) debouncer: Debouncer,
    pub(super) last_event_unix_ms: Option<u64>,
    pub(super) last_flush_unix_ms: Option<u64>,
    pub(super) last_error: Option<String>,
    pub(super) dirty: bool,
    pub(super) publish_retry_at: Option<u64>,
    pub(super) watcher_failed: bool,
    pub(super) retry_at: Option<u64>,
}

impl RootRuntime {
    pub(super) fn new(root: EnrolledRoot, root_id: RootId) -> Self {
        let root_abs = root.path_buf();
        Self {
            root,
            root_id,
            root_abs,
            policy: IndexPolicy::default(),
            phase: RootPhase::Building,
            memory: None,
            generation: None,
            baseline_built_at_ns: 0,
            debouncer: Debouncer::new(),
            last_event_unix_ms: None,
            last_flush_unix_ms: None,
            last_error: None,
            dirty: false,
            publish_retry_at: None,
            watcher_failed: false,
            retry_at: None,
        }
    }

    pub(super) fn pending(&self) -> u64 {
        self.debouncer.len() as u64 + u64::from(self.dirty)
    }

    pub(super) fn status(&self) -> RootStatus {
        RootStatus {
            root_id: self.root.id.clone(),
            path: self.root.path.clone(),
            name: self.root.name.clone(),
            state: self.phase.as_str().to_string(),
            generation: self.generation,
            pending: self.pending(),
            last_event_unix_ms: self.last_event_unix_ms,
            last_flush_unix_ms: self.last_flush_unix_ms,
            last_error: self.last_error.clone(),
        }
    }

    pub(super) fn state_root(&self) -> StateRoot {
        StateRoot {
            root_id: self.root.id.clone(),
            path: self.root.path.clone(),
            state: self.phase.as_str().to_string(),
            generation: self.generation,
            pending: self.pending(),
            last_flush_unix_ms: self.last_flush_unix_ms,
            last_error: self.last_error.clone(),
        }
    }
}

pub(super) enum IndexerCmd {
    Flush {
        root: Option<String>,
        ack: Sender<std::result::Result<FlushResult, ErrorPayload>>,
    },
    Reload {
        ack: Sender<std::result::Result<ReloadResult, ErrorPayload>>,
    },
    Stop,
}

pub(super) enum Wake {
    Cmd(Option<IndexerCmd>),
    Watch(Option<WatchMessage>),
    Tick,
}

pub(super) fn registry_mtime(paths: &AppPaths) -> Option<SystemTime> {
    std::fs::metadata(paths.registry_path())
        .and_then(|metadata| metadata.modified())
        .ok()
}
