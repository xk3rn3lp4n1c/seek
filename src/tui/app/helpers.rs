//! Small TUI helpers: ext parsing and tab expansion.

use std::path::PathBuf;

/// `(path, line, ranges)` describing the preview for the selected row.
pub type PreviewTarget = (PathBuf, Option<u64>, Vec<(u32, u32)>);

/// Parse the ext prompt input (`php,ts` / `.PHP, ts` / `php ts`) like `--ext`.
/// Tokens may be separated by commas and/or whitespace.
pub fn parse_ext_list(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let trimmed = part.trim();
        let trimmed = trimmed.strip_prefix('.').unwrap_or(trimmed).trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.to_lowercase();
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    out
}

/// Expand tabs in `line` to spaces and remap byte `ranges` to the expanded
/// buffer so highlights stay aligned.
pub fn expand_tabs_with_ranges(
    line: &[u8],
    ranges: &[(u32, u32)],
    tab_width: usize,
) -> (Vec<u8>, Vec<(u32, u32)>) {
    if !line.contains(&b'\t') {
        return (line.to_vec(), ranges.to_vec());
    }
    let width = tab_width.max(1);
    let mut map = vec![0usize; line.len() + 1];
    let mut out = Vec::with_capacity(line.len() + width);
    for (idx, &byte) in line.iter().enumerate() {
        map[idx] = out.len();
        if byte == b'\t' {
            out.extend(std::iter::repeat_n(b' ', width));
        } else {
            out.push(byte);
        }
    }
    map[line.len()] = out.len();
    let remapped = ranges
        .iter()
        .map(|&(start, end)| {
            let start = (start as usize).min(line.len());
            let end = (end as usize).min(line.len());
            (map[start] as u32, map[end] as u32)
        })
        .collect();
    (out, remapped)
}
