//! Trigram extraction and posting-list helpers (owned by WP2).
//!
//! WP1 pins only the shared constant consumed by the search planner and
//! verification path. `extract_trigrams`, query-trigram extraction and posting
//! intersection helpers are implemented in WP2 alongside the storage layer.

/// Maximum number of candidate documents accepted from the trigram index.
/// Larger candidate sets fall back to a direct scan (architecture §6.2).
pub const MAX_CANDIDATES: usize = 4_000_000;
