use super::*;
use clap::CommandFactory;
use std::path::PathBuf;

fn parse(args: &[&str]) -> Cli {
    Cli::parse_from(std::iter::once("seek").chain(args.iter().copied()))
}

#[test]
fn cli_definition_is_valid() {
    Cli::command().debug_assert();
}

#[test]
fn search_defaults() {
    let cli = parse(&["needle"]);
    assert!(cli.command.is_none());
    let s = &cli.search;
    assert_eq!(s.query.as_deref(), Some("needle"));
    assert!(s.paths.is_empty());
    assert_eq!(s.max_file_size, 4 * 1024 * 1024);
    assert_eq!(s.threads, 0);
    assert_eq!(s.context, 0);
    assert_eq!(s.limit, None);
    assert!(matches!(s.mode, ModeArg::Auto));
    assert!(matches!(s.color, ColorArg::Auto));
}

#[test]
fn search_flags_and_value_parsers() {
    let cli = parse(&[
        "--regex",
        "-i",
        "--ext",
        "php,.TS",
        "--ext",
        "rs",
        "--limit",
        "5",
        "--context",
        "2",
        "--hidden",
        "--no-ignore",
        "--include-sensitive",
        "--follow",
        "--max-file-size",
        "2k",
        "--threads",
        "3",
        "--mode",
        "scan",
        "--stats",
        "--color",
        "always",
        "needle",
        "src",
        "tests",
    ]);
    let s = &cli.search;
    assert!(s.regex && s.ignore_case && s.hidden && s.no_ignore);
    assert!(s.include_sensitive && s.follow && s.stats);
    assert_eq!(s.ext, vec!["php", ".TS", "rs"]);
    assert_eq!(s.limit, Some(5));
    assert_eq!(s.context, 2);
    assert_eq!(s.max_file_size, 2048);
    assert_eq!(s.threads, 3);
    assert!(matches!(s.mode, ModeArg::Scan));
    assert!(matches!(s.color, ColorArg::Always));
    assert_eq!(s.paths.len(), 2);
}

#[test]
fn double_dash_escapes_query() {
    let cli = parse(&["--", "index", "."]);
    assert!(cli.command.is_none());
    assert_eq!(cli.search.query.as_deref(), Some("index"));
    assert_eq!(cli.search.paths, vec![PathBuf::from(".")]);
    let cli = parse(&["--", "-needle"]);
    assert_eq!(cli.search.query.as_deref(), Some("-needle"));
}

#[test]
fn subcommands_parse() {
    let cli = parse(&["index", "add", ".", "--hidden", "--max-file-size", "8M"]);
    // Exercised through try_parse to keep the test independent of path existence.
    assert!(cli.command.is_some());
    let _ = cli;

    let err = Cli::try_parse_from(["seek", "index", "add", "."]).unwrap();
    match err.command {
        Some(Command::Index(IndexAction::Add { paths, policy })) => {
            assert_eq!(paths, vec![PathBuf::from(".")]);
            assert!(!policy.hidden);
            assert_eq!(policy.max_file_size, 4 * 1024 * 1024);
        }
        other => panic!("unexpected parse: {other:?}"),
    }

    let cli = Cli::try_parse_from(["seek", "index", "list", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Index(IndexAction::List { json: true }))
    ));
    let cli = Cli::try_parse_from(["seek", "index", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Index(IndexAction::Status {
            path: None,
            json: true
        }))
    ));
    let cli = Cli::try_parse_from(["seek", "index", "remove", "/tmp/x", "--yes"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Index(IndexAction::Remove { yes: true, .. }))
    ));
    let cli = Cli::try_parse_from(["seek", "index", "clear", "--yes"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Index(IndexAction::Clear { yes: true }))
    ));
    let cli = Cli::try_parse_from(["seek", "daemon", "start"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Daemon(DaemonAction::Start))
    ));
    let cli = Cli::try_parse_from(["seek", "daemon", "status", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Daemon(DaemonAction::Status { json: true }))
    ));
    let cli = Cli::try_parse_from(["seek", "daemon", "run"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Daemon(DaemonAction::Run))
    ));
}

#[test]
fn conflicting_flags_are_rejected() {
    for args in [
        vec!["--file", "--dir", "q"],
        vec!["--file", "--context", "2", "q"],
        vec!["--dir", "--ext", "rs", "q"],
        vec!["--regex", "--fuzzy", "q"],
        vec!["--fuzzy", "--context", "1", "q"],
        vec!["--global", "q", "."],
        vec!["--color", "always", "--no-color", "q"],
        vec!["--json", "--interactive"],
        vec!["--mode", "scan", "--interactive"],
        vec!["--fuzzy", "--dir", "--ext", "rs", "q"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("seek").chain(args.iter().copied())).is_err(),
            "{args:?} should conflict"
        );
    }
}

#[test]
fn interactive_without_query_parses() {
    let cli = Cli::try_parse_from(["seek", "--interactive"]).unwrap();
    assert!(cli.search.interactive);
    assert_eq!(cli.search.query, None);
}

#[test]
fn invalid_values_are_rejected() {
    assert!(Cli::try_parse_from(["seek", "--max-file-size", "4X", "q"]).is_err());
    assert!(Cli::try_parse_from(["seek", "--threads", "many", "q"]).is_err());
    assert!(Cli::try_parse_from(["seek", "--limit", "-1", "q"]).is_err());
    assert!(Cli::try_parse_from(["seek", "--mode", "bogus", "q"]).is_err());
    assert!(Cli::try_parse_from(["seek", "--color", "sometimes", "q"]).is_err());
    assert!(Cli::try_parse_from(["seek"]).is_err());
    assert!(Cli::try_parse_from(["seek", "index"]).is_err());
}
