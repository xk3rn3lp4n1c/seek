//! Headless TUI tests (architecture §13): state machine scripts, TestBackend
//! render assertions, escaping, editor table and a real Engine → worker flow.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};

use seek::config::AppPaths;
use seek::search::{
    ColorMode, DirEvent, DisplayPath, EventSource, ExecMode, FileEvent, Freshness, FuzzyEvent,
    MatchEvent, RunSummary, SearchEvent, SearchMode, SearchOptions, Stats, Target,
};
use seek::tui::app::{
    App, AppEvent, Command, PreviewResult, PreviewState, RowKind, StatusState, TUI_RESULT_CAP,
    Update, expand_tabs_with_ranges, parse_ext_list,
};
use seek::tui::editor::{Platform, command_from_spec, editor_command_resolved, fallback_opener};
use seek::tui::terminal_check_error;
use seek::tui::ui;
use seek::tui::worker::{PreviewWorker, SearchWorker, load_preview};

// ── Helpers ─────────────────────────────────────────────────────────────────

fn base_options() -> SearchOptions {
    SearchOptions {
        query: String::new(),
        target: Target::Content,
        regex: false,
        ignore_case: false,
        paths: vec![PathBuf::from(".")],
        global: false,
        ext: Vec::new(),
        hidden: false,
        no_ignore: false,
        include_sensitive: false,
        follow_links: false,
        max_file_size: 4 * 1024 * 1024,
        threads: 1,
        limit: 0,
        context: 0,
        mode: SearchMode::Auto,
        json: false,
        color: ColorMode::Never,
        stats: false,
    }
}

fn key(code: KeyCode) -> AppEvent {
    AppEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(ch: char) -> AppEvent {
    AppEvent::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL))
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        let cmds = app.update(key(KeyCode::Char(ch)));
        assert!(cmds.is_empty(), "typing must not emit commands directly");
    }
}

fn tick(app: &mut App) -> Vec<Command> {
    app.update(AppEvent::Tick)
}

fn ticks(app: &mut App, count: usize) -> Vec<Command> {
    let mut cmds = Vec::new();
    for _ in 0..count {
        cmds.extend(tick(app));
    }
    cmds
}

fn extract_start(cmds: &[Command]) -> Option<(u64, SearchOptions)> {
    cmds.iter().find_map(|cmd| match cmd {
        Command::StartSearch { seq, opts } => Some((*seq, opts.clone())),
        _ => None,
    })
}

fn start_of(cmds: &[Command]) -> (u64, SearchOptions) {
    extract_start(cmds).unwrap_or_else(|| panic!("expected StartSearch in {cmds:?}"))
}

fn summary(results: u64, mode: ExecMode, elapsed_ms: u64) -> RunSummary {
    RunSummary {
        results,
        mode,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_millis(elapsed_ms),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    }
}

fn dpath(display: &str) -> DisplayPath {
    DisplayPath {
        display: display.to_string(),
        abs: PathBuf::from("/repo").join(display),
        root: PathBuf::from("/repo"),
        root_id: None,
    }
}

fn match_event(
    display: &str,
    line: u64,
    col: u64,
    text: &[u8],
    ranges: Vec<(u32, u32)>,
) -> SearchEvent {
    SearchEvent::Match(MatchEvent {
        path: dpath(display),
        line,
        col,
        ranges,
        line_bytes: text.to_vec(),
        source: EventSource::Scan,
    })
}

fn file_event(display: &str) -> SearchEvent {
    SearchEvent::File(FileEvent {
        path: dpath(display),
        size: 12,
        mtime_ms: 0,
        ext: Some("rs".to_string()),
        source: EventSource::Scan,
    })
}

fn dir_event(display: &str) -> SearchEvent {
    SearchEvent::Dir(DirEvent {
        path: dpath(display),
        source: EventSource::Scan,
    })
}

fn fuzzy_event(display: &str, positions: Vec<u32>, is_dir: bool) -> SearchEvent {
    SearchEvent::Fuzzy(FuzzyEvent {
        path: dpath(display),
        score: 100,
        positions,
        is_dir,
    })
}

/// Create an app with query "needle", run the initial search start and feed
/// `events` as a batch for the current sequence.
fn app_with_results(events: Vec<SearchEvent>) -> App {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, _) = start_of(&cmds);
    assert_eq!(seq, 1);
    let cmds = app.update(AppEvent::SearchUpdate(Update::Batch { seq, events }));
    assert!(cmds.is_empty());
    app
}

fn buffer_text(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut out = String::new();
    for y in 0..area.height {
        let mut line = String::new();
        for x in 0..area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn buffer_has_control(buffer: &Buffer) -> bool {
    let area = buffer.area;
    for y in 0..area.height {
        for x in 0..area.width {
            if buffer[(x, y)].symbol().chars().any(|c| c.is_control()) {
                return true;
            }
        }
    }
    false
}

fn render_buffer(app: &App, width: u16, height: u16) -> (String, Buffer) {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| ui::render(frame, app))
        .expect("draw frame");
    let buffer = terminal.backend().buffer().clone();
    (buffer_text(&buffer), buffer)
}

fn render_text(app: &App, width: u16, height: u16) -> String {
    render_buffer(app, width, height).0
}

fn render_themed_buffer(app: &App, width: u16, height: u16, theme: &ui::Theme) -> (String, Buffer) {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| ui::render_themed(frame, app, theme))
        .expect("draw frame");
    let buffer = terminal.backend().buffer().clone();
    (buffer_text(&buffer), buffer)
}

/// Locate the row containing `needle` and the x offset (in cells) of the
/// first occurrence of `symbol` within that row.
fn cell_for(buffer: &Buffer, needle: &str, symbol: &str) -> Option<(u16, u16)> {
    let area = buffer.area;
    for y in 0..area.height {
        let mut line = String::new();
        for x in 0..area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        if let Some(pos) = line.find(needle) {
            let symbol_pos = line[pos..].find(symbol).map_or(pos, |offset| pos + offset);
            let x = line[..symbol_pos].chars().count() as u16;
            return Some((x, y));
        }
    }
    None
}

// ── Query editing and debounce ──────────────────────────────────────────────

#[test]
fn typing_debounces_search_for_120ms() {
    let mut app = App::new(base_options());
    type_text(&mut app, "needle");
    assert_eq!(app.input.text, "needle");
    assert_eq!(app.input.cursor, 6);
    assert!(app.results.is_empty());

    // 3 ticks = 90 ms: not yet due.
    let cmds = ticks(&mut app, 3);
    assert!(
        extract_start(&cmds).is_none(),
        "search started too early: {cmds:?}"
    );

    // 4th tick = 120 ms: search starts.
    let cmds = tick(&mut app);
    let (seq, opts) = start_of(&cmds);
    assert_eq!(seq, 1);
    assert_eq!(opts.query, "needle");
    assert_eq!(opts.mode, SearchMode::Auto);
    assert_eq!(opts.limit, TUI_RESULT_CAP);
    assert_eq!(opts.threads, 1);
    assert!(!opts.json && !opts.stats);
    assert_eq!(opts.paths, vec![PathBuf::from(".")]);
    assert!(matches!(app.status, StatusState::Searching));
    assert_eq!(app.seq, 1);
}

#[test]
fn typing_again_resets_the_debounce_window() {
    let mut app = App::new(base_options());
    type_text(&mut app, "ne");
    let cmds = ticks(&mut app, 3);
    assert!(extract_start(&cmds).is_none());
    type_text(&mut app, "ed");
    let cmds = ticks(&mut app, 3);
    assert!(extract_start(&cmds).is_none());
    let cmds = tick(&mut app);
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.query, "need");
}

#[test]
fn initial_query_starts_on_first_tick() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, opts) = start_of(&cmds);
    assert_eq!(seq, 1);
    assert_eq!(opts.query, "needle");
}

#[test]
fn cursor_editing_keys() {
    let mut app = App::new(base_options());
    type_text(&mut app, "abc");
    app.update(key(KeyCode::Left));
    app.update(key(KeyCode::Left));
    assert_eq!(app.input.cursor, 1);
    let cmds = app.update(key(KeyCode::Char('X')));
    assert!(cmds.is_empty());
    assert_eq!(app.input.text, "aXbc");
    assert_eq!(app.input.cursor, 2);
    app.update(key(KeyCode::Home));
    assert_eq!(app.input.cursor, 0);
    let cmds = app.update(key(KeyCode::Delete));
    assert!(cmds.is_empty());
    assert_eq!(app.input.text, "Xbc");
    app.update(key(KeyCode::End));
    assert_eq!(app.input.cursor, 3);
    let cmds = app.update(key(KeyCode::Backspace));
    assert!(cmds.is_empty());
    assert_eq!(app.input.text, "Xb");
    app.update(key(KeyCode::Right));
    assert_eq!(app.input.cursor, 2);
}

#[test]
fn paste_filters_control_characters() {
    let mut app = App::new(base_options());
    let cmds = app.update(AppEvent::Paste("hello\nworld\t!".to_string()));
    assert!(cmds.is_empty());
    // Newlines become a single space; other control characters are dropped.
    assert_eq!(app.input.text, "hello world!");
    let cmds = ticks(&mut app, 4);
    assert_eq!(start_of(&cmds).1.query, "hello world!");

    // CRLF counts as one line break and other control bytes never survive.
    let mut app = App::new(base_options());
    app.update(AppEvent::Paste("one\r\ntwo\x07three".to_string()));
    assert_eq!(app.input.text, "one twothree");
}

#[test]
fn esc_clears_query_and_cancels_search_then_is_inert() {
    let mut app = app_with_results(vec![match_event("a.rs", 1, 1, b"needle", vec![(0, 6)])]);
    assert_eq!(app.results.len(), 1);
    let cmds = app.update(key(KeyCode::Esc));
    assert!(cmds.iter().any(|c| matches!(c, Command::CancelSearch)));
    assert!(app.input.text.is_empty());
    assert!(app.results.is_empty());
    assert_eq!(app.selected, 0);
    assert!(matches!(app.status, StatusState::Idle));
    // Clearing bumped the sequence so stale worker updates are dropped.
    assert_eq!(app.seq, 2);
    let cmds = app.update(key(KeyCode::Esc));
    assert!(cmds.is_empty());
}

#[test]
fn backspace_to_empty_clears_search() {
    let mut app = App::new(base_options());
    type_text(&mut app, "a");
    let cmds = ticks(&mut app, 4);
    assert!(extract_start(&cmds).is_some());
    let cmds = app.update(key(KeyCode::Backspace));
    assert!(cmds.iter().any(|c| matches!(c, Command::CancelSearch)));
    assert!(app.input.text.is_empty());
    assert!(matches!(app.status, StatusState::Idle));
}

#[test]
fn result_cap_limits_options() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.limit = 10;
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    assert_eq!(start_of(&cmds).1.limit, 10);

    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.limit = TUI_RESULT_CAP + 123;
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    assert_eq!(start_of(&cmds).1.limit, TUI_RESULT_CAP);
}

// ── Navigation and preview debounce ─────────────────────────────────────────

#[test]
fn navigation_moves_and_debounces_preview() {
    let events: Vec<SearchEvent> = (1..=40)
        .map(|line| match_event("a.rs", line, 1, b"needle", vec![(0, 6)]))
        .collect();
    let mut app = app_with_results(events);
    assert_eq!(app.results.len(), 40);
    assert_eq!(app.selected, 0);

    // Moving selection emits no command immediately.
    let cmds = app.update(key(KeyCode::Down));
    assert!(cmds.is_empty());
    assert_eq!(app.selected, 1);

    // Preview load is debounced by 80 ms (3 ticks at 30 ms).
    let cmds = ticks(&mut app, 2);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Command::LoadPreview { .. })),
        "preview loaded too early"
    );
    let cmds = tick(&mut app);
    let cmd = cmds
        .iter()
        .find_map(|c| match c {
            Command::LoadPreview {
                seq,
                path,
                line,
                ranges,
            } => Some((*seq, path.clone(), *line, ranges.clone())),
            _ => None,
        })
        .expect("LoadPreview after 80 ms");
    assert_eq!(cmd.0, 1);
    assert_eq!(cmd.1, PathBuf::from("/repo/a.rs"));
    assert_eq!(cmd.2, Some(2));
    assert_eq!(cmd.3, vec![(0, 6)]);
    assert_eq!(
        app.preview,
        PreviewState::Loading {
            path: PathBuf::from("/repo/a.rs")
        }
    );

    // Up at the top clamps; Ctrl+P/Ctrl+N mirror Up/Down.
    app.update(key(KeyCode::Up));
    assert_eq!(app.selected, 0);
    app.update(ctrl('n'));
    assert_eq!(app.selected, 1);
    app.update(ctrl('p'));
    assert_eq!(app.selected, 0);

    // Page down/up and Ctrl+D/Ctrl+U move 15 rows and clamp at the end.
    app.update(key(KeyCode::PageDown));
    assert_eq!(app.selected, 15);
    app.update(ctrl('d'));
    assert_eq!(app.selected, 30);
    app.update(key(KeyCode::PageDown));
    assert_eq!(app.selected, 39);
    app.update(ctrl('u'));
    assert_eq!(app.selected, 24);
    app.update(key(KeyCode::PageUp));
    assert_eq!(app.selected, 9);
}

// ── Enter: editor vs. directory scope ───────────────────────────────────────

#[test]
fn enter_on_content_row_opens_editor() {
    let mut app = app_with_results(vec![match_event(
        "src/main.rs",
        12,
        4,
        b"xx needle yy",
        vec![(3, 9)],
    )]);
    let cmds = app.update(key(KeyCode::Enter));
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        Command::OpenEditor { abs, line, col } => {
            assert_eq!(abs, &PathBuf::from("/repo/src/main.rs"));
            assert_eq!(*line, Some(12));
            assert_eq!(*col, Some(4));
        }
        other => panic!("expected OpenEditor, got {other:?}"),
    }
}

#[test]
fn enter_on_file_and_fuzzy_rows_opens_editor() {
    let mut app = app_with_results(vec![file_event("src/lib.rs")]);
    let cmds = app.update(key(KeyCode::Enter));
    match &cmds[0] {
        Command::OpenEditor { abs, line, col } => {
            assert_eq!(abs, &PathBuf::from("/repo/src/lib.rs"));
            assert_eq!(*line, None);
            assert_eq!(*col, None);
        }
        other => panic!("expected OpenEditor, got {other:?}"),
    }

    let mut app = app_with_results(vec![fuzzy_event("app/UserController.php", vec![4], false)]);
    let cmds = app.update(key(KeyCode::Enter));
    match &cmds[0] {
        Command::OpenEditor { abs, line, col } => {
            assert_eq!(abs, &PathBuf::from("/repo/app/UserController.php"));
            assert_eq!(*line, None);
            assert_eq!(*col, None);
        }
        other => panic!("expected OpenEditor, got {other:?}"),
    }
}

#[test]
fn enter_on_dir_row_sets_local_scope_and_researches() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.global = true;
    opts.paths = vec![PathBuf::from("src")];
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, _) = start_of(&cmds);
    app.update(AppEvent::SearchUpdate(Update::Batch {
        seq,
        events: vec![dir_event("modules/controllers")],
    }));
    assert!(app.filters.global);

    let cmds = app.update(key(KeyCode::Enter));
    let (new_seq, opts) = start_of(&cmds);
    assert_eq!(new_seq, seq + 1);
    assert_eq!(opts.query, "needle");
    assert!(!opts.global);
    assert_eq!(opts.paths, vec![PathBuf::from("/repo/modules/controllers")]);
    assert_eq!(app.scope.local_paths, opts.paths);
    assert!(!app.filters.global);
    assert!(app.results.is_empty());

    // Global toggle off restores the local scope established by Enter.
    let cmds = app.update(ctrl('g'));
    let (_, opts) = start_of(&cmds);
    assert!(opts.global);
    assert!(opts.paths.is_empty());
    let cmds = app.update(ctrl('g'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.global);
    assert_eq!(opts.paths, app.scope.local_paths);
}

#[test]
fn enter_on_fuzzy_dir_row_sets_scope() {
    let mut app = app_with_results(vec![fuzzy_event("src/generated", vec![0], true)]);
    let cmds = app.update(key(KeyCode::Enter));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.paths, vec![PathBuf::from("/repo/src/generated")]);
}

#[test]
fn enter_with_no_results_is_inert() {
    let mut app = App::new(base_options());
    type_text(&mut app, "needle");
    let cmds = ticks(&mut app, 4);
    assert!(extract_start(&cmds).is_some());
    let cmds = app.update(key(KeyCode::Enter));
    assert!(cmds.is_empty());
}

// ── Filters, target and toggles ─────────────────────────────────────────────

#[test]
fn target_cycles_content_file_dir_fuzzy() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let _ = tick(&mut app);

    let cmds = app.update(ctrl('f'));
    let (seq1, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::FileName);
    assert_eq!(seq1, 2);

    let cmds = app.update(ctrl('f'));
    let (seq2, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::DirName);
    assert_eq!(seq2, 3);

    let cmds = app.update(ctrl('f'));
    let (seq3, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::FuzzyPath);
    assert_eq!(seq3, 4);
    assert!(!opts.regex);

    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::Content);
}

#[test]
fn dir_target_drops_ext_and_fuzzy_drops_regex() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.ext = vec!["php".to_string()];
    opts.regex = true;
    let mut app = App::new(opts);
    let _ = tick(&mut app);

    // Content with regex and ext keeps both.
    let cmds = app.update(ctrl('o'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.ext, vec!["php"]);
    assert!(opts.regex);

    // FileName keeps regex + ext.
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::FileName);
    assert!(opts.regex);
    assert_eq!(opts.ext, vec!["php"]);

    // DirName cannot combine with --ext.
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::DirName);
    assert!(opts.ext.is_empty());

    // FuzzyPath clears regex (regex + fuzzy is invalid).
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::FuzzyPath);
    assert!(!opts.regex);

    // Ctrl+R from a fuzzy target returns to Content with regex enabled.
    let cmds = app.update(ctrl('r'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::Content);
    assert!(opts.regex);
}

#[test]
fn filter_toggles_update_options() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.paths = vec![PathBuf::from("src")];
    let mut app = App::new(opts);
    let _ = tick(&mut app);

    let cmds = app.update(ctrl('t'));
    let (_, opts) = start_of(&cmds);
    assert!(opts.ignore_case);
    let cmds = app.update(ctrl('t'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.ignore_case);

    let cmds = app.update(ctrl('k'));
    let (_, opts) = start_of(&cmds);
    assert!(opts.hidden);
    let cmds = app.update(ctrl('k'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.hidden);

    let cmds = app.update(ctrl('g'));
    let (_, opts) = start_of(&cmds);
    assert!(opts.global);
    assert!(opts.paths.is_empty());
    let cmds = app.update(ctrl('g'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.global);
    assert_eq!(opts.paths, vec![PathBuf::from("src")]);

    let cmds = app.update(ctrl('r'));
    let (_, opts) = start_of(&cmds);
    assert!(opts.regex);
    let cmds = app.update(ctrl('r'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.regex);

    // Ctrl+O refreshes with a new sequence.
    let before = app.seq;
    let cmds = app.update(ctrl('o'));
    let (seq, _) = start_of(&cmds);
    assert_eq!(seq, before + 1);
}

#[test]
fn ext_prompt_applies_clears_and_cancels() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let _ = tick(&mut app);

    // Open prompt: no search yet, editing goes to the prompt only.
    let cmds = app.update(ctrl('e'));
    assert!(cmds.is_empty());
    assert_eq!(app.input.prompt, Some(seek::tui::app::PromptKind::Ext));
    assert_eq!(app.input.text, "needle");
    type_text(&mut app, "PHP, .ts,php,");
    assert_eq!(app.input.prompt_text, "PHP, .ts,php,");
    let cmds = app.update(key(KeyCode::Enter));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.ext, vec!["php", "ts"]);
    assert_eq!(app.filters.ext, vec!["php", "ts"]);
    assert!(app.input.prompt.is_none());

    // Re-opening seeds the prompt with the current extension list; Esc cancels.
    app.update(ctrl('e'));
    assert_eq!(app.input.prompt_text, "php,ts");
    let cmds = app.update(key(KeyCode::Char('x')));
    assert!(cmds.is_empty());
    let cmds = app.update(key(KeyCode::Esc));
    assert!(cmds.is_empty());
    assert!(app.input.prompt.is_none());
    assert_eq!(app.filters.ext, vec!["php", "ts"]);
    assert_eq!(app.input.text, "needle");

    // Empty prompt input clears the extension filter.
    app.update(ctrl('e'));
    for _ in 0.."php,ts".len() {
        let cmds = app.update(key(KeyCode::Backspace));
        assert!(cmds.is_empty());
    }
    assert!(app.input.prompt_text.is_empty());
    let cmds = tick(&mut app);
    assert!(extract_start(&cmds).is_none());
    let cmds = app.update(key(KeyCode::Enter));
    let (_, opts) = start_of(&cmds);
    assert!(opts.ext.is_empty());
}

#[test]
fn parse_ext_list_normalizes() {
    assert_eq!(parse_ext_list(" PHP, ts ,.php,, "), vec!["php", "ts"]);
    assert!(parse_ext_list("   ").is_empty());
}

#[test]
fn reset_filters_restores_initial_state() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.target = Target::Content;
    opts.ext = vec!["rs".to_string()];
    opts.paths = vec![PathBuf::from("src")];
    let mut app = App::new(opts);
    let _ = tick(&mut app);

    // Change several filters and scope into a directory.
    app.update(ctrl('f'));
    app.update(ctrl('t'));
    app.update(ctrl('k'));
    app.update(ctrl('g'));
    let cmds = app.update(ctrl('r'));
    assert!(extract_start(&cmds).is_some());
    app.update(ctrl('e'));

    let cmds = app.update(ctrl('w'));
    assert!(cmds.iter().any(|c| matches!(c, Command::ResetSearch)));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.query, "needle");
    assert_eq!(opts.target, Target::Content);
    assert!(!opts.ignore_case);
    assert!(!opts.hidden);
    assert!(!opts.global);
    assert!(!opts.regex);
    assert_eq!(opts.ext, vec!["rs"]);
    assert_eq!(opts.paths, vec![PathBuf::from("src")]);
    assert!(app.input.prompt.is_none());
}

// ── Help overlay and quit ───────────────────────────────────────────────────

#[test]
fn help_overlay_toggles_and_swallows_keys() {
    let mut app = App::new(base_options());
    type_text(&mut app, "abc");
    let cmds = app.update(key(KeyCode::F(1)));
    assert!(cmds.is_empty());
    assert!(app.show_help);
    let cmds = app.update(key(KeyCode::Char('x')));
    assert!(cmds.is_empty());
    assert_eq!(app.input.text, "abc");
    let cmds = app.update(key(KeyCode::Esc));
    assert!(cmds.is_empty());
    assert!(!app.show_help);
    assert_eq!(app.input.text, "abc");

    app.update(key(KeyCode::F(1)));
    assert!(app.show_help);
    app.update(key(KeyCode::F(1)));
    assert!(!app.show_help);

    // Ctrl+C still quits while help is open.
    app.update(key(KeyCode::F(1)));
    let cmds = app.update(ctrl('c'));
    assert!(cmds.iter().any(|c| matches!(c, Command::Quit)));
}

#[test]
fn ctrl_c_cancels_and_quits() {
    let mut app = App::new(base_options());
    let cmds = app.update(ctrl('c'));
    assert!(cmds.iter().any(|c| matches!(c, Command::CancelSearch)));
    assert!(matches!(cmds.last(), Some(Command::Quit)));
}

// ── Worker updates and stale sequences ──────────────────────────────────────

#[test]
fn stale_worker_updates_are_dropped() {
    let mut app = App::new(base_options());
    type_text(&mut app, "needle");
    let cmds = ticks(&mut app, 4);
    let (seq, _) = start_of(&cmds);
    assert_eq!(seq, 1);

    let stale = seq + 7;
    app.update(AppEvent::SearchUpdate(Update::Batch {
        seq: stale,
        events: vec![match_event("a.rs", 1, 1, b"needle", vec![(0, 6)])],
    }));
    assert!(app.results.is_empty());
    app.update(AppEvent::SearchUpdate(Update::Failed {
        seq: stale,
        message: "boom".to_string(),
    }));
    assert!(matches!(app.status, StatusState::Searching));
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq: stale,
        summary: summary(0, ExecMode::Scan, 1),
    }));
    assert!(matches!(app.status, StatusState::Searching));

    app.update(AppEvent::SearchUpdate(Update::Batch {
        seq,
        events: vec![match_event("a.rs", 1, 1, b"needle", vec![(0, 6)])],
    }));
    assert_eq!(app.results.len(), 1);
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq,
        summary: summary(1, ExecMode::Scan, 2),
    }));
    assert!(matches!(app.status, StatusState::Done(_)));

    // A subsequent search invalidates the previous sequence.
    type_text(&mut app, "x");
    let cmds = ticks(&mut app, 4);
    let (seq2, _) = start_of(&cmds);
    assert_eq!(seq2, 2);
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq,
        summary: summary(1, ExecMode::Scan, 2),
    }));
    assert!(matches!(app.status, StatusState::Searching));
    app.update(AppEvent::SearchUpdate(Update::Failed {
        seq: seq2,
        message: "invalid regex".to_string(),
    }));
    match &app.status {
        StatusState::Error(message) => assert_eq!(message, "invalid regex"),
        other => panic!("expected Error, got {other:?}"),
    }
    assert!(app.results.is_empty());
}

#[test]
fn warnings_are_collected_and_done_without_results_clears_preview() {
    use seek::search::WarningEvent;
    let app = app_with_results(vec![SearchEvent::Warning(WarningEvent {
        message: "cannot read x".to_string(),
        path: None,
    })]);
    assert_eq!(app.warnings.len(), 1);
    assert!(app.results.is_empty());
    assert_eq!(app.preview, PreviewState::Empty);
}

#[test]
fn preview_events_apply_only_when_accepting_and_seq_matches() {
    let mut app = App::new(base_options());
    let state = PreviewState::Error("nope".to_string());
    // A result tagged with an older request sequence is dropped.
    app.update(AppEvent::Preview(PreviewResult {
        seq: app.preview_seq + 1,
        state: state.clone(),
    }));
    assert_eq!(app.preview, PreviewState::Empty);
    app.update(AppEvent::Preview(PreviewResult {
        seq: app.preview_seq,
        state: state.clone(),
    }));
    assert_eq!(app.preview, state);

    // Starting a search flips accepting off until a preview is requested.
    type_text(&mut app, "needle");
    let _ = ticks(&mut app, 4);
    app.update(AppEvent::Preview(PreviewResult {
        seq: app.preview_seq,
        state: PreviewState::Error("stale".to_string()),
    }));
    assert_eq!(app.preview, PreviewState::Empty);

    // After a new preview request, only the matching sequence is applied.
    app.preview_accepting = true;
    app.preview_seq = 7;
    app.update(AppEvent::Preview(PreviewResult {
        seq: 6,
        state: PreviewState::Error("old request".to_string()),
    }));
    assert_ne!(
        app.preview,
        PreviewState::Error("old request".to_string()),
        "stale seq must be ignored"
    );
    app.update(AppEvent::Preview(PreviewResult {
        seq: 7,
        state: PreviewState::Error("current request".to_string()),
    }));
    assert_eq!(
        app.preview,
        PreviewState::Error("current request".to_string())
    );
}

// ── Render tests (TestBackend) ──────────────────────────────────────────────

#[test]
fn render_shows_query_rows_status_and_preview_title() {
    let events = vec![
        match_event("src/main.rs", 12, 4, b"xx needle yy", vec![(3, 9)]),
        dir_event("src/lib"),
        file_event("Cargo.toml"),
    ];
    let mut app = app_with_results(events);
    let seq = app.seq;
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq,
        summary: summary(3, ExecMode::Scan, 2),
    }));
    // One retry summary with a precise elapsed value for status assertions.
    app.status = StatusState::Done(summary(3, ExecMode::Scan, 2));

    let text = render_text(&app, 100, 30);
    assert!(text.contains("> needle"), "header missing:\n{text}");
    assert!(
        text.contains("Results 1/3"),
        "scroll indicator missing:\n{text}"
    );
    assert!(
        text.contains("src/main.rs:12:4:xx needle yy"),
        "content row missing:\n{text}"
    );
    assert!(text.contains("src/lib/"), "dir row missing:\n{text}");
    assert!(text.contains("Cargo.toml"), "file row missing:\n{text}");
    assert!(
        text.contains("3 results | scan | 2.0 ms | content | flags: none"),
        "status bar missing:\n{text}"
    );
    assert!(text.contains("Preview"), "preview panel missing:\n{text}");
}

#[test]
fn render_status_flags_and_searching_indicator() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    assert!(extract_start(&cmds).is_some());
    app.filters.target = Target::FileName;
    app.filters.ignore_case = true;
    app.filters.regex = true;
    app.filters.ext = vec!["php".to_string(), "ts".to_string()];
    app.filters.hidden = true;
    app.filters.global = true;

    let text = render_text(&app, 120, 24);
    assert!(
        text.contains(
            "0 results | [searching…] | file | flags: ci regex ext=php,ts hidden global | F1 help"
        ),
        "status bar missing:\n{text}"
    );
    assert!(text.contains("Searching…"));
}

#[test]
fn render_limit_reached_and_error_states() {
    let mut app = app_with_results(vec![match_event("a.rs", 1, 1, b"needle", vec![(0, 6)])]);
    let mut done = summary(1, ExecMode::Scan, 5);
    done.limit_reached = true;
    app.status = StatusState::Done(done);
    let text = render_text(&app, 100, 20);
    assert!(
        text.contains("1 result (limit reached)"),
        "status missing:\n{text}"
    );

    let mut app = app_with_results(vec![]);
    app.status = StatusState::Done(summary(0, ExecMode::Scan, 1));
    let text = render_text(&app, 100, 20);
    assert!(text.contains("No results"), "{text}");
    assert!(text.contains("0 results |"), "{text}");

    let mut app = App::new(base_options());
    let text = render_text(&app, 100, 20);
    assert!(
        text.contains("Type a query to search. F1 for help."),
        "{text}"
    );

    app.status = StatusState::Error("invalid regex (\n".to_string());
    let (text, buffer) = render_buffer(&app, 100, 20);
    assert!(text.contains("error: invalid regex"), "{text}");
    assert!(!buffer_has_control(&buffer));
}

#[test]
fn render_preview_file_with_highlight_and_truncation() {
    let abs = PathBuf::from("/repo/src/main.rs");
    let mut app = app_with_results(vec![match_event(
        "src/main.rs",
        2,
        1,
        b"xx needle yy",
        vec![(3, 9)],
    )]);
    app.preview = PreviewState::File {
        path: abs.clone(),
        lines: vec![
            "first line".to_string(),
            "xx needle yy".to_string(),
            "third line".to_string(),
        ],
        highlight_line: Some(2),
        ranges: vec![(3, 9)],
        truncated: false,
    };
    let (text, buffer) = render_buffer(&app, 100, 30);
    assert!(text.contains("src/main.rs (3 lines)"), "{text}");
    assert!(text.contains("first line"), "{text}");
    assert!(text.contains("xx needle yy"), "{text}");
    assert!(text.contains("third line"), "{text}");

    // The matched range on the highlight line is red + bold.
    let (x, y) = cell_for(&buffer, "xx needle yy", "n").expect("highlight line cell");
    // Find the actual needle start (the first 'n' in the line after the line number).
    let mut needle_x = x;
    let area = buffer.area;
    let row: String = (0..area.width).map(|cx| buffer[(cx, y)].symbol()).collect();
    // The line number prefix precedes the content; locate "xx needle".
    if let Some(pos) = row.find("xx needle") {
        needle_x = (row[..pos].chars().count() + 3) as u16;
    }
    let cell = &buffer[(needle_x, y)];
    assert_eq!(cell.fg, Color::Red, "match range should be red");
    assert!(cell.modifier.contains(Modifier::BOLD));

    // Truncated files show a footer and title marker.
    app.preview = PreviewState::File {
        path: abs,
        lines: vec!["a".to_string(); 5],
        highlight_line: Some(1),
        ranges: Vec::new(),
        truncated: true,
    };
    let text = render_text(&app, 100, 18);
    assert!(text.contains("(5 lines, truncated)"), "{text}");
    assert!(text.contains("… (truncated)"), "{text}");
}

#[test]
fn render_preview_dir_binary_and_error() {
    let mut app = app_with_results(vec![dir_event("src")]);
    app.preview = PreviewState::Dir {
        path: PathBuf::from("/repo/src"),
        entries: vec!["a.rs".to_string(), "nested/".to_string()],
    };
    let text = render_text(&app, 100, 24);
    assert!(text.contains("src/ (2 entries)"), "{text}");
    assert!(text.contains("a.rs"), "{text}");
    assert!(text.contains("nested/"), "{text}");

    app.preview = PreviewState::Binary {
        path: PathBuf::from("/repo/data.bin"),
        size: 123,
    };
    let text = render_text(&app, 100, 24);
    assert!(text.contains("Binary file (123 bytes)"), "{text}");
    assert!(text.contains("data.bin (binary, 123 bytes)"), "{text}");

    app.preview = PreviewState::Error("cannot open /repo/missing.rs: No such file".to_string());
    let text = render_text(&app, 100, 24);
    assert!(text.contains("Preview error"), "{text}");
    assert!(text.contains("cannot open /repo/missing.rs"), "{text}");

    app.preview = PreviewState::Empty;
    let text = render_text(&app, 100, 24);
    assert!(text.contains("No preview"), "{text}");

    app.preview = PreviewState::Loading {
        path: PathBuf::from("/repo/slow.rs"),
    };
    let text = render_text(&app, 100, 24);
    assert!(text.contains("Loading…"), "{text}");
}

#[test]
fn preview_is_hidden_below_80_columns_and_toggleable() {
    let mut app = app_with_results(vec![match_event(
        "src/main.rs",
        1,
        1,
        b"needle line",
        vec![(0, 6)],
    )]);
    app.preview = PreviewState::File {
        path: PathBuf::from("/repo/src/main.rs"),
        lines: vec!["PREVIEW_SECRET_LINE".to_string()],
        highlight_line: None,
        ranges: Vec::new(),
        truncated: false,
    };
    let narrow = render_text(&app, 70, 20);
    assert!(!narrow.contains("PREVIEW_SECRET_LINE"), "{narrow}");
    assert!(narrow.contains("src/main.rs:1:1:needle line"), "{narrow}");
    let wide = render_text(&app, 100, 20);
    assert!(wide.contains("PREVIEW_SECRET_LINE"), "{wide}");

    // Tab toggles preview_enabled.
    let cmds = app.update(key(KeyCode::Tab));
    assert!(cmds.is_empty());
    assert!(!app.preview_enabled);
    let wide = render_text(&app, 100, 20);
    assert!(!wide.contains("PREVIEW_SECRET_LINE"), "{wide}");
    app.update(key(KeyCode::Tab));
    assert!(app.preview_enabled);
}

#[test]
fn render_help_overlay() {
    let mut app = App::new(base_options());
    app.show_help = true;
    let text = render_text(&app, 100, 30);
    assert!(text.contains("Help"), "{text}");
    assert!(text.contains("toggle preview panel"), "{text}");
    assert!(text.contains("Ctrl+C"), "{text}");
    assert!(text.contains("quit"), "{text}");
}

#[test]
fn fuzzy_rows_bold_matched_characters() {
    let mut app = app_with_results(vec![fuzzy_event(
        "app/UserController.php",
        vec![4, 8],
        false,
    )]);
    app.preview_enabled = false;
    let (text, buffer) = render_buffer(&app, 100, 20);
    assert!(text.contains("app/UserController.php"), "{text}");
    let (x, y) = cell_for(&buffer, "app/UserController.php", "U").expect("fuzzy path row");
    // Recompute exact x for the 'U' in the row.
    let area = buffer.area;
    let row: String = (0..area.width).map(|cx| buffer[(cx, y)].symbol()).collect();
    let pos = row.find("app/UserController.php").expect("path in row");
    let u_x = (row[..pos].chars().count() + row[pos..].find('U').unwrap()) as u16;
    let _ = x;
    let cell = &buffer[(u_x, y)];
    assert_eq!(cell.fg, Color::Yellow, "matched char should be highlighted");
    assert!(cell.modifier.contains(Modifier::BOLD));
    // An unmatched character keeps the cyan path style.
    let a_pos = row[..pos].chars().count() as u16;
    let cell = &buffer[(a_pos, y)];
    assert_eq!(cell.fg, Color::Cyan);
}

#[test]
fn control_characters_never_reach_the_terminal_buffer() {
    let event = match_event(
        "evil\x1b[31m.txt\x07",
        1,
        1,
        b"\x1b[31mneedle\x1b[0m\x07",
        vec![(5, 11)],
    );
    let mut app = app_with_results(vec![event]);
    // Hide the preview so the results panel is wide enough for the full row.
    app.preview_enabled = false;
    let (text, buffer) = render_buffer(&app, 100, 30);
    assert!(!buffer_has_control(&buffer), "raw control char in buffer");
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\x07'));
    assert!(text.contains("evil\\x1B[31m.txt\\x07"), "{text}");
    assert!(text.contains("\\x1B[31mneedle\\x1B[0m\\x07"), "{text}");

    app.preview_enabled = true;
    app.preview = PreviewState::File {
        path: PathBuf::from("/tmp/evil\x1b[31m"),
        lines: vec!["ok\x07line".to_string(), "\x1b[2J".to_string()],
        highlight_line: None,
        ranges: Vec::new(),
        truncated: false,
    };
    let (text, buffer) = render_buffer(&app, 100, 30);
    assert!(!buffer_has_control(&buffer), "raw control char in buffer");
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\x07'));
    assert!(text.contains("ok\\x07line"), "{text}");
    assert!(text.contains("\\x1B[2J"), "{text}");
    assert!(
        text.contains("evil\\x1B[31m"),
        "preview title should escape path:\n{text}"
    );

    // Directory entries and error messages are escaped too.
    app.preview = PreviewState::Dir {
        path: PathBuf::from("/tmp/dir\x1b"),
        entries: vec!["name\x07.txt".to_string()],
    };
    let (text, buffer) = render_buffer(&app, 100, 30);
    assert!(!buffer_has_control(&buffer));
    assert!(text.contains("name\\x07.txt"), "{text}");
    assert!(text.contains("dir\\x1B"), "{text}");

    app.preview = PreviewState::Error("bad\x1bthing".to_string());
    let (text, buffer) = render_buffer(&app, 100, 30);
    assert!(!buffer_has_control(&buffer));
    assert!(text.contains("bad\\x1Bthing"), "{text}");
}

// ── Editor table ────────────────────────────────────────────────────────────

#[test]
fn editor_command_table() {
    let path = Path::new("/repo/src/main.rs");
    let file = "/repo/src/main.rs";
    let expect = |spec: &str, line: Option<u64>, col: Option<u64>, program: &str, args: &[&str]| {
        let expected_args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (actual_program, actual_args) = command_from_spec(spec, path, line, col);
        assert_eq!(actual_program, program, "spec {spec:?}");
        assert_eq!(actual_args, expected_args, "spec {spec:?}");
    };

    for spec in ["vim", "vi", "nvim", "nano", "micro"] {
        expect(spec, Some(12), Some(4), spec, &["+12", file]);
        expect(spec, None, None, spec, &[file]);
    }
    expect("emacs", Some(12), Some(4), "emacs", &["+12:4", file]);
    expect("emacs", Some(12), None, "emacs", &["+12", file]);
    expect("emacs", None, None, "emacs", &[file]);

    let position = format!("{file}:12:4");
    let position_line = format!("{file}:12");
    for spec in ["hx", "helix", "subl", "zed", "zeditor"] {
        expect(spec, Some(12), Some(4), spec, &[&position]);
        expect(spec, Some(12), None, spec, &[&position_line]);
        expect(spec, None, None, spec, &[file]);
    }
    for spec in ["code", "cursor", "codium"] {
        expect(spec, Some(12), Some(4), spec, &["--goto", &position]);
        expect(spec, Some(12), None, spec, &["--goto", &position_line]);
        expect(spec, None, None, spec, &[file]);
    }
    // Unknown programs receive the file only.
    expect("myeditor", Some(12), Some(4), "myeditor", &[file]);
    // Full path programs resolve by basename.
    expect(
        "/usr/bin/nvim",
        Some(7),
        None,
        "/usr/bin/nvim",
        &["+7", file],
    );
    // Extra tokens stay as leading arguments.
    expect(
        "code --wait --new-window",
        Some(3),
        Some(9),
        "code",
        &["--wait", "--new-window", "--goto", &format!("{file}:3:9")],
    );
    expect(
        "vim -u NONE",
        Some(5),
        None,
        "vim",
        &["-u", "NONE", "+5", file],
    );
    // Windows-style executable suffix.
    expect(
        "/usr/bin/code.exe",
        Some(1),
        Some(2),
        "/usr/bin/code.exe",
        &["--goto", &format!("{file}:1:2")],
    );
}

#[test]
fn editor_command_resolution_prefers_visual_and_falls_back() {
    let path = Path::new("/repo/a.rs");
    let (program, args) = editor_command_resolved(
        Some("nvim -u NONE"),
        Some("code"),
        Platform::MacOs,
        path,
        Some(3),
        Some(7),
    );
    assert_eq!(program, "nvim");
    assert_eq!(args, vec!["-u", "NONE", "+3", "/repo/a.rs"]);

    let (program, args) =
        editor_command_resolved(None, Some("nano"), Platform::Linux, path, Some(1), None);
    assert_eq!(program, "nano");
    assert_eq!(args, vec!["+1", "/repo/a.rs"]);

    // Blank VISUAL falls through to EDITOR.
    let (program, _) =
        editor_command_resolved(Some("   "), Some("hx"), Platform::Linux, path, None, None);
    assert_eq!(program, "hx");

    // No environment: platform opener.
    let (program, args) =
        editor_command_resolved(None, None, Platform::MacOs, path, Some(3), Some(7));
    assert_eq!(
        (program.as_str(), args),
        ("open", vec!["-t".to_string(), "/repo/a.rs".to_string()])
    );
    let (program, args) = editor_command_resolved(None, None, Platform::Linux, path, None, None);
    assert_eq!(
        (program.as_str(), args),
        ("xdg-open", vec!["/repo/a.rs".to_string()])
    );
    let (program, args) = editor_command_resolved(None, None, Platform::Windows, path, None, None);
    assert_eq!(
        (program.as_str(), args),
        (
            "cmd",
            vec![
                "/C".to_string(),
                "start".to_string(),
                String::new(),
                "/repo/a.rs".to_string()
            ]
        )
    );
    assert_eq!(
        fallback_opener(Platform::MacOs, path),
        (
            "open".to_string(),
            vec!["-t".to_string(), "/repo/a.rs".to_string()]
        )
    );
}

// ── Terminal requirement checks and preview worker helpers ──────────────────

#[test]
fn terminal_checks() {
    assert!(terminal_check_error(false, true, Some("xterm")).is_some());
    assert!(terminal_check_error(true, false, Some("xterm")).is_some());
    assert!(terminal_check_error(true, true, Some("dumb")).is_some());
    assert!(terminal_check_error(true, true, Some("")).is_some());
    assert!(terminal_check_error(true, true, None).is_some());
    assert!(terminal_check_error(true, true, Some("xterm-256color")).is_none());
}

#[test]
fn expand_tabs_remaps_ranges() {
    let (out, ranges) = expand_tabs_with_ranges(b"\tneedle", &[(1, 7)], 4);
    assert_eq!(out, b"    needle");
    assert_eq!(ranges, vec![(4, 10)]);
    let (out, ranges) = expand_tabs_with_ranges(b"abc", &[(1, 2)], 4);
    assert_eq!(out, b"abc");
    assert_eq!(ranges, vec![(1, 2)]);
}

#[test]
fn preview_loader_handles_files_dirs_binary_and_controls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let text_path = root.join("sample.txt");
    std::fs::write(&text_path, "first\n\tneedle here\nbad\x07line\n").unwrap();
    let state = load_preview(&text_path, Some(2), &[(1, 7)]);
    match state {
        PreviewState::File {
            lines,
            highlight_line,
            ranges,
            truncated,
            ..
        } => {
            assert!(!truncated);
            assert_eq!(highlight_line, Some(2));
            assert_eq!(lines.len(), 3);
            assert_eq!(lines[0], "first");
            assert_eq!(lines[1], "needle here");
            assert_eq!(ranges, vec![(0, 6)]);
            assert_eq!(lines[2], "bad\\x07line");
        }
        other => panic!("unexpected preview: {other:?}"),
    }

    // Binary probe (NUL in the first 8192 bytes).
    let bin_path = root.join("data.bin");
    std::fs::write(&bin_path, b"abc\0def").unwrap();
    assert_eq!(
        load_preview(&bin_path, None, &[]),
        PreviewState::Binary {
            path: bin_path.clone(),
            size: 7
        }
    );

    // Directory listing: sorted, dirs suffixed with `/`.
    let sub = root.join("subdir");
    std::fs::create_dir_all(sub.join("zeta")).unwrap();
    std::fs::write(sub.join("a.txt"), "a").unwrap();
    std::fs::write(sub.join("b.txt"), "b").unwrap();
    match load_preview(&sub, None, &[]) {
        PreviewState::Dir { entries, .. } => {
            assert_eq!(entries, vec!["a.txt", "b.txt", "zeta/"]);
        }
        other => panic!("unexpected preview: {other:?}"),
    }

    // Missing path -> Error.
    let missing = root.join("missing.txt");
    match load_preview(&missing, None, &[]) {
        PreviewState::Error(message) => assert!(message.contains("missing.txt"), "{message}"),
        other => panic!("unexpected preview: {other:?}"),
    }

    // Truncated by line count.
    let many_path = root.join("many.txt");
    let mut many = String::new();
    for i in 0..(seek_lines() + 10) {
        many.push_str(&format!("line {i}\n"));
    }
    std::fs::write(&many_path, many).unwrap();
    match load_preview(&many_path, None, &[]) {
        PreviewState::File {
            lines, truncated, ..
        } => {
            assert_eq!(lines.len(), 10_000);
            assert!(truncated);
        }
        other => panic!("unexpected preview: {other:?}"),
    }

    // Truncated by byte cap: a single huge line is read up to 256 KiB and
    // further windowed to the 400-byte snippet limit.
    let huge_path = root.join("huge.txt");
    std::fs::write(&huge_path, vec![b'a'; 300_000]).unwrap();
    match load_preview(&huge_path, None, &[]) {
        PreviewState::File {
            lines, truncated, ..
        } => {
            assert!(truncated);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].len() <= 400 + '…'.len_utf8());
        }
        other => panic!("unexpected preview: {other:?}"),
    }
}

fn seek_lines() -> usize {
    seek::tui::worker::PREVIEW_MAX_LINES
}

// ── Real Engine → worker → App integration ──────────────────────────────────

#[test]
fn worker_engine_search_and_preview_flow() {
    let repo = tempfile::tempdir().expect("repo");
    let root = repo.path().canonicalize().expect("canonicalize");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "first line\nlet needle = 1;\nthird\n",
    )
    .unwrap();
    std::fs::write(root.join("src/other.rs"), "nothing here\n").unwrap();
    let data_dir = tempfile::tempdir().expect("data dir");
    let paths = AppPaths::from_data_dir(data_dir.path());

    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.paths = vec![root.clone()];

    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, search_opts) = start_of(&cmds);
    assert_eq!(seq, 1);
    assert_eq!(search_opts.query, "needle");

    let search = SearchWorker::spawn(paths.clone());
    let preview = PreviewWorker::spawn();
    search.start(seq, search_opts);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_done = false;
    while Instant::now() < deadline && !saw_done {
        let Some(update) = search.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if let Update::Done { seq: done_seq, .. } = &update {
            saw_done = *done_seq == seq;
        }
        let cmds = app.update(AppEvent::SearchUpdate(update));
        assert!(cmds.is_empty());
    }
    assert!(saw_done, "worker did not finish search");
    assert!(matches!(app.status, StatusState::Done(_)));
    assert_eq!(app.results.len(), 1, "results: {:?}", app.results);
    let row = &app.results[0];
    assert_eq!(row.kind, RowKind::Content);
    assert!(
        row.display.ends_with("src/main.rs"),
        "display {}",
        row.display
    );
    assert_eq!(row.line, Some(2));
    assert_eq!(row.col, Some(5));

    // Preview load is debounced; 3 ticks fire it.
    let cmds = ticks(&mut app, 3);
    let preview_cmd = cmds
        .iter()
        .find_map(|cmd| match cmd {
            Command::LoadPreview {
                seq,
                path,
                line,
                ranges,
            } => Some((*seq, path.clone(), *line, ranges.clone())),
            _ => None,
        })
        .expect("LoadPreview command");
    assert_eq!(preview_cmd.2, Some(2));
    preview.load(
        preview_cmd.0,
        preview_cmd.1.clone(),
        preview_cmd.2,
        preview_cmd.3,
    );
    let result = preview
        .recv_timeout(Duration::from_secs(5))
        .expect("preview result");
    assert_eq!(result.seq, preview_cmd.0, "worker echoes the request seq");
    app.update(AppEvent::Preview(result));
    match &app.preview {
        PreviewState::File {
            lines,
            highlight_line,
            ranges,
            truncated,
            ..
        } => {
            assert_eq!(*highlight_line, Some(2));
            assert!(!*truncated);
            assert!(
                lines.iter().any(|line| line.contains("needle")),
                "{lines:?}"
            );
            assert_eq!(ranges, &vec![(4, 10)]);
        }
        other => panic!("unexpected preview: {other:?}"),
    }
}

#[test]
fn worker_cancel_and_superseding_searches_stay_responsive() {
    let repo = tempfile::tempdir().expect("repo");
    let root = repo.path().canonicalize().expect("canonicalize");
    for i in 0..120 {
        std::fs::write(
            root.join(format!("file{i:03}.txt")),
            format!("alpha line {i}\nalpha again {i}\n"),
        )
        .unwrap();
    }
    std::fs::write(root.join("beta.txt"), "beta only here\n").unwrap();
    let data_dir = tempfile::tempdir().expect("data dir");
    let paths = AppPaths::from_data_dir(data_dir.path());
    let search = SearchWorker::spawn(paths);

    let mut alpha = base_options();
    alpha.query = "alpha".to_string();
    alpha.paths = vec![root.clone()];
    let mut beta = base_options();
    beta.query = "beta".to_string();
    beta.paths = vec![root.clone()];

    // Start a large search, then immediately supersede it with a small one.
    search.start(1, alpha.clone());
    search.start(2, beta.clone());

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut beta_results = 0u64;
    let mut beta_done = false;
    while Instant::now() < deadline && !beta_done {
        let Some(update) = search.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        match update {
            Update::Batch { seq: 2, events } => {
                beta_results += events
                    .iter()
                    .filter(|ev| {
                        matches!(
                            ev,
                            SearchEvent::Match(_)
                                | SearchEvent::File(_)
                                | SearchEvent::Dir(_)
                                | SearchEvent::Fuzzy(_)
                        )
                    })
                    .count() as u64;
            }
            Update::Done {
                seq: 2, summary, ..
            } => {
                assert_eq!(summary.results, 1);
                beta_done = true;
            }
            _ => {}
        }
    }
    assert!(beta_done, "superseding search did not finish");
    assert_eq!(beta_results, 1);

    // Cancel a running search; the worker must still finish it and stay usable.
    search.start(3, alpha);
    search.cancel();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut cancelled_done = false;
    while Instant::now() < deadline && !cancelled_done {
        let Some(update) = search.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if let Update::Done { seq: 3, .. } = update {
            cancelled_done = true;
        }
    }
    assert!(cancelled_done, "cancelled search never reported Done");

    search.start(4, beta);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut final_done = false;
    while Instant::now() < deadline && !final_done {
        let Some(update) = search.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if let Update::Done {
            seq: 4, summary, ..
        } = update
        {
            assert_eq!(summary.results, 1);
            final_done = true;
        }
    }
    assert!(final_done, "worker unusable after cancel");
}

// ── UX / accessibility fixes (H1–H3, M1–M11, L1–L12) ────────────────────────

fn long_match_event() -> SearchEvent {
    match_event(
        "src/app/Http/Controllers/TicketController.php",
        17,
        5,
        b"let ticket = needle;",
        vec![(13, 19)],
    )
}

#[test]
fn content_rows_keep_line_col_snippet_and_highlight_at_narrow_widths() {
    let mut app = app_with_results(vec![long_match_event()]);
    app.preview_enabled = true;
    for (w, h) in [(40u16, 12u16), (60, 18), (80, 24), (120, 30)] {
        let (text, buffer) = render_buffer(&app, w, h);
        let lines: Vec<&str> = text.lines().collect();
        let pos_line = lines
            .iter()
            .find(|line| line.contains("17:5"))
            .unwrap_or_else(|| panic!("line:col hidden at {w}x{h}:\n{text}"));
        assert!(
            pos_line.contains("TicketController.php"),
            "basename lost from the :line:col line at {w}x{h}: {pos_line:?}\n{text}"
        );
        assert!(
            lines.iter().any(|line| line.contains("needle")),
            "snippet hidden at {w}x{h}:\n{text}"
        );
        let (nx, ny) = cell_for(&buffer, "let ticket = needle", "n")
            .unwrap_or_else(|| panic!("no snippet cell at {w}x{h}:\n{text}"));
        let cell = &buffer[(nx, ny)];
        assert!(
            cell.modifier.contains(Modifier::UNDERLINED),
            "match not underlined at {w}x{h}"
        );
        assert!(
            cell.modifier.contains(Modifier::BOLD),
            "match not bold at {w}x{h}"
        );
        assert_eq!(cell.fg, Color::Red, "match not red at {w}x{h}");
    }
    // At 40 columns the row falls back to two lines.
    let text = render_text(&app, 40, 12);
    let lines: Vec<&str> = text.lines().collect();
    let pos_idx = lines.iter().position(|l| l.contains("17:5")).unwrap();
    assert!(lines[pos_idx + 1].contains("needle"), "{text}");
}

#[test]
fn status_bar_leads_with_transient_state_and_truncates_flags() {
    let mut app = app_with_results(vec![long_match_event()]);
    app.filters.target = Target::FileName;
    app.filters.ignore_case = true;
    app.filters.regex = true;
    app.filters.ext = ["php", "ts", "js", "jsx", "tsx", "vue", "go", "rs"]
        .into_iter()
        .map(str::to_string)
        .collect();
    app.filters.hidden = true;
    app.filters.no_ignore = true;
    app.filters.follow = true;
    app.filters.global = true;
    app.warnings.push("cannot read secret.txt".to_string());
    app.status = StatusState::Searching;
    let text = render_text(&app, 80, 24);
    let status = text.lines().last().unwrap();
    assert!(status.contains("1 result "), "{status}");
    assert!(status.contains("1 warning (F2)"), "{status}");
    assert!(status.contains("[searching…]"), "{status}");
    assert!(status.contains("flags:"), "{status}");
    assert!(
        status.contains('…'),
        "flags not middle-ellipsized: {status}"
    );
    assert!(status.contains("global"), "{status}");
    assert!(status.contains("F1 help"), "{status}");
    assert!(!status.contains("ext=php"), "flags not truncated: {status}");
    assert!(status.chars().count() <= 80, "{status}");
    // Some flag tokens survive on both sides of the ellipsis.
    let flag_pos = status.find("flags:").unwrap();
    assert!(status[flag_pos..].contains("ci"), "{status}");

    // A transient error with results present: full error in the banner, the
    // status bar keeps the last summary's strategy and elapsed time.
    let seq = app.seq;
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq,
        summary: summary(1, ExecMode::Scan, 2),
    }));
    app.set_error("failed to launch editor: vim not found\nsecond line of error");
    let text = render_text(&app, 80, 24);
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[1].contains("error: failed to launch editor"),
        "{text}"
    );
    assert!(lines[2].contains("second line of error"), "{text}");
    let status = lines.last().unwrap();
    assert!(status.contains("error:"), "{status}");
    assert!(status.contains("1 warning (F2)"), "{status}");
    assert!(status.contains("scan"), "strategy blanked: {status}");
    assert!(status.contains("2.0 ms"), "elapsed blanked: {status}");
    assert!(status.contains("F1 help"), "{status}");
}

#[test]
fn multiline_errors_render_escaped_lines_in_body_and_banner() {
    let mut app = App::new(base_options());
    app.status = StatusState::Error(
        "regex parse error:\n    abc(\n       ^\nerror: unclosed group\x1b[31m".to_string(),
    );
    let (text, buffer) = render_buffer(&app, 80, 24);
    assert!(text.contains("Error: regex parse error:"), "{text}");
    assert!(text.contains("abc("), "{text}");
    assert!(text.contains('^'), "{text}");
    assert!(text.contains("error: unclosed group\\x1B[31m"), "{text}");
    assert!(!buffer_has_control(&buffer));
    let status = text.lines().last().unwrap();
    assert!(status.contains("error: regex parse error:"), "{status}");
    assert!(!status.contains("unclosed group"), "{status}");

    // With results present the error also appears as a banner above the body.
    let mut app = app_with_results(vec![long_match_event()]);
    let seq = app.seq;
    app.update(AppEvent::SearchUpdate(Update::Done {
        seq,
        summary: summary(1, ExecMode::Scan, 2),
    }));
    app.set_error("editor failed\nsecond line");
    let text = render_text(&app, 80, 24);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[1].contains("error: editor failed"), "{text}");
    assert!(lines[2].contains("second line"), "{text}");
    assert!(
        text.contains("17:5"),
        "results missing below banner:\n{text}"
    );
    let status = lines.last().unwrap();
    assert!(status.contains("error: editor failed"), "{status}");
    assert!(status.contains("scan"), "{status}");
    assert!(status.contains("2.0 ms"), "{status}");
}

#[test]
fn help_overlay_scrolls_and_keeps_f1_ctrl_c_reachable() {
    let mut app = App::new(base_options());
    app.show_help = true;
    let text = render_text(&app, 40, 10);
    assert!(text.contains("Help"), "{text}");
    assert!(!text.contains("Ctrl+C"), "{text}");
    assert!(text.contains("/21"), "position hint missing:\n{text}");
    assert!(text.contains("Esc/F1"), "{text}");
    for _ in 0..8 {
        app.update(key(KeyCode::PageDown));
    }
    let (text, buffer) = render_buffer(&app, 40, 10);
    assert!(
        text.contains("Ctrl+C"),
        "Ctrl+C unreachable at 40x10:\n{text}"
    );
    assert!(text.contains("quit"), "Ctrl+C action missing:\n{text}");
    assert!(!buffer_has_control(&buffer));
    for _ in 0..10 {
        app.update(key(KeyCode::PageUp));
    }
    let text = render_text(&app, 40, 10);
    assert!(text.contains("Enter"), "{text}");
    assert!(text.contains("open file in editor"), "{text}");

    let mut app = App::new(base_options());
    app.show_help = true;
    let text = render_text(&app, 60, 18);
    assert!(!text.contains("Ctrl+C"), "{text}");
    // Scrolling a page at a time reaches Ctrl+B and the last entry (Ctrl+C).
    for _ in 0..2 {
        app.update(key(KeyCode::PageDown));
    }
    let text = render_text(&app, 60, 18);
    assert!(text.contains("Ctrl+B"), "{text}");
    assert!(text.contains("previous/base scope"), "{text}");
    for _ in 0..8 {
        app.update(key(KeyCode::PageDown));
    }
    let text = render_text(&app, 60, 18);
    assert!(
        text.contains("Ctrl+C"),
        "Ctrl+C unreachable at 60x18:\n{text}"
    );
    assert!(text.contains("quit"), "{text}");

    let mut app = App::new(base_options());
    app.show_help = true;
    let text = render_text(&app, 100, 30);
    assert!(text.contains("Ctrl+C"), "{text}");
    assert!(text.contains("Ctrl+B"), "{text}");
    assert!(text.contains("F2"), "{text}");
    assert!(text.contains("Delete"), "{text}");
    assert!(text.contains("Home/End"), "{text}");
    assert!(text.contains("previous/base scope"), "{text}");
    assert!(text.contains("warnings"), "{text}");
    assert!(text.contains("≥80 cols"), "{text}");
    assert!(text.contains("all shown"), "{text}");
}

#[test]
fn header_windows_long_query_keeping_cursor_visible() {
    let mut app = App::new(base_options());
    let query = format!("START_{}_END", "x".repeat(80));
    type_text(&mut app, &query);
    let text = render_text(&app, 40, 12);
    let header = text.lines().next().unwrap();
    assert!(
        header.contains('…'),
        "clipped header needs ellipsis: {header:?}"
    );
    assert!(header.contains("_END"), "cursor tail hidden: {header:?}");
    assert!(header.contains('█'), "cursor block missing: {header:?}");
    assert!(
        !header.contains("START_"),
        "head should scroll out: {header:?}"
    );
    assert!(header.chars().count() <= 40, "{header:?}");

    app.update(key(KeyCode::Home));
    let text = render_text(&app, 40, 12);
    let header = text.lines().next().unwrap();
    assert!(
        header.contains("START_"),
        "head should be visible: {header:?}"
    );
    assert!(header.contains('█'), "{header:?}");
    assert!(header.contains('…'), "{header:?}");

    let mut app = App::new(base_options());
    type_text(&mut app, &"日本語".repeat(30));
    let text = render_text(&app, 30, 10);
    let header = text.lines().next().unwrap();
    assert!(header.contains('█'), "{header:?}");
    assert!(header.contains('…'), "{header:?}");
}

#[test]
fn scope_shown_in_status_and_ctrl_b_returns_to_base_scope() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.paths = vec![PathBuf::from("src")];
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, _) = start_of(&cmds);
    let text = render_text(&app, 120, 24);
    assert!(text.contains("in: src (Ctrl+B back)"), "{text}");

    app.update(AppEvent::SearchUpdate(Update::Batch {
        seq,
        events: vec![dir_event("modules/controllers")],
    }));
    let cmds = app.update(key(KeyCode::Enter));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.paths, vec![PathBuf::from("/repo/modules/controllers")]);
    let text = render_text(&app, 120, 24);
    let status = text.lines().last().unwrap();
    assert!(
        status.contains("in: …/modules/controllers (Ctrl+B back)"),
        "{status}"
    );
    assert_eq!(app.scope.history.len(), 1);

    let cmds = app.update(ctrl('b'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.global);
    assert_eq!(opts.paths, vec![PathBuf::from("src")]);
    assert_eq!(app.scope.local_paths, vec![PathBuf::from("src")]);
    assert!(app.scope.history.is_empty());

    // Empty history: Ctrl+B restores the CLI base scope.
    app.scope.local_paths = vec![PathBuf::from("/elsewhere")];
    let cmds = app.update(ctrl('b'));
    assert_eq!(start_of(&cmds).1.paths, vec![PathBuf::from("src")]);

    // Ctrl+B also leaves global mode, restoring the local scope.
    let cmds = app.update(ctrl('g'));
    assert!(start_of(&cmds).1.global);
    let cmds = app.update(ctrl('b'));
    let (_, opts) = start_of(&cmds);
    assert!(!opts.global);
    assert_eq!(opts.paths, vec![PathBuf::from("src")]);

    // Nothing left to pop and scope unchanged: no command.
    let cmds = app.update(ctrl('b'));
    assert!(cmds.is_empty(), "{cmds:?}");
}

#[test]
fn warnings_overlay_lists_escaped_messages_and_scrolls() {
    let mut app = app_with_results(vec![long_match_event()]);
    app.warnings
        .push("cannot read \x1b[31msecret.txt".to_string());
    app.warnings.push("second warning".to_string());
    for i in 0..18 {
        app.warnings.push(format!("warning number {i}"));
    }
    let text = render_text(&app, 80, 24);
    let status = text.lines().last().unwrap();
    assert!(status.contains("20 warnings (F2)"), "{status}");

    let cmds = app.update(key(KeyCode::F(2)));
    assert!(cmds.is_empty());
    assert!(app.show_warnings);
    let (text, buffer) = render_buffer(&app, 80, 24);
    assert!(text.contains("Warnings (20)"), "{text}");
    assert!(text.contains("cannot read \\x1B[31msecret.txt"), "{text}");
    assert!(!buffer_has_control(&buffer));
    assert!(text.contains("Esc/F2"), "{text}");

    for _ in 0..10 {
        app.update(key(KeyCode::PageDown));
    }
    let text = render_text(&app, 80, 24);
    assert!(text.contains("warning number 17"), "{text}");

    app.update(key(KeyCode::Esc));
    assert!(!app.show_warnings);
    app.update(key(KeyCode::F(2)));
    assert!(app.show_warnings);
    app.update(key(KeyCode::F(2)));
    assert!(!app.show_warnings);
    // Keys are swallowed while the overlay is open.
    app.update(key(KeyCode::F(2)));
    let cmds = app.update(key(KeyCode::Char('x')));
    assert!(cmds.is_empty());
    assert_eq!(app.input.text, "needle");
}

#[test]
fn selection_markers_attributes_and_no_color_mode() {
    let mut app = app_with_results(vec![match_event(
        "src/main.rs",
        12,
        4,
        b"xx needle yy",
        vec![(3, 9)],
    )]);
    app.preview_enabled = false;

    let (text, buffer) = render_themed_buffer(&app, 60, 12, &ui::Theme::colored());
    assert!(text.contains('▸'), "selection marker missing:\n{text}");
    let (nx, ny) = cell_for(&buffer, "xx needle yy", "n").expect("match cell");
    let cell = &buffer[(nx, ny)];
    assert_eq!(cell.fg, Color::Red);
    assert!(cell.modifier.contains(Modifier::UNDERLINED));
    assert!(cell.modifier.contains(Modifier::BOLD));
    assert!(cell.modifier.contains(Modifier::REVERSED));
    // Selection reverse-video padding extends to the pane's inner width.
    assert!(
        buffer[(58, ny)].modifier.contains(Modifier::REVERSED),
        "selection does not span the pane width"
    );

    let (text, buffer) = render_themed_buffer(&app, 60, 12, &ui::Theme::plain());
    assert!(text.contains('▸'), "marker must survive NO_COLOR:\n{text}");
    let (nx, ny) = cell_for(&buffer, "xx needle yy", "n").expect("match cell");
    let cell = &buffer[(nx, ny)];
    assert_eq!(cell.fg, Color::Reset);
    assert_eq!(cell.bg, Color::Reset);
    assert!(cell.modifier.contains(Modifier::UNDERLINED));
    assert!(cell.modifier.contains(Modifier::BOLD));
    assert!(cell.modifier.contains(Modifier::REVERSED));
    let area = buffer.area;
    for y in 0..area.height {
        for x in 0..area.width {
            let c = &buffer[(x, y)];
            assert_eq!(c.fg, Color::Reset, "fg color leaked at {x},{y}");
            assert_eq!(c.bg, Color::Reset, "bg color leaked at {x},{y}");
        }
    }
    assert_eq!(ui::Theme::from_no_color(true), ui::Theme::plain());
    assert_eq!(ui::Theme::from_no_color(false), ui::Theme::colored());
}

#[test]
fn preview_title_elides_path_and_highlight_windows_match() {
    let abs = PathBuf::from(
        "/Users/someone/workspace/very/long/project/path/src/components/controllers/TicketController.php",
    );
    let mut app = app_with_results(vec![match_event(
        "src/main.rs",
        1,
        1,
        b"needle",
        vec![(0, 6)],
    )]);
    let long_line = format!("{}needle{}", "a".repeat(220), "b".repeat(220));
    app.preview = PreviewState::File {
        path: abs,
        lines: vec!["fn main() {".to_string(), long_line, "}".to_string()],
        highlight_line: Some(2),
        ranges: vec![(220, 226)],
        truncated: true,
    };
    let (text, buffer) = render_buffer(&app, 80, 24);
    assert!(
        text.contains("TicketController.php (3 lines, truncated)"),
        "title suffix/basename missing:\n{text}"
    );
    let lines: Vec<&str> = text.lines().collect();
    let hi_idx = lines
        .iter()
        .position(|line| line.contains("needle") && line.contains("aaa") && line.contains('…'))
        .unwrap_or_else(|| panic!("windowed highlight line missing:\n{text}"));
    let hi_line = lines[hi_idx];
    // The matched substring is visible in the preview pane (right side).
    let preview_part = &hi_line[hi_line.find('│').unwrap_or(0)..];
    let _ = preview_part;
    assert!(hi_line.contains("needle"), "{hi_line:?}");
    // The matched range is highlighted after remapping.
    let row: String = (0..buffer.area.width)
        .map(|cx| buffer[(cx, hi_idx as u16)].symbol())
        .collect();
    let pos = row.find("needle").expect("needle in windowed line");
    let needle_x = row[..pos].chars().count() as u16;
    let cell = &buffer[(needle_x, hi_idx as u16)];
    assert_eq!(cell.fg, Color::Red);
    assert!(cell.modifier.contains(Modifier::UNDERLINED));
}

#[test]
fn ext_prompt_hint_parsing_and_dirname_suppression() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    let mut app = App::new(opts);
    let _ = tick(&mut app);
    app.update(ctrl('e'));
    type_text(&mut app, "php ts");
    let text = render_text(&app, 100, 20);
    let header = text.lines().next().unwrap();
    assert!(header.contains("ext> php ts"), "{header}");
    assert!(header.contains("⏎ apply"), "{header}");
    assert!(header.contains("Esc cancel"), "{header}");
    let cmds = app.update(key(KeyCode::Enter));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.ext, vec!["php", "ts"]);
    assert_eq!(parse_ext_list("php, .TS  js"), vec!["php", "ts", "js"]);

    // DirName ignores ext, so the status bar must not advertise it.
    let _ = app.update(ctrl('f'));
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::DirName);
    assert!(opts.ext.is_empty());
    let text = render_text(&app, 120, 24);
    let status = text.lines().last().unwrap();
    assert!(status.contains("| dir |"), "{status}");
    assert!(!status.contains("ext=php"), "{status}");

    // Ext tokens are escaped like all other displayed text.
    app.filters.target = Target::FileName;
    app.filters.ext = vec!["php\x1b[31m".to_string()];
    let (text, buffer) = render_buffer(&app, 120, 24);
    assert!(!buffer_has_control(&buffer));
    assert!(text.contains("ext=php\\x1B[31m"), "{text}");
}

#[test]
fn tab_below_80_cols_flashes_notice_and_skips_preview_fetch() {
    let events = vec![
        match_event("a.rs", 1, 1, b"needle", vec![(0, 6)]),
        match_event("b.rs", 2, 1, b"needle", vec![(0, 6)]),
    ];
    let mut app = app_with_results(events);
    app.set_viewport(60, 20);
    let cmds = app.update(key(KeyCode::Tab));
    assert!(cmds.is_empty());
    assert!(app.preview_enabled, "Tab below 80 cols must not toggle");
    assert_eq!(
        app.notice.as_deref(),
        Some("preview needs ≥80 cols (widen the terminal)")
    );
    let text = render_text(&app, 60, 20);
    assert!(text.contains("preview needs ≥80 cols"), "{text}");

    assert!(app.update(key(KeyCode::Down)).is_empty());
    assert!(app.notice.is_none(), "next key clears the transient notice");
    let cmds = ticks(&mut app, 4);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Command::LoadPreview { .. })),
        "preview must not load while hidden: {cmds:?}"
    );

    // Widening again allows Tab to toggle and schedule previews.
    app.set_viewport(120, 30);
    let _ = ticks(&mut app, 4);
    app.update(key(KeyCode::Tab));
    assert!(!app.preview_enabled);
    app.update(key(KeyCode::Tab));
    assert!(app.preview_enabled);
    let cmds = ticks(&mut app, 4);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::LoadPreview { .. })),
        "{cmds:?}"
    );
}

#[test]
fn seeded_cli_options_are_visible_in_status_bar() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.include_sensitive = true;
    opts.context = 3;
    opts.limit = 250;
    opts.threads = 4;
    opts.max_file_size = 8 * 1024 * 1024;
    let mut app = App::new(opts);
    let cmds = tick(&mut app);
    let (seq, opts) = start_of(&cmds);
    assert!(opts.include_sensitive);
    app.update(AppEvent::SearchUpdate(Update::Batch {
        seq,
        events: vec![long_match_event()],
    }));
    let text = render_text(&app, 120, 24);
    let status = text.lines().last().unwrap();
    assert!(status.contains("!include-sensitive"), "{status}");
    assert!(status.contains("ctx=3"), "{status}");
    assert!(status.contains("limit=250"), "{status}");
    assert!(status.contains("threads=4"), "{status}");
    assert!(status.contains("max-size=8M"), "{status}");
    assert!(status.contains("F1 help"), "{status}");
}

#[test]
fn idle_ready_debounce_searching_and_no_results_hints() {
    let app = App::new(base_options());
    let text = render_text(&app, 80, 24);
    let status = text.lines().last().unwrap();
    assert!(
        status.contains("0 results | ready | content | flags: none | F1 help"),
        "{status}"
    );
    assert!(!status.contains("- | -"), "{status}");

    let mut app = App::new(base_options());
    type_text(&mut app, "abc");
    assert!(
        matches!(app.status, StatusState::Searching),
        "searching state should start with the debounce"
    );
    let text = render_text(&app, 80, 24);
    assert!(text.contains("[searching…]"), "{text}");

    let mut app = app_with_results(vec![]);
    app.preview_enabled = false;
    app.status = StatusState::Done(summary(0, ExecMode::Scan, 1));
    let text = render_text(&app, 80, 24);
    assert!(text.contains("No results"), "{text}");
    assert!(text.contains("Ctrl+W reset"), "{text}");
    assert!(text.contains("Ctrl+G global"), "{text}");
    assert!(text.contains("F1 help"), "{text}");
}

#[test]
fn cycling_to_fuzzy_uses_cli_default_limit() {
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.limit = 0;
    let mut app = App::new(opts);
    let _ = tick(&mut app);
    let _ = app.update(ctrl('f'));
    let _ = app.update(ctrl('f'));
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::FuzzyPath);
    assert_eq!(opts.limit, seek::config::FUZZY_DEFAULT_LIMIT);
    assert_eq!(opts.limit, 100);
    let cmds = app.update(ctrl('f'));
    let (_, opts) = start_of(&cmds);
    assert_eq!(opts.target, Target::Content);
    assert_eq!(opts.limit, TUI_RESULT_CAP);

    // An explicit limit is kept; raising it is capped by the TUI cap.
    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.limit = 250;
    let mut app = App::new(opts);
    let _ = tick(&mut app);
    let _ = app.update(ctrl('f'));
    let _ = app.update(ctrl('f'));
    let cmds = app.update(ctrl('f'));
    assert_eq!(start_of(&cmds).1.limit, 250);

    let mut opts = base_options();
    opts.query = "needle".to_string();
    opts.limit = TUI_RESULT_CAP + 500;
    let mut app = App::new(opts);
    let _ = tick(&mut app);
    let _ = app.update(ctrl('f'));
    let _ = app.update(ctrl('f'));
    let cmds = app.update(ctrl('f'));
    assert_eq!(start_of(&cmds).1.limit, TUI_RESULT_CAP);
}

#[test]
fn tiny_terminals_render_without_panicking() {
    let mut app = app_with_results(vec![
        long_match_event(),
        file_event("a/b/c.rs"),
        dir_event("d/e"),
        fuzzy_event("x/y.rs", vec![0], false),
    ]);
    app.warnings.push("warn".to_string());
    for (w, h) in [(0u16, 0u16), (1, 1), (4, 2), (10, 3), (20, 6), (40, 10)] {
        let _ = render_text(&app, w, h);
        app.show_help = true;
        let _ = render_text(&app, w, h);
        app.show_help = false;
        app.show_warnings = true;
        let _ = render_text(&app, w, h);
        app.show_warnings = false;
        app.set_error("boom\nline2");
        let _ = render_text(&app, w, h);
    }
    let mut app = app_with_results(vec![long_match_event()]);
    app.preview = PreviewState::File {
        path: PathBuf::from("/x/y"),
        lines: vec!["hello".to_string()],
        highlight_line: Some(1),
        ranges: Vec::new(),
        truncated: true,
    };
    for w in 80..=84 {
        let _ = render_text(&app, w, 6);
    }
}
