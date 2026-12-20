//! Pure TUI rendering (architecture §9).
//!
//! [`render`] takes `&App` and never mutates state. All file text, paths and
//! messages pass through [`escape_display`] before becoming ratatui spans, so
//! raw terminal control bytes are never emitted.

use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::output::escape_display;
use crate::search::Target;

use super::app::{App, PreviewState, ResultRow, RowKind, StatusState};

const ESCAPE_TAB_WIDTH: usize = 4;

fn escape_text(text: &str) -> String {
    escape_display(text.as_bytes(), Some(ESCAPE_TAB_WIDTH))
}

fn escape_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), Some(ESCAPE_TAB_WIDTH))
}

fn path_style() -> Style {
    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
}

fn pos_style() -> Style {
    Style::new().fg(Color::Green)
}

fn snippet_style() -> Style {
    Style::new().fg(Color::Gray).add_modifier(Modifier::DIM)
}

fn match_style() -> Style {
    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)
}

fn fuzzy_match_style() -> Style {
    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
}

fn selected_style(selected: bool) -> Style {
    if selected {
        Style::new().bg(Color::DarkGray)
    } else {
        Style::new()
    }
}

/// Render the whole application into `frame`.
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    render_header(frame, chunks[0], app);
    render_body(frame, chunks[1], app);
    render_status(frame, chunks[2], app);
    if app.show_help {
        render_help(frame, area);
    }
}

// ── Header ──────────────────────────────────────────────────────────────────

fn split_at_cursor(text: &str, cursor: usize) -> (&str, &str) {
    let mut at = cursor.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    (&text[..at], &text[at..])
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let line = if app.input.prompt.is_some() {
        let (before, after) = split_at_cursor(&app.input.prompt_text, app.input.prompt_cursor);
        Line::from(vec![
            Span::styled(
                "ext> ",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
            Span::raw(escape_text(before)),
            Span::styled("█", Style::new().fg(Color::Yellow)),
            Span::raw(escape_text(after)),
        ])
    } else {
        let (before, after) = split_at_cursor(&app.input.text, app.input.cursor);
        Line::from(vec![
            Span::styled(
                "> ",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::raw(escape_text(before)),
            Span::styled("█", Style::new().fg(Color::Cyan)),
            Span::raw(escape_text(after)),
        ])
    };
    frame.render_widget(Paragraph::new(line), area);
}

// ── Body ────────────────────────────────────────────────────────────────────

fn render_body(frame: &mut Frame, area: Rect, app: &App) {
    let show_preview = app.preview_enabled && area.width >= 80;
    if show_preview {
        let chunks = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(area);
        render_results(frame, chunks[0], app);
        render_preview(frame, chunks[1], app);
    } else {
        render_results(frame, area, app);
    }
}

fn panel_block(title: String) -> Block<'static> {
    Block::bordered()
        .title(Line::from(title).style(Style::new().fg(Color::Gray)))
        .border_style(Style::new().fg(Color::DarkGray))
}

fn render_results(frame: &mut Frame, area: Rect, app: &App) {
    let total = app.results.len();
    let title = if total == 0 {
        " Results ".to_string()
    } else {
        format!(" Results {}/{} ", app.selected.min(total - 1) + 1, total)
    };
    let block = panel_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let height = inner.height as usize;
    if total == 0 {
        let (message, style) = match &app.status {
            StatusState::Searching => ("Searching…".to_string(), Style::new().fg(Color::Gray)),
            StatusState::Error(err) => (
                format!(
                    "Error: {}",
                    escape_display(err.as_bytes(), Some(ESCAPE_TAB_WIDTH))
                ),
                Style::new().fg(Color::Red),
            ),
            StatusState::Done(_) => ("No results".to_string(), Style::new().fg(Color::Gray)),
            StatusState::Idle => (
                "Type a query to search. F1 for help.".to_string(),
                Style::new().fg(Color::DarkGray),
            ),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, style))),
            inner,
        );
        return;
    }

    let mut top = app.scroll.min(total - 1);
    if app.selected < top {
        top = app.selected;
    }
    if app.selected >= top + height {
        top = app.selected + 1 - height;
    }
    top = top.min(total.saturating_sub(1));

    let end = (top + height).min(total);
    let lines: Vec<Line<'static>> = (top..end)
        .map(|idx| result_line(&app.results[idx], idx == app.selected))
        .collect();
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn result_line(row: &ResultRow, selected: bool) -> Line<'static> {
    let patch = selected_style(selected);
    let mut spans: Vec<Span<'static>> = Vec::new();
    match row.kind {
        RowKind::Content => {
            spans.push(Span::styled(
                escape_text(&row.display),
                path_style().patch(patch),
            ));
            spans.push(Span::styled(
                format!(":{}:{}:", row.line.unwrap_or(0), row.col.unwrap_or(0)),
                pos_style().patch(patch),
            ));
            if let Some(view) = &row.snippet {
                spans.extend(snippet_spans(&view.text, &view.ranges, patch));
            }
        }
        RowKind::File => {
            spans.push(Span::styled(
                escape_text(&row.display),
                path_style().patch(patch),
            ));
        }
        RowKind::Dir => {
            spans.push(Span::styled(
                format!("{}/", escape_text(&row.display)),
                path_style().patch(patch),
            ));
        }
        RowKind::Fuzzy => {
            spans.extend(fuzzy_spans(&row.display, &row.positions, row.is_dir, patch));
        }
    }
    Line::from(spans)
}

fn snippet_spans(text: &str, ranges: &[(u32, u32)], patch: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor = 0usize;
    for &(start, end) in ranges {
        let start = (start as usize).min(text.len());
        let end = (end as usize).min(text.len());
        if start < cursor || end <= start {
            continue;
        }
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        if start > cursor {
            spans.push(Span::styled(
                text[cursor..start].to_string(),
                snippet_style().patch(patch),
            ));
        }
        spans.push(Span::styled(
            text[start..end].to_string(),
            match_style().patch(patch),
        ));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(
            text[cursor..].to_string(),
            snippet_style().patch(patch),
        ));
    }
    spans
}

fn flush_fuzzy_run(spans: &mut Vec<Span<'static>>, run: &mut String, matched: bool, patch: Style) {
    if run.is_empty() {
        return;
    }
    let style = if matched {
        fuzzy_match_style().patch(patch)
    } else {
        path_style().patch(patch)
    };
    spans.push(Span::styled(std::mem::take(run), style));
}

fn fuzzy_spans(display: &str, positions: &[u32], is_dir: bool, patch: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_matched: Option<bool> = None;
    for (idx, ch) in display.chars().enumerate() {
        let matched = positions.binary_search(&(idx as u32)).is_ok();
        if run_matched != Some(matched) {
            if let Some(previous) = run_matched {
                flush_fuzzy_run(&mut spans, &mut run, previous, patch);
            }
            run_matched = Some(matched);
        }
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        run.push_str(&escape_text(encoded));
    }
    if let Some(previous) = run_matched {
        flush_fuzzy_run(&mut spans, &mut run, previous, patch);
    }
    if is_dir {
        spans.push(Span::styled("/".to_string(), path_style().patch(patch)));
    }
    spans
}

// ── Preview ─────────────────────────────────────────────────────────────────

fn preview_title(state: &PreviewState) -> String {
    match state {
        PreviewState::Empty => " Preview ".to_string(),
        PreviewState::Loading { path } => {
            format!(" Preview: {} (loading…) ", escape_path(path))
        }
        PreviewState::File {
            path,
            lines,
            truncated,
            ..
        } => {
            let mut title = format!(" {} ({} lines", escape_path(path), lines.len());
            if *truncated {
                title.push_str(", truncated");
            }
            title.push_str(") ");
            title
        }
        PreviewState::Dir { path, entries } => {
            format!(" {}/ ({} entries) ", escape_path(path), entries.len())
        }
        PreviewState::Binary { path, size } => {
            format!(" {} (binary, {size} bytes) ", escape_path(path))
        }
        PreviewState::Error(_) => " Preview error ".to_string(),
    }
}

fn render_preview(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel_block(preview_title(&app.preview));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let height = inner.height as usize;
    let lines: Vec<Line<'static>> = match &app.preview {
        PreviewState::Empty => vec![Line::from(Span::styled(
            "No preview",
            Style::new().fg(Color::DarkGray),
        ))],
        PreviewState::Loading { .. } => vec![Line::from(Span::styled(
            "Loading…",
            Style::new().fg(Color::Gray),
        ))],
        PreviewState::Error(message) => vec![Line::from(Span::styled(
            format!("Error: {}", escape_text(message)),
            Style::new().fg(Color::Red),
        ))],
        PreviewState::Binary { size, .. } => vec![Line::from(Span::styled(
            format!("Binary file ({size} bytes) — preview unavailable"),
            Style::new().fg(Color::Gray),
        ))],
        PreviewState::Dir { entries, .. } => {
            if entries.is_empty() {
                vec![Line::from(Span::styled(
                    "(empty directory)",
                    Style::new().fg(Color::Gray),
                ))]
            } else {
                entries
                    .iter()
                    .take(height)
                    .map(|name| Line::from(Span::raw(escape_text(name))))
                    .collect()
            }
        }
        PreviewState::File {
            lines: file_lines,
            highlight_line,
            ranges,
            truncated,
            ..
        } => file_preview_lines(file_lines, *highlight_line, ranges, *truncated, height),
    };
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn file_preview_lines(
    lines: &[String],
    highlight_line: Option<u64>,
    ranges: &[(u32, u32)],
    truncated: bool,
    height: usize,
) -> Vec<Line<'static>> {
    if height == 0 {
        return Vec::new();
    }
    if lines.is_empty() {
        return vec![Line::from(Span::styled(
            "(empty file)",
            Style::new().fg(Color::Gray),
        ))];
    }
    let content_height = if truncated && height > 1 {
        height - 1
    } else {
        height
    };
    let total = lines.len();
    let highlight_idx = highlight_line
        .and_then(|line| usize::try_from(line).ok())
        .and_then(|line| line.checked_sub(1))
        .filter(|&idx| idx < total);
    let start = match highlight_idx {
        Some(idx) if total > content_height => idx
            .saturating_sub(content_height / 2)
            .min(total - content_height),
        _ => 0,
    };
    let end = (start + content_height).min(total);
    let number_width = end.max(1).to_string().len().max(4);

    let mut out: Vec<Line<'static>> = Vec::with_capacity(height);
    for (idx, raw) in lines.iter().enumerate().take(end).skip(start) {
        let line_no = idx + 1;
        let is_highlight = highlight_idx == Some(idx);
        let base = if is_highlight {
            Style::new().bg(Color::DarkGray)
        } else {
            Style::new()
        };
        let prefix = Span::styled(
            format!("{:>width$} ", line_no, width = number_width),
            Style::new().fg(Color::DarkGray).patch(base),
        );
        let text = escape_text(raw);
        let mut spans: Vec<Span<'static>> = vec![prefix];
        if is_highlight && !ranges.is_empty() {
            spans.extend(preview_range_spans(&text, ranges, base));
        } else if is_highlight {
            spans.push(Span::styled(
                text,
                Style::new().fg(Color::White).patch(base),
            ));
        } else {
            spans.push(Span::styled(text, Style::new().fg(Color::Gray)));
        }
        out.push(Line::from(spans));
    }
    if truncated && height > 1 {
        out.push(Line::from(Span::styled(
            "… (truncated)",
            Style::new().fg(Color::DarkGray),
        )));
    }
    out
}

fn preview_range_spans(text: &str, ranges: &[(u32, u32)], base: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor = 0usize;
    let normal = Style::new().fg(Color::White).patch(base);
    let matched = match_style().patch(base);
    for &(start, end) in ranges {
        let start = (start as usize).min(text.len());
        let end = (end as usize).min(text.len());
        if start < cursor || end <= start {
            continue;
        }
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        if start > cursor {
            spans.push(Span::styled(text[cursor..start].to_string(), normal));
        }
        spans.push(Span::styled(text[start..end].to_string(), matched));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(text[cursor..].to_string(), normal));
    }
    spans
}

// ── Status bar ──────────────────────────────────────────────────────────────

fn target_label(target: Target) -> &'static str {
    match target {
        Target::Content => "content",
        Target::FileName => "file",
        Target::DirName => "dir",
        Target::FuzzyPath => "fuzzy",
        Target::FuzzyFile => "fuzzy-file",
        Target::FuzzyDir => "fuzzy-dir",
    }
}

fn flags_string(app: &App) -> String {
    let mut parts: Vec<String> = Vec::new();
    if app.filters.ignore_case {
        parts.push("ci".to_string());
    }
    if app.filters.regex {
        parts.push("regex".to_string());
    }
    if !app.filters.ext.is_empty() {
        parts.push(format!("ext={}", app.filters.ext.join(",")));
    }
    if app.filters.hidden {
        parts.push("hidden".to_string());
    }
    if app.filters.no_ignore {
        parts.push("no-ignore".to_string());
    }
    if app.filters.follow {
        parts.push("follow".to_string());
    }
    if app.filters.global {
        parts.push("global".to_string());
    }
    if parts.is_empty() {
        "flags: none".to_string()
    } else {
        format!("flags: {}", parts.join(" "))
    }
}

fn render_status(frame: &mut Frame, area: Rect, app: &App) {
    let (strategy, elapsed, limit_reached) = match &app.status {
        StatusState::Done(summary) => (
            summary.mode.as_str().to_string(),
            format!("{:.1} ms", summary.elapsed.as_secs_f64() * 1000.0),
            summary.limit_reached,
        ),
        _ => ("-".to_string(), "-".to_string(), false),
    };
    let count = app.results.len();
    let noun = if count == 1 { "result" } else { "results" };
    let mut text = format!("{count} {noun}");
    if limit_reached {
        text.push_str(" (limit reached)");
    }
    text.push_str(&format!(
        " | {strategy} | {elapsed} | {} | {}",
        target_label(app.filters.target),
        flags_string(app)
    ));
    if matches!(app.status, StatusState::Searching) {
        text.push_str(" | [searching…]");
    }
    if !app.warnings.is_empty() {
        let count = app.warnings.len();
        text.push_str(&format!(
            " | {count} warning{}",
            if count == 1 { "" } else { "s" }
        ));
    }
    if let StatusState::Error(message) = &app.status {
        text.push_str(&format!(
            " | error: {}",
            escape_display(message.as_bytes(), Some(ESCAPE_TAB_WIDTH))
        ));
    }
    let style = match &app.status {
        StatusState::Error(_) => Style::new().bg(Color::DarkGray).fg(Color::Red),
        _ => Style::new().bg(Color::DarkGray).fg(Color::White),
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(format!(" {text}"), style))),
        area,
    );
}

// ── Help overlay ────────────────────────────────────────────────────────────

const HELP_ENTRIES: &[(&str, &str)] = &[
    ("Enter", "open in editor / scope into directory"),
    ("Esc", "clear query / cancel prompt / close help"),
    ("Tab", "toggle preview panel"),
    ("↑ / ↓, Ctrl+P / Ctrl+N", "move selection"),
    ("PgUp / PgDn, Ctrl+U / Ctrl+D", "move 15 rows"),
    ("Ctrl+F", "cycle target: content → file → dir → fuzzy"),
    ("Ctrl+R", "toggle regex (fuzzy → content first)"),
    ("Ctrl+T", "toggle ignore-case"),
    ("Ctrl+G", "toggle global scope"),
    ("Ctrl+E", "edit extension filter (ext> php,ts)"),
    ("Ctrl+K", "toggle hidden files"),
    ("Ctrl+O", "refresh search"),
    ("Ctrl+W", "reset filters to initial values"),
    ("F1", "toggle this help"),
    ("Ctrl+C", "quit"),
];

fn render_help(frame: &mut Frame, area: Rect) {
    let width = area.width.saturating_sub(4).clamp(20, 72).min(area.width);
    let height = area.height.saturating_sub(2).clamp(3, 20).min(area.height);
    if width == 0 || height == 0 {
        return;
    }
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let popup = Rect {
        x,
        y,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(HELP_ENTRIES.len() + 1);
    lines.push(Line::from(Span::styled(
        " seek — keys",
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));
    for (key, action) in HELP_ENTRIES {
        lines.push(Line::from(vec![
            Span::styled(format!(" {key:<30}"), Style::new().fg(Color::Yellow)),
            Span::raw(format!(" {action}")),
        ]));
    }
    let block = Block::bordered()
        .title(" Help ")
        .border_style(Style::new().fg(Color::Cyan))
        .style(Style::new().bg(Color::Black));
    let paragraph = Paragraph::new(Text::from(lines))
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, popup);
}
