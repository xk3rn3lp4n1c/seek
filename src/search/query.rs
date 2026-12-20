//! Compiled content and name matchers.

use crate::error::{Result, SeekError};

use super::fuzzy::FuzzyQuery;
use super::literal::LiteralMatcher;
use super::regex::RegexMatcher;

/// Compiled content matcher used by [`scanner::search_content`](crate::scanner::search_content).
#[derive(Clone, Debug)]
pub enum ContentMatcher {
    Literal(LiteralMatcher),
    Regex(RegexMatcher),
}

impl ContentMatcher {
    pub fn find_line_matches(&self, content: &[u8]) -> Vec<(u64, Vec<(u32, u32)>)> {
        match self {
            Self::Literal(matcher) => matcher.find_line_matches(content),
            Self::Regex(matcher) => matcher.find_line_matches(content),
        }
    }
}

/// Compiled query: opaque form stored by the planner and index lookup.
#[derive(Clone, Debug)]
pub enum Query {
    Content {
        raw: String,
        ignore_case: bool,
        regex: bool,
        matcher: ContentMatcher,
    },
    Fuzzy(FuzzyQuery),
}

impl Query {
    /// Compile a literal content query.
    pub fn literal(needle: &str, ignore_case: bool) -> Result<Self> {
        let matcher = LiteralMatcher::new(needle, ignore_case)?;
        Ok(Self::Content {
            raw: needle.to_string(),
            ignore_case,
            regex: false,
            matcher: ContentMatcher::Literal(matcher),
        })
    }

    /// Compile a regex content query.
    pub fn regex(pattern: &str, ignore_case: bool) -> Result<Self> {
        let matcher = RegexMatcher::new(pattern, ignore_case)?;
        Ok(Self::Content {
            raw: pattern.to_string(),
            ignore_case,
            regex: true,
            matcher: ContentMatcher::Regex(matcher),
        })
    }

    /// Compile a fuzzy path query.
    pub fn fuzzy(needle: &str) -> Result<Self> {
        Ok(Self::Fuzzy(FuzzyQuery::new(needle)?))
    }

    pub fn raw(&self) -> &str {
        match self {
            Self::Content { raw, .. } => raw,
            Self::Fuzzy(query) => query.raw(),
        }
    }

    /// The literal bytes usable for trigram index lookup: `Some` iff the query
    /// is a case-sensitive literal of at least 3 bytes.
    pub fn indexed_literal(&self) -> Option<&[u8]> {
        match self {
            Self::Content {
                raw,
                ignore_case,
                regex,
                ..
            } if !*ignore_case && !*regex && raw.len() >= 3 => Some(raw.as_bytes()),
            _ => None,
        }
    }

    pub fn content_matcher(&self) -> &ContentMatcher {
        match self {
            Self::Content { matcher, .. } => matcher,
            Self::Fuzzy(_) => panic!("fuzzy query has no content matcher"),
        }
    }

    pub fn fuzzy_query(&self) -> Option<&FuzzyQuery> {
        match self {
            Self::Fuzzy(query) => Some(query),
            Self::Content { .. } => None,
        }
    }
}

/// Basename matcher for `--file` / `--dir` searches.
///
/// Literal `--ignore-case` matching uses Unicode lowercase on both sides;
/// regex matching uses the `regex` crate with Unicode enabled.
#[derive(Clone, Debug)]
pub enum NameMatcher {
    Literal {
        needle: String,
        needle_lower: String,
        ignore_case: bool,
    },
    Regex(::regex::Regex),
}

impl NameMatcher {
    pub fn new(query: &str, regex: bool, ignore_case: bool) -> Result<Self> {
        if query.is_empty() {
            return Err(SeekError::InvalidQuery(
                "query must not be empty".to_string(),
            ));
        }
        if query.contains('\n') {
            return Err(SeekError::InvalidQuery(
                "query must not contain a newline".to_string(),
            ));
        }
        if regex {
            let compiled = ::regex::RegexBuilder::new(query)
                .case_insensitive(ignore_case)
                .unicode(true)
                .multi_line(false)
                .dot_matches_new_line(false)
                .crlf(false)
                .build()
                .map_err(|err| SeekError::InvalidRegex(err.to_string()))?;
            Ok(Self::Regex(compiled))
        } else {
            Ok(Self::Literal {
                needle: query.to_string(),
                needle_lower: query.to_lowercase(),
                ignore_case,
            })
        }
    }

    /// True when `basename` matches the query.
    pub fn is_match(&self, basename: &str) -> bool {
        match self {
            Self::Literal {
                needle,
                needle_lower,
                ignore_case,
            } => {
                if *ignore_case {
                    basename.to_lowercase().contains(needle_lower.as_str())
                } else {
                    basename.contains(needle.as_str())
                }
            }
            Self::Regex(regex) => regex.is_match(basename),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_indexed_literal_eligibility() {
        let q = Query::literal("abc", false).unwrap();
        assert_eq!(q.indexed_literal(), Some(&b"abc"[..]));
        assert_eq!(q.raw(), "abc");
        assert_eq!(Query::literal("ab", false).unwrap().indexed_literal(), None);
        assert_eq!(Query::literal("abc", true).unwrap().indexed_literal(), None);
        assert_eq!(Query::regex("abc", false).unwrap().indexed_literal(), None);
        let fuzzy = Query::fuzzy("abc").unwrap();
        assert_eq!(fuzzy.indexed_literal(), None);
        assert!(fuzzy.fuzzy_query().is_some());
        assert!(Query::fuzzy("").is_err());
        assert!(Query::fuzzy("a\nb").is_err());
    }

    #[test]
    fn name_matcher_literal_unicode_and_regex() {
        let ci = NameMatcher::new("CAFÉ", false, true).unwrap();
        assert!(ci.is_match("café.rs"));
        let cs = NameMatcher::new("Controller", false, false).unwrap();
        assert!(cs.is_match("UserController.php"));
        assert!(!cs.is_match("usercontroller.php"));
        let re = NameMatcher::new("^User.*\\.php$", true, true).unwrap();
        assert!(re.is_match("user_controller.PHP"));
        assert!(!re.is_match("MyUserController.php"));
        assert!(NameMatcher::new("(", true, false).is_err());
    }
}
