//! Preview panel rendering.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use crate::tui::app::{App, PreviewState};
use crate::tui::worker::PREVIEW_MAX_ENTRIES;

use super::error_display_lines;
use super::text::{
    elide_left, ellipsize_tail, escape_path, escape_text, str_width, window_text_ranges,
};
use super::theme::{Theme, accent_style, error_style, match_style, panel_block, secondary_style};

// ── Preview ─────────────────────────────────────────────────────────────────

/// Build a panel title `" {prefix}{path}{suffix} "` that fits inside a panel
/// of `width` cells (borders included), left-eliding the path while keeping
/// the `prefix` and `suffix` (for example ` (12 lines, truncated)`).
fn path_title(prefix: &str, path: &str, suffix: &str, width: usize) -> String {
    let inner = width.saturating_sub(2).max(1);
    let base_w = str_width(prefix) + str_width(suffix);
    let path_w = str_width(path);
    let basename_w = str_width(path.rsplit('/').next().unwrap_or(path));
    for &(pad, lead, trail) in &[(2usize, 1usize, 1usize), (1, 1, 0), (0, 0, 0)] {
        if inner < pad + base_w {
            continue;
        }
        let budget = inner - pad - base_w;
        let keep_basename = path_w <= budget || budget > basename_w;
        if !keep_basename {
            continue;
        }
        let path_part = if path_w <= budget {
            path.to_string()
        } else {
            elide_left(path, budget)
        };
        let text = format!(
            "{}{prefix}{path_part}{suffix}{}",
            " ".repeat(lead),
            " ".repeat(trail)
        );
        if str_width(&text) <= inner {
            return text;
        }
    }
    let core = format!("{prefix}{suffix}");
    format!(" {}", ellipsize_tail(core.trim(), inner.saturating_sub(1)))
}

fn preview_title(state: &PreviewState, width: usize) -> String {
    match state {
        PreviewState::Empty => " Preview ".to_string(),
        PreviewState::Loading { path } => {
            path_title("Preview: ", &escape_path(path), " (loading…)", width)
        }
        PreviewState::File {
            path,
            lines,
            truncated,
            ..
        } => {
            let suffix = format!(
                " ({} lines{})",
                lines.len(),
                if *truncated { ", truncated" } else { "" }
            );
            path_title("", &escape_path(path), &suffix, width)
        }
        PreviewState::Dir { path, entries } => {
            let path = format!("{}/", escape_path(path));
            let suffix = format!(
                " ({} entries{})",
                entries.len(),
                if entries.len() >= PREVIEW_MAX_ENTRIES {
                    ", truncated"
                } else {
                    ""
                }
            );
            path_title("", &path, &suffix, width)
        }
        PreviewState::Binary { path, size } => path_title(
            "",
            &escape_path(path),
            &format!(" (binary, {size} bytes)"),
            width,
        ),
        PreviewState::Error(_) => " Preview error ".to_string(),
    }
}

pub(super) fn render_preview(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = panel_block(preview_title(&app.preview, area.width as usize), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let height = inner.height as usize;
    let width = inner.width as usize;
    let lines: Vec<Line<'static>> = match &app.preview {
        PreviewState::Empty => vec![Line::from(Span::styled(
            "No preview",
            secondary_style(theme),
        ))],
        PreviewState::Loading { .. } => {
            vec![Line::from(Span::styled("Loading…", secondary_style(theme)))]
        }
        PreviewState::Error(message) => error_display_lines(message, width, "Error: ")
            .into_iter()
            .map(|text| Line::from(Span::styled(text, error_style(theme))))
            .collect(),
        PreviewState::Binary { size, .. } => vec![Line::from(Span::styled(
            ellipsize_tail(
                &format!("Binary file ({size} bytes) — preview unavailable"),
                width,
            ),
            secondary_style(theme),
        ))],
        PreviewState::Dir { entries, .. } => {
            if entries.is_empty() {
                vec![Line::from(Span::styled(
                    "(empty directory)",
                    secondary_style(theme),
                ))]
            } else {
                let truncated = entries.len() >= PREVIEW_MAX_ENTRIES;
                let content_height = if truncated && height > 1 {
                    height - 1
                } else {
                    height
                };
                let mut out: Vec<Line<'static>> = entries
                    .iter()
                    .take(content_height)
                    .map(|name| Line::from(Span::raw(ellipsize_tail(&escape_text(name), width))))
                    .collect();
                if truncated && height > 1 {
                    out.push(Line::from(Span::styled(
                        "… (truncated)",
                        secondary_style(theme),
                    )));
                }
                out
            }
        }
        PreviewState::File {
            lines: file_lines,
            highlight_line,
            ranges,
            truncated,
            ..
        } => file_preview_lines(
            file_lines,
            *highlight_line,
            ranges,
            *truncated,
            height,
            width,
            theme,
        ),
    };
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn file_preview_lines(
    lines: &[String],
    highlight_line: Option<u64>,
    ranges: &[(u32, u32)],
    truncated: bool,
    height: usize,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if height == 0 {
        return Vec::new();
    }
    if lines.is_empty() {
        return vec![Line::from(Span::styled(
            "(empty file)",
            secondary_style(theme),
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
    let content_width = width.saturating_sub(number_width + 1);

    let mut out: Vec<Line<'static>> = Vec::with_capacity(height);
    for (idx, raw) in lines.iter().enumerate().take(end).skip(start) {
        let line_no = idx + 1;
        let is_highlight = highlight_idx == Some(idx);
        let base = if is_highlight {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new()
        };
        let number_style = if is_highlight {
            accent_style(theme).patch(base)
        } else {
            secondary_style(theme)
        };
        let prefix = Span::styled(
            format!("{:>width$} ", line_no, width = number_width),
            number_style,
        );
        let text = escape_text(raw);
        let mut spans: Vec<Span<'static>> = vec![prefix];
        if is_highlight && !ranges.is_empty() {
            let (win, win_ranges) = window_text_ranges(&text, ranges, content_width);
            spans.extend(preview_range_spans(&win, &win_ranges, base, theme));
        } else if is_highlight {
            let (win, _) = window_text_ranges(&text, &[], content_width);
            spans.push(Span::styled(win, Style::new().patch(base)));
        } else {
            let (win, _) = window_text_ranges(&text, &[], content_width);
            spans.push(Span::styled(win, Style::new()));
        }
        out.push(Line::from(spans));
    }
    if truncated && height > 1 {
        out.push(Line::from(Span::styled(
            "… (truncated)",
            secondary_style(theme),
        )));
    }
    out
}

fn preview_range_spans(
    text: &str,
    ranges: &[(u32, u32)],
    base: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor = 0usize;
    let normal = Style::new().patch(base);
    let matched = match_style(theme).patch(base);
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
