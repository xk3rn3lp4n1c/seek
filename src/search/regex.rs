//! Regex content matching.
//!
//! Matching is line-oriented (architecture §4): the buffer is split on `\n`, a
//! trailing `\r` is stripped from each line, and the regex is evaluated against
//! each line independently with `unicode(true)`, `multi_line(false)`,
//! `dot_matches_new_line(false)` and `crlf(false)`. Anchors are therefore line
//! anchors and `\n` in a pattern never matches. Zero-length matches are discarded.
//!
//! Because zero-length matches are discarded, the engine matches the non-empty
//! language of the pattern: the HIR is transformed to remove every path that
//! can only match the empty string (so `^|TODO` behaves like `TODO`, `x*|word`
//! can still find `word`, and `(^|TODO)here` finds both `here` and `TODOhere`)
//! while preserving anchors, look-arounds and leftmost-first ordering. If the
//! pattern matches only the empty string the compiled regex matches nothing.

use crate::error::{Result, SeekError};
use regex_syntax::hir::{Capture, Hir, HirKind, Literal, Repetition};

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
        // Compile the pattern as written first: invalid regexes report the
        // engine's error message.
        let original = build_regex(pattern, ignore_case)?;
        // Then replace it with the non-empty-match equivalent. Any unexpected
        // failure keeps the original regex (zero-length matches are still
        // discarded by the matcher).
        let re = non_empty_regex(pattern, ignore_case).unwrap_or(original);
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

fn build_regex(pattern: &str, ignore_case: bool) -> Result<regex::bytes::Regex> {
    regex::bytes::RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .unicode(true)
        .multi_line(false)
        .dot_matches_new_line(false)
        .crlf(false)
        .build()
        .map_err(|err| SeekError::InvalidRegex(err.to_string()))
}

/// Compile the non-empty language of `pattern` with the same flags as the
/// original regex. Returns `None` if parsing or recompilation unexpectedly
/// fails (callers fall back to the original regex).
fn non_empty_regex(pattern: &str, ignore_case: bool) -> Option<regex::bytes::Regex> {
    let mut parser = regex_syntax::ParserBuilder::new();
    parser
        .unicode(true)
        .case_insensitive(ignore_case)
        .multi_line(false)
        .dot_matches_new_line(false)
        .crlf(false);
    let hir = parser.build().parse(pattern).ok()?;
    let transformed = non_empty_hir(&hir);
    let printed = transformed.to_string();
    // Case folding is already baked into the transformed HIR.
    regex::bytes::RegexBuilder::new(&printed)
        .unicode(true)
        .multi_line(false)
        .dot_matches_new_line(false)
        .crlf(false)
        .build()
        .ok()
}

/// True when `hir` cannot match any string.
fn hir_is_fail(hir: &Hir) -> bool {
    hir.properties().minimum_len().is_none()
}

/// Return an HIR that accepts exactly the non-empty strings accepted by `hir`,
/// preserving anchors/look-arounds and leftmost-first preference order.
fn non_empty_hir(hir: &Hir) -> Hir {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => Hir::fail(),
        HirKind::Literal(Literal(bytes)) => {
            if bytes.is_empty() {
                Hir::fail()
            } else {
                hir.clone()
            }
        }
        HirKind::Class(class) => {
            if class.is_empty() {
                Hir::fail()
            } else {
                hir.clone()
            }
        }
        HirKind::Capture(Capture { sub, .. }) => non_empty_hir(sub),
        HirKind::Alternation(subs) => {
            let branches: Vec<Hir> = subs
                .iter()
                .map(non_empty_hir)
                .filter(|branch| !hir_is_fail(branch))
                .collect();
            if branches.is_empty() {
                Hir::fail()
            } else {
                Hir::alternation(branches)
            }
        }
        HirKind::Concat(subs) => {
            // Union over each component: prefix * non_empty(component) * suffix.
            // Components before/after the distinguished one may match empty
            // strings (e.g. anchors), which keeps `^TODO` anchored.
            let mut branches: Vec<Hir> = Vec::new();
            for (index, sub) in subs.iter().enumerate() {
                let ne = non_empty_hir(sub);
                if hir_is_fail(&ne) {
                    continue;
                }
                let mut parts: Vec<Hir> = Vec::with_capacity(subs.len());
                parts.extend(subs[..index].iter().cloned());
                parts.push(ne);
                parts.extend(subs[index + 1..].iter().cloned());
                branches.push(Hir::concat(parts));
            }
            if branches.is_empty() {
                Hir::fail()
            } else {
                Hir::alternation(branches)
            }
        }
        HirKind::Repetition(rep) => {
            if rep.max == Some(0) {
                return Hir::fail();
            }
            let ne_sub = non_empty_hir(&rep.sub);
            let sub_min = rep.sub.properties().minimum_len();
            if sub_min.is_none() || hir_is_fail(&ne_sub) {
                // The repeated expression can never match a non-empty string.
                return Hir::fail();
            }
            if sub_min != Some(0) {
                // Every iteration consumes at least one byte.
                if rep.min >= 1 {
                    return hir.clone();
                }
                // `sub*` / `sub{0,n}`: at least one iteration is required.
                return Hir::repetition(Repetition {
                    min: 1,
                    max: rep.max,
                    greedy: rep.greedy,
                    sub: rep.sub.clone(),
                });
            }
            // `sub` can match the empty string.
            match rep.max {
                None => {
                    // L* \ {ε} = L* · non_empty(L) · L* (also for L+ since L
                    // contains the empty string).
                    let any = Hir::repetition(Repetition {
                        min: 0,
                        max: None,
                        greedy: rep.greedy,
                        sub: rep.sub.clone(),
                    });
                    Hir::concat(vec![any.clone(), ne_sub, any])
                }
                Some(max) => {
                    // L^{[0,max]} \ {ε} = L^{[0,max-1]} · non_empty(L).
                    let prefix = Hir::repetition(Repetition {
                        min: 0,
                        max: Some(max - 1),
                        greedy: rep.greedy,
                        sub: rep.sub.clone(),
                    });
                    Hir::concat(vec![prefix, ne_sub])
                }
            }
        }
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
    fn zero_length_alternative_does_not_hide_non_empty_match() {
        // `^|TODO`: the leading empty alternative must not swallow `TODO`.
        assert_eq!(
            find("^|TODO", false, b"TODO here\nnothing\n"),
            vec![(1, vec![(0, 4)])]
        );
        assert_eq!(find("^|ba", false, b"ba\n"), vec![(1, vec![(0, 2)])]);
        assert_eq!(
            find("TODO|^", false, b"TODO here\nnothing\n"),
            vec![(1, vec![(0, 4)])]
        );
        // `^TODO` stays anchored.
        assert_eq!(
            find("^TODO", false, b"x TODO\nTODO\n"),
            vec![(2, vec![(0, 4)])]
        );
        // `(^|TODO)here` matches `here` at line start and `TODOhere` anywhere.
        assert_eq!(
            find("(^|TODO)here", false, b"here\nxTODOhere\nxhere\n"),
            vec![(1, vec![(0, 4)]), (2, vec![(1, 9)])]
        );
        // `x*|word`: empty `x*` at every position does not hide `word`.
        assert_eq!(
            find("x*|word", false, b"xxx word\n"),
            vec![(1, vec![(0, 3), (4, 8)])]
        );
        assert_eq!(find("x*|word", false, b"word\n"), vec![(1, vec![(0, 4)])]);
        // Word-boundary-only alternatives are dropped.
        assert_eq!(
            find("\\b|error", false, b"an error here\n"),
            vec![(1, vec![(3, 8)])]
        );
        // Case-insensitive variant.
        assert_eq!(
            find("^|todo", true, b"TODO here\n"),
            vec![(1, vec![(0, 4)])]
        );
        // Mixed nullable concat components.
        assert_eq!(find("a*b*", false, b"c\nab\n"), vec![(2, vec![(0, 2)])]);
        // Bounded nullable repetitions.
        assert_eq!(
            find("(ab?){1,3}", false, b"x\na\n"),
            vec![(2, vec![(0, 1)])]
        );
        assert_eq!(find("a{2,3}", false, b"aaaa\n"), vec![(1, vec![(0, 3)])]);
        assert_eq!(find("(a?){2}", false, b"x\naa\n"), vec![(2, vec![(0, 2)])]);
        // Non-greedy and normal patterns are unaffected.
        assert_eq!(
            find("ne+edle", false, b"a needle\n"),
            vec![(1, vec![(2, 8)])]
        );
        assert_eq!(find("a*?", false, b"aa\n"), vec![(1, vec![(0, 1), (1, 2)])]);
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
