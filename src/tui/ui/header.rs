//! Header (query/prompt input) rendering.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::app::App;

use super::text::{escape_text, split_at_cursor, str_width, take_prefix_width, take_suffix_width};
use super::theme::{Theme, accent_style, warning_style};

// ── Header ──────────────────────────────────────────────────────────────────

/// Window the query/prompt text around the cursor so the cursor block stays
/// visible. Returns `(leading_ellipsis, before_shown, after_shown)`.
fn window_before_after(before: &str, after: &str, avail: usize) -> (bool, String, String) {
    if avail == 0 {
        return (false, String::new(), String::new());
    }
    let budget = avail.saturating_sub(1); // reserve one cell for the cursor
    let bw = str_width(before);
    let aw = str_width(after);
    if bw + aw <= budget {
        return (false, before.to_string(), after.to_string());
    }
    if bw <= budget {
        let rest = budget - bw;
        let after_shown = if aw <= rest {
            after.to_string()
        } else if rest <= 1 {
            String::new()
        } else {
            let mut shown = take_prefix_width(after, rest - 1);
            shown.push('…');
            shown
        };
        return (false, before.to_string(), after_shown);
    }
    // The cursor is past what fits: show the tail of `before` with a leading
    // ellipsis.
    if budget == 0 {
        return (false, String::new(), String::new());
    }
    if budget == 1 {
        return (true, String::new(), String::new());
    }
    let tail = take_suffix_width(before, budget - 1);
    (true, tail, String::new())
}

pub(super) fn render_header(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = area.width as usize;
    if app.input.prompt.is_some() {
        let label = "ext> ";
        let label_w = str_width(label);
        let hint = "  ⏎ apply · Esc cancel";
        let hint_w = str_width(hint);
        let show_hint = width >= label_w + hint_w + 12;
        let text_avail = if show_hint {
            width - label_w - hint_w
        } else {
            width.saturating_sub(label_w)
        };
        let (before, after) = split_at_cursor(&app.input.prompt_text, app.input.prompt_cursor);
        let before_esc = escape_text(before);
        let after_esc = escape_text(after);
        let (leading, before_shown, after_shown) =
            window_before_after(&before_esc, &after_esc, text_avail);
        let mut spans = vec![Span::styled(label, warning_style(theme))];
        if leading {
            spans.push(Span::raw("…"));
        }
        spans.push(Span::raw(before_shown));
        spans.push(Span::styled("█", warning_style(theme)));
        spans.push(Span::raw(after_shown));
        if show_hint {
            spans.push(Span::styled(hint, Style::new()));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }
    let label = "> ";
    let label_w = str_width(label);
    let text_avail = width.saturating_sub(label_w);
    let (before, after) = split_at_cursor(&app.input.text, app.input.cursor);
    let before_esc = escape_text(before);
    let after_esc = escape_text(after);
    let (leading, before_shown, after_shown) =
        window_before_after(&before_esc, &after_esc, text_avail);
    let mut spans = vec![Span::styled(label, accent_style(theme))];
    if leading {
        spans.push(Span::raw("…"));
    }
    spans.push(Span::raw(before_shown));
    spans.push(Span::styled("█", accent_style(theme)));
    spans.push(Span::raw(after_shown));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
