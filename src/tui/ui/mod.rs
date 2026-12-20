//! Pure TUI rendering (architecture §9).
//!
//! [`render`] takes `&App` and never mutates state. All file text, paths and
//! messages pass through [`escape_display`](crate::output::escape_display) before becoming ratatui spans, so
//! raw terminal control bytes are never emitted.
//!
//! Rendering is width-aware: rows elide long paths from the left, content rows
//! fall back to a two-line layout when the path, `:line:col:` and snippet do
//! not fit together, the status bar leads with transient state and truncates
//! the flags list instead of clipping its tail, and the help/warnings overlays
//! scroll. `NO_COLOR` disables all colors (see [`Theme`]) while selection
//! markers and attribute highlights (reverse/bold/underline) remain.

mod header;
mod overlays;
mod preview;
mod results;
mod status;
mod text;
mod theme;

pub use overlays::{HELP_ENTRIES, HELP_ENTRY_COUNT};
pub use theme::Theme;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use crate::tui::app::{App, StatusState};

use header::render_header;
use overlays::{render_help, render_warnings};
use results::render_body;
use status::render_status;
use text::{ellipsize_tail, escape_text, wrap_plain};
use theme::error_style;

// ── Render entry points ─────────────────────────────────────────────────────

/// Render the whole application into `frame` using the environment theme
/// (`NO_COLOR` disables colors).
pub fn render(frame: &mut Frame, app: &App) {
    render_themed(frame, app, &Theme::from_env());
}

/// Render the whole application with an explicit [`Theme`] (used by tests to
/// exercise colored and `NO_COLOR` modes deterministically).
pub fn render_themed(frame: &mut Frame, app: &App, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let banner_lines: Vec<String> = match &app.status {
        StatusState::Error(message) if !app.results.is_empty() => {
            error_display_lines(message, area.width as usize, "error: ")
        }
        _ => Vec::new(),
    };
    let max_banner = (area.height.saturating_sub(3)) as usize;
    let banner_height = banner_lines.len().min(max_banner).min(3);
    let mut constraints = vec![Constraint::Length(1)];
    if banner_height > 0 && area.height >= 4 {
        constraints.push(Constraint::Length(banner_height as u16));
    }
    constraints.push(Constraint::Min(1));
    constraints.push(Constraint::Length(1));
    let chunks = Layout::vertical(constraints).split(area);
    render_header(frame, chunks[0], app, theme);
    let body_idx = if banner_height > 0 && area.height >= 4 {
        render_error_banner(frame, chunks[1], &banner_lines, banner_height, theme);
        2usize
    } else {
        1usize
    };
    render_body(frame, chunks[body_idx], app, theme);
    render_status(frame, chunks[body_idx + 1], app, theme);
    if app.show_warnings {
        render_warnings(frame, area, app, theme);
    }
    if app.show_help {
        render_help(frame, area, app, theme);
    }
}

fn render_error_banner(
    frame: &mut Frame,
    area: Rect,
    lines: &[String],
    height: usize,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = area.width as usize;
    let mut text: Vec<Line<'static>> = Vec::with_capacity(height);
    for (idx, raw) in lines.iter().take(height).enumerate() {
        let mut line = raw.clone();
        if idx + 1 == height && lines.len() > height {
            line = ellipsize_tail(&format!("{} …", line.trim_end()), width);
        }
        text.push(Line::from(Span::styled(line, error_style(theme))));
    }
    frame.render_widget(Paragraph::new(Text::from(text)), area);
}

/// Split a (possibly multi-line) error message into escaped, wrapped display
/// lines. Each source line is escaped independently; control characters never
/// reach the buffer.
pub(super) fn error_display_lines(message: &str, width: usize, prefix: &str) -> Vec<String> {
    let width = width.max(1);
    let mut out: Vec<String> = Vec::new();
    let trimmed = message.trim_end_matches('\n');
    for (idx, raw) in trimmed.split('\n').enumerate() {
        let escaped = escape_text(raw);
        let text = if idx == 0 {
            format!("{prefix}{escaped}")
        } else {
            escaped
        };
        if text.is_empty() {
            out.push(String::new());
            continue;
        }
        out.extend(wrap_plain(&text, width));
    }
    if out.is_empty() {
        out.push(prefix.trim_end().to_string());
    }
    out
}
