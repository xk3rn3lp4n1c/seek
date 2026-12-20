//! Regex content matching.
//!
//! Matching is line-oriented (architecture §4): the buffer is split on `\n`, a
//! trailing `\r` is stripped from each line, and the regex is evaluated against
//! each line independently with `unicode(true)`, `multi_line(false)`,
//! `dot_matches_new_line(false)` and `crlf(false)`. Anchors are therefore line
//! anchors and `\n` in a pattern never matches. Zero-length matches are discarded.

use crate::error::{Result, SeekError};

/// Compiled regex matcher (one query).
#[derive(Clone, Debug)]
pub struct RegexMatcher {
    re: regex::bytes::Regex,
}

impl RegexMatcher {
    /// Compile a regex. Rejects empty patterns and patterns containing a raw newline.
    pub fn new(pattern: &str, ignore_case: bool) -> Result<Self> {
        if pattern.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if pattern.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        let re = regex::bytes::RegexBuilder::new(pattern)
            .case_insensitive(ignore_case)
            .unicode(true)
            .multi_line(false)
            .dot_matches_new_line(false)
            .crlf(false)
            .build()
            .map_err(|err| SeekError::InvalidRegex(err.to_string()))?;
        Ok(Self { re })
    }

    pub fn regex(&self) -> &regex::bytes::Regex {
        &self.re
    }

    /// Find all non-overlapping, leftmost-first, non-empty matches grouped by
    /// 1-based line number. Ranges are byte offsets within the stripped line.
    pub fn find_line_matches(&self, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        find_line_matches_regex(&self.re, content)
    }
}

/// Evaluate `re` on every line of `content`, returning only lines with at least
/// one non-empty match.
///
/// Shared by [`RegexMatcher`] and the ASCII-folded case-insensitive literal
/// matcher (which compiles to a regex of the escaped needle).
pub(crate) fn find_line_matches_regex(
    re: &regex::bytes::Regex,
    content: &[u8],
) -> Vec<(u64, Vec<(u32, u32)>)> {
    let mut out: Vec<(u64, Vec<(u32, u32)>)> = Vec::new();
    let mut start = 0usize;
    let mut line_no = 0u64;
    while start < content.len() {
        let end = memchr::memchr(b'\n', &content[start..]).map_or(content.len(), |i| start + i);
        let mut line = &content[start..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        line_no += 1;
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for found in re.find_iter(line) {
            // Zero-length matches are discarded (architecture §4).
            if found.start() == found.end() {
                continue;
            }
            ranges.push((found.start() as u32, found.end() as u32));
        }
        if !ranges.is_empty() {
            out.push((line_no, ranges));
        }
        start = if end < content.len() {
            end + 1
        } else {
            content.len()
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pattern: &str, ignore_case: bool, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        RegexMatcher::new(pattern, ignore_case)
            .unwrap()
            .find_line_matches(content)
    }

    #[test]
    fn alternation_and_columns() {
        assert_eq!(
            find("TODO|FIXME", false, b"a TODO b FIXME c\nnothing\nTODO\n"),
            vec![(1, vec![(2, 6), (9, 14)]), (3, vec![(0, 4)])]
        );
    }

    #[test]
    fn anchors_are_line_anchors() {
        let content = b"fn main() {\nfn inner() {\n}\n}\n";
        assert_eq!(
            find("^fn ", false, content),
            vec![(1, vec![(0, 3)]), (2, vec![(0, 3)])]
        );
        assert_eq!(
            find("\\{$", false, content),
            vec![(1, vec![(10, 11)]), (2, vec![(11, 12)])]
        );
        assert_eq!(
            find("^}$", false, content),
            vec![(3, vec![(0, 1)]), (4, vec![(0, 1)])]
        );
        // Without multi_line, an interior "fn" is not matched by '^'.
        assert_eq!(find("^inner", false, content), vec![]);
        assert_eq!(
            find("inner$", false, b"fn inner\n"),
            vec![(1, vec![(3, 8)])]
        );
    }

    #[test]
    fn zero_length_matches_are_discarded() {
        assert!(find("^$", false, b"\n\n").is_empty());
        assert!(find("x*", false, b"abc").is_empty());
        assert_eq!(find("a*", false, b"baaac"), vec![(1, vec![(1, 4)])]);
        assert_eq!(find("\\b", false, b"foo bar").len(), 0);
    }

    #[test]
    fn crlf_lines_are_stripped_before_matching() {
        assert_eq!(
            find("bar$", false, b"foo\r\nbar\r\n"),
            vec![(2, vec![(0, 3)])]
        );
        // `r$` can only match a CR that is not the stripped line ending.
        assert_eq!(find("r$", false, b"foo\r\n"), vec![]);
        assert_eq!(find("o$", false, b"foo\r\n"), vec![(1, vec![(2, 3)])]);
    }

    #[test]
    fn case_insensitive_regex_is_unicode_aware() {
        assert_eq!(
            find("café", true, "un CAFÉ".as_bytes()),
            vec![(1, vec![(3, 8)])]
        );
        assert_eq!(find("todo", true, b"TODO FIXME\n"), vec![(1, vec![(0, 4)])]);
    }

    #[test]
    fn dot_does_not_match_newline_and_pattern_newline_never_matches() {
        // There is no line that contains '\n', so a pattern containing an escape
        // for a newline never matches.
        assert!(find("a\\nb", false, b"a\nb\n").is_empty());
        assert!(find("a\\sb", false, b"a\nb\n").is_empty());
        assert_eq!(find("a.b", false, b"a\nb\n"), vec![]);
        assert_eq!(find("a.b", false, b"axb\n"), vec![(1, vec![(0, 3)])]);
    }

    #[test]
    fn invalid_pattern_and_newline_rejected() {
        assert!(RegexMatcher::new("(", false).is_err());
        assert!(RegexMatcher::new("a\nb", false).is_err());
        assert!(RegexMatcher::new("", false).is_err());
    }

    #[test]
    fn unicode_and_invalid_utf8() {
        // `.` matches Unicode scalars in valid UTF-8; invalid bytes are skipped by unicode classes.
        assert_eq!(find("é", false, "café".as_bytes()), vec![(1, vec![(3, 5)])]);
        assert_eq!(
            find("ok", false, b"ok \xff ok\n"),
            vec![(1, vec![(0, 2), (5, 7)])]
        );
    }
}
