//! [`Writer`]: text/NDJSON output implementing [`EventSink`].

use std::env;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::ops::ControlFlow;

use crate::error::{Result, SeekError};
use crate::search::{
    ColorMode, ContextEvent, DirEvent, EventSink, FileEvent, FuzzyEvent, MatchEvent, RunSummary,
    SearchEvent, SearchOptions, WarningEvent,
};

use super::json::{
    JsonContext, JsonDir, JsonFile, JsonFuzzy, JsonMatch, root_id_hex, summary_json,
};
use super::snippet::{
    escape_display, escape_display_remap_positions, escape_path, escape_str, format_context_line,
    format_snippet,
};
use super::style::{STYLE_DIM, STYLE_PATH, STYLE_POS, STYLE_RESET};
use super::text::{push_styled_snippet, stats_block, summary_text};

/// Maximum number of warning lines printed before the overflow summary line.
const MAX_WARNINGS: u64 = 10;
/// Capacity of the output buffer used between explicit flushes.
const BUFFER_CAPACITY: usize = 32 * 1024;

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
mod tests;
