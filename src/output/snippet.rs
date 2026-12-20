//! Escaping, snippet windowing and context-line formatting.

use std::path::Path;

use crate::config::{SNIPPET_MAX_BYTES, SNIPPET_PRE_WINDOW};

// ── Escaping and snippet formatting ─────────────────────────────────────────

/// Escape bytes for terminal/JSON display (architecture §10).
///
/// Decodes UTF-8 lossily (invalid bytes become U+FFFD). Tabs are kept as tabs
/// or expanded to `expand_tabs` spaces. Every control character becomes
/// `\xNN` (≤ U+007F) or `\u{NNNN}`; bidi/zero-width spoofing characters
/// (U+202A..=U+202E, U+2066..=U+2069, U+200E, U+200F) become `\u{NNNN}`.
pub fn escape_display(bytes: &[u8], expand_tabs: Option<usize>) -> String {
    let decoded = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        push_escaped_char(ch, expand_tabs, &mut out);
    }
    out
}

fn push_escaped_char(ch: char, expand_tabs: Option<usize>, out: &mut String) {
    if ch == '\t' {
        match expand_tabs {
            Some(width) => {
                for _ in 0..width {
                    out.push(' ');
                }
            }
            None => out.push('\t'),
        }
        return;
    }
    if ch.is_control()
        || matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
        )
    {
        let code = ch as u32;
        if code <= 0x7F {
            out.push_str(&format!("\\x{code:02X}"));
        } else {
            out.push_str(&format!("\\u{{{code:04X}}}"));
        }
        return;
    }
    out.push(ch);
}

/// Escape dynamic CLI text (paths, names, errors) for human-readable output.
pub fn escape_text(text: &str) -> String {
    escape_display(text.as_bytes(), None)
}

/// Escape `text` and remap Unicode-scalar `positions` (indices into `text`)
/// into Unicode-scalar indices into the escaped string.
///
/// Escaping can expand one character into several (`\x1B`), so positions from
/// a matcher over the raw text must be shifted to stay meaningful for the
/// emitted path. A position that points at an escaped character maps to the
/// first character of its escape sequence.
pub fn escape_display_remap_positions(text: &str, positions: &[u32]) -> (String, Vec<u32>) {
    let mut out = String::with_capacity(text.len());
    let char_count = text.chars().count();
    let mut mapping: Vec<u32> = Vec::with_capacity(char_count + 1);
    let mut out_chars: u32 = 0;
    for ch in text.chars() {
        mapping.push(out_chars);
        let before = out.len();
        push_escaped_char(ch, None, &mut out);
        out_chars += out[before..].chars().count() as u32;
    }
    mapping.push(out_chars);
    let remapped = positions
        .iter()
        .map(|&position| mapping.get(position as usize).copied().unwrap_or(out_chars))
        .collect();
    (out, remapped)
}

/// Rendered snippet: text after trimming/windowing/escaping plus byte ranges
/// into `text` for matched ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnippetView {
    pub text: String,
    pub ranges: Vec<(u32, u32)>,
}

/// Format a matching line for display (shared by text output, JSON and TUI).
///
/// 1. ASCII whitespace is trimmed from both ends; byte ranges are adjusted.
/// 2. Lines longer than [`SNIPPET_MAX_BYTES`] are windowed to 120 bytes before
///    the first match and up to 400 bytes total, snapped to UTF-8 character
///    boundaries, with `…` prefixed/suffixed when content was cut.
/// 3. The window is decoded lossily and escaped via [`escape_display`]; ranges
///    are remapped to byte offsets in the escaped text.
pub fn format_snippet(line: &[u8], ranges: &[(u32, u32)]) -> SnippetView {
    let mut trim_start = 0usize;
    let mut trim_end = line.len();
    while trim_start < trim_end && line[trim_start].is_ascii_whitespace() {
        trim_start += 1;
    }
    while trim_end > trim_start && line[trim_end - 1].is_ascii_whitespace() {
        trim_end -= 1;
    }
    let trimmed = &line[trim_start..trim_end];

    let mut adjusted: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in ranges {
        let start = (start as usize).clamp(trim_start, trim_end) - trim_start;
        let end = (end as usize).clamp(trim_start, trim_end) - trim_start;
        if end > start {
            adjusted.push((start, end));
        }
    }

    let trimmed_len = trimmed.len();
    let (window_start, window_end) = if trimmed_len > SNIPPET_MAX_BYTES {
        let first = adjusted.first().map_or(0, |range| range.0);
        let mut start = first.saturating_sub(SNIPPET_PRE_WINDOW);
        while start < trimmed_len && trimmed[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let mut end = (start + SNIPPET_MAX_BYTES).min(trimmed_len);
        while end > start && end < trimmed_len && trimmed[end] & 0xC0 == 0x80 {
            end -= 1;
        }
        (start, end)
    } else {
        (0, trimmed_len)
    };

    let mut window_ranges: Vec<(usize, usize)> = Vec::new();
    for (start, end) in &adjusted {
        let start = (*start).max(window_start);
        let end = (*end).min(window_end);
        if end > start {
            window_ranges.push((start - window_start, end - window_start));
        }
    }

    let prefix = if window_start > 0 { "…" } else { "" };
    let suffix = if window_end < trimmed_len { "…" } else { "" };
    let (body, body_ranges) = render_ranges(&trimmed[window_start..window_end], &window_ranges);
    let shift = prefix.len() as u32;
    let mut text = String::with_capacity(prefix.len() + body.len() + suffix.len());
    text.push_str(prefix);
    text.push_str(&body);
    text.push_str(suffix);
    let ranges = body_ranges
        .into_iter()
        .map(|(start, end)| (start + shift, end + shift))
        .collect();
    SnippetView { text, ranges }
}

/// Format a context line: trim, truncate long lines at 400 bytes, escape.
pub fn format_context_line(line: &[u8]) -> String {
    let mut trim_start = 0usize;
    let mut trim_end = line.len();
    while trim_start < trim_end && line[trim_start].is_ascii_whitespace() {
        trim_start += 1;
    }
    while trim_end > trim_start && line[trim_end - 1].is_ascii_whitespace() {
        trim_end -= 1;
    }
    let trimmed = &line[trim_start..trim_end];
    if trimmed.len() <= SNIPPET_MAX_BYTES {
        return escape_display(trimmed, None);
    }
    let mut cut = SNIPPET_MAX_BYTES;
    while cut > 0 && trimmed[cut] & 0xC0 == 0x80 {
        cut -= 1;
    }
    let mut text = escape_display(&trimmed[..cut], None);
    text.push('…');
    text
}

/// Escape raw pieces and map raw byte ranges to byte offsets in the output.
fn render_ranges(raw: &[u8], ranges: &[(usize, usize)]) -> (String, Vec<(u32, u32)>) {
    let mut out = String::new();
    let mut out_ranges: Vec<(u32, u32)> = Vec::new();
    let mut cursor = 0usize;
    for &(start, end) in ranges {
        let start = start.max(cursor).min(raw.len());
        let end = end.max(start).min(raw.len());
        if end <= start {
            continue;
        }
        out.push_str(&escape_display(&raw[cursor..start], None));
        let out_start = out.len();
        out.push_str(&escape_display(&raw[start..end], None));
        let out_end = out.len();
        if out_end > out_start {
            out_ranges.push((out_start as u32, out_end as u32));
        }
        cursor = end;
    }
    out.push_str(&escape_display(&raw[cursor..], None));
    (out, out_ranges)
}

/// Escape a string for JSON or human-readable output.
pub(super) fn escape_str(text: &str) -> String {
    escape_display(text.as_bytes(), None)
}

/// Escape a path for display in JSON or human-readable output.
pub fn escape_path(path: &Path) -> String {
    escape_display(path.as_os_str().as_encoded_bytes(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_controls_and_bidi() {
        assert_eq!(escape_display(b"a\x1bb\tc", None), "a\\x1Bb\tc");
        assert_eq!(escape_display(b"a\tb", Some(2)), "a  b");
        assert_eq!(escape_display(b"a\x7fb", None), "a\\x7Fb");
        assert_eq!(escape_display("a\u{0085}b".as_bytes(), None), "a\\u{0085}b");
        assert_eq!(escape_display("a\u{202E}b".as_bytes(), None), "a\\u{202E}b");
        assert_eq!(
            escape_display("a\u{2066}b\u{200F}c".as_bytes(), None),
            "a\\u{2066}b\\u{200F}c"
        );
        assert_eq!(escape_display(b"ok \xff\xfe", None), "ok \u{FFFD}\u{FFFD}");
        assert_eq!(escape_display("café".as_bytes(), None), "café");
    }

    #[test]
    fn remapped_positions_index_into_escaped_path() {
        // Raw: "a\x1bb" -> chars ['a', '\x1b', 'b'] (indices 0,1,2)
        // Escaped: "a\\x1Bb" -> chars ['a','\\','x','1','B','b'] (indices 0..5)
        let (escaped, positions) = escape_display_remap_positions("a\x1bb", &[0, 1, 2]);
        assert_eq!(escaped, "a\\x1Bb");
        assert_eq!(positions, vec![0, 1, 5]);
        let chars: Vec<char> = escaped.chars().collect();
        assert_eq!(chars[positions[0] as usize], 'a');
        assert_eq!(chars[positions[1] as usize], '\\');
        assert_eq!(chars[positions[2] as usize], 'b');

        // Out-of-range positions clamp to the escaped length.
        let (_, positions) = escape_display_remap_positions("ab", &[99]);
        assert_eq!(positions, vec![2]);

        // Unicode bidi override expands to `\u{202E}` (8 chars).
        let (escaped, positions) = escape_display_remap_positions("x\u{202E}y", &[0, 1, 2]);
        assert_eq!(escaped, "x\\u{202E}y");
        assert_eq!(positions, vec![0, 1, 9]);
    }

    #[test]
    fn snippet_trims_and_adjusts_ranges() {
        let view = format_snippet(b"  hello world  ", &[(2, 7), (8, 13)]);
        assert_eq!(view.text, "hello world");
        assert_eq!(view.ranges, vec![(0, 5), (6, 11)]);
    }

    #[test]
    fn snippet_escapes_controls_and_remaps_ranges() {
        // A tab inside the match expands to four chars in escaped coordinates.
        let line = b"\x1b[31mneedle\x1b[0m";
        let view = format_snippet(line, &[(5, 11)]);
        assert_eq!(view.text, "\\x1B[31mneedle\\x1B[0m");
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
    }

    #[test]
    fn snippet_long_line_window() {
        // 1000 'a' bytes, then "needle", then 1000 'b' bytes.
        let mut line = vec![b'a'; 1000];
        line.extend_from_slice(b"needle");
        line.extend_from_slice(&vec![b'b'; 1000]);
        let view = format_snippet(&line, &[(1000, 1006)]);
        assert!(view.text.starts_with('…'));
        assert!(view.text.ends_with('…'));
        assert_eq!(view.ranges.len(), 1);
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
        // Body is at most 400 bytes plus the two 3-byte ellipses.
        let body_len = view.text.len() - "…".len() * 2;
        assert_eq!(body_len, 400);
        // 120 bytes before the match plus the 6 match bytes.
        assert_eq!(start as usize, "…".len() + 120);
    }

    #[test]
    fn snippet_window_near_end_and_utf8_boundaries() {
        let line = format!("{}needle", "é".repeat(400));
        let byte_pos = "é".repeat(400).len() as u32;
        let view = format_snippet(line.as_bytes(), &[(byte_pos, byte_pos + 6)]);
        assert!(view.text.starts_with('…'));
        assert!(!view.text.ends_with('…'));
        let (start, end) = view.ranges[0];
        assert_eq!(&view.text[start as usize..end as usize], "needle");
        assert_eq!(view.ranges.len(), 1);
    }

    #[test]
    fn context_line_formatting() {
        assert_eq!(format_context_line(b"  plain line \t"), "plain line");
        assert_eq!(format_context_line(b"\x01"), "\\x01");
        let long = vec![b'x'; 500];
        let out = format_context_line(&long);
        assert!(out.ends_with('…'));
        assert_eq!(out.len(), 400 + '…'.len_utf8());
    }
}
