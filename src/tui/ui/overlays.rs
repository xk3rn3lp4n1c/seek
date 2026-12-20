//! Help and warnings overlays.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::tui::app::App;

use super::text::{ellipsize_tail, escape_text, str_width, wrap_words};
use super::theme::{Theme, warning_style};

// ── Help overlay ────────────────────────────────────────────────────────────

/// Help overlay rows: `(key, action)`. Keep key strings short and actions
/// under ~40 chars so a row fits on one line at 70 columns.
pub const HELP_ENTRIES: &[(&str, &str)] = &[
    ("Enter", "open file in editor / scope into dir"),
    ("Esc", "close overlay/prompt or clear query"),
    ("Tab", "toggle preview panel (needs ≥80 cols)"),
    ("↑/↓, Ctrl+P/N", "move selection"),
    ("PgUp/PgDn, Ctrl+U/D", "move 15 rows"),
    ("Left/Right, Home/End", "move query cursor"),
    ("Delete", "delete character under cursor"),
    ("Ctrl+F", "cycle target: content/file/dir/fuzzy"),
    ("Ctrl+R", "toggle regex (fuzzy → content)"),
    ("Ctrl+T", "toggle ignore-case"),
    ("Ctrl+G", "toggle global scope"),
    ("Ctrl+B", "back to previous/base scope"),
    ("Ctrl+E", "ext filter (ext> php,ts; Enter apply)"),
    ("Ctrl+K", "toggle hidden files"),
    ("Ctrl+O", "refresh search"),
    ("Ctrl+W", "reset filters and scope to CLI values"),
    ("Note", "preview pane appears at ≥80 columns"),
    ("Note", "local scope unless global is on"),
    ("F1", "toggle this help"),
    ("F2", "view collected warnings"),
    ("Ctrl+C", "quit"),
];

/// Number of entries in [`HELP_ENTRIES`] (used to clamp overlay scrolling).
pub const HELP_ENTRY_COUNT: usize = HELP_ENTRIES.len();

fn popup_rect(area: Rect, max_width: u16, max_height: u16) -> Option<Rect> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let width = area
        .width
        .saturating_sub(4)
        .clamp(20, max_width)
        .min(area.width);
    let height = area
        .height
        .saturating_sub(2)
        .clamp(3, max_height)
        .min(area.height);
    if width == 0 || height == 0 {
        return None;
    }
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

fn overlay_footer(
    first: usize,
    last: usize,
    total: usize,
    more_below: bool,
    scrolled: bool,
) -> String {
    let hint = match (scrolled, more_below) {
        (true, true) => "↑↓ more",
        (false, true) => "↓ more",
        (true, false) => "↑ more",
        (false, false) => "all shown",
    };
    format!(" {}-{}/{} · {} · Esc/F1", first + 1, last + 1, total, hint)
}

pub(super) fn render_help(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let Some(popup) = popup_rect(area, 84, 28) else {
        return;
    };
    frame.render_widget(Clear, popup);
    let border_style = if theme.color {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new()
    };
    let block = Block::bordered().title(" Help ").border_style(border_style);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let inner_w = inner.width as usize;
    let inner_h = inner.height as usize;
    let total = HELP_ENTRIES.len();
    let scroll = app.help_scroll.min(total.saturating_sub(1));
    let key_col = if inner_w >= 50 {
        20usize
    } else {
        12usize.min(inner_w.saturating_sub(4).max(4))
    };
    let action_w = inner_w.saturating_sub(key_col + 2).max(1);
    let has_footer = inner_h >= 2;
    let content_h = if has_footer { inner_h - 1 } else { inner_h };
    let key_style = warning_style(theme);
    let all_chunks: Vec<Vec<String>> = HELP_ENTRIES
        .iter()
        .map(|(_, action)| wrap_words(action, action_w))
        .collect();

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut last_shown = scroll;
    for idx in scroll..total {
        if lines.len() >= content_h {
            break;
        }
        let (key, _) = HELP_ENTRIES[idx];
        let key_text = ellipsize_tail(key, key_col);
        let chunks = &all_chunks[idx];
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            if lines.len() >= content_h {
                break;
            }
            if chunk_idx == 0 {
                let pad = key_col.saturating_sub(str_width(&key_text));
                lines.push(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(key_text.clone(), key_style),
                    Span::raw(" ".repeat(pad + 1)),
                    Span::raw(chunk.clone()),
                ]));
            } else {
                lines.push(Line::from(Span::raw(format!(
                    "{}{}",
                    " ".repeat(key_col + 2),
                    chunk
                ))));
            }
            last_shown = idx;
        }
    }
    if has_footer {
        let footer = overlay_footer(
            scroll,
            last_shown,
            total,
            last_shown + 1 < total,
            scroll > 0,
        );
        lines.push(Line::from(Span::styled(
            ellipsize_tail(&footer, inner_w),
            Style::new().add_modifier(Modifier::BOLD),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

// ── Warnings overlay ────────────────────────────────────────────────────────

pub(super) fn render_warnings(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let Some(popup) = popup_rect(area, 84, 28) else {
        return;
    };
    frame.render_widget(Clear, popup);
    let border_style = if theme.color {
        Style::new().fg(Color::Yellow)
    } else {
        Style::new()
    };
    let title = format!(" Warnings ({}) ", app.warnings.len());
    let block = Block::bordered()
        .title(Line::from(title).style(warning_style(theme)))
        .border_style(border_style);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let inner_w = inner.width as usize;
    let inner_h = inner.height as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.warnings.is_empty() {
        lines.push(Line::from(Span::raw("No warnings")));
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);
        return;
    }
    let total = app.warnings.len();
    let scroll = app.warnings_scroll.min(total - 1);
    let has_footer = inner_h >= 2;
    let content_h = if has_footer { inner_h - 1 } else { inner_h };
    let msg_w = inner_w.saturating_sub(3).max(1);
    let mut last_shown = scroll;
    for idx in scroll..total {
        if lines.len() >= content_h {
            break;
        }
        let msg = escape_text(&app.warnings[idx]);
        let chunks = wrap_words(&msg, msg_w);
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            if lines.len() >= content_h {
                break;
            }
            let text = if chunk_idx == 0 {
                format!(" • {chunk}")
            } else {
                format!("   {chunk}")
            };
            lines.push(Line::from(Span::raw(ellipsize_tail(&text, inner_w))));
            last_shown = idx;
        }
    }
    if has_footer {
        let footer = overlay_footer(
            scroll,
            last_shown,
            total,
            last_shown + 1 < total,
            scroll > 0,
        )
        .replace("Esc/F1", "Esc/F2");
        lines.push(Line::from(Span::styled(
            ellipsize_tail(&footer, inner_w),
            Style::new().add_modifier(Modifier::BOLD),
        )));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}
