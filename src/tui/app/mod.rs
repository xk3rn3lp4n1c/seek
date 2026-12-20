//! Pure TUI state machine (architecture §9).
//!
//! [`App::update`] maps an [`AppEvent`] to zero or more [`Command`]s and has no
//! terminal, thread or hidden-timer side effects. Debounced work (search start
//! after 120 ms, preview load after 80 ms) is driven by [`AppEvent::Tick`]
//! advancing a virtual clock, so tests can script time deterministically.

mod helpers;
mod input;
mod keys;
mod state;
mod update;

pub use helpers::{PreviewTarget, expand_tabs_with_ranges, parse_ext_list};
pub use input::InputState;
pub use state::{
    App, AppEvent, Command, DEFAULT_VIEWPORT_HEIGHT, DEFAULT_VIEWPORT_WIDTH, FilterState,
    MAX_WARNINGS, OVERLAY_PAGE_ENTRIES, PAGE_ROWS, PREVIEW_DEBOUNCE_MS, PREVIEW_MIN_COLS,
    PreviewResult, PreviewState, PromptKind, QUERY_DEBOUNCE_MS, ResultRow, RowKind, ScopeState,
    StatusState, TICK_MS, TUI_RESULT_CAP, Update,
};
