//! Fuzzy path matching (owned by WP2, uses `nucleo-matcher`).
//!
//! WP1 stub: the types exist so later work packages can fill in scoring and
//! candidate generation without changing the module tree.

use crate::error::{Result, SeekError};

/// Compiled fuzzy query. Construction fails in WP1 until WP2 implements
/// `nucleo_matcher` pattern compilation.
#[derive(Clone, Debug)]
pub struct FuzzyQuery;

impl FuzzyQuery {
    pub fn new(_needle: &str) -> Result<Self> {
        Err(SeekError::NotImplemented("fuzzy search"))
    }
}
