//! WP1 CLI / direct-scan behavior tests (architecture §2, §4, §13).

mod common;

use common::*;
use serde_json::Value;

#[test]
fn literal_basic_single_match() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", "fn main() {\n    let needle = 1;\n}\n");
    repo.write("README.md", "nothing to see\n");

    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "");
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "output: {text:?}");
    assert_eq!(lines[0], "src/main.rs:2:9:let needle = 1;");
    assert_eq!(lines[1], "");
    assert_summary(&text, 1, "match", "scan");
}

#[test]
fn literal_multiple_matches_and_columns() {
    let repo = TempRepo::new();
    repo.write(
        "notes.txt",
        "xx needle yy needle\nno match\n  needle\nneedle\n",
    );
    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 3);
    assert_eq!(matches[0]["line"], 1);
    assert_eq!(matches[0]["col"], 4);
    assert_eq!(matches[0]["ranges"], serde_json::json!([[3, 9], [13, 19]]));
    assert_eq!(matches[0]["text"], "xx needle yy needle");
    assert_eq!(matches[1]["line"], 3);
    assert_eq!(matches[1]["col"], 3);
    assert_eq!(matches[1]["text"], "needle");
    assert_eq!(matches[1]["ranges"], serde_json::json!([[0, 6]]));
    assert_eq!(matches[2]["line"], 4);
    assert_eq!(matches[2]["col"], 1);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 3);
    let text = stdout(&repo.run(&["needle", "."]));
    assert_summary(&text, 3, "matches", "scan");
}

#[test]
fn literal_overlapping_matches() {
    let repo = TempRepo::new();
    repo.write("aaaa.txt", "aaaa\n");
    let out = repo.run(&["aa", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1, "one result record per matching line");
    assert_eq!(matches[0]["col"], 1);
    assert_eq!(matches[0]["ranges"], serde_json::json!([[0, 2], [2, 4]]));
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 1);
    let text = stdout(&repo.run(&["aa", "."]));
    assert_eq!(text.lines().next(), Some("aaaa.txt:1:1:aaaa"));
    assert_summary(&text, 1, "match", "scan");
}

#[test]
fn matches_defaults_to_cwd_and_cleans_display_prefix() {
    let repo = TempRepo::new();
    repo.write("src/lib.rs", "needle\n");

    // No PATH argument: default `.` and cwd-relative display paths.
    let text = stdout(&repo.run(&["needle"]));
    assert!(text.starts_with("src/lib.rs:1:1:needle\n"), "{text:?}");
    assert_summary(&text, 1, "match", "scan");

    // Leading `./` and trailing `/` are stripped from the display prefix.
    for path in ["./src", "src/", "./src/"] {
        let text = stdout(&repo.run(&["needle", path]));
        assert!(
            text.starts_with("src/lib.rs:1:1:needle\n"),
            "path {path:?} produced {text:?}"
        );
    }

    // Running from inside the subdirectory with `.` gives bare relative paths.
    let text = stdout(&repo.run_in(&repo.path("src"), &["needle", "."]));
    assert!(text.starts_with("lib.rs:1:1:needle\n"), "{text:?}");
}

#[test]
fn json_match_and_summary_schema() {
    let repo = TempRepo::new();
    repo.write("a.txt", "hi needle there\nneedle\n");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "two matches + summary: {text}");

    // Field order on match records (§2.4).
    assert_key_order(
        lines[0],
        &[
            "type", "path", "line", "col", "text", "ranges", "abs_path", "root_id", "root",
            "source",
        ],
    );
    let records = parse_ndjson(&out.stdout);
    let first = &records[0];
    assert_eq!(first["type"], "match");
    assert_eq!(first["path"], "a.txt");
    assert_eq!(first["line"], 1);
    assert_eq!(first["col"], 4);
    assert_eq!(first["text"], "hi needle there");
    assert_eq!(first["ranges"], serde_json::json!([[3, 9]]));
    assert_eq!(
        first["abs_path"],
        repo.path("a.txt").to_string_lossy().as_ref()
    );
    assert!(first["root_id"].is_null());
    assert_eq!(first["root"], repo.root().to_string_lossy().as_ref());
    assert_eq!(first["source"], "scan");

    let second = &records[1];
    assert_eq!(second["line"], 2);
    assert_eq!(second["col"], 1);
    assert_eq!(second["ranges"], serde_json::json!([[0, 6]]));

    // Summary fields and order.
    assert_key_order(
        lines[2],
        &[
            "type",
            "results",
            "mode",
            "freshness",
            "limit_reached",
            "elapsed_ms",
            "query",
            "roots",
            "snapshot",
            "daemon",
        ],
    );
    let summary = &records[2];
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["results"], 2);
    assert_eq!(summary["mode"], "scan");
    assert_eq!(summary["freshness"], "live");
    assert_eq!(summary["limit_reached"], false);
    assert!(summary["elapsed_ms"].is_number());
    assert_eq!(
        summary["query"],
        serde_json::json!({
            "text": "needle",
            "target": "content",
            "regex": false,
            "ignore_case": false,
            "mode": "auto",
            "global": false
        })
    );
    let roots = summary["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    let root = &roots[0];
    assert!(root["root_id"].is_null());
    assert_eq!(root["path"], repo.root().to_string_lossy().as_ref());
    assert_eq!(root["strategy"], "scan");
    assert!(root["generation"].is_null());
    assert!(root["generation_age_ms"].is_null());
    assert!(root["reconcile"].is_null());
    assert!(summary["snapshot"].is_null());
    assert!(summary["daemon"].is_null());
    assert!(
        summary.get("stats").is_none(),
        "stats omitted without --stats"
    );
    // Every line is one compact JSON object.
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert!(line.starts_with('{') && line.ends_with('}'));
    }
}

#[test]
fn json_summary_always_written_for_zero_results() {
    let repo = TempRepo::new();
    repo.write("a.txt", "nothing here\n");

    let out = repo.run(&["absent", "--json", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stderr(&out), "");
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records.len(), 1, "only the summary line");
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 0);
    assert_eq!(summary["freshness"], "live");
    assert_eq!(summary["limit_reached"], false);

    // Text mode prints nothing at all to stdout when there are no results.
    let out = repo.run(&["absent", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");
}

#[test]
fn regex_alternation_anchors_and_flags() {
    let repo = TempRepo::new();
    repo.write(
        "app.rs",
        "fn alpha() {}\nfn beta() {}\n  fn nested() {}\n// TODO fix\n// FIXME now\n",
    );

    let out = repo.run(&["--regex", "TODO|FIXME", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["line"], 4);
    assert_eq!(matches[0]["col"], 4);
    assert_eq!(matches[0]["ranges"], serde_json::json!([[3, 7]]));
    assert_eq!(matches[0]["text"], "// TODO fix");
    assert_eq!(matches[1]["line"], 5);
    assert_eq!(matches[1]["ranges"], serde_json::json!([[3, 8]]));

    // Anchors are line anchors.
    let records = parse_ndjson(&repo.run(&["--regex", "^fn ", "--json", "."]).stdout);
    let lines: Vec<u64> = records_of(&records, "match")
        .iter()
        .map(|m| m["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, vec![1, 2]);

    let records = parse_ndjson(&repo.run(&["--regex", r"\{\}$", "--json", "."]).stdout);
    assert_eq!(records_of(&records, "match").len(), 3);

    // Regex with -i folds case (Unicode-aware).
    let records = parse_ndjson(&repo.run(&["--regex", "todo", "-i", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["line"], 4);
    let records = parse_ndjson(&repo.run(&["--regex", "TODO", "-i", "--json", "."]).stdout);
    assert_eq!(records_of(&records, "match").len(), 1);

    // Summary records the regex flag.
    let out = repo.run(&["--regex", "alpha", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(summary_of(&records)["query"]["regex"], true);
}

#[test]
fn regex_zero_length_discarded_and_invalid_regex() {
    let repo = TempRepo::new();
    repo.write("a.txt", "baaac\nplin\n");
    // `a*` matches zero-length at many positions; those are discarded, the run stays.
    let records = parse_ndjson(&repo.run(&["--regex", "a*", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["ranges"], serde_json::json!([[1, 4]]));
    assert_eq!(matches[0]["col"], 2);

    // `x*` and `^$` only produce zero-length matches -> no results, exit 1.
    let out = repo.run(&["--regex", "x*", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
    repo.write("blank.txt", "\n\n");
    let out = repo.run(&["--regex", "^$", "."]);
    assert_eq!(code(&out), 1);

    // Invalid regex is fatal (exit 2) and mentions the problem.
    let out = repo.run(&["--regex", "(", "."]);
    assert_eq!(code(&out), 2);
    assert!(stdout(&out).is_empty());
    let err = stderr(&out);
    assert!(err.starts_with("error: invalid regex:"), "{err:?}");

    // A pattern containing a raw newline is rejected before compilation.
    let out = repo.run(&["--regex", "a\nb", "."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("must not contain a newline"));
}

#[test]
fn ignore_case_literal_is_ascii_only() {
    let repo = TempRepo::new();
    repo.write("a.txt", "HeLLo world\nCAFÉ\ncafé\n");

    let records = parse_ndjson(&repo.run(&["hello", "-i", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["line"], 1);
    assert_eq!(matches[0]["col"], 1);
    assert_eq!(matches[0]["ranges"], serde_json::json!([[0, 5]]));

    // Literal --ignore-case folds ASCII only: "café" does not match "CAFÉ".
    let records = parse_ndjson(&repo.run(&["café", "-i", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["line"], 3);
    assert_eq!(matches[0]["text"], "café");

    // Regex -i is Unicode-aware: "CAFÉ" matches both "CAFÉ" and "café".
    let out = repo.run(&["--regex", "--ignore-case", "CAFÉ", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let lines: Vec<u64> = records_of(&records, "match")
        .iter()
        .map(|m| m["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, vec![2, 3]);
    assert_eq!(summary_of(&records)["query"]["ignore_case"], true);

    // Without -i matching is case-sensitive.
    let out = repo.run(&["hello", "."]);
    assert_eq!(code(&out), 1);
}

#[test]
fn crlf_and_final_line_without_newline() {
    let repo = TempRepo::new();
    repo.write("crlf.txt", b"foo\r\nbar needle\r\nbaz\r\n");
    repo.write("eof.txt", b"one\ntwo needle");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 2);
    let crlf = matches.iter().find(|m| m["path"] == "crlf.txt").unwrap();
    assert_eq!(crlf["line"], 2);
    assert_eq!(crlf["col"], 5);
    assert_eq!(crlf["text"], "bar needle");
    assert_eq!(crlf["ranges"], serde_json::json!([[4, 10]]));
    let eof = matches.iter().find(|m| m["path"] == "eof.txt").unwrap();
    assert_eq!(eof["line"], 2);
    assert_eq!(eof["col"], 5);
    assert_eq!(eof["text"], "two needle");

    let text = stdout(&repo.run(&["needle", "."]));
    assert!(
        !text.contains('\r'),
        "CR must not leak into output: {text:?}"
    );
    assert!(text.contains("crlf.txt:2:5:bar needle\n"), "{text:?}");
    assert!(text.contains("eof.txt:2:5:two needle\n"), "{text:?}");
}

#[test]
fn query_validation_empty_newline_missing() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");

    let out = repo.run(&["a\nb", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("must not contain a newline"),
        "{}",
        stderr(&out)
    );

    let out = repo.run(&["", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("must not be empty"),
        "{}",
        stderr(&out)
    );

    let out = repo.run(&["--json"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("QUERY"), "{}", stderr(&out));

    let out = repo.run(&["--file", "", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("must not be empty"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn long_line_window_and_column() {
    let repo = TempRepo::new();
    let mut line = "a".repeat(1000);
    line.push_str("needle");
    line.push_str(&"b".repeat(1000));
    line.push('\n');
    repo.write("long.txt", line);

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    let record = matches[0];
    assert_eq!(record["line"], 1);
    assert_eq!(
        record["col"], 1001,
        "column refers to the full original line"
    );
    let text = record["text"].as_str().unwrap();
    assert_eq!(text.chars().next(), Some('…'));
    assert_eq!(text.chars().last(), Some('…'));
    assert_eq!(text.len(), 3 + 400 + 3);
    let body = &text[3..text.len() - 3];
    assert!(body.contains("needle"));
    let ranges = record["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), 1);
    let start = ranges[0][0].as_u64().unwrap() as usize;
    let end = ranges[0][1].as_u64().unwrap() as usize;
    assert_eq!(&text[start..end], "needle");
    assert_eq!(start, 3 + 120);
    assert_eq!(end, 3 + 120 + 6);

    // Text mode uses the same snippet.
    let text_out = stdout(&repo.run(&["needle", "."]));
    let first = text_out.lines().next().unwrap();
    assert!(first.starts_with("long.txt:1:1001:…"), "{first:?}");
    assert!(first.ends_with("…"), "{first:?}");
}

#[test]
fn invalid_utf8_content_is_rendered_lossily() {
    let repo = TempRepo::new();
    repo.write("invalid.txt", b"pre \xff\xfe needle post\n");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let record = records_of(&records, "match")[0];
    assert_eq!(
        record["col"], 8,
        "column is a byte offset in the original line"
    );
    assert_eq!(record["text"], "pre \u{FFFD}\u{FFFD} needle post");
    let ranges = record["ranges"].as_array().unwrap();
    let start = ranges[0][0].as_u64().unwrap() as usize;
    let end = ranges[0][1].as_u64().unwrap() as usize;
    let text = record["text"].as_str().unwrap();
    assert_eq!(&text[start..end], "needle");
    assert_eq!((start, end), (11, 17));

    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("invalid.txt:1:8:pre \u{FFFD}\u{FFFD} needle post\n"));
}

#[cfg(unix)]
#[test]
fn non_utf8_filename_is_rendered_lossily() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let repo = TempRepo::new();
    let name = OsString::from_vec(b"bad_\xff_name.txt".to_vec());
    // Some filesystems (e.g. APFS on macOS) reject non-UTF-8 names; skip there.
    if let Err(err) = std::fs::write(repo.root().join(&name), b"needle here\n") {
        eprintln!("skipping non-UTF-8 filename test: filesystem rejected the name: {err}");
        return;
    }

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let record = records_of(&records, "match")[0];
    assert_eq!(record["path"], "bad_\u{FFFD}_name.txt");
    assert!(
        record["abs_path"]
            .as_str()
            .unwrap()
            .ends_with("bad_\u{FFFD}_name.txt")
    );

    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).starts_with("bad_\u{FFFD}_name.txt:1:1:needle here\n"));
}

#[test]
fn snippet_trims_whitespace_and_keeps_tabs() {
    let repo = TempRepo::new();
    repo.write("trim.txt", "  \tneedle  \n");
    repo.write("tabs.txt", "a\tneedle\tb\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    let trim = matches.iter().find(|m| m["path"] == "trim.txt").unwrap();
    assert_eq!(trim["col"], 4, "column refers to the untrimmed line");
    assert_eq!(trim["text"], "needle");
    assert_eq!(trim["ranges"], serde_json::json!([[0, 6]]));
    let tabs = matches.iter().find(|m| m["path"] == "tabs.txt").unwrap();
    assert_eq!(tabs["text"], "a\tneedle\tb");
    assert_eq!(tabs["ranges"], serde_json::json!([[2, 8]]));
}

#[test]
fn context_groups_in_text_and_json() {
    let repo = TempRepo::new();
    repo.write(
        "ctx.txt",
        "one\ntwo needle\nthree\nfour\nfive\nsix\nseven\nneedle eight\nnine\n",
    );

    let out = repo.run(&["needle", "-C", "1", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    let expected_head = "\
ctx.txt-1-one
ctx.txt:2:5:two needle
ctx.txt-3-three
--
ctx.txt-7-seven
ctx.txt:8:1:needle eight
ctx.txt-9-nine
";
    assert!(
        text.starts_with(expected_head),
        "unexpected output:\n{text}"
    );
    assert_summary(&text, 2, "matches", "scan");
    // Default context line is compact, one blank line before the summary.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 9, "output:\n{text}");
    assert_eq!(lines[7], "");
    assert!(lines[8].starts_with("2 matches | scan | elapsed: "));

    // JSON: context records around each match, no col field, fixed field order.
    let out = repo.run(&["needle", "-C", "1", "--json", "."]);
    let raw = stdout(&out);
    let raw_lines: Vec<&str> = raw.lines().collect();
    let records = parse_ndjson(&out.stdout);
    let kinds: Vec<&str> = records
        .iter()
        .map(|r| r["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "context", "match", "context", "context", "match", "context", "summary"
        ]
    );
    assert_key_order(
        raw_lines[0],
        &[
            "type", "path", "line", "text", "abs_path", "root_id", "root",
        ],
    );
    assert_eq!(records[0]["line"], 1);
    assert_eq!(records[0]["text"], "one");
    assert!(records[0].get("col").is_none());
    assert!(records[0].get("ranges").is_none());
    assert_eq!(records[2]["line"], 3);
    assert_eq!(records[3]["line"], 7);
    assert_eq!(records[5]["line"], 9);
    assert_eq!(records[5]["text"], "nine");
    assert_eq!(summary_of(&records)["results"], 2);
    // JSON mode never prints `--` group markers.
    assert!(!raw.lines().any(|line| line == "--"));
}

#[test]
fn context_merges_adjacent_windows_and_separates_files() {
    let repo = TempRepo::new();
    repo.write("m.txt", "needle a\nx\nneedle b\ny\nz\n");
    let out = repo.run(&["needle", "-C", "1", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(text.starts_with(
        "m.txt:1:1:needle a\nm.txt-2-x\nm.txt:3:1:needle b\nm.txt-4-y\n\n2 matches | scan | elapsed: "
    ), "unexpected output:\n{text}");
    assert!(
        !text.contains("\n--\n"),
        "adjacent windows merge without a separator"
    );

    // Groups from different files are separated by `--` in the stream.
    let repo = TempRepo::new();
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    let out = repo.run(&["needle", "-C", "1", "--threads", "1", "."]);
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "a.txt:1:1:needle a");
    assert_eq!(lines[1], "--");
    assert_eq!(lines[2], "b.txt:1:1:needle b");
    assert_eq!(lines[3], "");
    assert_summary(&text, 2, "matches", "scan");

    // Without context there are no group separators at all.
    let out = repo.run(&["needle", "--threads", "1", "."]);
    let text = stdout(&out);
    assert!(!text.lines().any(|line| line == "--"));
    assert_eq!(text.lines().filter(|l| l.contains("needle")).count(), 2);
}

#[test]
fn limit_stops_early_and_reports_limit_reached() {
    let repo = TempRepo::new();
    let mut content = String::new();
    for i in 0..5 {
        content.push_str(&format!("needle {i}\n"));
    }
    repo.write("many.txt", content);

    let out = repo.run(&["needle", "--limit", "2", "--threads", "1", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 2);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 2);
    assert_eq!(summary["limit_reached"], true);

    let out = repo.run(&["needle", "--limit", "10", "--threads", "1", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 5);
    assert_eq!(summary_of(&records)["limit_reached"], false);

    // --limit 0 means unlimited.
    let out = repo.run(&["needle", "--limit", "0", "--threads", "1", "."]);
    let text = stdout(&out);
    assert_eq!(text.lines().filter(|l| l.contains("many.txt:")).count(), 5);
    assert_summary(&text, 5, "matches", "scan");

    // Text mode stops at the limit too.
    let out = repo.run(&["needle", "--limit", "1", "--threads", "1", "."]);
    let text = stdout(&out);
    assert_eq!(text.lines().filter(|l| l.contains("many.txt:")).count(), 1);
    assert_eq!(code(&out), 0);

    // Limit spans multiple files.
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    repo.write("b.txt", "needle\n");
    let out = repo.run(&["needle", "--limit", "1", "--threads", "1", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["limit_reached"], true);
}

#[test]
fn file_name_search_literal_and_json() {
    let repo = TempRepo::new();
    repo.write("src/UserController.php", "<?php\n");
    repo.write("src/User.php", "<?php\n");
    repo.write("tests/UserControllerTest.php", "<?php\n");
    repo.write("src/controllers/UserController/readme.md", "dir fixture\n");

    let out = repo.run(&["--file", "Controller", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    let mut result_lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("src/") || line.starts_with("tests/"))
        .collect();
    result_lines.sort_unstable();
    assert_eq!(
        result_lines,
        vec!["src/UserController.php", "tests/UserControllerTest.php"]
    );
    assert_summary(&text, 2, "files", "scan");

    let out = repo.run(&["--file", "Controller", "--json", "."]);
    let raw = stdout(&out);
    let raw_lines: Vec<&str> = raw.lines().collect();
    let records = parse_ndjson(&out.stdout);
    let files = records_of(&records, "file");
    assert_eq!(files.len(), 2);
    assert_key_order(
        raw_lines[0],
        &[
            "type", "path", "abs_path", "root_id", "root", "name", "ext", "size", "mtime_ms",
        ],
    );
    let controller = files
        .iter()
        .find(|f| f["path"] == "src/UserController.php")
        .unwrap();
    assert_eq!(controller["type"], "file");
    assert_eq!(
        controller["abs_path"],
        repo.path("src/UserController.php")
            .to_string_lossy()
            .as_ref()
    );
    assert!(controller["root_id"].is_null());
    assert_eq!(controller["root"], repo.root().to_string_lossy().as_ref());
    assert_eq!(controller["name"], "UserController.php");
    assert_eq!(controller["ext"], "php");
    assert_eq!(controller["size"], 6);
    assert!(controller["mtime_ms"].is_i64());
    assert_eq!(summary_of(&records)["query"]["target"], "file");

    // Matching is against the basename only, not directories or full paths.
    let out = repo.run(&["--file", "controllers", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
}

#[test]
fn file_name_search_regex_and_ignore_case() {
    let repo = TempRepo::new();
    repo.write("src/UserController.php", "<?php\n");
    repo.write("src/usercontroller.php.bak", "<?php\n");
    repo.write("README.md", "hi\n");

    let out = repo.run(&["--file", "--regex", "^User.*\\.php$", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let files = records_of(&records, "file");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["name"], "UserController.php");

    // Literal --ignore-case for names uses Unicode lowercase.
    repo.write("src/CAFÉ.txt", "");
    let out = repo.run(&["--file", "café", "-i", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let files = records_of(&records, "file");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "src/CAFÉ.txt");

    // Regex on names is case-insensitive with -i.
    let out = repo.run(&["--file", "--regex", "^usercontroller\\.PHP$", "-i", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(text.contains("src/UserController.php\n"), "{text:?}");

    // Invalid regex in name mode is fatal.
    let out = repo.run(&["--file", "--regex", "([", "."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("invalid regex"));
}

#[test]
fn dir_name_search_literal_and_json() {
    let repo = TempRepo::new();
    repo.mkdir("src/Controllers");
    repo.write("src/Controllers/UserController.php", "<?php\n");
    repo.mkdir("src/Models");
    repo.mkdir("Controllers");

    let out = repo.run(&["--dir", "Controllers", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    let mut lines: Vec<&str> = text.lines().filter(|line| line.ends_with('/')).collect();
    lines.sort_unstable();
    assert_eq!(lines, vec!["Controllers/", "src/Controllers/"]);
    assert_summary(&text, 2, "dirs", "scan");

    let out = repo.run(&["--dir", "Controllers", "--json", "."]);
    let raw = stdout(&out);
    let raw_lines: Vec<&str> = raw.lines().collect();
    let records = parse_ndjson(&out.stdout);
    let dirs = records_of(&records, "dir");
    assert_eq!(dirs.len(), 2);
    assert_key_order(
        raw_lines[0],
        &["type", "path", "abs_path", "root_id", "root", "name"],
    );
    let nested = dirs
        .iter()
        .find(|d| d["path"] == "src/Controllers")
        .unwrap();
    assert_eq!(nested["name"], "Controllers");
    assert_eq!(
        nested["abs_path"],
        repo.path("src/Controllers").to_string_lossy().as_ref()
    );
    assert_eq!(nested["root"], repo.root().to_string_lossy().as_ref());
    assert!(nested["root_id"].is_null());
    assert_eq!(summary_of(&records)["query"]["target"], "dir");

    // Case-insensitive literal dir search.
    let out = repo.run(&["--dir", "controllers", "-i", "."]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("src/Controllers/\n"));

    // The search root itself is never reported.
    let out = repo.run_in(
        &repo.path("src/Controllers"),
        &["--dir", "Controllers", "."],
    );
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");

    // Default-skip directories are not matched unless --no-ignore.
    repo.mkdir("node_modules/Controllers");
    let out = repo.run(&["--dir", "Controllers", "."]);
    assert!(!stdout(&out).contains("node_modules"));
    let out = repo.run(&["--dir", "Controllers", "--no-ignore", "."]);
    assert!(stdout(&out).contains("node_modules/Controllers/\n"));
}

#[test]
fn ext_filter_case_insensitive_and_repeatable() {
    let repo = TempRepo::new();
    repo.write("a.PHP", "needle\n");
    repo.write("b.php", "needle\n");
    repo.write("c.ts", "needle\n");
    repo.write("d.rs", "needle\n");
    repo.write("Makefile", "needle\n");
    repo.write("nested/e.TS", "needle\n");

    let records = parse_ndjson(&repo.run(&["needle", "--ext", "php", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["a.PHP", "b.php"]);

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--ext", ".PHP,TS", "--json", "."])
            .stdout,
    );
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["a.PHP", "b.php", "c.ts", "nested/e.TS"]);

    // Repeatable flag.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--ext", ".rs", "--ext", "php", "--json", "."])
            .stdout,
    );
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["a.PHP", "b.php", "d.rs"]);

    // Extension-less files and other extensions are skipped.
    let out = repo.run(&["needle", "--ext", "md", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");

    // `--ext` conflicts with `--dir` at the CLI level.
    let out = repo.run(&["--dir", "--ext", "php", "needle", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("cannot be used with"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn multiple_paths_dedupe_and_display() {
    let repo = TempRepo::new();
    repo.write("alpha/src/a.rs", "needle\n");
    repo.write("beta/src/b.rs", "needle\n");
    repo.write("gamma.txt", "needle\n");

    let out = repo.run(&["needle", "./alpha/", "beta/", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["alpha/src/a.rs", "beta/src/b.rs"]);
    let summary = summary_of(&records);
    assert_eq!(summary["roots"].as_array().unwrap().len(), 2);
    assert_eq!(summary["results"], 2);

    // Identical canonical roots are deduplicated; results appear once.
    let out = repo.run(&["needle", "alpha", "./alpha/", "./alpha/../alpha", "--json"]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["alpha/src/a.rs"]);
    assert_eq!(summary_of(&records)["roots"].as_array().unwrap().len(), 1);

    // Absolute PATH produces an absolute display prefix.
    let alpha_abs = repo.path("alpha");
    let out = repo.run(&["needle", alpha_abs.to_str().unwrap()]);
    assert_eq!(code(&out), 0);
    let expected = format!("{}/src/a.rs:1:1:needle\n", alpha_abs.to_string_lossy());
    assert!(stdout(&out).starts_with(&expected), "{}", stdout(&out));
}

#[test]
fn single_file_path_display_and_json() {
    let repo = TempRepo::new();
    repo.write("notes.txt", "hello needle\n");
    repo.write("other.txt", "needle elsewhere\n");

    let out = repo.run(&["needle", "notes.txt"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.starts_with("notes.txt:1:7:hello needle\n"), "{text:?}");
    assert_summary(&text, 1, "match", "scan");
    assert!(!text.contains("other.txt"));

    // Leading ./ is cleaned for the single-file display path.
    let text = stdout(&repo.run(&["needle", "./notes.txt"]));
    assert!(text.starts_with("notes.txt:1:7:hello needle\n"), "{text:?}");

    // JSON: the single file is its own root; abs_path and root are the canonical file.
    let out = repo.run(&["needle", "--json", "notes.txt"]);
    let records = parse_ndjson(&out.stdout);
    let record = records_of(&records, "match")[0];
    let abs = repo.path("notes.txt");
    assert_eq!(record["path"], "notes.txt");
    assert_eq!(record["abs_path"], abs.to_string_lossy().as_ref());
    assert_eq!(record["root"], abs.to_string_lossy().as_ref());
    let summary = summary_of(&records);
    assert_eq!(summary["roots"][0]["path"], abs.to_string_lossy().as_ref());

    // `--file` works with a single-file PATH too.
    let out = repo.run(&["--file", "notes", "."]);
    assert!(stdout(&out).contains("notes.txt\n"));
    let out = repo.run(&["--file", "notes", "notes.txt"]);
    assert_eq!(stdout(&out).lines().next(), Some("notes.txt"));

    // `--dir` on a file PATH finds nothing.
    let out = repo.run(&["--dir", "notes", "notes.txt"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
}

#[test]
fn error_exit_codes() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");

    // Missing path: fatal, exit 2, message names the path.
    let out = repo.run(&["needle", "does-not-exist"]);
    assert_eq!(code(&out), 2);
    assert!(stdout(&out).is_empty());
    assert!(
        stderr(&out).contains("path not found: does-not-exist"),
        "{}",
        stderr(&out)
    );

    // One missing path among several is fatal before any scanning.
    let out = repo.run(&["needle", ".", "missing-dir"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("path not found: missing-dir"));

    // Empty directory: no results, exit 1, nothing on stdout or stderr.
    let empty = TempRepo::new();
    empty.mkdir("empty");
    let out = empty.run_in(&empty.path("empty"), &["needle", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");

    // Results found -> exit 0 even with warnings (tested elsewhere).
    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0);
}

#[test]
fn stats_text_block_and_json_object() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle here\nneedle again\n");
    repo.write("b.txt", "no match\n");
    repo.write("c.log", "needle\n");

    let out = repo.run(&["needle", "--stats", "--ext", "txt", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(err.starts_with("seek stats:\n"), "{err:?}");
    assert!(
        err.contains("  mode: scan | freshness: live | limit reached: no | threads: "),
        "{err:?}"
    );
    assert!(
        err.contains("  visited: 2 files, 0 dirs | searched: 2 files, "),
        "{err:?}"
    );
    assert!(
        err.contains("  skipped: ext=1 too_large=0 binary=0 unreadable=0"),
        "{err:?}"
    );
    assert!(
        err.contains("  pruned: sensitive=0 default_dir=0 symlink=0"),
        "{err:?}"
    );
    assert!(
        err.contains("  index: 0 candidates, 0 verified, new=0 changed=0 removed=0"),
        "{err:?}"
    );
    assert!(err.contains("  elapsed: "), "{err:?}");
    assert!(err.contains(" ms (walk "), "{err:?}");
    let text = stdout(&out);
    assert!(
        !text.contains("seek stats"),
        "stats block goes to stderr only"
    );
    assert_summary(&text, 2, "matches", "scan");

    // JSON: stats object only with --stats, fields present.
    let out = repo.run(&["needle", "--json", "--stats", "--ext", "txt", "."]);
    let records = parse_ndjson(&out.stdout);
    let summary = summary_of(&records);
    let stats = &summary["stats"];
    assert_eq!(stats["files_visited"], 2);
    assert_eq!(stats["dirs_visited"], 0);
    assert_eq!(stats["files_searched"], 2);
    assert_eq!(stats["skipped"]["ext"], 1);
    assert_eq!(stats["skipped"]["too_large"], 0);
    assert_eq!(stats["skipped"]["binary"], 0);
    assert_eq!(stats["skipped"]["unreadable"], 0);
    assert_eq!(stats["pruned"]["sensitive"], 0);
    assert_eq!(stats["pruned"]["default_dir"], 0);
    assert_eq!(stats["pruned"]["symlink"], 0);
    assert_eq!(stats["sorted_candidates"], 0);
    assert_eq!(stats["verified"], 0);
    assert!(stats["reconcile"].is_null());
    assert_eq!(stats["matches"], 2);
    assert!(stats["elapsed_ms"].is_number());
    assert!(stats["elapsed_walk_ms"].is_number());
    assert!(stats["threads"].as_u64().unwrap() >= 1);
    assert_eq!(stats["limit_reached"], false);
    assert_eq!(stats["warnings"], 0);
    // `elapsed_ms` float with up to two decimals.
    assert_eq!(
        summary["elapsed_ms"].as_f64().unwrap(),
        (summary["elapsed_ms"].as_f64().unwrap() * 100.0).round() / 100.0
    );

    let out = repo.run(&["needle", "--json", "--ext", "txt", "."]);
    let records = parse_ndjson(&out.stdout);
    assert!(summary_of(&records).get("stats").is_none());
}

#[test]
fn color_modes_and_no_ansi_in_json() {
    let repo = TempRepo::new();
    repo.write("a.txt", "xx needle\n");
    repo.write("c.txt", "needle zz\n");

    let out = repo.run(&["needle", "--color", "always", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(text.contains("\x1b[1;36m"), "paths are bold cyan: {text:?}");
    assert!(
        text.contains("\x1b[1;31m"),
        "matches are bold red: {text:?}"
    );
    assert!(text.contains("\x1b[32m"), "line/col are green: {text:?}");
    assert!(text.contains("\x1b[2m"), "summary is dim: {text:?}");
    assert!(
        text.ends_with("\x1b[0m\n"),
        "summary ends with reset: {text:?}"
    );
    // `--color always` output must still contain the plain text once ANSI is stripped.
    let stripped = strip_ansi(&text);
    assert!(stripped.contains("a.txt:1:4:xx needle\n"));
    assert_summary(&stripped, 2, "matches", "scan");

    // --no-color and --color never produce no escape bytes.
    for args in [
        vec!["needle", "--no-color", "."],
        vec!["needle", "--color", "never", "."],
        vec!["needle", "--color", "auto", "."],
        vec!["needle", "."],
    ] {
        let out = repo.run(&args);
        assert_eq!(code(&out), 0);
        assert!(!stdout(&out).contains('\x1b'), "{args:?} emitted ANSI");
    }

    // NO_COLOR disables auto color (pipes never color anyway) but always still forces color.
    let out = repo.run_env(
        repo.root(),
        &["needle", "--color", "auto", "."],
        &[("NO_COLOR", "1")],
    );
    assert!(!stdout(&out).contains('\x1b'));
    let out = repo.run_env(
        repo.root(),
        &["needle", "--color", "always", "."],
        &[("NO_COLOR", "1")],
    );
    assert!(stdout(&out).contains('\x1b'));

    // JSON mode never contains ANSI, even with --color always and/or NO_COLOR.
    for envs in [vec![], vec![("NO_COLOR", "1")]] {
        let out = repo.run_env(
            repo.root(),
            &["needle", "--json", "--color", "always", "."],
            &envs,
        );
        assert_eq!(code(&out), 0);
        assert!(!stdout(&out).contains('\x1b'), "JSON must not contain ANSI");
        assert_eq!(parse_ndjson(&out.stdout).len(), 3);
    }

    // Stats and warnings on stderr stay ANSI-free.
    let out = repo.run(&[
        "needle",
        "--color",
        "always",
        "--stats",
        "--include-sensitive",
        ".",
    ]);
    assert_eq!(code(&out), 0);
    assert!(
        !stderr(&out).contains('\x1b'),
        "stderr must not contain ANSI"
    );
    assert!(stderr(&out).contains("seek: warning: --include-sensitive:"));
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Skip CSI sequence: ESC '[' params... final byte.
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[test]
fn help_version_and_conflicts() {
    let repo = TempRepo::new();

    for flag in ["--help", "-h"] {
        let out = repo.run(&[flag]);
        assert_eq!(code(&out), 0);
        let text = stdout(&out);
        assert!(text.contains("Usage: seek"), "{text}");
        assert!(text.contains("--mode"), "{text}");
        assert!(text.contains("--json"), "{text}");
        assert!(
            text.contains("seek -- index ."),
            "help documents the escape: {text}"
        );
        assert!(text.contains("index"), "{text}");
        assert!(text.contains("daemon"), "{text}");
    }

    for flag in ["--version", "-V"] {
        let out = repo.run(&[flag]);
        assert_eq!(code(&out), 0);
        assert_eq!(stdout(&out), "seek 0.1.0\n");
    }

    // Help for subcommands works and exits 0.
    for sub in [
        &["index", "--help"][..],
        &["index", "add", "--help"][..],
        &["daemon", "--help"][..],
    ] {
        let out = repo.run(sub);
        assert_eq!(code(&out), 0, "{sub:?}: {}", stderr(&out));
        assert!(stdout(&out).contains("Usage:"), "{sub:?}");
    }

    let conflicts: &[&[&str]] = &[
        &["--file", "--dir", "needle"],
        &["--file", "--context", "1", "needle"],
        &["--dir", "--context", "1", "needle"],
        &["--fuzzy", "--regex", "needle"],
        &["--fuzzy", "--context", "2", "needle"],
        &["--dir", "--ext", "rs", "needle"],
        &["--global", "needle", "."],
        &["--color", "always", "--no-color", "needle"],
        &["--json", "--interactive"],
        &["--mode", "scan", "--interactive"],
    ];
    for args in conflicts {
        let out = repo.run(args);
        assert_eq!(code(&out), 2, "{args:?} should be a usage error");
        assert!(stdout(&out).is_empty(), "{args:?}");
        let err = stderr(&out);
        assert!(
            err.contains("cannot be used with") || err.contains("cannot be used"),
            "{args:?} stderr: {err:?}"
        );
    }

    // Invalid option values are usage errors (exit 2).
    for args in [
        vec!["--max-file-size", "4X", "needle"],
        vec!["--threads", "many", "needle"],
        vec!["--limit", "-3", "needle"],
        vec!["--context", "-1", "needle"],
        vec!["--mode", "fuzzy", "needle"],
        vec!["--color", "sometimes", "needle"],
        vec!["--unknown-flag", "needle"],
    ] {
        let out = repo.run(&args);
        assert_eq!(code(&out), 2, "{args:?} should be rejected");
        assert!(!stderr(&out).is_empty(), "{args:?}");
    }

    // Bare invocation prints help and exits 2; `seek index` without an action too.
    let out = repo.run(&[]);
    assert_eq!(code(&out), 2);
    assert!(
        stdout(&out).contains("Usage: seek") || stderr(&out).contains("Usage: seek"),
        "bare invocation should print help: stdout={:?} stderr={:?}",
        stdout(&out),
        stderr(&out)
    );
    let out = repo.run(&["index"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("Usage:"), "{}", stderr(&out));
}

#[test]
fn double_dash_escapes_subcommand_words_and_hyphens() {
    let repo = TempRepo::new();
    repo.write(
        "notes.txt",
        "the index and the daemon are words\n-search flag like token\n",
    );

    let out = repo.run(&["--", "index", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().next(),
        Some("notes.txt:1:5:the index and the daemon are words")
    );

    let out = repo.run(&["--json", "--", "daemon", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(records[0]["col"], 19);

    let out = repo.run(&["--", "-search", "."]);
    assert_eq!(code(&out), 0);
    assert_eq!(
        stdout(&out).lines().next(),
        Some("notes.txt:2:1:-search flag like token")
    );

    // Without the escape, a leading hyphen is parsed as an (unknown) option.
    let out = repo.run(&["-search", "."]);
    assert_eq!(code(&out), 2);

    // Subcommand words without the escape still select the subcommands
    // (WP2: `index list` is implemented and lists an empty registry).
    let out = repo.run(&["index", "list"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("ID"));
    assert_eq!(stderr(&out), "");
}

#[test]
fn stage_stubs_error_with_exit_code_2() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");

    // WP2 implements index/fuzzy/global/indexed; WP4 implements the TUI
    // (so `--interactive` errors in a non-interactive test runner). The daemon
    // is implemented by WP3 and covered by tests/watcher_daemon.rs; here we
    // only check the non-running daemon status/stop contract.
    let cases: &[(&[&str], &str)] = &[(
        &["--interactive"],
        "--interactive requires an interactive terminal",
    )];
    for (args, expected) in cases {
        let out = repo.run(args);
        assert_eq!(code(&out), 2, "{args:?} should exit 2");
        assert!(stdout(&out).is_empty(), "{args:?} should not write stdout");
        let err = stderr(&out);
        assert!(
            err.contains(expected),
            "{args:?} stderr {err:?} should contain {expected:?}"
        );
    }

    // `daemon status` without a running daemon: exit 1 and a clear message.
    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "daemon: not running\n");
    assert_eq!(stderr(&out), "");
    let out = repo.run(&["daemon", "status", "--json"]);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "daemon: not running\n");
    // `daemon stop` without a running daemon succeeds idempotently.
    let out = repo.run(&["daemon", "stop"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "daemon not running\n");
    assert_eq!(stderr(&out), "");

    // `--mode indexed` on an unenrolled root is a strict-mode error.
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("--mode indexed requires an indexed root"),
        "{}",
        stderr(&out)
    );

    // `--global` with an empty registry finds nothing (exit 1).
    let out = repo.run(&["--global", "needle"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stderr(&out), "");

    // `--mode scan` and `--mode auto` behave as a direct scan when the root
    // is not enrolled.
    let out = repo.run(&["needle", "--mode", "scan", "."]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("a.txt:1:1:needle"));
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "auto", "--json", "."])
            .stdout,
    );
    assert_eq!(summary_of(&records)["mode"], "scan");
    assert_eq!(summary_of(&records)["query"]["mode"], "auto");
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "scan", "--json", "."])
            .stdout,
    );
    assert_eq!(summary_of(&records)["query"]["mode"], "scan");
}

#[test]
fn threads_are_deterministic_and_equivalent() {
    let repo = TempRepo::new();
    for i in 0..20 {
        repo.write(
            &format!("src/file_{i:02}.rs"),
            format!("line one\nvalue {i} needle here\n"),
        );
    }

    let single = repo.run(&["needle", "--threads", "1", "--json", "."]);
    assert_eq!(code(&single), 0);
    let single_records = parse_ndjson(&single.stdout);
    let multi = repo.run(&["needle", "--threads", "4", "--json", "."]);
    assert_eq!(code(&multi), 0);
    let multi_records = parse_ndjson(&multi.stdout);
    let auto = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&auto), 0);
    let auto_records = parse_ndjson(&auto.stdout);

    let set = |records: &[serde_json::Value]| -> Vec<(String, u64, u64)> {
        let mut hits: Vec<(String, u64, u64)> = records_of(records, "match")
            .iter()
            .map(|m| {
                (
                    m["path"].as_str().unwrap().to_string(),
                    m["line"].as_u64().unwrap(),
                    m["col"].as_u64().unwrap(),
                )
            })
            .collect();
        hits.sort();
        hits
    };
    let expected = set(&single_records);
    assert_eq!(expected.len(), 20);
    assert_eq!(set(&multi_records), expected);
    assert_eq!(set(&auto_records), expected);
    assert_eq!(summary_of(&multi_records)["results"], 20);
    assert_eq!(summary_of(&auto_records)["results"], 20);

    // `--threads 1` output order is stable across runs.
    let again = repo.run(&["needle", "--threads", "1", "--json", "."]);
    assert_eq!(
        result_paths(&parse_ndjson(&again.stdout)),
        result_paths(&single_records)
    );
}

#[test]
fn control_characters_are_escaped_in_content_and_paths() {
    let repo = TempRepo::new();
    repo.write("ctrl.txt", b"before \x1b[31mneedle\x1b[0m after\n");
    repo.write("bidi.txt", "a\u{202E}needle\u{2066}b\n");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    let ctrl = matches.iter().find(|m| m["path"] == "ctrl.txt").unwrap();
    assert_eq!(ctrl["text"], "before \\x1B[31mneedle\\x1B[0m after");
    let ranges = ctrl["ranges"].as_array().unwrap();
    let start = ranges[0][0].as_u64().unwrap() as usize;
    let end = ranges[0][1].as_u64().unwrap() as usize;
    let text = ctrl["text"].as_str().unwrap();
    assert_eq!(&text[start..end], "needle");
    let bidi = matches.iter().find(|m| m["path"] == "bidi.txt").unwrap();
    assert_eq!(bidi["text"], "a\\u{202E}needle\\u{2066}b");

    // Text mode: no raw ESC / bidi control characters on stdout.
    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(!text.contains('\x1b'), "raw ESC leaked: {text:?}");
    assert!(!text.contains('\u{202E}'), "raw bidi leaked: {text:?}");
    assert!(text.contains("ctrl.txt:1:13:before \\x1B[31mneedle\\x1B[0m after\n"));
    assert!(text.contains("bidi.txt:1:5:a\\u{202E}needle\\u{2066}b\n"));

    // A trailing/internal bare CR is escaped too.
    repo.write("cr.txt", b"x\ry needle\n");
    let out = repo.run(&["needle", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let cr = records_of(&records, "match")
        .into_iter()
        .find(|m| m["path"] == "cr.txt")
        .unwrap()
        .clone();
    assert_eq!(cr["text"], "x\\x0Dy needle");
    assert_eq!(cr["col"], 5);
}

#[cfg(unix)]
#[test]
fn control_characters_are_escaped_in_file_names() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let repo = TempRepo::new();
    let name = OsString::from_vec(b"evil_\x1b[2J_name.txt".to_vec());
    std::fs::write(repo.root().join(&name), b"needle\n").unwrap();

    let out = repo.run(&["needle", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
        !text.contains('\x1b'),
        "raw ESC leaked from filename: {text:?}"
    );
    assert!(
        text.starts_with("evil_\\x1B[2J_name.txt:1:1:needle\n"),
        "{text:?}"
    );
    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let record = records_of(&records, "match")[0];
    assert_eq!(record["path"], "evil_\\x1B[2J_name.txt");
    assert!(
        record["abs_path"]
            .as_str()
            .unwrap()
            .ends_with("evil_\\x1B[2J_name.txt")
    );
}

#[cfg(unix)]
#[test]
fn broken_pipe_stops_cleanly_with_exit_zero() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let repo = TempRepo::new();
    let mut content = String::new();
    for i in 0..4000 {
        content.push_str(&format!(
            "line {i} needle with some filler text to fill the pipe buffer\n"
        ));
    }
    repo.write("big.txt", content);

    let mut child = Command::new(seek_bin())
        .args(["needle", "--threads", "1", "."])
        .current_dir(repo.root())
        .env("SEEK_DATA_DIR", repo.data_dir())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn seek");

    {
        let stdout = child.stdout.take().expect("piped stdout");
        let mut reader = BufReader::new(stdout);
        let mut first = String::new();
        reader.read_line(&mut first).expect("read first line");
        assert!(
            first.starts_with("big.txt:1:8:line 0 needle"),
            "unexpected first line {first:?}"
        );
    } // stdout pipe is closed here (like `| head -1`)

    let output = child.wait_with_output().expect("wait for seek");
    assert!(
        output.status.success(),
        "broken pipe should exit 0, got {:?} (stderr: {})",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn huge_thread_count_is_clamped_without_panicking() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle here\n");

    let out = repo.run(&["needle", "--threads", "100000", "--stats", "."]);
    assert_eq!(
        code(&out),
        0,
        "stdout: {} stderr: {}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("a.txt:1:1:needle here"));
    assert!(
        stderr(&out).contains("threads: 256"),
        "threads should be clamped to 256: {}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("panicked"));

    // The index build and indexed verification paths clamp too.
    let out = repo.run(&["index", "add", ".", "--threads", "100000"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let out = repo.run(&[
        "needle",
        "--mode",
        "indexed",
        "--threads",
        "100000",
        "--json",
        ".",
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
}

#[test]
fn regex_zero_length_alternatives_do_not_hide_non_empty_matches() {
    let repo = TempRepo::new();
    repo.write(
        "t.txt",
        "TODO here\nhere\nxTODOhere\nxhere\nxxx word\nan error here\nTODO\n",
    );

    let search = |args: &[&str]| -> Vec<(u64, u64, String, Value)> {
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--threads", "1", "--json", "."]);
        let out = repo.run(&full);
        assert_eq!(code(&out), 0, "args {args:?} stderr: {}", stderr(&out));
        parse_ndjson(&out.stdout)
            .into_iter()
            .filter(|record| record["type"] == "match")
            .map(|record| {
                (
                    record["line"].as_u64().unwrap(),
                    record["col"].as_u64().unwrap(),
                    record["text"].as_str().unwrap().to_string(),
                    record["ranges"].clone(),
                )
            })
            .collect()
    };

    // `^|TODO`: the zero-length `^` alternative must not swallow `TODO`.
    for pattern in ["^|TODO", "TODO|^"] {
        let hits = search(&["--regex", pattern]);
        assert_eq!(
            hits,
            vec![
                (1, 1, "TODO here".to_string(), serde_json::json!([[0, 4]])),
                (3, 2, "xTODOhere".to_string(), serde_json::json!([[1, 5]])),
                (7, 1, "TODO".to_string(), serde_json::json!([[0, 4]])),
            ],
            "pattern {pattern}"
        );
    }

    // `^TODO` stays anchored.
    let hits = search(&["--regex", "^TODO"]);
    assert_eq!(
        hits.iter().map(|hit| (hit.0, hit.1)).collect::<Vec<_>>(),
        vec![(1, 1), (7, 1)]
    );

    // `(^|TODO)here`: matches `here` at line start and `TODOhere` anywhere.
    let hits = search(&["--regex", "(^|TODO)here"]);
    assert_eq!(
        hits,
        vec![
            (2, 1, "here".to_string(), serde_json::json!([[0, 4]])),
            (3, 2, "xTODOhere".to_string(), serde_json::json!([[1, 9]])),
        ]
    );

    // `x*|word`: the empty `x*` at every position does not hide `word`.
    let hits = search(&["--regex", "x*|word"]);
    let line5: Vec<_> = hits.iter().filter(|hit| hit.0 == 5).collect();
    assert_eq!(line5.len(), 1, "hits: {hits:?}");
    assert_eq!(line5[0].1, 1);
    assert_eq!(line5[0].3, serde_json::json!([[0, 3], [4, 8]]));

    // `\b|error`: word-boundary-only alternatives are dropped.
    let hits = search(&["--regex", r"\b|error"]);
    assert_eq!(
        hits.iter().map(|hit| (hit.0, hit.1)).collect::<Vec<_>>(),
        vec![(6, 4)]
    );

    // Case-insensitive variant.
    let hits = search(&["--regex", "--ignore-case", "^|todo"]);
    assert_eq!(
        hits.iter().map(|hit| (hit.0, hit.1)).collect::<Vec<_>>(),
        vec![(1, 1), (3, 2), (7, 1)]
    );

    // Normal patterns are unaffected and invalid regexes still exit 2.
    let hits = search(&["--regex", "TODO|error"]);
    assert_eq!(
        hits.iter().map(|hit| (hit.0, hit.1)).collect::<Vec<_>>(),
        vec![(1, 1), (3, 2), (6, 4), (7, 1)]
    );
    let out = repo.run(&["--regex", "(", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).to_lowercase().contains("regex"),
        "{}",
        stderr(&out)
    );
}

/// NB11 regression: `limit_reached` is only reported when a result is actually
/// suppressed by `--limit`; exactly N results with `--limit N` is not truncated.
#[test]
fn limit_reached_only_when_a_result_is_suppressed() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle 1\nneedle 2\nneedle 3\n");

    for (limit, expected_results, expected_reached) in [
        ("1", 1u64, true),
        ("2", 2, true),
        ("3", 3, false),
        ("4", 3, false),
        ("0", 3, false),
    ] {
        let out = repo.run(&["needle", "--limit", limit, "--threads", "1", "--json", "."]);
        assert_eq!(code(&out), 0, "limit {limit}: {}", stderr(&out));
        let records = parse_ndjson(&out.stdout);
        assert_eq!(
            records_of(&records, "match").len() as u64,
            expected_results,
            "limit {limit}"
        );
        let summary = summary_of(&records);
        assert_eq!(summary["results"], expected_results, "limit {limit}");
        assert_eq!(
            summary["limit_reached"],
            Value::Bool(expected_reached),
            "limit {limit}: {summary}"
        );
    }

    // Stats block mirrors the JSON flag.
    let out = repo.run(&["needle", "--limit", "3", "--threads", "1", "--stats", "."]);
    assert!(
        stderr(&out).contains("limit reached: no"),
        "{}",
        stderr(&out)
    );
    let out = repo.run(&["needle", "--limit", "2", "--threads", "1", "--stats", "."]);
    assert!(
        stderr(&out).contains("limit reached: yes"),
        "{}",
        stderr(&out)
    );

    // Exactly N results spread across files with `--limit N`.
    let repo = TempRepo::new();
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    let out = repo.run(&["needle", "--limit", "2", "--threads", "1", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 2);
    assert_eq!(summary_of(&records)["limit_reached"], false);
    let out = repo.run(&["needle", "--limit", "1", "--threads", "1", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["limit_reached"], true);
}
