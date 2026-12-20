//! Indexed execution: candidate verification and live-scan fallback.

mod content;
mod names;
mod verify;

pub(super) use content::execute_indexed_content;
pub(super) use names::execute_indexed_names;
