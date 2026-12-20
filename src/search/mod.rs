//! Query compilation, search options, the event model, the execution planner
//! and the search engine (architecture §2, §3, §6.2–§6.5, §7).
//!
//! Strategies:
//! - `Strategy::Scan` — direct filesystem scan via [`scanner::scan_parallel`](crate::scanner::scan_parallel)
//!   (or a path-only walk for fuzzy targets).
//! - `Strategy::Index` with `reconcile == false` — strict snapshot
//!   (`--mode indexed`, or fuzzy using the path table): trigram/name candidates
//!   are verified against live bytes; results are reported as `snapshot`.
//! - `Strategy::Index` with `reconcile == true` — `--mode auto`:
//!   `indexed+scan`. Reconcile metadata first, verify unchanged candidates,
//!   then live-scan added/changed files. Never reports duplicates and never
//!   misses unchanged results.

pub mod fuzzy;
pub mod literal;
pub mod regex;
pub mod trigram;

mod engine;
mod events;
mod execute;
mod indexed;
mod options;
mod plan;
mod query;
mod summary;

pub use engine::Engine;
pub use events::{
    ContextEvent, DirEvent, DisplayPath, EventSink, EventSource, FileEvent, FuzzyEvent, MatchEvent,
    SearchEvent, SearchRoot, WarningEvent,
};
pub use options::{ColorMode, ExecMode, SearchMode, SearchOptions, Target};
pub use query::{ContentMatcher, NameMatcher, Query};
pub use summary::{
    DaemonFreshness, Freshness, PruneCounts, ReconcileCounts, RootOutcome, RunSummary, SkipCounts,
    SnapshotInfo, Stats,
};
