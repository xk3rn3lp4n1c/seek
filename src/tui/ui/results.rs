//! Body layout and result list rendering.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use crate::tui::app::{App, ResultRow, RowKind, StatusState};

use super::error_display_lines;
use super::preview::render_preview;
use super::text::{
    MIN_LAYOUT_WIDTH, SELECT_MARKER_WIDTH, elide_left, ellipsize_tail, escape_text, str_width,
    window_text_ranges, wrap_plain,
};
use super::theme::{
    Theme, accent_style, error_style, fuzzy_match_style, match_style, panel_block, path_style,
    pos_style, selected_patch, snippet_style,
};

// ── Body ────────────────────────────────────────────────────────────────────

pub(super) fn render_body(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let show_preview = app.preview_enabled && area.width >= 80;
    if show_preview {
        let chunks = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(area);
        render_results(frame, chunks[0], app, theme);
        render_preview(frame, chunks[1], app, theme);
    } else {
        render_results(frame, area, app, theme);
    }
}

// ── Results ─────────────────────────────────────────────────────────────────

pub(super) fn render_results(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let total = app.results.len();
    let title = if total == 0 {
        " Results ".to_string()
    } else {
        format!(" Results {}/{} ", app.selected.min(total - 1) + 1, total)
    };
    let block = panel_block(title, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let height = inner.height as usize;
    let width = inner.width as usize;
    if total == 0 {
        let lines = empty_state_lines(app, width, theme);
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);
        return;
    }

    let mut top = app.scroll.min(total - 1);
    if app.selected < top {
        top = app.selected;
    }
    // Keep the whole selected row visible when rows are two lines tall.
    while top < app.selected {
        let used: usize = (top..=app.selected)
            .map(|idx| row_height(&app.results[idx], width))
            .sum();
        if used <= height {
            break;
        }
        top += 1;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    for idx in top..total {
        let selected = idx == app.selected;
        let row_lines = result_lines(&app.results[idx], selected, width, theme);
        if lines.len() + row_lines.len() > height {
            if lines.is_empty() && selected {
                lines.extend(row_lines.into_iter().take(height));
            }
            break;
        }
        lines.extend(row_lines);
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn empty_state_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    match &app.status {
        StatusState::Searching => vec![Line::from(Span::styled("Searching…", accent_style(theme)))],
        StatusState::Error(err) => error_display_lines(err, width, "Error: ")
            .into_iter()
            .map(|text| Line::from(Span::styled(text, error_style(theme))))
            .collect(),
        StatusState::Done(_) => {
            wrap_plain("No results — Ctrl+W reset · Ctrl+G global · F1 help", width)
                .into_iter()
                .map(|text| Line::from(Span::raw(text)))
                .collect()
        }
        StatusState::Idle => wrap_plain("Type a query to search. F1 for help.", width)
            .into_iter()
            .map(|text| Line::from(Span::raw(text)))
            .collect(),
    }
}

fn suffix_text(row: &ResultRow) -> String {
    format!(":{}:{}:", row.line.unwrap_or(0), row.col.unwrap_or(0))
}

fn content_fits_single(row: &ResultRow, avail: usize) -> bool {
    let suffix = suffix_text(row);
    let suffix_w = str_width(&suffix);
    let snip_w = row.snippet.as_ref().map_or(0, |view| str_width(&view.text));
    if suffix_w + snip_w > avail {
        return false;
    }
    let budget = avail - suffix_w - snip_w;
    let path = escape_text(&row.display);
    if str_width(&path) <= budget {
        return true;
    }
    let basename = row.display.rsplit('/').next().unwrap_or(&row.display);
    let min_path = str_width(&escape_text(basename)) + 1; // `…basename`
    budget >= min_path
}

fn row_height(row: &ResultRow, width: usize) -> usize {
    if width < MIN_LAYOUT_WIDTH || row.kind != RowKind::Content {
        return 1;
    }
    if content_fits_single(row, width.saturating_sub(SELECT_MARKER_WIDTH)) {
        1
    } else {
        2
    }
}

fn selected_marker(selected: bool) -> &'static str {
    if selected { "▸ " } else { "  " }
}

fn pad_line(mut spans: Vec<Span<'static>>, selected: bool, width: usize) -> Vec<Span<'static>> {
    if selected {
        let used: usize = spans.iter().map(Span::width).sum();
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), selected_patch(true)));
        }
    }
    spans
}

fn result_lines(
    row: &ResultRow,
    selected: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let marker = selected_marker(selected);
    let patch = selected_patch(selected);
    let marker_span = || Span::styled(marker.to_string(), accent_style(theme).patch(patch));
    if width < MIN_LAYOUT_WIDTH {
        let text = match row.kind {
            RowKind::Content => format!(
                "{}:{}:{}",
                escape_text(&row.display),
                row.line.unwrap_or(0),
                row.col.unwrap_or(0)
            ),
            RowKind::Dir => format!("{}/", escape_text(&row.display)),
            _ => escape_text(&row.display),
        };
        return vec![Line::from(Span::styled(
            ellipsize_tail(&text, width),
            path_style(theme).patch(patch),
        ))];
    }
    let avail = width.saturating_sub(SELECT_MARKER_WIDTH);
    match row.kind {
        RowKind::Content => {
            let escaped_path = escape_text(&row.display);
            let suffix = suffix_text(row);
            let suffix_w = str_width(&suffix);
            let (snip_text, snip_ranges): (&str, &[(u32, u32)]) = match &row.snippet {
                Some(view) => (view.text.as_str(), view.ranges.as_slice()),
                None => ("", &[]),
            };
            if content_fits_single(row, avail) {
                let snip_w = str_width(snip_text);
                let budget = avail.saturating_sub(suffix_w + snip_w);
                let path_part = elide_left(&escaped_path, budget);
                let mut spans = vec![
                    marker_span(),
                    Span::styled(path_part, path_style(theme).patch(patch)),
                    Span::styled(suffix, pos_style(theme).patch(patch)),
                ];
                spans.extend(snippet_spans(snip_text, snip_ranges, patch, theme));
                vec![Line::from(pad_line(spans, selected, width))]
            } else {
                let path_budget = avail.saturating_sub(suffix_w);
                let path_part = elide_left(&escaped_path, path_budget);
                let mut first = vec![marker_span()];
                if !path_part.is_empty() {
                    first.push(Span::styled(path_part, path_style(theme).patch(patch)));
                }
                first.push(Span::styled(suffix, pos_style(theme).patch(patch)));
                let first_line = Line::from(pad_line(first, selected, width));
                let (win_text, win_ranges) = window_text_ranges(snip_text, snip_ranges, avail);
                let mut second = vec![Span::styled("  ".to_string(), patch)];
                second.extend(snippet_spans(&win_text, &win_ranges, patch, theme));
                let second_line = Line::from(pad_line(second, selected, width));
                vec![first_line, second_line]
            }
        }
        RowKind::File => {
            let escaped = escape_text(&row.display);
            let spans = vec![
                marker_span(),
                Span::styled(elide_left(&escaped, avail), path_style(theme).patch(patch)),
            ];
            vec![Line::from(pad_line(spans, selected, width))]
        }
        RowKind::Dir => {
            let escaped = format!("{}/", escape_text(&row.display));
            let spans = vec![
                marker_span(),
                Span::styled(elide_left(&escaped, avail), path_style(theme).patch(patch)),
            ];
            vec![Line::from(pad_line(spans, selected, width))]
        }
        RowKind::Fuzzy => {
            let mut spans = vec![marker_span()];
            spans.extend(fuzzy_spans(
                &row.display,
                &row.positions,
                row.is_dir,
                patch,
                theme,
            ));
            vec![Line::from(pad_line(spans, selected, width))]
        }
    }
}

fn snippet_spans(
    text: &str,
    ranges: &[(u32, u32)],
    patch: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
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
            match_style(theme).patch(patch),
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

fn flush_fuzzy_run(
    spans: &mut Vec<Span<'static>>,
    run: &mut String,
    matched: bool,
    patch: Style,
    theme: &Theme,
) {
    if run.is_empty() {
        return;
    }
    let style = if matched {
        fuzzy_match_style(theme).patch(patch)
    } else {
        path_style(theme).patch(patch)
    };
    spans.push(Span::styled(std::mem::take(run), style));
}

fn fuzzy_spans(
    display: &str,
    positions: &[u32],
    is_dir: bool,
    patch: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_matched: Option<bool> = None;
    for (idx, ch) in display.chars().enumerate() {
        let matched = positions.binary_search(&(idx as u32)).is_ok();
        if run_matched != Some(matched) {
            if let Some(previous) = run_matched {
                flush_fuzzy_run(&mut spans, &mut run, previous, patch, theme);
            }
            run_matched = Some(matched);
        }
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        run.push_str(&escape_text(encoded));
    }
    if let Some(previous) = run_matched {
        flush_fuzzy_run(&mut spans, &mut run, previous, patch, theme);
    }
    if is_dir {
        spans.push(Span::styled(
            "/".to_string(),
            path_style(theme).patch(patch),
        ));
    }
    spans
}
