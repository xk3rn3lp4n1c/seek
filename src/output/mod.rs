//! Output formatting: text and NDJSON writers over the search event stream.
//!
//! Text mode (architecture §2.3):
//! - content match: `{path}:{line}:{col}:{snippet}` (1-based byte column)
//! - context line: `{path}-{line}-{snippet}`, groups separated by `--`
//! - file / fuzzy hit: `{path}`; directory: `{path}/`
//! - summary (stdout, only when there is at least one result, preceded by a
//!   blank line): `{N} {noun} | {strategy} | elapsed: {ms:.1} ms`
//!
//! JSON mode (architecture §2.4): one compact NDJSON object per record with a
//! fixed field order, no ANSI, and a summary line that is always written.
//!
//! Warnings always go to stderr as `seek: warning: ...` (capped at 10 lines
//! plus `seek: warning: … and N more`). Broken pipes stop output silently.

mod json;
mod snippet;
mod style;
mod text;
mod writer;

pub use snippet::{
    SnippetView, escape_display, escape_display_remap_positions, escape_path, escape_text,
    format_context_line, format_snippet,
};
pub use writer::Writer;
