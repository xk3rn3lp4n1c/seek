//! Width-aware text helpers.

use std::path::Path;

use ratatui::text::Span;

use crate::output::escape_display;

pub(super) const ESCAPE_TAB_WIDTH: usize = 4;
/// Width of the selection marker (`▸ ` or two spaces) at the start of a row.
pub(super) const SELECT_MARKER_WIDTH: usize = 2;
/// Content rows narrower than this are rendered as a single truncated line.
pub(super) const MIN_LAYOUT_WIDTH: usize = 6;

// ── Width helpers ───────────────────────────────────────────────────────────

pub(super) fn str_width(text: &str) -> usize {
    Span::raw(text).width()
}

pub(super) fn char_width(ch: char) -> usize {
    let mut buf = [0u8; 4];
    let encoded: &str = ch.encode_utf8(&mut buf);
    Span::raw(encoded).width()
}

pub(super) fn take_prefix_width(text: &str, max_width: usize) -> String {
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

pub(super) fn take_suffix_width(text: &str, max_width: usize) -> String {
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

pub(super) fn ellipsize_tail(text: &str, max_width: usize) -> String {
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

pub(super) fn ellipsize_middle(text: &str, max_width: usize) -> String {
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
pub(super) fn elide_left(text: &str, max_width: usize) -> String {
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
pub(super) fn wrap_plain(text: &str, width: usize) -> Vec<String> {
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
pub(super) fn wrap_words(text: &str, width: usize) -> Vec<String> {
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
pub(super) fn window_text_ranges(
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

pub(super) fn escape_text(text: &str) -> String {
    escape_display(text.as_bytes(), Some(ESCAPE_TAB_WIDTH))
}

pub(super) fn escape_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), Some(ESCAPE_TAB_WIDTH))
}

pub(super) fn split_at_cursor(text: &str, cursor: usize) -> (&str, &str) {
    let mut at = cursor.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    (&text[..at], &text[at..])
}
