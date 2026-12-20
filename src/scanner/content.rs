//! Line-oriented content matching and context group construction.

use std::ops::ControlFlow;

use crate::search::ContentMatcher;

/// One item emitted by the shared file-matching routine.
pub enum FileItem<'a> {
    /// Start of a context group (print `--` before it in text context output).
    GroupStart,
    /// A matching line: 1-based line number, 1-based byte column of the first
    /// match, byte ranges within the line, and the stripped line bytes.
    Match {
        line: u64,
        col: u64,
        ranges: &'a [(u32, u32)],
        line_bytes: &'a [u8],
    },
    /// A non-matching context line.
    Context { line: u64, bytes: &'a [u8] },
}

/// What [`search_content`] did with a buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileSearchOutcome {
    /// Bytes examined (the buffer length).
    pub bytes_searched: u64,
    /// Matching lines offered to the emit callback.
    pub matches: u64,
}

/// The single file-matching routine shared by direct scans and indexed verification.
///
/// Matching is line-oriented (§4). Context windows are merged when they overlap
/// or are adjacent; `FileItem::GroupStart` is emitted before every group.
/// Returning `ControlFlow::Break` from `emit` stops the search immediately.
pub fn search_content(
    content: &[u8],
    matcher: &ContentMatcher,
    context: usize,
    emit: &mut dyn FnMut(FileItem<'_>) -> ControlFlow<()>,
) -> FileSearchOutcome {
    let matches = matcher.find_line_matches(content);
    if matches.is_empty() {
        return FileSearchOutcome {
            bytes_searched: content.len() as u64,
            matches: 0,
        };
    }
    let mut emitted_matches = 0u64;
    let mut offset = 0usize;
    let mut line_no = 0u64;
    let mut match_idx = 0usize;

    if context == 0 {
        while match_idx < matches.len()
            && let Some((line, next)) = next_line(content, offset)
        {
            offset = next;
            line_no += 1;
            if matches[match_idx].0 == line_no {
                let ranges = &matches[match_idx].1;
                let col = ranges[0].0 as u64 + 1;
                emitted_matches += 1;
                let flow = emit(FileItem::Match {
                    line: line_no,
                    col,
                    ranges: ranges.as_slice(),
                    line_bytes: line,
                });
                match_idx += 1;
                if flow.is_break() {
                    break;
                }
            }
        }
        return FileSearchOutcome {
            bytes_searched: content.len() as u64,
            matches: emitted_matches,
        };
    }

    // Context groups: merge overlapping or adjacent windows (grep semantics).
    let last_line = count_lines(content);
    let context_u64 = context as u64;
    let mut groups: Vec<(u64, u64)> = Vec::new();
    for (line, _) in &matches {
        let start = line.saturating_sub(context_u64).max(1);
        let end = line.saturating_add(context_u64).min(last_line);
        match groups.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => groups.push((start, end)),
        }
    }

    let mut group_idx = 0usize;
    while let Some((line, next)) = next_line(content, offset) {
        offset = next;
        line_no += 1;
        let Some(&(group_start, group_end)) = groups.get(group_idx) else {
            break;
        };
        if line_no < group_start {
            continue;
        }
        if line_no == group_start && emit(FileItem::GroupStart).is_break() {
            break;
        }
        if match_idx < matches.len() && matches[match_idx].0 == line_no {
            let ranges = &matches[match_idx].1;
            let col = ranges[0].0 as u64 + 1;
            emitted_matches += 1;
            let flow = emit(FileItem::Match {
                line: line_no,
                col,
                ranges: ranges.as_slice(),
                line_bytes: line,
            });
            match_idx += 1;
            if flow.is_break() {
                break;
            }
        } else if emit(FileItem::Context {
            line: line_no,
            bytes: line,
        })
        .is_break()
        {
            break;
        }
        if line_no == group_end {
            group_idx += 1;
        }
    }
    FileSearchOutcome {
        bytes_searched: content.len() as u64,
        matches: emitted_matches,
    }
}

/// Return the next stripped line and the offset of the line after it.
fn next_line(content: &[u8], start: usize) -> Option<(&[u8], usize)> {
    if start >= content.len() {
        return None;
    }
    let end = memchr::memchr(b'\n', &content[start..]).map_or(content.len(), |i| start + i);
    let mut line = &content[start..end];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    let next = if end < content.len() {
        end + 1
    } else {
        content.len()
    };
    Some((line, next))
}

/// Number of lines in a buffer (same counting as [`next_line`]).
fn count_lines(content: &[u8]) -> u64 {
    if content.is_empty() {
        return 0;
    }
    let newlines = memchr::memchr_iter(b'\n', content).count() as u64;
    if content.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_iteration_and_counting() {
        assert_eq!(next_line(b"", 0), None);
        assert_eq!(next_line(b"a", 0), Some((&b"a"[..], 1)));
        assert_eq!(next_line(b"a\n", 0), Some((&b"a"[..], 2)));
        assert_eq!(next_line(b"a\r\nb", 0), Some((&b"a"[..], 3)));
        assert_eq!(next_line(b"a\r\nb", 3), Some((&b"b"[..], 4)));
        assert_eq!(next_line(b"\n", 0), Some((&b""[..], 1)));
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"\n"), 1);
        assert_eq!(count_lines(b"\n\n"), 2);
        assert_eq!(count_lines(b"a\nb"), 2);
    }

    #[test]
    fn context_groups_merge_adjacent_and_overlapping_windows() {
        use crate::search::regex::RegexMatcher;
        use crate::search::{ContentMatcher, EventSource};

        // Matches on lines 1, 3, 8, 9 (line 2 and 7 exist).
        let content = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\n";
        let matcher =
            ContentMatcher::Regex(RegexMatcher::new("one|three|eight|nine", false).unwrap());
        let mut items: Vec<String> = Vec::new();
        let outcome = search_content(content, &matcher, 1, &mut |item| {
            match item {
                FileItem::GroupStart => items.push("--".to_string()),
                FileItem::Match {
                    line,
                    col,
                    line_bytes,
                    ..
                } => {
                    items.push(format!(
                        "{line}:{col}:{}",
                        String::from_utf8_lossy(line_bytes)
                    ));
                }
                FileItem::Context { line, bytes } => {
                    items.push(format!("{line}-{}", String::from_utf8_lossy(bytes)));
                }
            }
            ControlFlow::Continue(())
        });
        // Windows: [1,2] and [2,4] merge to [1,4]; then [7,9] and [8,9] merge to [7,9].
        assert_eq!(
            items,
            vec![
                "--",
                "1:1:one",
                "2-two",
                "3:1:three",
                "4-four",
                "--",
                "7-seven",
                "8:1:eight",
                "9:1:nine",
            ]
        );
        assert_eq!(outcome.matches, 4);
        assert_eq!(outcome.bytes_searched, content.len() as u64);

        // Context zero: one Match item per matching line, no group markers.
        let mut lines = Vec::new();
        let outcome = search_content(content, &matcher, 0, &mut |item| {
            if let FileItem::Match { line, .. } = item {
                lines.push(line);
            }
            assert!(!matches!(
                item,
                FileItem::GroupStart | FileItem::Context { .. }
            ));
            ControlFlow::Continue(())
        });
        assert_eq!(lines, vec![1, 3, 8, 9]);
        assert_eq!(outcome.matches, 4);

        // The shared event source is Scan for direct scans.
        assert_eq!(EventSource::Scan.as_str(), "scan");
    }

    #[test]
    fn context_break_stops_emission() {
        use crate::search::ContentMatcher;
        use crate::search::literal::LiteralMatcher;

        let content = b"a needle\nb\nc needle\n";
        let matcher = ContentMatcher::Literal(LiteralMatcher::new("needle", false).unwrap());
        let mut seen = 0;
        search_content(content, &matcher, 5, &mut |_| {
            seen += 1;
            if seen >= 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert_eq!(seen, 2);
    }
}
