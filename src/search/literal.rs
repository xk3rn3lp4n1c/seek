//! Literal content matching.
//!
//! Case-sensitive matching uses `memchr::memmem` over the whole file buffer and
//! then maps match positions to lines. Case-insensitive matching compiles an
//! escaped pattern with ASCII-only case folding (`unicode(false)`), exactly as
//! specified in architecture §4; it is evaluated line by line.

use crate::error::{Result, SeekError};
use crate::search::regex::find_line_matches_regex;

/// Compiled literal matcher (one query).
#[derive(Clone, Debug)]
pub struct LiteralMatcher {
    needle: Vec<u8>,
    ignore_case: bool,
    finder: Option<memchr::memmem::Finder<'static>>,
    folded: Option<regex::bytes::Regex>,
}

impl LiteralMatcher {
    /// Compile a literal query. Rejects empty needles and needles containing `\n`.
    pub fn new(needle: &str, ignore_case: bool) -> Result<Self> {
        if needle.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if needle.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        let bytes = needle.as_bytes().to_vec();
        if ignore_case {
            // ASCII folding only: `unicode(false)` keeps `é`/`É` distinct.
            let pattern = regex::escape(needle);
            let folded = regex::bytes::RegexBuilder::new(&pattern)
                .case_insensitive(true)
                .unicode(false)
                .multi_line(false)
                .dot_matches_new_line(false)
                .crlf(false)
                .build()
                .map_err(|err| SeekError::InvalidRegex(err.to_string()))?;
            Ok(Self {
                needle: bytes,
                ignore_case,
                finder: None,
                folded: Some(folded),
            })
        } else {
            let finder = memchr::memmem::Finder::new(&bytes).into_owned();
            Ok(Self {
                needle: bytes,
                ignore_case,
                finder: Some(finder),
                folded: None,
            })
        }
    }

    pub fn is_ignore_case(&self) -> bool {
        self.ignore_case
    }

    pub fn needle(&self) -> &[u8] {
        &self.needle
    }

    /// Find all non-overlapping, leftmost-first matches, grouped by 1-based line
    /// number. Ranges are byte offsets within the line with `\r\n` stripped.
    pub fn find_line_matches(&self, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        if let Some(finder) = &self.finder {
            find_literal_cs(finder, self.needle.len(), content)
        } else if let Some(folded) = &self.folded {
            find_line_matches_regex(folded, content)
        } else {
            Vec::new()
        }
    }
}

/// Whole-buffer literal search with line mapping.
///
/// The needle cannot contain `\n`. A match is discarded when it would include
/// the line's trailing `\r` (the `\r` of a CRLF pair is not part of the line);
/// scanning then resumes one byte later so no valid match is lost. This keeps
/// whole-buffer search equivalent to matching each stripped line independently.
fn find_literal_cs(
    finder: &memchr::memmem::Finder<'_>,
    needle_len: usize,
    content: &[u8],
) -> Vec<(u64, Vec<(u32, u32)>)> {
    let mut out: Vec<(u64, Vec<(u32, u32)>)> = Vec::new();
    if needle_len == 0 || content.len() < needle_len {
        return out;
    }
    let mut pos = 0usize;
    let mut line_no = 1u64;
    let mut counted_to = 0usize;
    while pos + needle_len <= content.len() {
        let Some(offset) = finder.find(&content[pos..]) else {
            break;
        };
        let start = pos + offset;
        let end = start + needle_len;

        // Count newlines between the previous match start (or 0) and this one.
        if start > counted_to {
            line_no += memchr::memchr_iter(b'\n', &content[counted_to..start]).count() as u64;
            counted_to = start;
        }

        let line_start = memchr::memrchr(b'\n', &content[..start]).map_or(0, |i| i + 1);
        let raw_end = memchr::memchr(b'\n', &content[start..]).map_or(content.len(), |i| start + i);
        let stripped_end = if raw_end > line_start && content[raw_end - 1] == b'\r' {
            raw_end - 1
        } else {
            raw_end
        };

        if end > stripped_end {
            // The match includes the stripped CR of a CRLF line ending.
            pos = start + 1;
            continue;
        }

        let range = ((start - line_start) as u32, (end - line_start) as u32);
        match out.last_mut() {
            Some((last_line, ranges)) if *last_line == line_no => ranges.push(range),
            _ => out.push((line_no, vec![range])),
        }
        pos = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(matcher: &LiteralMatcher, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        matcher.find_line_matches(content)
    }

    #[test]
    fn case_sensitive_overlapping_matches() {
        let m = LiteralMatcher::new("aa", false).unwrap();
        assert_eq!(ranges(&m, b"aaaa"), vec![(1, vec![(0, 2), (2, 4)])]);
        assert_eq!(ranges(&m, b"aaa"), vec![(1, vec![(0, 2)])]);
    }

    #[test]
    fn multiple_lines_and_columns() {
        let m = LiteralMatcher::new("needle", false).unwrap();
        let content = b"first\nxx needle needle\nyy needle\n";
        assert_eq!(
            ranges(&m, content),
            vec![(2, vec![(3, 9), (10, 16)]), (3, vec![(3, 9)]),]
        );
    }

    #[test]
    fn crlf_line_endings_are_stripped() {
        let m = LiteralMatcher::new("needle", false).unwrap();
        assert_eq!(
            ranges(&m, b"foo\r\nneedle here\r\n"),
            vec![(2, vec![(0, 6)])]
        );
        // A needle that would need the stripped CR of the CRLF pair does not match.
        let cr = LiteralMatcher::new("here\r", false).unwrap();
        assert!(ranges(&cr, b"needle here\r\n").is_empty());
        // A CR that is not a line ending is ordinary content.
        let inner = LiteralMatcher::new("a\rb", false).unwrap();
        assert_eq!(ranges(&inner, b"xa\rby\n"), vec![(1, vec![(1, 4)])]);
        // At EOF a trailing CR is stripped as well.
        let eof_cr = LiteralMatcher::new("here\r", false).unwrap();
        assert!(ranges(&eof_cr, b"needle here\r").is_empty());
    }

    #[test]
    fn final_line_without_newline() {
        let m = LiteralMatcher::new("second", false).unwrap();
        assert_eq!(ranges(&m, b"first\nsecond"), vec![(2, vec![(0, 6)])]);
    }

    #[test]
    fn no_trailing_phantom_line() {
        let m = LiteralMatcher::new("b", false).unwrap();
        assert_eq!(ranges(&m, b"a\nb\n"), vec![(2, vec![(0, 1)])]);
    }

    #[test]
    fn ignore_case_is_ascii_only() {
        let m = LiteralMatcher::new("hello", true).unwrap();
        assert_eq!(ranges(&m, b"say HeLLo!"), vec![(1, vec![(4, 9)])]);
        // Non-ASCII letters are not folded by literal --ignore-case.
        let m = LiteralMatcher::new("café", true).unwrap();
        assert!(ranges(&m, "CAFÉ".as_bytes()).is_empty());
        assert_eq!(ranges(&m, "un CAFÉ".as_bytes()), vec![]);
        assert_eq!(
            LiteralMatcher::new("CAFÉ", true)
                .unwrap()
                .find_line_matches("un café".as_bytes()),
            vec![]
        );
        assert_eq!(
            LiteralMatcher::new("café", true)
                .unwrap()
                .find_line_matches("un café".as_bytes()),
            vec![(1, vec![(3, 8)])]
        );
    }

    #[test]
    fn rejects_empty_and_newline_needles() {
        assert!(LiteralMatcher::new("", false).is_err());
        assert!(LiteralMatcher::new("a\nb", false).is_err());
    }
}
