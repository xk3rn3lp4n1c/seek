use super::*;
use crate::search::{ColorMode, DisplayPath, EventSource, ExecMode, Freshness, Stats, Target};
use crate::storage::RootId;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

fn display(display: &str) -> DisplayPath {
    DisplayPath {
        display: display.to_string(),
        abs: PathBuf::from("/abs").join(display),
        root: PathBuf::from("/abs"),
        root_id: None,
    }
}

fn options(json: bool) -> SearchOptions {
    SearchOptions {
        query: "needle".to_string(),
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
        mode: crate::search::SearchMode::Auto,
        json,
        color: ColorMode::Never,
        stats: false,
    }
}

#[test]
fn text_output_match_context_and_summary() {
    let opts = options(false);
    let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
    let path = display("src/main.rs");
    let flow = writer.on_event(SearchEvent::Match(MatchEvent {
        path: path.clone(),
        line: 12,
        col: 4,
        ranges: vec![(3, 9)],
        line_bytes: b"xx needle yy".to_vec(),
        source: EventSource::Scan,
    }));
    assert!(flow.is_continue());
    let flow = writer.on_event(SearchEvent::Context(ContextEvent {
        path: path.clone(),
        line: 13,
        bytes: b"after".to_vec(),
    }));
    assert!(flow.is_continue());
    let summary = RunSummary {
        results: 1,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_micros(2400),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
    let out = writer.out.into_inner().unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text,
        "src/main.rs:12:4:xx needle yy\nsrc/main.rs-13-after\n\n1 match | scan | elapsed: 2.4 ms\n"
    );
}

#[test]
fn json_output_record_order_and_summary() {
    let opts = options(true);
    let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, true);
    let path = DisplayPath {
        display: "src/main.rs".to_string(),
        abs: PathBuf::from("/abs/src/main.rs"),
        root: PathBuf::from("/abs"),
        root_id: Some(RootId([0x3f, 0x9c, 0x2a, 0x1b, 0x7d, 0x4e, 0x5f, 0x60])),
    };
    let _ = writer.on_event(SearchEvent::Match(MatchEvent {
        path: path.clone(),
        line: 1,
        col: 1,
        ranges: vec![(0, 6)],
        line_bytes: b"needle".to_vec(),
        source: EventSource::Scan,
    }));
    let _ = writer.on_event(SearchEvent::GroupStart);
    let _ = writer.on_event(SearchEvent::Fuzzy(FuzzyEvent {
        path: path.clone(),
        score: 42,
        positions: vec![0, 1],
        is_dir: false,
    }));
    let summary = RunSummary {
        results: 2,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_micros(1234),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
    let out = writer.out.into_inner().unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains('\x1b'));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    let position = |haystack: &str, needle: &str| haystack.find(needle).unwrap();
    let m = lines[0];
    assert_eq!(
        m,
        r#"{"type":"match","path":"src/main.rs","line":1,"col":1,"text":"needle","ranges":[[0,6]],"abs_path":"/abs/src/main.rs","root_id":"3f9c2a1b7d4e5f60","root":"/abs","source":"scan"}"#
    );
    let f = lines[1];
    assert!(f.starts_with(r#"{"type":"fuzzy","path":"src/main.rs","abs_path":"/abs/src/main.rs","root_id":"3f9c2a1b7d4e5f60","root":"/abs""#));
    let summary_line = lines[2];
    let expected_prefix = r#"{"type":"summary","results":2,"mode":"scan","freshness":"live","limit_reached":false,"elapsed_ms":1.23,"query":{"text":"needle","target":"content","regex":false,"ignore_case":false,"mode":"auto","global":false},"roots":[],"snapshot":null,"daemon":null"#;
    assert!(
        summary_line.starts_with(expected_prefix),
        "unexpected summary: {summary_line}"
    );
    assert!(!summary_line.contains("\"stats\""));
    assert!(position(m, "\"text\"") < position(m, "\"ranges\""));
    assert!(position(m, "\"ranges\"") < position(m, "\"abs_path\""));
}

#[test]
fn broken_pipe_stops_silently() {
    struct BrokenWriter;
    impl Write for BrokenWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let opts = options(false);
    // A TTY-like writer flushes per event, so the broken pipe surfaces immediately.
    let mut writer = Writer::new(BrokenWriter, Vec::new(), &opts, true);
    let flow = writer.on_event(SearchEvent::Match(MatchEvent {
        path: display("a.txt"),
        line: 1,
        col: 1,
        ranges: vec![(0, 6)],
        line_bytes: b"needle".to_vec(),
        source: EventSource::Scan,
    }));
    assert!(flow.is_break());
    let summary = RunSummary {
        results: 1,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_millis(1),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
}

#[test]
fn group_separator_is_printed_lazily() {
    let mut opts = options(false);
    opts.context = 1;
    let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
    let path = display("a.txt");
    let _ = writer.on_event(SearchEvent::GroupStart);
    let _ = writer.on_event(SearchEvent::Match(MatchEvent {
        path: path.clone(),
        line: 2,
        col: 1,
        ranges: vec![(0, 6)],
        line_bytes: b"needle".to_vec(),
        source: EventSource::Scan,
    }));
    // A group that produces no output lines must not print a dangling `--`.
    let _ = writer.on_event(SearchEvent::GroupStart);
    // A real second group prints `--` before its first line.
    let _ = writer.on_event(SearchEvent::Context(ContextEvent {
        path: path.clone(),
        line: 7,
        bytes: b"ctx".to_vec(),
    }));
    let summary = RunSummary {
        results: 1,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_millis(1),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
    let out = String::from_utf8(writer.out.into_inner().unwrap()).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "a.txt:2:1:needle");
    assert_eq!(lines[1], "--");
    assert_eq!(lines[2], "a.txt-7-ctx");
    assert_eq!(lines[3], "");
    assert_summary_like(lines[4]);

    // A trailing empty group (limit reached before any line) prints nothing.
    let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
    let _ = writer.on_event(SearchEvent::GroupStart);
    let _ = writer.on_event(SearchEvent::Match(MatchEvent {
        path: path.clone(),
        line: 2,
        col: 1,
        ranges: vec![(0, 6)],
        line_bytes: b"needle".to_vec(),
        source: EventSource::Scan,
    }));
    let _ = writer.on_event(SearchEvent::GroupStart);
    let summary = RunSummary {
        results: 1,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: true,
        elapsed: Duration::from_millis(1),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
    let out = String::from_utf8(writer.out.into_inner().unwrap()).unwrap();
    assert!(!out.contains("--"), "no dangling separator: {out:?}");
}

fn assert_summary_like(line: &str) {
    assert!(line.starts_with("1 match | scan | elapsed: "), "{line:?}");
}

#[test]
fn warnings_are_capped() {
    let opts = options(false);
    let mut writer = Writer::new(Vec::new(), Vec::new(), &opts, false);
    for i in 0..12 {
        let _ = writer.on_event(SearchEvent::Warning(WarningEvent {
            message: format!("problem {i}"),
            path: None,
        }));
    }
    let summary = RunSummary {
        results: 0,
        mode: ExecMode::Scan,
        freshness: Freshness::Live,
        limit_reached: false,
        elapsed: Duration::from_millis(1),
        roots: Vec::new(),
        daemon: None,
        stats: Stats::default(),
    };
    writer.finish(&summary).unwrap();
    let err = String::from_utf8(writer.err).unwrap();
    assert_eq!(
        err.lines()
            .filter(|l| l.starts_with("seek: warning: problem"))
            .count(),
        10
    );
    assert!(err.ends_with("seek: warning: … and 2 more\n"));
    let out = writer.out.into_inner().unwrap();
    assert!(out.is_empty());
}
