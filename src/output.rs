//! Output formatting: text and NDJSON writers over the search event stream.
//!
//! Text mode (architecture §2.3):
//! - content match: `{path}:{line}:{col}:{snippet}` (1-based byte column)
//! - context line: `{path}-{line}-{snippet}`, groups separated by `--`
//! - file / fuzzy hit: `{path}`; directory: `{path}/`
//! - summary (stdout, only when there is at least one result, preceded by a
//!   blank line): `{N} {noun} | {strategy} | elapsed: {ms:.1} ms`
//!
//! JSON mode (architecture §2.4): one compact NDJSON object per record with a
//! fixed field order, no ANSI, and a summary line that is always written.
//!
//! Warnings always go to stderr as `seek: warning: ...` (capped at 10 lines
//! plus `seek: warning: … and N more`). Broken pipes stop output silently.

use std::env;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::config::{SNIPPET_MAX_BYTES, SNIPPET_PRE_WINDOW, human_bytes};
use crate::error::{Result, SeekError};
use crate::search::{
    ColorMode, ContextEvent, DirEvent, EventSink, FileEvent, Freshness, FuzzyEvent, MatchEvent,
    ReconcileCounts, RunSummary, SearchEvent, SearchOptions, Stats, Target, WarningEvent,
};
use crate::storage::RootId;

/// Maximum number of warning lines printed before the overflow summary line.
const MAX_WARNINGS: u64 = 10;
/// Capacity of the output buffer used between explicit flushes.
const BUFFER_CAPACITY: usize = 32 * 1024;

const STYLE_RESET: &str = "\x1b[0m";
/// Bold cyan for paths.
const STYLE_PATH: &str = "\x1b[1;36m";
/// Green for line and column numbers.
const STYLE_POS: &str = "\x1b[32m";
/// Bold red for matched ranges.
const STYLE_MATCH: &str = "\x1b[1;31m";
/// Dim for context lines, group separators and the summary.
const STYLE_DIM: &str = "\x1b[2m";

// ── Escaping and snippet formatting ─────────────────────────────────────────

/// Escape bytes for terminal/JSON display (architecture §10).
///
/// Decodes UTF-8 lossily (invalid bytes become U+FFFD). Tabs are kept as tabs
/// or expanded to `expand_tabs` spaces. Every control character becomes
/// `\xNN` (≤ U+007F) or `\u{NNNN}`; bidi/zero-width spoofing characters
/// (U+202A..=U+202E, U+2066..=U+2069, U+200E, U+200F) become `\u{NNNN}`.
pub fn escape_display(bytes: &[u8], expand_tabs: Option<usize>) -> String {
    let decoded = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        push_escaped_char(ch, expand_tabs, &mut out);
    }
    out
}

fn push_escaped_char(ch: char, expand_tabs: Option<usize>, out: &mut String) {
    if ch == '\t' {
        match expand_tabs {
            Some(width) => {
                for _ in 0..width {
                    out.push(' ');
                }
            }
            None => out.push('\t'),
        }
        return;
    }
    if ch.is_control()
        || matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
        )
    {
        let code = ch as u32;
        if code <= 0x7F {
            out.push_str(&format!("\\x{code:02X}"));
        } else {
            out.push_str(&format!("\\u{{{code:04X}}}"));
        }
        return;
    }
    out.push(ch);
}

/// Escape dynamic CLI text (paths, names, errors) for human-readable output.
pub fn escape_text(text: &str) -> String {
    escape_display(text.as_bytes(), None)
}

/// Escape `text` and remap Unicode-scalar `positions` (indices into `text`)
/// into Unicode-scalar indices into the escaped string.
///
/// Escaping can expand one character into several (`\x1B`), so positions from
/// a matcher over the raw text must be shifted to stay meaningful for the
/// emitted path. A position that points at an escaped character maps to the
/// first character of its escape sequence.
pub fn escape_display_remap_positions(text: &str, positions: &[u32]) -> (String, Vec<u32>) {
    let mut out = String::with_capacity(text.len());
    let char_count = text.chars().count();
    let mut mapping: Vec<u32> = Vec::with_capacity(char_count + 1);
    let mut out_chars: u32 = 0;
    for ch in text.chars() {
        mapping.push(out_chars);
        let before = out.len();
        push_escaped_char(ch, None, &mut out);
        out_chars += out[before..].chars().count() as u32;
    }
    mapping.push(out_chars);
    let remapped = positions
        .iter()
        .map(|&position| mapping.get(position as usize).copied().unwrap_or(out_chars))
        .collect();
    (out, remapped)
}

/// Rendered snippet: text after trimming/windowing/escaping plus byte ranges
/// into `text` for matched ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetView {
    pub text: String,
    pub ranges: Vec<(u32, u32)>,
}

/// Format a matching line for display (shared by text output, JSON and TUI).
///
/// 1. ASCII whitespace is trimmed from both ends; byte ranges are adjusted.
/// 2. Lines longer than [`SNIPPET_MAX_BYTES`] are windowed to 120 bytes before
///    the first match and up to 400 bytes total, snapped to UTF-8 character
///    boundaries, with `…` prefixed/suffixed when content was cut.
/// 3. The window is decoded lossily and escaped via [`escape_display`]; ranges
///    are remapped to byte offsets in the escaped text.
pub fn format_snippet(line: &[u8], ranges: &[(u32, u32)]) -> SnippetView {
    let mut trim_start = 0usize;
    let mut trim_end = line.len();
    while trim_start < trim_end && line[trim_start].is_ascii_whitespace() {
        trim_start += 1;
    }
    while trim_end > trim_start && line[trim_end - 1].is_ascii_whitespace() {
        trim_end -= 1;
    }
    let trimmed = &line[trim_start..trim_end];

    let mut adjusted: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in ranges {
        let start = (start as usize).clamp(trim_start, trim_end) - trim_start;
        let end = (end as usize).clamp(trim_start, trim_end) - trim_start;
        if end > start {
            adjusted.push((start, end));
        }
    }

    let trimmed_len = trimmed.len();
    let (window_start, window_end) = if trimmed_len > SNIPPET_MAX_BYTES {
        let first = adjusted.first().map_or(0, |range| range.0);
        let mut start = first.saturating_sub(SNIPPET_PRE_WINDOW);
        while start < trimmed_len && trimmed[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let mut end = (start + SNIPPET_MAX_BYTES).min(trimmed_len);
        while end > start && end < trimmed_len && trimmed[end] & 0xC0 == 0x80 {
            end -= 1;
        }
        (start, end)
    } else {
        (0, trimmed_len)
    };

    let mut window_ranges: Vec<(usize, usize)> = Vec::new();
    for (start, end) in &adjusted {
        let start = (*start).max(window_start);
        let end = (*end).min(window_end);
        if end > start {
            window_ranges.push((start - window_start, end - window_start));
        }
    }

    let prefix = if window_start > 0 { "…" } else { "" };
    let suffix = if window_end < trimmed_len { "…" } else { "" };
    let (body, body_ranges) = render_ranges(&trimmed[window_start..window_end], &window_ranges);
    let shift = prefix.len() as u32;
    let mut text = String::with_capacity(prefix.len() + body.len() + suffix.len());
    text.push_str(prefix);
    text.push_str(&body);
    text.push_str(suffix);
    let ranges = body_ranges
        .into_iter()
        .map(|(start, end)| (start + shift, end + shift))
        .collect();
    SnippetView { text, ranges }
}

/// Format a context line: trim, truncate long lines at 400 bytes, escape.
pub fn format_context_line(line: &[u8]) -> String {
    let mut trim_start = 0usize;
    let mut trim_end = line.len();
    while trim_start < trim_end && line[trim_start].is_ascii_whitespace() {
        trim_start += 1;
    }
    while trim_end > trim_start && line[trim_end - 1].is_ascii_whitespace() {
        trim_end -= 1;
    }
    let trimmed = &line[trim_start..trim_end];
    if trimmed.len() <= SNIPPET_MAX_BYTES {
        return escape_display(trimmed, None);
    }
    let mut cut = SNIPPET_MAX_BYTES;
    while cut > 0 && trimmed[cut] & 0xC0 == 0x80 {
        cut -= 1;
    }
    let mut text = escape_display(&trimmed[..cut], None);
    text.push('…');
    text
}

/// Escape raw pieces and map raw byte ranges to byte offsets in the output.
fn render_ranges(raw: &[u8], ranges: &[(usize, usize)]) -> (String, Vec<(u32, u32)>) {
    let mut out = String::new();
    let mut out_ranges: Vec<(u32, u32)> = Vec::new();
    let mut cursor = 0usize;
    for &(start, end) in ranges {
        let start = start.max(cursor).min(raw.len());
        let end = end.max(start).min(raw.len());
        if end <= start {
            continue;
        }
        out.push_str(&escape_display(&raw[cursor..start], None));
        let out_start = out.len();
        out.push_str(&escape_display(&raw[start..end], None));
        let out_end = out.len();
        if out_end > out_start {
            out_ranges.push((out_start as u32, out_end as u32));
        }
        cursor = end;
    }
    out.push_str(&escape_display(&raw[cursor..], None));
    (out, out_ranges)
}

// ── JSON record shapes (field order is part of the contract) ────────────────

#[derive(Serialize)]
struct JsonMatch {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    line: u64,
    col: u64,
    text: String,
    ranges: Vec<(u32, u32)>,
    abs_path: String,
    root_id: Option<String>,
    root: String,
    source: &'static str,
}

#[derive(Serialize)]
struct JsonContext {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    line: u64,
    text: String,
    abs_path: String,
    root_id: Option<String>,
    root: String,
}

#[derive(Serialize)]
struct JsonFile {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    abs_path: String,
    root_id: Option<String>,
    root: String,
    name: String,
    ext: Option<String>,
    size: u64,
    mtime_ms: i64,
}

#[derive(Serialize)]
struct JsonDir {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    abs_path: String,
    root_id: Option<String>,
    root: String,
    name: String,
}

#[derive(Serialize)]
struct JsonFuzzy {
    #[serde(rename = "type")]
    kind: &'static str,
    path: String,
    abs_path: String,
    root_id: Option<String>,
    root: String,
    score: u32,
    positions: Vec<u32>,
    is_dir: bool,
}

#[derive(Serialize)]
struct JsonQuery {
    text: String,
    target: &'static str,
    regex: bool,
    ignore_case: bool,
    mode: &'static str,
    global: bool,
}

#[derive(Serialize)]
struct JsonReconcile {
    changed: u64,
    added: u64,
    removed: u64,
    unchanged: u64,
}

impl From<ReconcileCounts> for JsonReconcile {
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
struct JsonRoot {
    root_id: Option<String>,
    path: String,
    strategy: &'static str,
    generation: Option<u64>,
    generation_age_ms: Option<u64>,
    reconcile: Option<JsonReconcile>,
}

#[derive(Serialize)]
struct JsonSnapshot {
    generation: u64,
    built_at_unix_ms: u64,
    age_ms: u64,
}

#[derive(Serialize)]
struct JsonDaemon {
    running: bool,
    pending_changes: u64,
    generation: Option<u64>,
}

#[derive(Serialize)]
struct JsonSkipCounts {
    ext: u64,
    too_large: u64,
    binary: u64,
    unreadable: u64,
}

#[derive(Serialize)]
struct JsonPruneCounts {
    sensitive: u64,
    default_dir: u64,
    symlink: u64,
}

#[derive(Serialize)]
struct JsonStats {
    files_visited: u64,
    dirs_visited: u64,
    files_searched: u64,
    bytes_searched: u64,
    skipped: JsonSkipCounts,
    pruned: JsonPruneCounts,
    sorted_candidates: u64,
    verified: u64,
    reconcile: Option<JsonReconcile>,
    matches: u64,
    elapsed_ms: f64,
    elapsed_walk_ms: f64,
    elapsed_scan_ms: f64,
    elapsed_verify_ms: f64,
    elapsed_index_ms: f64,
    threads: usize,
    limit_reached: bool,
    warnings: u64,
}

impl JsonStats {
    fn from_stats(stats: &Stats) -> Self {
        Self {
            files_visited: stats.files_visited,
            dirs_visited: stats.dirs_visited,
            files_searched: stats.files_searched,
            bytes_searched: stats.bytes_searched,
            skipped: JsonSkipCounts {
                ext: stats.skipped.ext,
                too_large: stats.skipped.too_large,
                binary: stats.skipped.binary,
                unreadable: stats.skipped.unreadable,
            },
            pruned: JsonPruneCounts {
                sensitive: stats.pruned.sensitive,
                default_dir: stats.pruned.default_dir,
                symlink: stats.pruned.symlink,
            },
            sorted_candidates: stats.sorted_candidates,
            verified: stats.verified,
            reconcile: stats.reconcile.map(JsonReconcile::from),
            matches: stats.matches,
            elapsed_ms: ms_rounded(stats.elapsed),
            elapsed_walk_ms: ms_rounded(stats.elapsed_walk),
            elapsed_scan_ms: ms_rounded(stats.elapsed_scan),
            elapsed_verify_ms: ms_rounded(stats.elapsed_verify),
            elapsed_index_ms: ms_rounded(stats.elapsed_index),
            threads: stats.threads,
            limit_reached: stats.limit_reached,
            warnings: stats.warnings,
        }
    }
}

#[derive(Serialize)]
struct JsonSummary {
    #[serde(rename = "type")]
    kind: &'static str,
    results: u64,
    mode: &'static str,
    freshness: &'static str,
    limit_reached: bool,
    elapsed_ms: f64,
    query: JsonQuery,
    roots: Vec<JsonRoot>,
    snapshot: Option<JsonSnapshot>,
    daemon: Option<JsonDaemon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<JsonStats>,
}

fn escape_str(text: &str) -> String {
    escape_display(text.as_bytes(), None)
}

/// Escape a path for display in JSON or human-readable output.
pub fn escape_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), None)
}

fn root_id_hex(id: Option<RootId>) -> Option<String> {
    id.map(RootId::to_hex)
}

fn ms_rounded(duration: Duration) -> f64 {
    let ms = duration.as_secs_f64() * 1000.0;
    (ms * 100.0).round() / 100.0
}

fn summary_text(opts: &SearchOptions, summary: &RunSummary) -> String {
    let noun = match opts.target {
        Target::Content => {
            if summary.results == 1 {
                "match"
            } else {
                "matches"
            }
        }
        Target::FileName => "files",
        Target::DirName => "dirs",
        Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => "paths",
    };
    let mut line = format!(
        "{} {} | {} | elapsed: {:.1} ms",
        summary.results,
        noun,
        summary.mode.as_str(),
        summary.elapsed.as_secs_f64() * 1000.0
    );
    if let Freshness::Snapshot(Some(info)) = &summary.freshness {
        line.push_str(&format!(
            " | snapshot: generation {}, age {}s",
            info.generation,
            info.age.as_secs()
        ));
    }
    line
}

fn summary_json(opts: &SearchOptions, summary: &RunSummary) -> String {
    let query = JsonQuery {
        text: escape_str(&opts.query),
        target: opts.target.as_str(),
        regex: opts.regex,
        ignore_case: opts.ignore_case,
        mode: opts.mode.as_str(),
        global: opts.global,
    };
    let roots = summary
        .roots
        .iter()
        .map(|root| JsonRoot {
            root_id: root_id_hex(root.root_id),
            path: escape_path(&root.path),
            strategy: root.strategy.as_str(),
            generation: root.generation,
            generation_age_ms: root.generation_age_ms,
            reconcile: root.reconcile.map(JsonReconcile::from),
        })
        .collect();
    let snapshot = match &summary.freshness {
        Freshness::Live | Freshness::Snapshot(None) => None,
        Freshness::Snapshot(Some(info)) => Some(JsonSnapshot {
            generation: info.generation,
            built_at_unix_ms: info.built_at_unix_ms,
            age_ms: u64::try_from(info.age.as_millis()).unwrap_or(u64::MAX),
        }),
    };
    let daemon = summary.daemon.as_ref().map(|daemon| JsonDaemon {
        running: daemon.running,
        pending_changes: daemon.pending_changes,
        generation: daemon.generation,
    });
    let stats = opts.stats.then(|| JsonStats::from_stats(&summary.stats));
    let record = JsonSummary {
        kind: "summary",
        results: summary.results,
        mode: summary.mode.as_str(),
        freshness: summary.freshness.as_str(),
        limit_reached: summary.limit_reached,
        elapsed_ms: ms_rounded(summary.elapsed),
        query,
        roots,
        snapshot,
        daemon,
        stats,
    };
    serde_json::to_string(&record).expect("summary serialization cannot fail")
}

fn stats_block(summary: &RunSummary) -> String {
    let stats = &summary.stats;
    let reconcile = stats.reconcile.unwrap_or_default();
    format!(
        "seek stats:\n  mode: {} | freshness: {} | limit reached: {} | threads: {}\n  visited: {} files, {} dirs | searched: {} files, {}\n  skipped: ext={} too_large={} binary={} unreadable={}\n  pruned: sensitive={} default_dir={} symlink={}\n  index: {} candidates, {} verified, new={} changed={} removed={}\n  elapsed: {:.1} ms (walk {:.1}, scan {:.1}, verify {:.1}, index {:.1})\n",
        summary.mode.as_str(),
        summary.freshness.as_str(),
        if summary.limit_reached { "yes" } else { "no" },
        stats.threads,
        stats.files_visited,
        stats.dirs_visited,
        stats.files_searched,
        human_bytes(stats.bytes_searched),
        stats.skipped.ext,
        stats.skipped.too_large,
        stats.skipped.binary,
        stats.skipped.unreadable,
        stats.pruned.sensitive,
        stats.pruned.default_dir,
        stats.pruned.symlink,
        stats.sorted_candidates,
        stats.verified,
        reconcile.added,
        reconcile.changed,
        reconcile.removed,
        stats.elapsed.as_secs_f64() * 1000.0,
        stats.elapsed_walk.as_secs_f64() * 1000.0,
        stats.elapsed_scan.as_secs_f64() * 1000.0,
        stats.elapsed_verify.as_secs_f64() * 1000.0,
        stats.elapsed_index.as_secs_f64() * 1000.0,
    )
}

fn push_styled_snippet(out: &mut String, view: &SnippetView) {
    let mut cursor = 0usize;
    for &(start, end) in &view.ranges {
        let start = (start as usize).max(cursor).min(view.text.len());
        let end = (end as usize).max(start).min(view.text.len());
        if end <= start {
            continue;
        }
        if !view.text.is_char_boundary(start) || !view.text.is_char_boundary(end) {
            continue;
        }
        out.push_str(&view.text[cursor..start]);
        out.push_str(STYLE_MATCH);
        out.push_str(&view.text[start..end]);
        out.push_str(STYLE_RESET);
        cursor = end;
    }
    out.push_str(&view.text[cursor..]);
}

// ── Writer ──────────────────────────────────────────────────────────────────

/// Output writer implementing [`EventSink`]: renders text or NDJSON records on
/// stdout and warnings / stats on stderr.
pub struct Writer<W: Write, E: Write> {
    out: BufWriter<W>,
    err: E,
    opts: SearchOptions,
    /// Resolved color decision (never true in JSON mode).
    color: bool,
    /// Flush stdout after every event (stdout is a TTY).
    flush_each: bool,
    broken_pipe: bool,
    io_error: Option<io::Error>,
    /// At least one result line has been written (controls `--` separators).
    wrote_result: bool,
    /// A group started after earlier output; `--` is printed before the group's
    /// first output line so an empty group never emits a dangling separator.
    pending_group_separator: bool,
    warning_count: u64,
}

impl Writer<io::StdoutLock<'static>, io::StderrLock<'static>> {
    /// Writer bound to the process stdout/stderr.
    pub fn stdio(opts: &SearchOptions) -> Self {
        let tty = io::stdout().is_terminal();
        Self::new(io::stdout().lock(), io::stderr().lock(), opts, tty)
    }
}

impl<W: Write, E: Write> Writer<W, E> {
    /// Create a writer over arbitrary streams. `stdout_is_tty` drives auto color
    /// and the per-event flush policy.
    pub fn new(out: W, err: E, opts: &SearchOptions, stdout_is_tty: bool) -> Self {
        let color = match opts.color {
            ColorMode::Always => !opts.json,
            ColorMode::Never => false,
            ColorMode::Auto => {
                !opts.json
                    && stdout_is_tty
                    && env::var_os("NO_COLOR").is_none()
                    && env::var_os("TERM").is_none_or(|term| term != "dumb")
            }
        };
        Self {
            out: BufWriter::with_capacity(BUFFER_CAPACITY, out),
            err,
            opts: opts.clone(),
            color,
            flush_each: stdout_is_tty,
            broken_pipe: false,
            io_error: None,
            wrote_result: false,
            pending_group_separator: false,
            warning_count: 0,
        }
    }

    /// Write the final summary line (stdout) and stats block (stderr, text mode
    /// only), plus the warning overflow line. JSON mode always writes the
    /// summary record; text mode only writes a summary when there are results.
    pub fn finish(&mut self, summary: &RunSummary) -> Result<()> {
        if !self.broken_pipe {
            if self.opts.json {
                let mut line = summary_json(&self.opts, summary);
                line.push('\n');
                let _ = self.write_out(line.as_bytes());
            } else if summary.results > 0 {
                let text = summary_text(&self.opts, summary);
                let rendered = if self.color {
                    format!("{STYLE_DIM}{text}{STYLE_RESET}\n")
                } else {
                    format!("{text}\n")
                };
                let _ = self.write_out(b"\n");
                let _ = self.write_out(rendered.as_bytes());
            }
            if self.warning_count > MAX_WARNINGS {
                let line = format!(
                    "seek: warning: … and {} more\n",
                    self.warning_count - MAX_WARNINGS
                );
                let _ = self.err.write_all(line.as_bytes());
            }
            if self.opts.stats && !self.opts.json {
                let block = stats_block(summary);
                let _ = self.err.write_all(block.as_bytes());
            }
        }
        if !self.broken_pipe
            && self.io_error.is_none()
            && let Err(err) = self.out.flush()
            && err.kind() != io::ErrorKind::BrokenPipe
        {
            self.io_error = Some(err);
        }
        let _ = self.err.flush();
        if let Some(err) = self.io_error.take() {
            return Err(SeekError::Output(err));
        }
        Ok(())
    }

    fn write_out(&mut self, bytes: &[u8]) -> ControlFlow<()> {
        if self.broken_pipe {
            return ControlFlow::Break(());
        }
        if let Err(err) = self.out.write_all(bytes) {
            return self.handle_out_error(err);
        }
        if self.flush_each
            && let Err(err) = self.out.flush()
        {
            return self.handle_out_error(err);
        }
        ControlFlow::Continue(())
    }

    fn handle_out_error(&mut self, err: io::Error) -> ControlFlow<()> {
        if err.kind() == io::ErrorKind::BrokenPipe {
            self.broken_pipe = true;
        } else {
            self.io_error = Some(err);
        }
        ControlFlow::Break(())
    }

    fn styled_path(&self, text: &str) -> String {
        if self.color {
            format!("{STYLE_PATH}{text}{STYLE_RESET}")
        } else {
            text.to_string()
        }
    }

    fn on_group_start(&mut self) -> ControlFlow<()> {
        if !self.opts.json && self.opts.context > 0 && self.wrote_result {
            self.pending_group_separator = true;
        }
        ControlFlow::Continue(())
    }

    /// Print the `--` group separator before the first line of a new group.
    fn separator_if_needed(&mut self) -> ControlFlow<()> {
        if self.opts.json || self.opts.context == 0 || !self.pending_group_separator {
            return ControlFlow::Continue(());
        }
        self.pending_group_separator = false;
        if !self.wrote_result {
            return ControlFlow::Continue(());
        }
        let line = if self.color {
            format!("{STYLE_DIM}--{STYLE_RESET}\n")
        } else {
            "--\n".to_string()
        };
        self.write_out(line.as_bytes())
    }

    fn on_match(&mut self, ev: &MatchEvent) -> ControlFlow<()> {
        if self.separator_if_needed().is_break() {
            return ControlFlow::Break(());
        }
        let view = format_snippet(&ev.line_bytes, &ev.ranges);
        if self.opts.json {
            let record = JsonMatch {
                kind: "match",
                path: escape_str(&ev.path.display),
                line: ev.line,
                col: ev.col,
                text: view.text,
                ranges: view.ranges,
                abs_path: escape_path(&ev.path.abs),
                root_id: root_id_hex(ev.path.root_id),
                root: escape_path(&ev.path.root),
                source: ev.source.as_str(),
            };
            let mut line = serde_json::to_string(&record).expect("match serialization cannot fail");
            line.push('\n');
            return self.write_out(line.as_bytes());
        }
        let path = escape_str(&ev.path.display);
        let mut line = String::new();
        if self.color {
            line.push_str(STYLE_PATH);
            line.push_str(&path);
            line.push_str(STYLE_RESET);
            line.push(':');
            line.push_str(&format!("{STYLE_POS}{}{STYLE_RESET}", ev.line));
            line.push(':');
            line.push_str(&format!("{STYLE_POS}{}{STYLE_RESET}", ev.col));
        } else {
            line.push_str(&format!("{path}:{}:{}", ev.line, ev.col));
        }
        line.push(':');
        if self.color {
            push_styled_snippet(&mut line, &view);
        } else {
            line.push_str(&view.text);
        }
        line.push('\n');
        self.write_out(line.as_bytes())
    }

    fn on_context(&mut self, ev: &ContextEvent) -> ControlFlow<()> {
        if self.separator_if_needed().is_break() {
            return ControlFlow::Break(());
        }
        let snippet = format_context_line(&ev.bytes);
        if self.opts.json {
            let record = JsonContext {
                kind: "context",
                path: escape_str(&ev.path.display),
                line: ev.line,
                text: snippet,
                abs_path: escape_path(&ev.path.abs),
                root_id: root_id_hex(ev.path.root_id),
                root: escape_path(&ev.path.root),
            };
            let mut line =
                serde_json::to_string(&record).expect("context serialization cannot fail");
            line.push('\n');
            return self.write_out(line.as_bytes());
        }
        let plain = format!("{}-{}-{}\n", escape_str(&ev.path.display), ev.line, snippet);
        let line = if self.color {
            format!("{STYLE_DIM}{}{STYLE_RESET}", plain.trim_end_matches('\n'))
        } else {
            plain
        };
        if self.color {
            let mut with_newline = line;
            with_newline.push('\n');
            self.write_out(with_newline.as_bytes())
        } else {
            self.write_out(line.as_bytes())
        }
    }

    fn on_file(&mut self, ev: &FileEvent) -> ControlFlow<()> {
        if self.opts.json {
            let name = ev
                .path
                .abs
                .file_name()
                .map(|n| escape_str(&n.to_string_lossy()))
                .unwrap_or_default();
            let record = JsonFile {
                kind: "file",
                path: escape_str(&ev.path.display),
                abs_path: escape_path(&ev.path.abs),
                root_id: root_id_hex(ev.path.root_id),
                root: escape_path(&ev.path.root),
                name,
                ext: ev.ext.as_deref().map(escape_str),
                size: ev.size,
                mtime_ms: ev.mtime_ms,
            };
            let mut line = serde_json::to_string(&record).expect("file serialization cannot fail");
            line.push('\n');
            return self.write_out(line.as_bytes());
        }
        let path = escape_str(&ev.path.display);
        let line = format!("{}\n", self.styled_path(&path));
        self.write_out(line.as_bytes())
    }

    fn on_dir(&mut self, ev: &DirEvent) -> ControlFlow<()> {
        if self.opts.json {
            let name = ev
                .path
                .abs
                .file_name()
                .map(|n| escape_str(&n.to_string_lossy()))
                .unwrap_or_default();
            let record = JsonDir {
                kind: "dir",
                path: escape_str(&ev.path.display),
                abs_path: escape_path(&ev.path.abs),
                root_id: root_id_hex(ev.path.root_id),
                root: escape_path(&ev.path.root),
                name,
            };
            let mut line = serde_json::to_string(&record).expect("dir serialization cannot fail");
            line.push('\n');
            return self.write_out(line.as_bytes());
        }
        let path = format!("{}/", escape_str(&ev.path.display));
        let line = format!("{}\n", self.styled_path(&path));
        self.write_out(line.as_bytes())
    }

    fn on_fuzzy(&mut self, ev: &FuzzyEvent) -> ControlFlow<()> {
        if self.opts.json {
            let (path, positions) = escape_display_remap_positions(&ev.path.display, &ev.positions);
            let record = JsonFuzzy {
                kind: "fuzzy",
                path,
                abs_path: escape_path(&ev.path.abs),
                root_id: root_id_hex(ev.path.root_id),
                root: escape_path(&ev.path.root),
                score: ev.score,
                positions,
                is_dir: ev.is_dir,
            };
            let mut line = serde_json::to_string(&record).expect("fuzzy serialization cannot fail");
            line.push('\n');
            return self.write_out(line.as_bytes());
        }
        let path = if ev.is_dir {
            format!("{}/", escape_str(&ev.path.display))
        } else {
            escape_str(&ev.path.display)
        };
        let line = format!("{}\n", self.styled_path(&path));
        self.write_out(line.as_bytes())
    }

    fn on_warning(&mut self, ev: &WarningEvent) -> ControlFlow<()> {
        self.warning_count += 1;
        if self.warning_count <= MAX_WARNINGS {
            let message = escape_display(ev.message.as_bytes(), None);
            let line = format!("seek: warning: {message}\n");
            let _ = self.err.write_all(line.as_bytes());
        }
        ControlFlow::Continue(())
    }
}

impl<W: Write, E: Write> EventSink for Writer<W, E> {
    fn on_event(&mut self, ev: SearchEvent) -> ControlFlow<()> {
        if self.broken_pipe {
            return ControlFlow::Break(());
        }
        let is_result = matches!(
            ev,
            SearchEvent::Match(_)
                | SearchEvent::File(_)
                | SearchEvent::Dir(_)
                | SearchEvent::Fuzzy(_)
        );
        let flow = match ev {
            SearchEvent::GroupStart => self.on_group_start(),
            SearchEvent::Match(event) => self.on_match(&event),
            SearchEvent::Context(event) => self.on_context(&event),
            SearchEvent::File(event) => self.on_file(&event),
            SearchEvent::Dir(event) => self.on_dir(&event),
            SearchEvent::Fuzzy(event) => self.on_fuzzy(&event),
            SearchEvent::Warning(event) => return self.on_warning(&event),
        };
        if is_result && flow.is_continue() {
            self.wrote_result = true;
        }
        flow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{DisplayPath, EventSource, ExecMode, Freshness, FuzzyEvent, Stats};
    use std::path::PathBuf;

    fn display(display: &str) -> DisplayPath {
        DisplayPath {
            display: display.to_string(),
            abs: PathBuf::from("/abs").join(display),
            root: PathBuf::from("/abs"),
            root_id: None,
        }
    }

    fn options(json: bool) -> SearchOptions {
        SearchOptions {
            query: "needle".to_string(),
            target: Target::Content,
            regex: false,
            ignore_case: false,
            paths: vec![PathBuf::from(".")],
            global: false,
            ext: Vec::new(),
            hidden: false,
            no_ignore: false,
            include_sensitive: false,
            follow_links: false,
            max_file_size: 4 * 1024 * 1024,
            threads: 1,
            limit: 0,
            context: 0,
            mode: crate::search::SearchMode::Auto,
            json,
            color: ColorMode::Never,
            stats: false,
        }
    }

    #[test]
    fn escape_controls_and_bidi() {
        assert_eq!(escape_display(b"a\x1bb\tc", None), "a\\x1Bb\tc");
        assert_eq!(escape_display(b"a\tb", Some(2)), "a  b");
        assert_eq!(escape_display(b"a\x7fb", None), "a\\x7Fb");
        assert_eq!(escape_display("a\u{0085}b".as_bytes(), None), "a\\u{0085}b");
        assert_eq!(escape_display("a\u{202E}b".as_bytes(), None), "a\\u{202E}b");
        assert_eq!(
            escape_display("a\u{2066}b\u{200F}c".as_bytes(), None),
            "a\\u{2066}b\\u{200F}c"
        );
        assert_eq!(escape_display(b"ok \xff\xfe", None), "ok \u{FFFD}\u{FFFD}");
        assert_eq!(escape_display("café".as_bytes(), None), "café");
    }

    #[test]
    fn remapped_positions_index_into_escaped_path() {
        // Raw: "a\x1bb" -> chars ['a', '\x1b', 'b'] (indices 0,1,2)
        // Escaped: "a\\x1Bb" -> chars ['a','\\','x','1','B','b'] (indices 0..5)
        let (escaped, positions) = escape_display_remap_positions("a\x1bb", &[0, 1, 2]);
        assert_eq!(escaped, "a\\x1Bb");
        assert_eq!(positions, vec![0, 1, 5]);
        let chars: Vec<char> = escaped.chars().collect();
        assert_eq!(chars[positions[0] as usize], 'a');
        assert_eq!(chars[positions[1] as usize], '\\');
        assert_eq!(chars[positions[2] as usize], 'b');

        // Out-of-range positions clamp to the escaped length.
        let (_, positions) = escape_display_remap_positions("ab", &[99]);
        assert_eq!(positions, vec![2]);

        // Unicode bidi override expands to `\u{202E}` (8 chars).
        let (escaped, positions) = escape_display_remap_positions("x\u{202E}y", &[0, 1, 2]);
        assert_eq!(escaped, "x\\u{202E}y");
        assert_eq!(positions, vec![0, 1, 9]);
    }

    #[test]
    fn snippet_trims_and_adjusts_ranges() {
        let view = format_snippet(b"  hello world  ", &[(2, 7), (8, 13)]);
        assert_eq!(view.text, "hello world");
        assert_eq!(view.ranges, vec![(0, 5), (6, 11)]);
    }

    #[test]
    fn snippet_escapes_controls_and_remaps_ranges() {
        // A tab inside the match expands to four chars in escaped coordinates.
        let line = b"\x1b[31mneedle\x1b[0m";
        let view = format_snippet(line, &[(5, 11)]);
        assert_eq!(view.text, "\\x1B[31mneedle\\x1B[0m");
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
    }

    #[test]
    fn snippet_long_line_window() {
        // 1000 'a' bytes, then "needle", then 1000 'b' bytes.
        let mut line = vec![b'a'; 1000];
        line.extend_from_slice(b"needle");
        line.extend_from_slice(&vec![b'b'; 1000]);
        let view = format_snippet(&line, &[(1000, 1006)]);
        assert!(view.text.starts_with('…'));
        assert!(view.text.ends_with('…'));
        assert_eq!(view.ranges.len(), 1);
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
        // Body is at most 400 bytes plus the two 3-byte ellipses.
        let body_len = view.text.len() - "…".len() * 2;
        assert_eq!(body_len, 400);
        // 120 bytes before the match plus the 6 match bytes.
        assert_eq!(start as usize, "…".len() + 120);
    }

    #[test]
    fn snippet_window_near_end_and_utf8_boundaries() {
        let line = format!("{}needle", "é".repeat(400));
        let byte_pos = "é".repeat(400).len() as u32;
        let view = format_snippet(line.as_bytes(), &[(byte_pos, byte_pos + 6)]);
        assert!(view.text.starts_with('…'));
        assert!(!view.text.ends_with('…'));
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
        assert_eq!(view.ranges.len(), 1);
    }

    #[test]
    fn context_line_formatting() {
        assert_eq!(format_context_line(b"  plain line \t"), "plain line");
        assert_eq!(format_context_line(b"\x01"), "\\x01");
        let long = vec![b'x'; 500];
        let out = format_context_line(&long);
        assert!(out.ends_with('…'));
        assert_eq!(out.len(), 400 + '…'.len_utf8());
    }

    #[test]
    fn text_output_match_context_and_summary() {
        let opts = options(false);
        let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
        let path = display("src/main.rs");
        let flow = writer.on_event(SearchEvent::Match(MatchEvent {
            path: path.clone(),
            line: 12,
            col: 4,
            ranges: vec![(3, 9)],
            line_bytes: b"xx needle yy".to_vec(),
            source: EventSource::Scan,
        }));
        assert!(flow.is_continue());
        let flow = writer.on_event(SearchEvent::Context(ContextEvent {
            path: path.clone(),
            line: 13,
            bytes: b"after".to_vec(),
        }));
        assert!(flow.is_continue());
        let summary = RunSummary {
            results: 1,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: false,
            elapsed: Duration::from_micros(2400),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
        let out = writer.out.into_inner().unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "src/main.rs:12:4:xx needle yy\nsrc/main.rs-13-after\n\n1 match | scan | elapsed: 2.4 ms\n"
        );
    }

    #[test]
    fn json_output_record_order_and_summary() {
        let opts = options(true);
        let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, true);
        let path = DisplayPath {
            display: "src/main.rs".to_string(),
            abs: PathBuf::from("/abs/src/main.rs"),
            root: PathBuf::from("/abs"),
            root_id: Some(RootId([0x3f, 0x9c, 0x2a, 0x1b, 0x7d, 0x4e, 0x5f, 0x60])),
        };
        let _ = writer.on_event(SearchEvent::Match(MatchEvent {
            path: path.clone(),
            line: 1,
            col: 1,
            ranges: vec![(0, 6)],
            line_bytes: b"needle".to_vec(),
            source: EventSource::Scan,
        }));
        let _ = writer.on_event(SearchEvent::GroupStart);
        let _ = writer.on_event(SearchEvent::Fuzzy(FuzzyEvent {
            path: path.clone(),
            score: 42,
            positions: vec![0, 1],
            is_dir: false,
        }));
        let summary = RunSummary {
            results: 2,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: false,
            elapsed: Duration::from_micros(1234),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
        let out = writer.out.into_inner().unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\x1b'));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        let position = |haystack: &str, needle: &str| haystack.find(needle).unwrap();
        let m = lines[0];
        assert_eq!(
            m,
            r#"{"type":"match","path":"src/main.rs","line":1,"col":1,"text":"needle","ranges":[[0,6]],"abs_path":"/abs/src/main.rs","root_id":"3f9c2a1b7d4e5f60","root":"/abs","source":"scan"}"#
        );
        let f = lines[1];
        assert!(f.starts_with(r#"{"type":"fuzzy","path":"src/main.rs","abs_path":"/abs/src/main.rs","root_id":"3f9c2a1b7d4e5f60","root":"/abs""#));
        let summary_line = lines[2];
        let expected_prefix = r#"{"type":"summary","results":2,"mode":"scan","freshness":"live","limit_reached":false,"elapsed_ms":1.23,"query":{"text":"needle","target":"content","regex":false,"ignore_case":false,"mode":"auto","global":false},"roots":[],"snapshot":null,"daemon":null"#;
        assert!(
            summary_line.starts_with(expected_prefix),
            "unexpected summary: {summary_line}"
        );
        assert!(!summary_line.contains("\"stats\""));
        assert!(position(m, "\"text\"") < position(m, "\"ranges\""));
        assert!(position(m, "\"ranges\"") < position(m, "\"abs_path\""));
    }

    #[test]
    fn broken_pipe_stops_silently() {
        struct BrokenWriter;
        impl Write for BrokenWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let opts = options(false);
        // A TTY-like writer flushes per event, so the broken pipe surfaces immediately.
        let mut writer = Writer::new(BrokenWriter, Vec::new(), &opts, true);
        let flow = writer.on_event(SearchEvent::Match(MatchEvent {
            path: display("a.txt"),
            line: 1,
            col: 1,
            ranges: vec![(0, 6)],
            line_bytes: b"needle".to_vec(),
            source: EventSource::Scan,
        }));
        assert!(flow.is_break());
        let summary = RunSummary {
            results: 1,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: false,
            elapsed: Duration::from_millis(1),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
    }

    #[test]
    fn group_separator_is_printed_lazily() {
        let mut opts = options(false);
        opts.context = 1;
        let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
        let path = display("a.txt");
        let _ = writer.on_event(SearchEvent::GroupStart);
        let _ = writer.on_event(SearchEvent::Match(MatchEvent {
            path: path.clone(),
            line: 2,
            col: 1,
            ranges: vec![(0, 6)],
            line_bytes: b"needle".to_vec(),
            source: EventSource::Scan,
        }));
        // A group that produces no output lines must not print a dangling `--`.
        let _ = writer.on_event(SearchEvent::GroupStart);
        // A real second group prints `--` before its first line.
        let _ = writer.on_event(SearchEvent::Context(ContextEvent {
            path: path.clone(),
            line: 7,
            bytes: b"ctx".to_vec(),
        }));
        let summary = RunSummary {
            results: 1,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: false,
            elapsed: Duration::from_millis(1),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
        let out = String::from_utf8(writer.out.into_inner().unwrap()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "a.txt:2:1:needle");
        assert_eq!(lines[1], "--");
        assert_eq!(lines[2], "a.txt-7-ctx");
        assert_eq!(lines[3], "");
        assert_summary_like(lines[4]);

        // A trailing empty group (limit reached before any line) prints nothing.
        let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
        let _ = writer.on_event(SearchEvent::GroupStart);
        let _ = writer.on_event(SearchEvent::Match(MatchEvent {
            path: path.clone(),
            line: 2,
            col: 1,
            ranges: vec![(0, 6)],
            line_bytes: b"needle".to_vec(),
            source: EventSource::Scan,
        }));
        let _ = writer.on_event(SearchEvent::GroupStart);
        let summary = RunSummary {
            results: 1,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: true,
            elapsed: Duration::from_millis(1),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
        let out = String::from_utf8(writer.out.into_inner().unwrap()).unwrap();
        assert!(!out.contains("--"), "no dangling separator: {out:?}");
    }

    fn assert_summary_like(line: &str) {
        assert!(line.starts_with("1 match | scan | elapsed: "), "{line:?}");
    }

    #[test]
    fn warnings_are_capped() {
        let opts = options(false);
        let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
        for i in 0..12 {
            let _ = writer.on_event(SearchEvent::Warning(WarningEvent {
                message: format!("problem {i}"),
                path: None,
            }));
        }
        let summary = RunSummary {
            results: 0,
            mode: ExecMode::Scan,
            freshness: Freshness::Live,
            limit_reached: false,
            elapsed: Duration::from_millis(1),
            roots: Vec::new(),
            daemon: None,
            stats: Stats::default(),
        };
        writer.finish(&summary).unwrap();
        let err = String::from_utf8(writer.err).unwrap();
        assert_eq!(
            err.lines()
                .filter(|l| l.starts_with("seek: warning: problem"))
                .count(),
            10
        );
        assert!(err.ends_with("seek: warning: … and 2 more\n"));
        let out = writer.out.into_inner().unwrap();
        assert!(out.is_empty());
    }
}
