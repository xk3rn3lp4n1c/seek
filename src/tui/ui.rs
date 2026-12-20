//! Pure TUI rendering (architecture §9).
//!
//! [`render`] takes `&App` and never mutates state. All file text, paths and
//! messages pass through [`escape_display`] before becoming ratatui spans, so
//! raw terminal control bytes are never emitted.
//!
//! Rendering is width-aware: rows elide long paths from the left, content rows
//! fall back to a two-line layout when the path, `:line:col:` and snippet do
//! not fit together, the status bar leads with transient state and truncates
//! the flags list instead of clipping its tail, and the help/warnings overlays
//! scroll. `NO_COLOR` disables all colors (see [`Theme`]) while selection
//! markers and attribute highlights (reverse/bold/underline) remain.

use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::config::DEFAULT_MAX_FILE_SIZE;
use crate::output::escape_display;
use crate::search::Target;

use super::app::{App, PreviewState, ResultRow, RowKind, StatusState};
use super::worker::PREVIEW_MAX_ENTRIES;

const ESCAPE_TAB_WIDTH: usize = 4;
/// Width of the selection marker (`▸ ` or two spaces) at the start of a row.
const SELECT_MARKER_WIDTH: usize = 2;
/// Content rows narrower than this are rendered as a single truncated line.
const MIN_LAYOUT_WIDTH: usize = 6;

// ── Theme ───────────────────────────────────────────────────────────────────

/// Color/attribute policy for rendering.
///
/// When `color` is false (the `NO_COLOR` environment variable is present) no
/// foreground/background colors are emitted; the UI relies on attributes
/// (bold, reverse, underline) and the `▸` selection marker instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub color: bool,
}

impl Theme {
    /// Build a theme from whether `NO_COLOR` is present (presence-based).
    pub fn from_no_color(no_color_set: bool) -> Self {
        Self {
            color: !no_color_set,
        }
    }

    /// Read `NO_COLOR` from the process environment (presence-based, including
    /// an empty value).
    pub fn from_env() -> Self {
        Self::from_no_color(std::env::var_os("NO_COLOR").is_some())
    }

    /// Colored theme (default when `NO_COLOR` is unset).
    pub fn colored() -> Self {
        Self { color: true }
    }

    /// Plain theme (attributes + markers only, no colors).
    pub fn plain() -> Self {
        Self { color: false }
    }

    /// Apply `color` + `modifier` when colors are allowed, otherwise only
    /// `modifier`.
    fn paint(self, color: Color, modifier: Modifier) -> Style {
        let style = Style::new().add_modifier(modifier);
        if self.color { style.fg(color) } else { style }
    }
}

fn path_style(theme: &Theme) -> Style {
    theme.paint(Color::Cyan, Modifier::BOLD)
}

fn pos_style(theme: &Theme) -> Style {
    theme.paint(Color::Green, Modifier::BOLD)
}

/// Snippet text keeps the terminal's default foreground (no `DIM`, no gray)
/// so it stays readable on both light and dark terminals.
fn snippet_style() -> Style {
    Style::new()
}

/// Matched text: red+bold+underline when colors are enabled, bold+underline
/// (visible on any background and under selection) when `NO_COLOR` is set.
fn match_style(theme: &Theme) -> Style {
    theme.paint(Color::Red, Modifier::BOLD | Modifier::UNDERLINED)
}

fn fuzzy_match_style(theme: &Theme) -> Style {
    theme.paint(Color::Yellow, Modifier::BOLD | Modifier::UNDERLINED)
}

fn error_style(theme: &Theme) -> Style {
    theme.paint(Color::LightRed, Modifier::BOLD)
}

fn warning_style(theme: &Theme) -> Style {
    theme.paint(Color::Yellow, Modifier::BOLD)
}

fn accent_style(theme: &Theme) -> Style {
    theme.paint(Color::Cyan, Modifier::BOLD)
}

fn secondary_style(theme: &Theme) -> Style {
    theme.paint(Color::Gray, Modifier::empty())
}

fn selected_patch(selected: bool) -> Style {
    if selected {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new()
    }
}

// ── Width helpers ───────────────────────────────────────────────────────────

fn str_width(text: &str) -> usize {
    Span::raw(text).width()
}

fn char_width(ch: char) -> usize {
    let mut buf = [0u8; 4];
    let encoded: &str = ch.encode_utf8(&mut buf);
    Span::raw(encoded).width()
}

fn take_prefix_width(text: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = char_width(ch);
        if used + w > max_width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

fn take_suffix_width(text: &str, max_width: usize) -> String {
    let mut chars: Vec<char> = Vec::new();
    let mut used = 0usize;
    for ch in text.chars().rev() {
        let w = char_width(ch);
        if used + w > max_width {
            break;
        }
        used += w;
        chars.push(ch);
    }
    chars.reverse();
    chars.into_iter().collect()
}

fn ellipsize_tail(text: &str, max_width: usize) -> String {
    if str_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out = take_prefix_width(text, max_width - 1);
    out.push('…');
    out
}

fn ellipsize_middle(text: &str, max_width: usize) -> String {
    if str_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    if max_width == 2 {
        return format!("{}…", take_prefix_width(text, 1));
    }
    let left_budget = (max_width - 1) / 2;
    let right_budget = max_width - 1 - left_budget;
    let left = take_prefix_width(text, left_budget);
    let right = take_suffix_width(text, right_budget);
    format!("{left}…{right}")
}

/// Left-elide `text` to `max_width` cells, keeping the tail. Paths are cut at
/// a `/` boundary (`…/components/TicketController.php`); when the last
/// component itself is too long it becomes `…basename` or a tail slice.
fn elide_left(text: &str, max_width: usize) -> String {
    if str_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    for (idx, _) in text.match_indices('/') {
        let tail = &text[idx + 1..];
        if 2 + str_width(tail) <= max_width {
            return format!("…/{tail}");
        }
    }
    let basename = text.rsplit('/').next().unwrap_or(text);
    if str_width(basename) < max_width {
        return format!("…{basename}");
    }
    let mut out = String::from("…");
    out.push_str(&take_suffix_width(text, max_width - 1));
    out
}

/// Wrap plain (already escaped, single-line) text into chunks of at most
/// `width` display cells. Never splits mid-char; a wide char wider than the
/// pane is still emitted on its own line.
fn wrap_plain(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = char_width(ch);
        if used + w > width && !current.is_empty() {
            out.push(std::mem::take(&mut current));
            used = 0;
        }
        current.push(ch);
        used += w;
    }
    if !current.is_empty() || out.is_empty() {
        out.push(current);
    }
    out
}

/// Word-wrap plain text into lines of at most `width` cells (long words are
/// hard-split).
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_w = 0usize;
    for word in text.split_whitespace() {
        let word_w = str_width(word);
        if word_w > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_w = 0;
            }
            for ch in word.chars() {
                let w = char_width(ch);
                if current_w + w > width && !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    current_w = 0;
                }
                current.push(ch);
                current_w += w;
            }
            continue;
        }
        let sep = usize::from(!current.is_empty());
        if current_w + sep + word_w > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_w = 0;
        }
        if !current.is_empty() {
            current.push(' ');
            current_w += 1;
        }
        current.push_str(word);
        current_w += word_w;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Window `text` to `max_width` cells around its first range (if any),
/// inserting `…` where text was cut and remapping `ranges` to byte offsets in
/// the returned string. Used for snippet rows and the preview highlight line.
fn window_text_ranges(
    text: &str,
    ranges: &[(u32, u32)],
    max_width: usize,
) -> (String, Vec<(u32, u32)>) {
    if max_width == 0 {
        return (String::new(), Vec::new());
    }
    if str_width(text) <= max_width {
        return (text.to_string(), ranges.to_vec());
    }
    let cells: Vec<(usize, char, usize)> = text
        .char_indices()
        .map(|(i, ch)| (i, ch, char_width(ch)))
        .collect();
    let n = cells.len();
    if n == 0 {
        return (String::new(), Vec::new());
    }
    let mut cranges: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in ranges {
        let start = (start as usize).min(text.len());
        let end = (end as usize).min(text.len());
        if end <= start || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let cs = cells.partition_point(|&(b, _, _)| b < start);
        let ce = cells.partition_point(|&(b, _, _)| b < end);
        if ce > cs {
            cranges.push((cs, ce));
        }
    }
    let range_width =
        |a: usize, b: usize| -> usize { cells[a..b].iter().map(|&(_, _, w)| w).sum() };
    let (ws, we) = cranges.first().copied().unwrap_or((0, 0));
    let mut start = ws;
    let mut end = we;
    let mut acc = range_width(start, end);
    let left_ell = |s: usize| usize::from(s > 0);
    let right_ell = |e: usize| usize::from(e < n);
    if acc + left_ell(start) + right_ell(end) > max_width {
        // The match itself does not fit: keep its start and take what fits.
        start = ws;
        end = ws;
        acc = 0;
        while end < n {
            let w = cells[end].2;
            let le = left_ell(start);
            let re = usize::from(end + 1 < n);
            if acc + w + le + re > max_width {
                break;
            }
            acc += w;
            end += 1;
        }
        if end == start {
            end = (start + 1).min(n);
        }
    } else {
        while start > 0 {
            let w = cells[start - 1].2;
            let le = left_ell(start - 1);
            let re = right_ell(end);
            if acc + w + le + re <= max_width {
                start -= 1;
                acc += w;
            } else {
                break;
            }
        }
        while end < n {
            let w = cells[end].2;
            let le = left_ell(start);
            let re = usize::from(end + 1 < n);
            if acc + w + le + re <= max_width {
                acc += w;
                end += 1;
            } else {
                break;
            }
        }
    }

    let mut out_chars: Vec<char> = Vec::new();
    if start > 0 {
        out_chars.push('…');
    }
    let out_prefix_chars = out_chars.len();
    out_chars.extend(cells[start..end].iter().map(|&(_, ch, _)| ch));
    if end < n {
        out_chars.push('…');
    }
    let mut offsets: Vec<usize> = Vec::with_capacity(out_chars.len() + 1);
    let mut byte = 0usize;
    for ch in &out_chars {
        offsets.push(byte);
        byte += ch.len_utf8();
    }
    offsets.push(byte);
    let out: String = out_chars.iter().collect();
    let mut out_ranges: Vec<(u32, u32)> = Vec::new();
    for &(a, b) in &cranges {
        let a = a.max(start);
        let b = b.min(end);
        if b <= a {
            continue;
        }
        let oa = out_prefix_chars + (a - start);
        let ob = out_prefix_chars + (b - start);
        out_ranges.push((offsets[oa] as u32, offsets[ob] as u32));
    }
    (out, out_ranges)
}

fn escape_text(text: &str) -> String {
    escape_display(text.as_bytes(), Some(ESCAPE_TAB_WIDTH))
}

fn escape_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), Some(ESCAPE_TAB_WIDTH))
}

fn split_at_cursor(text: &str, cursor: usize) -> (&str, &str) {
    let mut at = cursor.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    (&text[..at], &text[at..])
}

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
fn error_display_lines(message: &str, width: usize, prefix: &str) -> Vec<String> {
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

fn render_header(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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

// ── Body ────────────────────────────────────────────────────────────────────

fn render_body(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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

fn panel_block(title: String, theme: &Theme) -> Block<'static> {
    let title_style = if theme.color {
        Style::new().fg(Color::Gray)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    let border_style = if theme.color {
        Style::new().fg(Color::DarkGray)
    } else {
        Style::new()
    };
    Block::bordered()
        .title(Line::from(title).style(title_style))
        .border_style(border_style)
}

// ── Results ─────────────────────────────────────────────────────────────────

fn render_results(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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

fn render_preview(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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
    // `--ext` is ignored for directory-name searches, so do not advertise it.
    if app.filters.target != Target::DirName && !app.filters.ext.is_empty() {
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
    let text = if parts.is_empty() {
        "flags: none".to_string()
    } else {
        format!("flags: {}", parts.join(" "))
    };
    escape_text(&text)
}

fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0".to_string();
    }
    if bytes.is_multiple_of(1024 * 1024) {
        format!("{}M", bytes / (1024 * 1024))
    } else if bytes.is_multiple_of(1024) {
        format!("{}K", bytes / 1024)
    } else {
        format!("{bytes}B")
    }
}

/// Compact view of non-default options seeded from the CLI (`ctx=`, `limit=`,
/// `threads=`, `max-size=`).
fn seeded_string(app: &App) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    if app.filters.target == Target::Content && app.base.context > 0 {
        tokens.push(format!("ctx={}", app.base.context));
    }
    if app.base.limit > 0 {
        tokens.push(format!("limit={}", app.base.limit));
    }
    if app.base.threads > 1 {
        tokens.push(format!("threads={}", app.base.threads));
    }
    if app.base.max_file_size != DEFAULT_MAX_FILE_SIZE {
        tokens.push(format!("max-size={}", format_size(app.base.max_file_size)));
    }
    if tokens.is_empty() {
        None
    } else {
        Some(escape_text(&tokens.join(" ")))
    }
}

fn scope_narrowed(app: &App) -> bool {
    if app.filters.global {
        return false;
    }
    let paths = &app.scope.local_paths;
    if paths.is_empty() {
        return false;
    }
    !(paths.len() == 1 && (paths[0] == Path::new(".") || paths[0] == Path::new("./")))
}

fn short_path(path: &Path) -> String {
    let escaped = escape_path(path);
    let parts: Vec<&str> = escaped.split('/').filter(|part| !part.is_empty()).collect();
    if parts.len() > 2 {
        return format!("…/{}", parts[parts.len() - 2..].join("/"));
    }
    if escaped.starts_with('/') {
        return format!("/{}", parts.join("/"));
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn scope_display(app: &App) -> String {
    let paths: Vec<String> = app
        .scope
        .local_paths
        .iter()
        .map(|path| short_path(path))
        .collect();
    if paths.is_empty() {
        ".".to_string()
    } else {
        paths.join(",")
    }
}

fn format_elapsed(summary: &crate::search::RunSummary) -> String {
    format!("{:.1} ms", summary.elapsed.as_secs_f64() * 1000.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusId {
    Count,
    Warnings,
    Error,
    Sensitive,
    Notice,
    Strategy,
    Elapsed,
    Target,
    Scope,
    Seeded,
    Flags,
    Hints,
}

#[derive(Clone, Debug)]
struct StatusPart {
    id: StatusId,
    text: String,
}

fn status_parts(app: &App) -> Vec<StatusPart> {
    let mut parts: Vec<StatusPart> = Vec::new();
    let count = app.results.len();
    let noun = if count == 1 { "result" } else { "results" };
    let mut count_text = format!("{count} {noun}");
    let limit_reached = match &app.status {
        StatusState::Done(summary) => summary.limit_reached,
        _ => app.last_summary.as_ref().is_some_and(|s| s.limit_reached),
    };
    if limit_reached {
        count_text.push_str(" (limit reached)");
    }
    parts.push(StatusPart {
        id: StatusId::Count,
        text: count_text,
    });

    if !app.warnings.is_empty() {
        let n = app.warnings.len();
        parts.push(StatusPart {
            id: StatusId::Warnings,
            text: format!("{n} warning{} (F2)", if n == 1 { "" } else { "s" }),
        });
    }
    if let StatusState::Error(message) = &app.status {
        let first = message.lines().next().unwrap_or("").trim_end_matches('\r');
        let escaped = escape_text(first);
        let text = if escaped.is_empty() {
            "error".to_string()
        } else {
            format!("error: {escaped}")
        };
        parts.push(StatusPart {
            id: StatusId::Error,
            text,
        });
    }
    if app.base.include_sensitive {
        parts.push(StatusPart {
            id: StatusId::Sensitive,
            text: "!include-sensitive".to_string(),
        });
    }
    if let Some(notice) = &app.notice {
        parts.push(StatusPart {
            id: StatusId::Notice,
            text: escape_text(notice),
        });
    }
    let (strategy, elapsed) = match &app.status {
        StatusState::Idle => ("ready".to_string(), None),
        StatusState::Searching => ("[searching…]".to_string(), None),
        StatusState::Done(summary) => (
            summary.mode.as_str().to_string(),
            Some(format_elapsed(summary)),
        ),
        StatusState::Error(_) => match &app.last_summary {
            Some(summary) => (
                summary.mode.as_str().to_string(),
                Some(format_elapsed(summary)),
            ),
            None => ("-".to_string(), None),
        },
    };
    parts.push(StatusPart {
        id: StatusId::Strategy,
        text: strategy,
    });
    if let Some(elapsed) = elapsed {
        parts.push(StatusPart {
            id: StatusId::Elapsed,
            text: elapsed,
        });
    }
    parts.push(StatusPart {
        id: StatusId::Target,
        text: target_label(app.filters.target).to_string(),
    });
    if scope_narrowed(app) {
        parts.push(StatusPart {
            id: StatusId::Scope,
            text: format!("in: {} (Ctrl+B back)", scope_display(app)),
        });
    }
    if let Some(seeded) = seeded_string(app) {
        parts.push(StatusPart {
            id: StatusId::Seeded,
            text: seeded,
        });
    }
    parts.push(StatusPart {
        id: StatusId::Flags,
        text: flags_string(app),
    });
    parts.push(StatusPart {
        id: StatusId::Hints,
        text: "F1 help".to_string(),
    });
    parts
}

fn status_width(parts: &[StatusPart]) -> usize {
    1 + parts
        .iter()
        .map(|part| str_width(&part.text))
        .sum::<usize>()
        + 3 * parts.len().saturating_sub(1)
}

/// Fit status parts into `width` cells: the flags list is middle-ellipsized
/// first, then lower-priority parts are dropped, then remaining transient
/// text is ellipsized from the tail.
fn fit_status(parts: &mut Vec<StatusPart>, width: usize) {
    if width == 0 {
        parts.clear();
        return;
    }
    if status_width(parts) <= width {
        return;
    }
    // 1. Middle-ellipsis the flags list to the leftover room.
    if let Some(idx) = parts.iter().position(|part| part.id == StatusId::Flags) {
        let others = status_width(parts) - str_width(&parts[idx].text);
        let avail = width.saturating_sub(others);
        if avail >= 8 {
            let text = ellipsize_middle(&parts[idx].text, avail);
            parts[idx].text = text;
            return;
        }
    }
    // 1b. Shrink the status-bar error text (the full message is shown in the
    // banner/body) so the strategy and elapsed fields survive a transient
    // error at 80 columns.
    if let Some(idx) = parts.iter().position(|part| part.id == StatusId::Error) {
        let others = status_width(parts) - str_width(&parts[idx].text);
        let avail = width.saturating_sub(others);
        if avail >= 10 {
            let text = ellipsize_tail(&parts[idx].text, avail);
            parts[idx].text = text;
            return;
        }
    }
    // 2. Drop lower-priority parts until it fits.
    let drop_order = [
        StatusId::Flags,
        StatusId::Elapsed,
        StatusId::Seeded,
        StatusId::Target,
        StatusId::Scope,
        StatusId::Strategy,
        StatusId::Hints,
        StatusId::Sensitive,
        StatusId::Count,
        StatusId::Warnings,
        StatusId::Error,
        StatusId::Notice,
    ];
    for id in drop_order {
        if status_width(parts) <= width {
            break;
        }
        parts.retain(|part| part.id != id);
        if status_width(parts) > width
            && let Some(idx) = parts.iter().position(|part| part.id == StatusId::Error)
        {
            let others = status_width(parts) - str_width(&parts[idx].text);
            let avail = width.saturating_sub(others);
            if avail >= 10 {
                let text = ellipsize_tail(&parts[idx].text, avail);
                parts[idx].text = text;
            }
        }
    }
    // 3. Shrink whatever remains, transient text first.
    for id in [
        StatusId::Error,
        StatusId::Notice,
        StatusId::Warnings,
        StatusId::Count,
        StatusId::Strategy,
        StatusId::Hints,
    ] {
        if status_width(parts) <= width {
            break;
        }
        let Some(idx) = parts.iter().position(|part| part.id == id) else {
            continue;
        };
        let others = status_width(parts) - str_width(&parts[idx].text);
        let avail = width.saturating_sub(others);
        if avail == 0 {
            parts.remove(idx);
        } else if avail < str_width(&parts[idx].text) {
            let text = ellipsize_tail(&parts[idx].text, avail);
            parts[idx].text = text;
        }
    }
}

fn status_part_style(id: StatusId, theme: &Theme) -> Style {
    match id {
        StatusId::Error => error_style(theme),
        StatusId::Warnings | StatusId::Sensitive | StatusId::Notice => warning_style(theme),
        StatusId::Strategy => accent_style(theme),
        StatusId::Count => Style::new().add_modifier(Modifier::BOLD),
        _ => Style::new(),
    }
}

fn render_status(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let width = area.width as usize;
    if width == 0 || area.height == 0 {
        return;
    }
    let mut parts = status_parts(app);
    fit_status(&mut parts, width);
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::raw(" "));
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" | "));
        }
        spans.push(Span::styled(
            part.text.clone(),
            status_part_style(part.id, theme),
        ));
    }
    let used: usize = spans.iter().map(Span::width).sum();
    if used > width {
        let mut plain = String::from(" ");
        for (idx, part) in parts.iter().enumerate() {
            if idx > 0 {
                plain.push_str(" | ");
            }
            plain.push_str(&part.text);
        }
        let text = ellipsize_tail(&plain, width);
        frame.render_widget(Paragraph::new(Line::from(Span::raw(text))), area);
        return;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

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

fn render_help(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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

fn render_warnings(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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
