//! Fuzzy path matching (architecture §7, `nucleo-matcher` 0.3.1).
//!
//! Pattern: [`Pattern::new`] with `CaseMatching::Ignore`, `Normalization::Smart`
//! and `AtomKind::Fuzzy` (whitespace splits atoms; no `^ $ ' !` syntax).
//! Scoring runs in parallel with one reusable [`Matcher`] per rayon job
//! (`map_init`), then results are sorted by `(score desc, path len asc, path
//! bytes asc)`. Only the top-N compute match positions.

use std::path::PathBuf;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::error::{Result, SeekError};
use crate::storage::RootId;

/// Compiled fuzzy pattern.
#[derive(Clone, Debug)]
pub struct FuzzyQuery {
    pattern: Pattern,
    raw: String,
}

impl FuzzyQuery {
    /// Compile a fuzzy path pattern. Rejects empty needles and newlines.
    pub fn new(needle: &str) -> Result<Self> {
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
        let pattern = Pattern::new(
            needle,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        Ok(Self {
            pattern,
            raw: needle.to_string(),
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn pattern(&self) -> &Pattern {
        &self.pattern
    }

    /// Convenience single-threaded score (tests / small call sites).
    pub fn score(&self, haystack: &str, matcher: &mut Matcher) -> Option<u32> {
        let mut buf = Vec::new();
        self.pattern
            .score(Utf32Str::new(haystack, &mut buf), matcher)
    }

    /// Score and compute sorted unique Unicode-scalar indices into `haystack`.
    pub fn score_and_positions(
        &self,
        haystack: &str,
        matcher: &mut Matcher,
    ) -> Option<(u32, Vec<u32>)> {
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        let score =
            self.pattern
                .indices(Utf32Str::new(haystack, &mut buf), matcher, &mut indices)?;
        indices.sort_unstable();
        indices.dedup();
        Some((score, indices))
    }
}

/// One path candidate to score.
#[derive(Clone, Debug)]
pub struct FuzzyCandidate {
    /// String handed to nucleo: display path (`FuzzyPath`) or basename.
    pub haystack: String,
    /// Path shown to the user (and JSON `path`).
    pub display: String,
    pub abs: PathBuf,
    pub root: PathBuf,
    pub root_id: Option<RootId>,
    pub is_dir: bool,
    /// Unicode-scalar offset added to nucleo indices so `positions` index into
    /// `display` (zero for `FuzzyPath`; prefix length for basename matching).
    pub position_offset: u32,
}

/// A ranked fuzzy hit (top-N only).
#[derive(Clone, Debug)]
pub struct FuzzyHit {
    pub candidate: FuzzyCandidate,
    pub score: u32,
    /// Sorted unique Unicode-scalar indices into `candidate.display`.
    pub positions: Vec<u32>,
}

/// Score and rank candidates. Returns `(hits, total_matches)` where `hits` is
/// truncated to `limit` (`0` = unlimited) and `total_matches` counts every
/// candidate that scored (`None` dropped).
pub fn fuzzy_rank(
    pool: &rayon::ThreadPool,
    query: &FuzzyQuery,
    candidates: Vec<FuzzyCandidate>,
    limit: usize,
) -> (Vec<FuzzyHit>, usize) {
    fuzzy_rank_with_pool(Some(pool), query, candidates, limit)
}

/// Like [`fuzzy_rank`] but accepts an optional pool; `None` scores on the
/// calling thread (used when worker-pool creation failed).
pub fn fuzzy_rank_with_pool(
    pool: Option<&rayon::ThreadPool>,
    query: &FuzzyQuery,
    candidates: Vec<FuzzyCandidate>,
    limit: usize,
) -> (Vec<FuzzyHit>, usize) {
    if candidates.is_empty() {
        return (Vec::new(), 0);
    }
    let pattern = &query.pattern;
    let score_all = || {
        candidates
            .par_iter()
            .enumerate()
            .map_init(
                || Matcher::new(MatcherConfig::DEFAULT),
                |matcher, (index, candidate)| {
                    let mut buf = Vec::new();
                    pattern
                        .score(Utf32Str::new(&candidate.haystack, &mut buf), matcher)
                        .map(|score| (index, score))
                },
            )
            .filter_map(|entry| entry)
            .collect::<Vec<(usize, u32)>>()
    };
    let scored: Vec<(usize, u32)> = match pool {
        Some(pool) => pool.install(score_all),
        None => {
            // No pool available (pool creation failed): score sequentially.
            let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
            let mut buf = Vec::new();
            candidates
                .iter()
                .enumerate()
                .filter_map(|(index, candidate)| {
                    pattern
                        .score(Utf32Str::new(&candidate.haystack, &mut buf), &mut matcher)
                        .map(|score| (index, score))
                })
                .collect()
        }
    };

    let mut scored = scored;
    scored.sort_by(|&(a_index, a_score), &(b_index, b_score)| {
        let a = &candidates[a_index];
        let b = &candidates[b_index];
        b_score
            .cmp(&a_score)
            .then_with(|| a.display.len().cmp(&b.display.len()))
            .then_with(|| a.display.as_bytes().cmp(b.display.as_bytes()))
            .then_with(|| a_index.cmp(&b_index))
    });

    let total_matches = scored.len();
    if limit > 0 && scored.len() > limit {
        scored.truncate(limit);
    }

    // Positions are only computed for the emitted top-N.
    let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
    let mut hits = Vec::with_capacity(scored.len());
    for (index, score) in scored {
        let candidate = &candidates[index];
        let mut buf = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let _ = pattern.indices(
            Utf32Str::new(&candidate.haystack, &mut buf),
            &mut matcher,
            &mut indices,
        );
        indices.sort_unstable();
        indices.dedup();
        let positions = indices
            .into_iter()
            .map(|index| index.saturating_add(candidate.position_offset))
            .collect();
        hits.push(FuzzyHit {
            candidate: candidate.clone(),
            score,
            positions,
        });
    }
    (hits, total_matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_newline_patterns() {
        assert!(FuzzyQuery::new("").is_err());
        assert!(FuzzyQuery::new("a\nb").is_err());
        assert!(FuzzyQuery::new("usrcontrlr").is_ok());
    }

    #[test]
    fn scores_abbreviation_and_exact_basename() {
        let query = FuzzyQuery::new("usrcontrlr").unwrap();
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let hit = "app/Http/Controllers/UserController.php";
        assert!(query.score(hit, &mut matcher).is_some());
        assert!(
            query
                .score("app/Http/Controllers/TicketController.php", &mut matcher)
                .is_none()
        );

        let exact = query.score("UserController.php", &mut matcher).unwrap();
        let scattered = query
            .score("uXsXeXrXcXoXnXtXrXoXlXlXeXrX.php", &mut matcher)
            .unwrap();
        assert!(
            exact > scattered,
            "exact {exact} should outrank {scattered}"
        );
    }

    #[test]
    fn multi_atom_and_positions_are_sorted_unique() {
        let query = FuzzyQuery::new("tctrl usr").unwrap();
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let (score, positions) = query
            .score_and_positions("ticket_controller_user.rs", &mut matcher)
            .unwrap();
        assert!(score > 0);
        assert!(!positions.is_empty());
        let mut sorted = positions.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(positions, sorted);
        // Positions are scalar indices within the haystack.
        let chars: Vec<char> = "ticket_controller_user.rs".chars().collect();
        for &position in &positions {
            assert!((position as usize) < chars.len());
        }
    }

    #[test]
    fn rank_orders_by_score_then_length_and_applies_limit() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let query = FuzzyQuery::new("abc").unwrap();
        let make = |display: &str| FuzzyCandidate {
            haystack: display.to_string(),
            display: display.to_string(),
            abs: PathBuf::from("/r").join(display),
            root: PathBuf::from("/r"),
            root_id: None,
            is_dir: false,
            position_offset: 0,
        };
        let candidates = vec![
            make("x/abc_long_name.rs"),
            make("x/abc.rs"),
            make("abc.rs"),
            make("zzz.rs"),
            make("a_b_c.rs"),
        ];
        let (hits, total) = fuzzy_rank(&pool, &query, candidates, 3);
        assert_eq!(total, 4);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].candidate.display, "abc.rs");
        // Scores are non-increasing.
        for pair in hits.windows(2) {
            assert!(pair[0].score >= pair[1].score);
        }
        // Limit 0 = unlimited.
        let query2 = FuzzyQuery::new("abc").unwrap();
        let candidates = vec![make("abc.rs"), make("a_b_c.rs")];
        let (all, total) = fuzzy_rank(&pool, &query2, candidates, 0);
        assert_eq!(total, 2);
        assert_eq!(all.len(), 2);
    }
}
