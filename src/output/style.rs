//! ANSI styling constants for text output.

pub(super) const STYLE_RESET: &str = "\x1b[0m";
/// Bold cyan for paths.
pub(super) const STYLE_PATH: &str = "\x1b[1;36m";
/// Green for line and column numbers.
pub(super) const STYLE_POS: &str = "\x1b[32m";
/// Bold red for matched ranges.
pub(super) const STYLE_MATCH: &str = "\x1b[1;31m";
/// Dim for context lines, group separators and the summary.
pub(super) const STYLE_DIM: &str = "\x1b[2m";
