//! Status bar rendering.

use std::path::Path;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::config::DEFAULT_MAX_FILE_SIZE;
use crate::search::Target;
use crate::tui::app::{App, StatusState};

use super::text::{ellipsize_middle, ellipsize_tail, escape_path, escape_text, str_width};
use super::theme::{Theme, accent_style, error_style, warning_style};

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

pub(super) fn render_status(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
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
