//! Background workers for the TUI: search execution and file previews.
//!
//! The search worker owns a long-lived dispatcher thread plus a cancel flag
//! per running [`Engine::search`]. A new `Start` sets the previous cancel flag
//! (observed by the channel sink, which returns `ControlFlow::Break`) and
//! spawns the next search; batches are flushed every [`BATCH_EVENT_LIMIT`]
//! events or [`BATCH_FLUSH_INTERVAL`] milliseconds, followed by `Done`/`Failed`.
//!
//! The preview worker loads one file/directory per request in a separate
//! thread, guarded by a monotonically increasing request sequence so stale
//! previews are discarded.

use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};

use crate::config::AppPaths;
use crate::output::{escape_display, format_context_line, format_snippet};
use crate::scanner::BINARY_PROBE_LEN;
use crate::search::{Engine, EventSink, SearchEvent, SearchOptions};

use super::app::{PreviewResult, PreviewState, Update, expand_tabs_with_ranges};

/// Maximum number of result rows the TUI requests from the engine.
pub const TUI_RESULT_CAP: usize = super::app::TUI_RESULT_CAP;
/// Maximum bytes read for a file preview.
pub const PREVIEW_MAX_BYTES: usize = 262_144;
/// Maximum lines kept for a file preview.
pub const PREVIEW_MAX_LINES: usize = 10_000;
/// Maximum directory entries listed in a preview.
pub const PREVIEW_MAX_ENTRIES: usize = 200;
/// Tab width used when rendering preview lines.
pub const PREVIEW_TAB_WIDTH: usize = 4;
/// Flush a batch after this many events.
pub const BATCH_EVENT_LIMIT: usize = 250;
/// Flush a partial batch after this much time.
pub const BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

// ── Search worker ───────────────────────────────────────────────────────────

enum SearchCommand {
    Start { seq: u64, opts: SearchOptions },
    Cancel,
}

/// Handle to the long-lived search dispatcher thread.
pub struct SearchWorker {
    cmd_tx: Sender<SearchCommand>,
    update_rx: Receiver<Update>,
}

impl SearchWorker {
    /// Start the dispatcher thread bound to `paths`.
    pub fn spawn(paths: AppPaths) -> Self {
        let (cmd_tx, cmd_rx) = unbounded::<SearchCommand>();
        let (update_tx, update_rx) = unbounded::<Update>();
        let _ = thread::Builder::new()
            .name("seek-tui-search".to_string())
            .spawn(move || search_dispatcher(paths, cmd_rx, update_tx));
        Self { cmd_tx, update_rx }
    }

    /// Request a new search; cancels any search still running.
    pub fn start(&self, seq: u64, opts: SearchOptions) {
        let _ = self.cmd_tx.send(SearchCommand::Start { seq, opts });
    }

    /// Ask the running search (if any) to stop.
    pub fn cancel(&self) {
        let _ = self.cmd_tx.send(SearchCommand::Cancel);
    }

    /// Non-blocking read of the next worker update.
    pub fn try_recv(&self) -> Option<Update> {
        self.update_rx.try_recv().ok()
    }

    /// Receive the next update, waiting up to `timeout` (used by tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Update> {
        self.update_rx.recv_timeout(timeout).ok()
    }
}

fn search_dispatcher(paths: AppPaths, cmd_rx: Receiver<SearchCommand>, update_tx: Sender<Update>) {
    let mut current_cancel: Option<Arc<AtomicBool>> = None;
    while let Ok(command) = cmd_rx.recv() {
        match command {
            SearchCommand::Start { seq, opts } => {
                if let Some(flag) = current_cancel.take() {
                    flag.store(true, Ordering::Release);
                }
                let cancel = Arc::new(AtomicBool::new(false));
                current_cancel = Some(cancel.clone());
                let update_tx = update_tx.clone();
                let paths = paths.clone();
                let _ = thread::Builder::new()
                    .name("seek-tui-run".to_string())
                    .spawn(move || run_search(&paths, seq, opts, cancel, update_tx));
            }
            SearchCommand::Cancel => {
                if let Some(flag) = current_cancel.take() {
                    flag.store(true, Ordering::Release);
                }
            }
        }
    }
    if let Some(flag) = current_cancel {
        flag.store(true, Ordering::Release);
    }
}

fn run_search(
    paths: &AppPaths,
    seq: u64,
    opts: SearchOptions,
    cancel: Arc<AtomicBool>,
    update_tx: Sender<Update>,
) {
    let engine = Engine::new(paths, opts.effective_threads());
    let mut sink = ChannelSink {
        seq,
        cancel,
        tx: &update_tx,
        batch: Vec::with_capacity(BATCH_EVENT_LIMIT),
        last_flush: Instant::now(),
    };
    let result = engine.search(&opts, &mut sink);
    let leftover = std::mem::take(&mut sink.batch);
    if !leftover.is_empty() {
        let _ = update_tx.send(Update::Batch {
            seq,
            events: leftover,
        });
    }
    match result {
        Ok(summary) => {
            let _ = update_tx.send(Update::Done { seq, summary });
        }
        Err(err) => {
            let _ = update_tx.send(Update::Failed {
                seq,
                message: err.to_string(),
            });
        }
    }
}

struct ChannelSink<'a> {
    seq: u64,
    cancel: Arc<AtomicBool>,
    tx: &'a Sender<Update>,
    batch: Vec<SearchEvent>,
    last_flush: Instant,
}

impl ChannelSink<'_> {
    fn flush(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.batch);
        let _ = self.tx.send(Update::Batch {
            seq: self.seq,
            events,
        });
        self.last_flush = Instant::now();
    }
}

impl EventSink for ChannelSink<'_> {
    fn on_event(&mut self, ev: SearchEvent) -> ControlFlow<()> {
        if self.cancel.load(Ordering::Acquire) {
            return ControlFlow::Break(());
        }
        self.batch.push(ev);
        if self.batch.len() >= BATCH_EVENT_LIMIT
            || self.last_flush.elapsed() >= BATCH_FLUSH_INTERVAL
        {
            self.flush();
        }
        if self.cancel.load(Ordering::Acquire) {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

// ── Preview worker ──────────────────────────────────────────────────────────

/// Request forwarded to the preview thread.
#[derive(Debug)]
pub struct PreviewRequest {
    pub seq: u64,
    pub path: PathBuf,
    pub line: Option<u64>,
    pub ranges: Vec<(u32, u32)>,
}

/// Handle to the long-lived preview loader thread.
pub struct PreviewWorker {
    req_tx: Sender<PreviewRequest>,
    result_rx: Receiver<PreviewResult>,
}

impl PreviewWorker {
    /// Start the preview thread.
    pub fn spawn() -> Self {
        let (req_tx, req_rx) = unbounded::<PreviewRequest>();
        let (result_tx, result_rx) = unbounded::<PreviewResult>();
        let _ = thread::Builder::new()
            .name("seek-tui-preview".to_string())
            .spawn(move || preview_loop(req_rx, result_tx));
        Self { req_tx, result_rx }
    }

    /// Queue a preview load; only the newest queued request is processed.
    pub fn load(&self, seq: u64, path: PathBuf, line: Option<u64>, ranges: Vec<(u32, u32)>) {
        let _ = self.req_tx.send(PreviewRequest {
            seq,
            path,
            line,
            ranges,
        });
    }

    /// Non-blocking read of the next preview result.
    pub fn try_recv(&self) -> Option<PreviewResult> {
        self.result_rx.try_recv().ok()
    }

    /// Receive the next preview result, waiting up to `timeout` (used by tests).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<PreviewResult> {
        self.result_rx.recv_timeout(timeout).ok()
    }
}

fn preview_loop(req_rx: Receiver<PreviewRequest>, result_tx: Sender<PreviewResult>) {
    while let Ok(mut request) = req_rx.recv() {
        loop {
            // Coalesce queued requests: only the latest one matters.
            while let Ok(newer) = req_rx.try_recv() {
                request = newer;
            }
            let state = load_preview(&request.path, request.line, &request.ranges);
            match req_rx.try_recv() {
                Ok(newer) => {
                    // A newer request arrived while loading; discard this result.
                    request = newer;
                }
                Err(_) => {
                    let _ = result_tx.send(PreviewResult {
                        seq: request.seq,
                        state,
                    });
                    break;
                }
            }
        }
    }
}

fn display_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), Some(PREVIEW_TAB_WIDTH))
}

/// Load a preview for `path` (file contents, directory listing, binary notice).
pub fn load_preview(path: &Path, line: Option<u64>, ranges: &[(u32, u32)]) -> PreviewState {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) => {
            return PreviewState::Error(format!("cannot open {}: {err}", display_path(path)));
        }
    };
    if metadata.is_dir() {
        return load_directory(path);
    }
    if !metadata.is_file() {
        return PreviewState::Error(format!("not a regular file: {}", display_path(path)));
    }
    let size = metadata.len();
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            return PreviewState::Error(format!("cannot open {}: {err}", display_path(path)));
        }
    };
    let mut bytes = Vec::with_capacity(size.min(PREVIEW_MAX_BYTES as u64) as usize);
    if let Err(err) = file.take(PREVIEW_MAX_BYTES as u64).read_to_end(&mut bytes) {
        return PreviewState::Error(format!("cannot read {}: {err}", display_path(path)));
    }
    let probe_len = bytes.len().min(BINARY_PROBE_LEN);
    if bytes[..probe_len].contains(&0) {
        return PreviewState::Binary {
            path: path.to_path_buf(),
            size,
        };
    }

    let mut truncated = (size as usize) > bytes.len();
    let mut lines: Vec<String> = Vec::new();
    let mut highlight_ranges: Vec<(u32, u32)> = Vec::new();
    let mut current_line = 0u64;
    let mut offset = 0usize;
    while offset < bytes.len() {
        if lines.len() >= PREVIEW_MAX_LINES {
            truncated = true;
            break;
        }
        let end = memchr::memchr(b'\n', &bytes[offset..]).map_or(bytes.len(), |i| offset + i);
        let mut raw = &bytes[offset..end];
        if raw.last() == Some(&b'\r') {
            raw = &raw[..raw.len() - 1];
        }
        current_line += 1;
        let is_match_line = line == Some(current_line);
        if is_match_line && !ranges.is_empty() {
            let (expanded, expanded_ranges) =
                expand_tabs_with_ranges(raw, ranges, PREVIEW_TAB_WIDTH);
            let view = format_snippet(&expanded, &expanded_ranges);
            lines.push(view.text);
            highlight_ranges = view.ranges;
        } else {
            let (expanded, _) = expand_tabs_with_ranges(raw, &[], PREVIEW_TAB_WIDTH);
            lines.push(format_context_line(&expanded));
        }
        offset = if end < bytes.len() {
            end + 1
        } else {
            bytes.len()
        };
    }

    PreviewState::File {
        path: path.to_path_buf(),
        lines,
        highlight_line: line,
        ranges: highlight_ranges,
        truncated,
    }
}

fn load_directory(path: &Path) -> PreviewState {
    let read_dir = match fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        Err(err) => {
            return PreviewState::Error(format!(
                "cannot read directory {}: {err}",
                display_path(path)
            ));
        }
    };
    let mut entries: Vec<String> = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let mut text = escape_display(name.as_encoded_bytes(), Some(PREVIEW_TAB_WIDTH));
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            text.push('/');
        }
        entries.push(text);
    }
    entries.sort();
    if entries.len() > PREVIEW_MAX_ENTRIES {
        entries.truncate(PREVIEW_MAX_ENTRIES);
    }
    PreviewState::Dir {
        path: path.to_path_buf(),
        entries,
    }
}
