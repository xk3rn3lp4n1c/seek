//! Daemon control loop, IPC server and indexer thread (architecture §8).
//!
//! Threads:
//! - *control* (main): non-blocking accept loop on the Unix socket; serves
//!   `ping`/`status` directly, forwards `flush`/`reload` to the indexer and
//!   triggers graceful shutdown on `shutdown` or idle timeout.
//! - *watcher-io*: owns the `notify` watcher and forwards mapped events to the
//!   indexer channel ([`crate::watcher`]).
//! - *indexer*: owns the per-root state machine ([`Indexer`]), debouncers and
//!   in-memory indexes; applies changes, publishes generations, writes
//!   `daemon/state.json` heartbeats and reloads the registry.

#[cfg(unix)]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    use crossbeam_channel::{Receiver, Sender, bounded};

    use super::super::memory::MemoryIndex;
    use super::super::protocol::{
        ErrorCode, ErrorPayload, FlushResult, MAX_LINE_BYTES, PingResult, ReloadResult, Request,
        Response, RootStatus, ShutdownResult, StateFile, StateRoot, StatusPayload,
        parse_request_line,
    };
    use crate::config::{AppPaths, MAX_AUTO_THREADS, create_private_dir_all};
    use crate::error::{Result, SeekError};
    use crate::indexer::{ReconcileDiff, Scope, build_enrolled_root, reconcile};
    use crate::policy::{IndexPolicy, PathFilter};
    use crate::storage::generation::{Generation, OpenOutcome, next_generation, read_current};
    use crate::storage::lock::RootLock;
    use crate::storage::registry::{EnrolledRoot, Registry};
    use crate::storage::{RootId, now_unix_ms, write_atomic};
    use crate::watcher::debounce::{ChangeKind, Debouncer};
    use crate::watcher::{
        WATCH_CHANNEL_CAPACITY, WatchMessage, WatcherCommand, WatcherHandle, debounce_change,
        spawn_watcher,
    };

    /// Default idle timeout (30 minutes) when `SEEK_DAEMON_IDLE_SECS` is unset.
    pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1800;
    /// Environment variable overriding the idle timeout; `0` disables idle shutdown.
    pub const IDLE_TIMEOUT_ENV: &str = "SEEK_DAEMON_IDLE_SECS";
    /// Minimum full-rebuild threshold for a startup reconcile batch.
    pub const FULL_REBUILD_MIN_THRESHOLD: u64 = 2000;

    const HOUSEKEEPING_MS: u64 = 500;
    const HEARTBEAT_MS: u64 = 5000;
    const ERROR_RETRY_MS: u64 = 5000;
    const WATCHER_FALLBACK_MS: u64 = 60_000;
    const MISSING_RETRY_MS: u64 = 2000;
    const PUBLISH_RETRY_MS: u64 = 250;
    const PUBLISH_LOCK_TIMEOUT: Duration = Duration::from_millis(200);
    const REBUILD_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
    const WATCHER_ACK_TIMEOUT: Duration = Duration::from_secs(2);
    const INDEXER_ACK_TIMEOUT: Duration = Duration::from_secs(30);
    const CONTROL_POLL_MS: u64 = 20;
    const SERVER_READ_TIMEOUT: Duration = Duration::from_secs(2);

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

    struct BusyGuard {
        shared: Arc<Shared>,
    }

    impl Drop for BusyGuard {
        fn drop(&mut self) {
            self.shared.building.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Shared {
        pid: u32,
        version: String,
        started_at_unix_ms: u64,
        socket: PathBuf,
        idle_timeout_secs: u64,
        roots: std::sync::Mutex<Vec<RootStatus>>,
        pending_total: AtomicU64,
        building: AtomicU64,
        last_activity_ms: AtomicU64,
    }

    impl Shared {
        fn new(pid: u32, socket: PathBuf, started_at_unix_ms: u64, idle_timeout_secs: u64) -> Self {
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

        fn touch(&self) {
            self.last_activity_ms.store(now_unix_ms(), Ordering::SeqCst);
        }

        fn last_activity(&self) -> u64 {
            self.last_activity_ms.load(Ordering::SeqCst)
        }

        fn busy(self: &Arc<Self>) -> BusyGuard {
            self.building.fetch_add(1, Ordering::SeqCst);
            BusyGuard {
                shared: self.clone(),
            }
        }

        fn is_busy(&self) -> bool {
            self.building.load(Ordering::SeqCst) > 0
                || self.pending_total.load(Ordering::SeqCst) > 0
        }

        fn status_payload(&self) -> StatusPayload {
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
    enum RootPhase {
        Watching,
        Building,
        Error,
        Missing,
    }

    impl RootPhase {
        fn as_str(&self) -> &'static str {
            match self {
                Self::Watching => "watching",
                Self::Building => "building",
                Self::Error => "error",
                Self::Missing => "missing",
            }
        }
    }

    struct RootRuntime {
        root: EnrolledRoot,
        root_id: RootId,
        root_abs: PathBuf,
        policy: IndexPolicy,
        phase: RootPhase,
        memory: Option<MemoryIndex>,
        generation: Option<u64>,
        baseline_built_at_ns: u64,
        debouncer: Debouncer,
        last_event_unix_ms: Option<u64>,
        last_flush_unix_ms: Option<u64>,
        last_error: Option<String>,
        dirty: bool,
        publish_retry_at: Option<u64>,
        watcher_failed: bool,
        retry_at: Option<u64>,
    }

    impl RootRuntime {
        fn new(root: EnrolledRoot, root_id: RootId) -> Self {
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

        fn pending(&self) -> u64 {
            self.debouncer.len() as u64 + u64::from(self.dirty)
        }

        fn status(&self) -> RootStatus {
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

        fn state_root(&self) -> StateRoot {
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

    enum IndexerCmd {
        Flush {
            root: Option<String>,
            ack: Sender<std::result::Result<FlushResult, ErrorPayload>>,
        },
        Reload {
            ack: Sender<std::result::Result<ReloadResult, ErrorPayload>>,
        },
        Stop,
    }

    enum Wake {
        Cmd(Option<IndexerCmd>),
        Watch(Option<WatchMessage>),
        Tick,
    }

    struct Indexer {
        paths: AppPaths,
        shared: Arc<Shared>,
        threads: usize,
        watch_rx: Receiver<WatchMessage>,
        cmd_rx: Receiver<IndexerCmd>,
        watcher_cmd_tx: Sender<WatcherCommand>,
        roots: Vec<RootRuntime>,
        registry_mtime: Option<SystemTime>,
        last_tick_at: u64,
        last_heartbeat_at: u64,
        watch_closed: bool,
        stop_requested: bool,
    }

    impl Indexer {
        fn new(
            paths: AppPaths,
            shared: Arc<Shared>,
            watch_rx: Receiver<WatchMessage>,
            cmd_rx: Receiver<IndexerCmd>,
            watcher_cmd_tx: Sender<WatcherCommand>,
        ) -> Self {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .clamp(1, MAX_AUTO_THREADS);
            let now = now_unix_ms();
            Self {
                paths,
                shared,
                threads,
                watch_rx,
                cmd_rx,
                watcher_cmd_tx,
                roots: Vec::new(),
                registry_mtime: None,
                last_tick_at: now,
                last_heartbeat_at: now,
                watch_closed: false,
                stop_requested: false,
            }
        }

        fn run(mut self) {
            let now = now_unix_ms();
            self.shared.touch();
            self.reload_registry(now);
            self.write_state(now);
            self.publish_status();
            loop {
                let now = now_unix_ms();
                self.run_due_timers(now);
                if self.stop_requested {
                    break;
                }
                let timeout = self.next_timeout(now_unix_ms());
                let wake = if self.watch_closed {
                    crossbeam_channel::select! {
                        recv(self.cmd_rx) -> msg => Wake::Cmd(msg.ok()),
                        default(timeout) => Wake::Tick,
                    }
                } else {
                    crossbeam_channel::select! {
                        recv(self.cmd_rx) -> msg => Wake::Cmd(msg.ok()),
                        recv(self.watch_rx) -> msg => Wake::Watch(msg.ok()),
                        default(timeout) => Wake::Tick,
                    }
                };
                match wake {
                    Wake::Cmd(Some(cmd)) => {
                        if self.handle_cmd(cmd) {
                            break;
                        }
                    }
                    Wake::Cmd(None) => break,
                    Wake::Watch(Some(msg)) => self.handle_watch(msg, now_unix_ms()),
                    Wake::Watch(None) => self.watch_closed = true,
                    Wake::Tick => {}
                }
            }
            self.shutdown();
        }

        fn publish_status(&self) {
            let statuses: Vec<RootStatus> = self.roots.iter().map(RootRuntime::status).collect();
            let pending_total: u64 = statuses.iter().map(|root| root.pending).sum();
            if let Ok(mut guard) = self.shared.roots.lock() {
                *guard = statuses;
            }
            self.shared
                .pending_total
                .store(pending_total, Ordering::SeqCst);
        }

        fn write_state(&self, now: u64) {
            let state = StateFile {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                updated_at_unix_ms: now,
                roots: self.roots.iter().map(RootRuntime::state_root).collect(),
            };
            let mut bytes = match serde_json::to_vec(&state) {
                Ok(bytes) => bytes,
                Err(_) => return,
            };
            bytes.push(b'\n');
            if let Err(err) = write_atomic(&self.paths.daemon_state_path(), &bytes) {
                tracing::warn!(%err, "cannot write daemon state.json");
            }
        }

        fn next_timeout(&self, now: u64) -> Duration {
            let mut wake = now.saturating_add(HOUSEKEEPING_MS);
            for rt in &self.roots {
                if matches!(rt.phase, RootPhase::Watching)
                    && let Some(deadline) = rt.debouncer.next_deadline()
                {
                    wake = wake.min(deadline);
                }
                if let Some(retry) = rt.publish_retry_at {
                    wake = wake.min(retry);
                }
                if let Some(retry) = rt.retry_at {
                    wake = wake.min(retry);
                }
            }
            let wait = wake.saturating_sub(now).clamp(1, HOUSEKEEPING_MS.max(1));
            Duration::from_millis(wait)
        }

        fn run_due_timers(&mut self, now: u64) {
            let count = self.roots.len();
            for i in 0..count {
                match self.roots[i].phase.clone() {
                    RootPhase::Watching => {
                        if self.roots[i].debouncer.is_due(now) {
                            self.apply_due_batch(i, now);
                        }
                        if self.roots[i].dirty
                            && self.roots[i].publish_retry_at.is_none_or(|at| now >= at)
                        {
                            let _ = self.publish_root(i, now);
                        }
                    }
                    RootPhase::Error | RootPhase::Missing => {
                        if self.roots[i].retry_at.is_some_and(|at| now >= at) {
                            self.retry_root(i, now);
                        }
                    }
                    RootPhase::Building => {}
                }
            }
            if now.saturating_sub(self.last_tick_at) >= HOUSEKEEPING_MS {
                self.last_tick_at = now;
                self.housekeeping(now);
            }
            if now.saturating_sub(self.last_heartbeat_at) >= HEARTBEAT_MS {
                self.last_heartbeat_at = now;
                self.write_state(now);
            }
        }

        fn handle_cmd(&mut self, cmd: IndexerCmd) -> bool {
            let now = now_unix_ms();
            self.shared.touch();
            match cmd {
                IndexerCmd::Stop => {
                    self.stop_requested = true;
                }
                IndexerCmd::Flush { root, ack } => {
                    let result = self.flush_cmd(root, now);
                    self.publish_status();
                    let _ = ack.send(result);
                }
                IndexerCmd::Reload { ack } => {
                    self.reload_registry(now);
                    self.publish_status();
                    self.write_state(now);
                    let _ = ack.send(Ok(ReloadResult {
                        roots: self.roots.len(),
                    }));
                }
            }
            self.stop_requested
        }

        fn handle_watch(&mut self, msg: WatchMessage, now: u64) {
            self.shared.touch();
            match msg {
                WatchMessage::Change(raw) => {
                    let Some(i) = self.roots.iter().position(|rt| rt.root_id == raw.root_id) else {
                        return;
                    };
                    if !matches!(self.roots[i].phase, RootPhase::Watching) {
                        return;
                    }
                    self.roots[i].last_event_unix_ms = Some(now);
                    let (rel, kind) = debounce_change(raw.kind);
                    self.roots[i].debouncer.record(rel, kind, now);
                    self.publish_status();
                }
                WatchMessage::Error { root_id, message } => {
                    tracing::warn!(%message, "watcher error");
                    let retry_at = now.saturating_add(WATCHER_FALLBACK_MS);
                    let targets: Vec<usize> = match root_id {
                        Some(id) => self
                            .roots
                            .iter()
                            .position(|rt| rt.root_id == id)
                            .into_iter()
                            .collect(),
                        None => (0..self.roots.len()).collect(),
                    };
                    for i in targets {
                        let rt = &mut self.roots[i];
                        rt.watcher_failed = true;
                        rt.last_error = Some(message.clone());
                        rt.phase = RootPhase::Error;
                        rt.retry_at = Some(retry_at);
                    }
                    let _ = self.set_watcher_roots(now, false);
                    self.publish_status();
                    self.write_state(now);
                }
            }
        }

        fn apply_due_batch(&mut self, i: usize, now: u64) {
            let changes = self.roots[i].debouncer.take();
            if changes.is_empty() {
                return;
            }
            let _guard = self.shared.busy();
            let result = {
                let RootRuntime {
                    memory, root_abs, ..
                } = &mut self.roots[i];
                match memory.as_mut() {
                    Some(memory) => memory
                        .apply_changes(root_abs, &changes)
                        .map_err(|err| err.to_string()),
                    None => Err("root index is not loaded".to_string()),
                }
            };
            match result {
                Ok(applied) => {
                    if applied > 0 {
                        self.roots[i].dirty = true;
                    }
                    if self.roots[i].dirty {
                        let _ = self.publish_root(i, now);
                    } else {
                        self.publish_status();
                    }
                }
                Err(message) => self.set_error(i, message, now),
            }
        }

        fn set_error(&mut self, i: usize, message: String, now: u64) {
            tracing::warn!(root = %self.roots[i].root.path, %message, "root error");
            let retry_at = now.saturating_add(ERROR_RETRY_MS);
            let rt = &mut self.roots[i];
            rt.last_error = Some(message.clone());
            rt.phase = RootPhase::Error;
            rt.retry_at = Some(retry_at);
            rt.dirty = false;
            rt.publish_retry_at = None;
            self.publish_status();
            self.write_state(now);
        }

        fn retry_root(&mut self, i: usize, now: u64) {
            if !matches!(self.roots[i].phase, RootPhase::Error | RootPhase::Missing) {
                return;
            }
            if self.roots[i].watcher_failed {
                let _ = self.set_watcher_roots(now, true);
                if self.roots[i].watcher_failed {
                    // Fall back to periodic reconcile while the watcher is down.
                    self.reconcile_without_watcher(i, now);
                    self.publish_status();
                    return;
                }
            }
            self.roots[i].phase = RootPhase::Building;
            self.init_root(i, now);
        }

        fn reconcile_without_watcher(&mut self, i: usize, now: u64) {
            if self.roots[i].memory.is_none() {
                return;
            }
            let _guard = self.shared.busy();
            let result = {
                let RootRuntime {
                    memory, root_abs, ..
                } = &mut self.roots[i];
                match memory.as_mut() {
                    Some(memory) => memory
                        .apply_changes(root_abs, &[(PathBuf::new(), ChangeKind::RescanRoot)])
                        .map_err(|err| err.to_string()),
                    None => Ok(0),
                }
            };
            match result {
                Ok(applied) => {
                    if applied > 0 {
                        self.roots[i].dirty = true;
                    }
                    if self.roots[i].dirty {
                        let _ = self.publish_root(i, now);
                    }
                }
                Err(message) => self.set_error(i, message, now),
            }
        }

        fn flush_root(&mut self, i: usize, now: u64) -> std::result::Result<u64, ErrorPayload> {
            if !matches!(self.roots[i].phase, RootPhase::Watching) || self.roots[i].memory.is_none()
            {
                if matches!(self.roots[i].phase, RootPhase::Missing) {
                    return Ok(0);
                }
                let message = self.roots[i].last_error.clone().unwrap_or_else(|| {
                    format!(
                        "root {} is in {} state",
                        self.roots[i].root.path,
                        self.roots[i].phase.as_str()
                    )
                });
                return Err(ErrorPayload::internal(message));
            }
            let changes = self.roots[i].debouncer.take();
            let mut applied = 0u64;
            if !changes.is_empty() {
                let _guard = self.shared.busy();
                let result = {
                    let RootRuntime {
                        memory, root_abs, ..
                    } = &mut self.roots[i];
                    match memory.as_mut() {
                        Some(memory) => memory
                            .apply_changes(root_abs, &changes)
                            .map_err(|err| err.to_string()),
                        None => Err("root index is not loaded".to_string()),
                    }
                };
                match result {
                    Ok(count) => {
                        applied = count;
                        if count > 0 {
                            self.roots[i].dirty = true;
                        }
                    }
                    Err(message) => {
                        self.set_error(i, message.clone(), now);
                        return Err(ErrorPayload::internal(message));
                    }
                }
            }
            if self.roots[i].dirty {
                let _guard = self.shared.busy();
                self.publish_root(i, now)?;
            }
            self.publish_status();
            Ok(applied)
        }

        fn flush_cmd(
            &mut self,
            root: Option<String>,
            now: u64,
        ) -> std::result::Result<FlushResult, ErrorPayload> {
            self.shared.touch();
            let started = Instant::now();
            match root {
                Some(root_hex) => {
                    let Some(i) = self.roots.iter().position(|rt| rt.root.id == root_hex) else {
                        return Err(ErrorPayload::bad_request(format!(
                            "unknown root: {root_hex}"
                        )));
                    };
                    let applied = self.flush_root(i, now)?;
                    let rt = &self.roots[i];
                    Ok(FlushResult {
                        root_id: Some(rt.root.id.clone()),
                        generation: rt.generation,
                        applied,
                        duration_ms: elapsed_ms(started),
                    })
                }
                None => {
                    let mut applied = 0u64;
                    for i in 0..self.roots.len() {
                        applied += self.flush_root(i, now)?;
                    }
                    Ok(FlushResult {
                        root_id: None,
                        generation: None,
                        applied,
                        duration_ms: elapsed_ms(started),
                    })
                }
            }
        }

        fn set_watcher_roots(&mut self, now: u64, include_failed: bool) -> HashMap<RootId, String> {
            let desired: Vec<(RootId, PathBuf)> = self
                .roots
                .iter()
                .filter(|rt| {
                    rt.root_abs.is_dir()
                        && !matches!(rt.phase, RootPhase::Missing)
                        && (include_failed || !rt.watcher_failed)
                })
                .map(|rt| (rt.root_id, rt.root_abs.clone()))
                .collect();
            let (ack_tx, ack_rx) = bounded(1);
            let errors: HashMap<RootId, String> = if self
                .watcher_cmd_tx
                .send(WatcherCommand::SetRoots {
                    roots: desired.clone(),
                    ack: ack_tx,
                })
                .is_ok()
            {
                match ack_rx.recv_timeout(WATCHER_ACK_TIMEOUT) {
                    Ok(list) => list.into_iter().collect(),
                    Err(_) => HashMap::new(),
                }
            } else {
                HashMap::new()
            };
            let desired_ids: HashSet<RootId> = desired.iter().map(|(id, _)| *id).collect();
            let retry_at = now.saturating_add(WATCHER_FALLBACK_MS);
            for rt in &mut self.roots {
                if !desired_ids.contains(&rt.root_id) {
                    continue;
                }
                if let Some(message) = errors.get(&rt.root_id) {
                    rt.watcher_failed = true;
                    rt.last_error = Some(message.clone());
                    rt.phase = RootPhase::Error;
                    rt.retry_at = Some(retry_at);
                } else if include_failed {
                    rt.watcher_failed = false;
                }
            }
            errors
        }

        fn reload_registry(&mut self, now: u64) {
            let registry = match Registry::load(&self.paths) {
                Ok(registry) => registry,
                Err(err) => {
                    tracing::warn!(%err, "cannot load registry");
                    self.registry_mtime = registry_mtime(&self.paths);
                    return;
                }
            };
            let mut old: HashMap<RootId, RootRuntime> =
                self.roots.drain(..).map(|rt| (rt.root_id, rt)).collect();
            let mut new_roots: Vec<RootRuntime> = Vec::new();
            let mut new_indices: Vec<usize> = Vec::new();
            for root in registry.sorted_by_path() {
                let Some(root_id) = root.root_id() else {
                    continue;
                };
                if let Some(existing) = old.remove(&root_id)
                    && existing.root.path == root.path
                {
                    new_roots.push(existing);
                    continue;
                }
                new_roots.push(RootRuntime::new(root.clone(), root_id));
                new_indices.push(new_roots.len() - 1);
            }
            // Anything left in `old` was removed from the registry and is dropped.
            self.roots = new_roots;
            self.registry_mtime = registry_mtime(&self.paths);
            let _ = self.set_watcher_roots(now, false);
            let indices = new_indices
                .into_iter()
                .filter(|&i| !self.roots[i].watcher_failed)
                .collect::<Vec<_>>();
            for i in indices {
                self.init_root(i, now);
            }
            self.publish_status();
        }

        fn init_root(&mut self, i: usize, now: u64) {
            if self.roots[i].watcher_failed {
                return;
            }
            let _guard = self.shared.busy();
            {
                let rt = &mut self.roots[i];
                rt.phase = RootPhase::Building;
                rt.debouncer.clear();
                rt.dirty = false;
                rt.publish_retry_at = None;
                rt.last_error = None;
                rt.retry_at = None;
            }
            let root_abs = self.roots[i].root_abs.clone();
            let root_id = self.roots[i].root_id;
            if !root_abs.is_dir() {
                let rt = &mut self.roots[i];
                rt.phase = RootPhase::Missing;
                rt.memory = None;
                rt.generation = read_current(&self.paths.root_dir(&root_id));
                rt.retry_at = Some(now.saturating_add(MISSING_RETRY_MS));
                self.publish_status();
                return;
            }
            self.publish_status();
            let _ = self.set_watcher_roots(now, false);
            if self.roots[i].watcher_failed {
                self.publish_status();
                self.write_state(now);
                return;
            }

            let root_dir = self.paths.root_dir(&root_id);
            self.roots[i].policy = IndexPolicy::default();
            match Generation::open_current(&root_dir, root_id) {
                Ok(OpenOutcome::Valid(generation)) => {
                    let policy = generation.meta.policy.clone();
                    let memory = match MemoryIndex::from_generation(&generation, policy.clone()) {
                        Ok(memory) => memory,
                        Err(err) => {
                            tracing::warn!(%err, "cannot load in-memory index; rebuilding");
                            self.roots[i].policy = policy;
                            self.full_rebuild_locked(i, now);
                            return;
                        }
                    };
                    let cfg = policy.filter_config(self.threads);
                    let diff = match reconcile(
                        &generation,
                        &root_abs,
                        &Scope::all(),
                        &cfg,
                        self.threads,
                    ) {
                        Ok(diff) => diff,
                        Err(err) => {
                            tracing::warn!(%err, "startup reconcile failed; rebuilding");
                            self.roots[i].policy = policy;
                            self.full_rebuild_locked(i, now);
                            return;
                        }
                    };
                    let counts = diff.counts;
                    let changed = counts.changed + counts.added + counts.removed;
                    let threshold = FULL_REBUILD_MIN_THRESHOLD.max(generation.meta.doc_count / 4);
                    if changed > threshold {
                        self.roots[i].policy = policy;
                        self.full_rebuild_locked(i, now);
                        return;
                    }
                    {
                        let rt = &mut self.roots[i];
                        rt.policy = policy;
                        rt.memory = Some(memory);
                        rt.generation = Some(generation.generation);
                        rt.baseline_built_at_ns = generation.meta.built_at_unix_ns;
                        rt.watcher_failed = false;
                        rt.last_error = None;
                        rt.retry_at = None;
                    }
                    if changed > 0 {
                        match self.apply_reconcile_diff(i, &generation, &diff) {
                            Ok(()) => {
                                self.roots[i].dirty = true;
                                if let Err(err) = self.publish_root(i, now) {
                                    // Busy root lock: keep `dirty` and the
                                    // publish retry deadline, and transition out
                                    // of Building so `run_due_timers` retries
                                    // (other errors already moved to Error).
                                    if matches!(self.roots[i].phase, RootPhase::Building) {
                                        self.roots[i].phase = RootPhase::Watching;
                                    }
                                    tracing::warn!(
                                        root = %self.roots[i].root.path,
                                        error = %err.message,
                                        "startup publish deferred"
                                    );
                                }
                            }
                            Err(message) => self.set_error(i, message, now),
                        }
                    } else {
                        self.roots[i].phase = RootPhase::Watching;
                        self.write_state(now);
                    }
                }
                _ => self.full_rebuild_locked(i, now),
            }
            self.shared.touch();
            self.publish_status();
        }

        fn apply_reconcile_diff(
            &mut self,
            i: usize,
            generation: &Generation,
            diff: &ReconcileDiff,
        ) -> std::result::Result<(), String> {
            let threads = self.threads;
            let RootRuntime {
                memory,
                policy,
                root_abs,
                ..
            } = &mut self.roots[i];
            let memory = memory
                .as_mut()
                .ok_or_else(|| "root index is not loaded".to_string())?;
            let cfg = policy.filter_config(threads);
            let mut filter = PathFilter::new(root_abs, &cfg).map_err(|err| err.to_string())?;
            let files = &generation.files;
            for &id in &diff.removed {
                memory.remove_exact(files.try_doc_path(id).map_err(|err| err.to_string())?);
            }
            for &id in &diff.changed {
                let rel = files.try_doc_path(id).map_err(|err| err.to_string())?;
                memory.upsert_rel_bytes(root_abs, rel, &mut filter);
            }
            for entry in &diff.added {
                memory.upsert_rel_bytes(root_abs, &entry.rel_path, &mut filter);
            }
            for &id in &diff.removed_dirs {
                let rel = files.try_dir_path(id).map_err(|err| err.to_string())?;
                memory.remove_dir(rel);
            }
            for entry in &diff.added_dirs {
                memory.insert_dir(&entry.rel_path);
            }
            Ok(())
        }

        fn full_rebuild_locked(&mut self, i: usize, now: u64) {
            let _guard = self.shared.busy();
            let root_id = self.roots[i].root_id;
            let root_abs = self.roots[i].root_abs.clone();
            let policy = self.roots[i].policy.clone();
            let lock = match RootLock::acquire_for(
                &self.paths,
                root_id,
                &root_abs,
                REBUILD_LOCK_TIMEOUT,
            ) {
                Ok(lock) => lock,
                Err(err) => {
                    self.set_error(i, err.to_string(), now);
                    return;
                }
            };
            let result = build_enrolled_root(
                &self.paths,
                &root_abs,
                root_id,
                &policy,
                self.threads,
                "daemon",
                None,
            );
            drop(lock);
            if let Err(err) = result {
                self.set_error(i, err.to_string(), now);
                return;
            }
            let root_dir = self.paths.root_dir(&root_id);
            match Generation::open_current(&root_dir, root_id) {
                Ok(OpenOutcome::Valid(generation)) => {
                    match MemoryIndex::from_generation(&generation, generation.meta.policy.clone())
                    {
                        Ok(memory) => {
                            let rt = &mut self.roots[i];
                            rt.policy = generation.meta.policy.clone();
                            rt.memory = Some(memory);
                            rt.generation = Some(generation.generation);
                            rt.baseline_built_at_ns = generation.meta.built_at_unix_ns;
                            rt.last_flush_unix_ms = Some(now);
                            rt.last_error = None;
                            rt.retry_at = None;
                            rt.dirty = false;
                            rt.publish_retry_at = None;
                            rt.watcher_failed = false;
                            rt.phase = RootPhase::Watching;
                            tracing::info!(
                                root = %rt.root.path,
                                generation = generation.generation,
                                "rebuilt index generation"
                            );
                            self.write_state(now);
                        }
                        Err(err) => self.set_error(i, err.to_string(), now),
                    }
                }
                Ok(other) => self.set_error(
                    i,
                    format!("cannot open rebuilt generation ({})", other.state_str()),
                    now,
                ),
                Err(err) => self.set_error(i, err.to_string(), now),
            }
            self.shared.touch();
            self.publish_status();
        }

        fn publish_root(&mut self, i: usize, now: u64) -> std::result::Result<(), ErrorPayload> {
            if !self.roots[i].dirty {
                return Ok(());
            }
            let _guard = self.shared.busy();
            let root_id = self.roots[i].root_id;
            let root_abs = self.roots[i].root_abs.clone();
            let lock = match RootLock::acquire_for(
                &self.paths,
                root_id,
                &root_abs,
                PUBLISH_LOCK_TIMEOUT,
            ) {
                Ok(lock) => lock,
                Err(SeekError::IndexBusy { message, .. }) => {
                    let err = SeekError::IndexBusy {
                        root: root_abs,
                        message,
                    };
                    self.roots[i].publish_retry_at = Some(now.saturating_add(PUBLISH_RETRY_MS));
                    return Err(ErrorPayload::busy(err.to_string()));
                }
                Err(err) => {
                    let message = err.to_string();
                    self.set_error(i, message.clone(), now);
                    return Err(ErrorPayload::internal(message));
                }
            };

            let root_dir = self.paths.root_dir(&root_id);
            let disk_current = read_current(&root_dir);
            if disk_current != self.roots[i].generation {
                // Another writer published (or removed) the index: discard the
                // in-memory state and reload/reconcile from disk.
                drop(lock);
                self.init_root(i, now);
                return Ok(());
            }
            let generation = match next_generation(&root_dir) {
                Ok(generation) => generation,
                Err(err) => {
                    drop(lock);
                    let message = err.to_string();
                    self.set_error(i, message.clone(), now);
                    return Err(ErrorPayload::internal(message));
                }
            };
            let write_result = match self.roots[i].memory.as_ref() {
                Some(memory) => {
                    memory.write_generation(&self.paths, &root_abs, root_id, generation, "daemon")
                }
                None => Err(SeekError::Other("root index is not loaded".to_string())),
            };
            drop(lock);
            match write_result {
                Ok(published) => {
                    let rt = &mut self.roots[i];
                    rt.generation = Some(published.generation);
                    rt.baseline_built_at_ns = published.built_at_unix_ns;
                    rt.last_flush_unix_ms = Some(now);
                    rt.last_error = None;
                    rt.dirty = false;
                    rt.publish_retry_at = None;
                    if !rt.watcher_failed {
                        rt.phase = RootPhase::Watching;
                        rt.retry_at = None;
                    }
                    tracing::debug!(
                        root = %rt.root.path,
                        generation = published.generation,
                        doc_count = published.doc_count,
                        "published index generation"
                    );
                    self.write_state(now);
                    self.publish_status();
                    Ok(())
                }
                Err(err) => {
                    let message = err.to_string();
                    self.set_error(i, message.clone(), now);
                    Err(ErrorPayload::internal(message))
                }
            }
        }

        fn housekeeping(&mut self, now: u64) {
            let mtime = registry_mtime(&self.paths);
            if mtime != self.registry_mtime {
                self.registry_mtime = mtime;
                self.reload_registry(now);
            }
            let count = self.roots.len();
            for i in 0..count {
                if !matches!(self.roots[i].phase, RootPhase::Watching) {
                    continue;
                }
                let disk = read_current(&self.paths.root_dir(&self.roots[i].root_id));
                if disk != self.roots[i].generation {
                    tracing::info!(
                        root = %self.roots[i].root.path,
                        "on-disk generation changed; reloading"
                    );
                    self.roots[i].phase = RootPhase::Building;
                    self.init_root(i, now);
                }
            }
            self.publish_status();
        }

        fn shutdown(&mut self) {
            let now = now_unix_ms();
            let _guard = self.shared.busy();
            for i in 0..self.roots.len() {
                if !matches!(self.roots[i].phase, RootPhase::Watching)
                    || self.roots[i].memory.is_none()
                {
                    continue;
                }
                let changes = self.roots[i].debouncer.take();
                if !changes.is_empty() {
                    let result = {
                        let RootRuntime {
                            memory, root_abs, ..
                        } = &mut self.roots[i];
                        memory
                            .as_mut()
                            .map(|memory| memory.apply_changes(root_abs, &changes))
                    };
                    if let Some(Ok(applied)) = result
                        && applied > 0
                    {
                        self.roots[i].dirty = true;
                    }
                }
                if self.roots[i].dirty {
                    let _ = self.publish_root(i, now);
                }
            }
            self.write_state(now);
            let _ = self.watcher_cmd_tx.send(WatcherCommand::Stop);
        }
    }

    fn elapsed_ms(started: Instant) -> u64 {
        started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn registry_mtime(paths: &AppPaths) -> Option<SystemTime> {
        std::fs::metadata(paths.registry_path())
            .and_then(|metadata| metadata.modified())
            .ok()
    }

    fn acquire_daemon_lock(paths: &AppPaths) -> Result<std::fs::File> {
        create_private_dir_all(&paths.daemon_dir())?;
        let path = paths.daemon_lock_path();
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|source| SeekError::Io {
            path: path.clone(),
            source,
        })?;
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(metadata) = file.metadata() {
                let mode = metadata.permissions().mode();
                if mode & 0o077 != 0 {
                    let mut permissions = metadata.permissions();
                    permissions.set_mode(0o600);
                    let _ = file.set_permissions(permissions);
                }
            }
        }
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(SeekError::Other(
                "another daemon is already running".to_string(),
            )),
            Err(std::fs::TryLockError::Error(source)) => Err(SeekError::Io { path, source }),
        }
    }

    fn write_pid_file(paths: &AppPaths) -> Result<()> {
        let path = paths.daemon_pid_path();
        let mut file = crate::storage::create_private_file(&path)?;
        let pid = std::process::id();
        file.write_all(format!("{pid}\n").as_bytes())
            .map_err(|source| SeekError::Io { path, source })?;
        file.sync_all().ok();
        Ok(())
    }

    fn init_tracing() {
        let filter = tracing_subscriber::EnvFilter::try_from_env("SEEK_DAEMON_LOG")
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_env_filter(filter)
            .try_init();
    }

    fn process_request(
        request: Request,
        shared: &Arc<Shared>,
        cmd_tx: &Sender<IndexerCmd>,
        shutdown: &mut bool,
    ) -> Response {
        shared.touch();
        match request {
            Request::Ping => Response::ok(PingResult {
                pong: true,
                pid: shared.pid,
                version: shared.version.clone(),
            }),
            Request::Status => Response::ok(shared.status_payload()),
            Request::Shutdown => {
                *shutdown = true;
                Response::ok(ShutdownResult {
                    stopping: true,
                    pid: shared.pid,
                })
            }
            Request::Flush { root } => {
                let (ack_tx, ack_rx) = bounded(1);
                if cmd_tx
                    .send(IndexerCmd::Flush { root, ack: ack_tx })
                    .is_err()
                {
                    return Response::error(ErrorCode::Internal, "indexer is not running");
                }
                match ack_rx.recv_timeout(INDEXER_ACK_TIMEOUT) {
                    Ok(Ok(result)) => Response::ok(result),
                    Ok(Err(payload)) => Response::from_error(payload),
                    Err(_) => Response::error(ErrorCode::Internal, "indexer did not respond"),
                }
            }
            Request::Reload => {
                let (ack_tx, ack_rx) = bounded(1);
                if cmd_tx.send(IndexerCmd::Reload { ack: ack_tx }).is_err() {
                    return Response::error(ErrorCode::Internal, "indexer is not running");
                }
                match ack_rx.recv_timeout(INDEXER_ACK_TIMEOUT) {
                    Ok(Ok(result)) => Response::ok(result),
                    Ok(Err(payload)) => Response::from_error(payload),
                    Err(_) => Response::error(ErrorCode::Internal, "indexer did not respond"),
                }
            }
        }
    }

    /// Handle one accepted connection; returns true when it requested shutdown.
    fn handle_connection(
        stream: UnixStream,
        shared: &Arc<Shared>,
        cmd_tx: &Sender<IndexerCmd>,
    ) -> bool {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(SERVER_READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SERVER_READ_TIMEOUT));
        let mut buf = Vec::new();
        let mut limited = BufReader::new((&stream).take(MAX_LINE_BYTES as u64 + 2));
        if limited.read_until(b'\n', &mut buf).is_err() {
            return false;
        }
        if buf.is_empty() {
            return false;
        }
        let line_end = buf.iter().position(|&b| b == b'\n').unwrap_or(buf.len());
        let line = &buf[..line_end];
        let mut shutdown = false;
        let response = if line.len() > MAX_LINE_BYTES {
            Response::error(
                ErrorCode::BadRequest,
                format!("request line exceeds {MAX_LINE_BYTES} bytes"),
            )
        } else {
            match parse_request_line(line) {
                Ok(request) => process_request(request, shared, cmd_tx, &mut shutdown),
                Err(message) => Response::error(ErrorCode::BadRequest, message),
            }
        };
        let out = response.to_line();
        let _ = (&stream).write_all(out.as_bytes());
        let _ = (&stream).flush();
        shutdown
    }

    fn control_loop(
        listener: UnixListener,
        socket_path: PathBuf,
        shared: Arc<Shared>,
        cmd_tx: Sender<IndexerCmd>,
    ) -> Result<i32> {
        listener
            .set_nonblocking(true)
            .map_err(|source| SeekError::Io {
                path: socket_path.clone(),
                source,
            })?;
        shared.touch();
        let mut shutdown = false;
        while !shutdown {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        shared.touch();
                        if handle_connection(stream, &shared, &cmd_tx) {
                            shutdown = true;
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        tracing::warn!(%err, "accept failed");
                        break;
                    }
                }
            }
            if shutdown {
                break;
            }
            if shared.idle_timeout_secs > 0 && !shared.is_busy() {
                let idle_ms = shared.idle_timeout_secs.saturating_mul(1000);
                if now_unix_ms().saturating_sub(shared.last_activity()) >= idle_ms {
                    tracing::info!("idle timeout reached; shutting down");
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(CONTROL_POLL_MS));
        }
        // Graceful stop: let the indexer flush pending work, then clean up.
        let _ = cmd_tx.send(IndexerCmd::Stop);
        Ok(0)
    }

    /// Run the daemon in the foreground until `shutdown`, idle timeout or error.
    pub fn run_foreground(paths: &AppPaths) -> Result<i32> {
        init_tracing();
        paths.ensure_layout()?;
        let _lock = acquire_daemon_lock(paths)?;
        write_pid_file(paths)?;
        let socket_path = paths.daemon_socket_path();
        let listener = match super::super::transport_unix::bind_listener(&socket_path) {
            Ok(listener) => listener,
            Err(err) => {
                let _ = std::fs::remove_file(paths.daemon_pid_path());
                return Err(err);
            }
        };
        let pid = std::process::id();
        let started = now_unix_ms();
        let idle_timeout = resolve_idle_timeout_secs();
        tracing::info!(
            pid,
            socket = %socket_path.display(),
            idle_timeout_secs = idle_timeout,
            "daemon starting"
        );
        // Initial heartbeat so `daemon::snapshot` and permission checks see a
        // fresh state.json as soon as the socket accepts requests.
        let initial_state = StateFile {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            updated_at_unix_ms: started,
            roots: Vec::new(),
        };
        let initial_write = serde_json::to_vec(&initial_state)
            .map_err(|err| SeekError::Other(format!("cannot serialize state.json: {err}")))
            .and_then(|mut bytes| {
                bytes.push(b'\n');
                write_atomic(&paths.daemon_state_path(), &bytes)
            });
        if let Err(err) = initial_write {
            let _ = std::fs::remove_file(&socket_path);
            let _ = std::fs::remove_file(paths.daemon_pid_path());
            return Err(err);
        }
        let shared = Arc::new(Shared::new(pid, socket_path.clone(), started, idle_timeout));
        let (watch_tx, watch_rx) = bounded(WATCH_CHANNEL_CAPACITY);
        let mut watcher: WatcherHandle = spawn_watcher(watch_tx);
        let watcher_cmd_tx = watcher.sender();
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let indexer = Indexer::new(
            paths.clone(),
            shared.clone(),
            watch_rx,
            cmd_rx,
            watcher_cmd_tx,
        );
        let indexer_handle = std::thread::Builder::new()
            .name("seek-indexer".to_string())
            .spawn(move || indexer.run())
            .map_err(|err| SeekError::Other(format!("cannot spawn indexer thread: {err}")))?;

        let result = control_loop(listener, socket_path.clone(), shared, cmd_tx);
        let _ = indexer_handle.join();
        watcher.stop();

        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_file(paths.daemon_pid_path());
        let _ = std::fs::remove_file(paths.daemon_state_path());
        tracing::info!("daemon stopped");
        result
    }
}

#[cfg(unix)]
pub use imp::{
    DEFAULT_IDLE_TIMEOUT_SECS, FULL_REBUILD_MIN_THRESHOLD, IDLE_TIMEOUT_ENV,
    resolve_idle_timeout_secs, run_foreground,
};

#[cfg(not(unix))]
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1800;
#[cfg(not(unix))]
pub const IDLE_TIMEOUT_ENV: &str = "SEEK_DAEMON_IDLE_SECS";
#[cfg(not(unix))]
pub const FULL_REBUILD_MIN_THRESHOLD: u64 = 2000;

#[cfg(not(unix))]
pub fn resolve_idle_timeout_secs() -> u64 {
    DEFAULT_IDLE_TIMEOUT_SECS
}

/// Non-Unix stub: the daemon is not supported on this platform.
#[cfg(not(unix))]
pub fn run_foreground(_paths: &crate::config::AppPaths) -> crate::error::Result<i32> {
    Err(crate::error::SeekError::DaemonUnsupported)
}
