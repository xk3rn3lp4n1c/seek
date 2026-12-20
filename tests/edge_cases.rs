//! Binary detection, size limits, unreadable files, special files and other
//! filesystem edge cases (architecture §4, §13).

mod common;

use common::*;

#[test]
fn binary_files_are_skipped_for_content_but_found_by_name() {
    let repo = TempRepo::new();
    repo.write("data.bin", b"needle\0more bytes\n");
    repo.write("text.txt", "needle text\n");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["text.txt"]);
    assert_eq!(summary_of(&records)["results"], 1);

    // Binary skips are counted in stats.
    let out = repo.run(&["needle", "--stats", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["skipped"]["binary"], 1);
    assert_eq!(stats["files_visited"], 2);
    assert_eq!(stats["files_searched"], 1);

    // Name search does not open file contents, so the binary file is a normal hit.
    let records = parse_ndjson(&repo.run(&["--file", "data", "--json", "."]).stdout);
    let files = records_of(&records, "file");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "data.bin");
    assert_eq!(files[0]["ext"], "bin");
}

#[test]
fn nul_after_the_probe_window_is_still_searched() {
    let repo = TempRepo::new();

    // NUL at byte index 8192 (the 8193rd byte) is outside the 8192-byte probe.
    let mut after = vec![b'a'; 8192];
    after.push(0);
    after.extend_from_slice(b"needle\n");
    repo.write("after_probe.txt", &after);

    // NUL at byte index 8191 is inside the probe -> binary skip.
    let mut inside = vec![b'a'; 8191];
    inside.push(0);
    inside.extend_from_slice(b"needle\n");
    repo.write("in_probe.txt", &inside);

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    let record = matches[0];
    assert_eq!(record["path"], "after_probe.txt");
    assert_eq!(record["line"], 1);
    assert_eq!(record["col"], 8194, "1-based byte column in the full line");
    let text = record["text"].as_str().unwrap();
    assert!(text.starts_with('…'), "{text:?}");
    assert!(text.ends_with("needle"), "{text:?}");
    assert!(text.contains("\\x00"), "the NUL is escaped: {text:?}");
    let ranges = record["ranges"].as_array().unwrap();
    let start = ranges[0][0].as_u64().unwrap() as usize;
    let end = ranges[0][1].as_u64().unwrap() as usize;
    assert_eq!(&text[start..end], "needle");
    assert_eq!(text.len(), 3 + 119 + 4 + 6);

    let out = repo.run(&["needle", "--stats", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["skipped"]["binary"], 1);
    assert_eq!(stats["files_searched"], 1);
}

#[test]
fn max_file_size_boundaries_and_unlimited() {
    let repo = TempRepo::new();
    let mut content = vec![b'x'; 2900];
    content.extend_from_slice(b"needle\n");
    assert_eq!(content.len(), 2907);
    repo.write("big.txt", &content);

    // 1K < 2907 -> skipped, exit 1, nothing on stdout.
    let out = repo.run(&["needle", "--max-file-size", "1K", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");

    let out = repo.run(&["needle", "--max-file-size", "1K", "--stats", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["skipped"]["too_large"], 1);
    assert_eq!(stats["files_visited"], 0);
    assert_eq!(summary_of(&records)["results"], 0);

    // Exactly the limit is allowed (skip only when len > max).
    let out = repo.run(&["needle", "--max-file-size", "2907", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(records_of(&parse_ndjson(&out.stdout), "match").len(), 1);

    let out = repo.run(&["needle", "--max-file-size", "2906", "."]);
    assert_eq!(code(&out), 1);

    // 4K and 0 (unlimited) include the file; lowercase suffixes parse too.
    for size in ["4K", "4k", "1M", "0"] {
        let out = repo.run(&["needle", "--max-file-size", size, "--json", "."]);
        assert_eq!(code(&out), 0, "--max-file-size {size}: {}", stderr(&out));
        assert_eq!(records_of(&parse_ndjson(&out.stdout), "match").len(), 1);
    }

    // Invalid sizes are usage errors.
    for bad in ["4X", "1.5M", "K", "-1"] {
        let out = repo.run(&["needle", "--max-file-size", bad, "."]);
        assert_eq!(code(&out), 2, "--max-file-size {bad} should be rejected");
        assert!(!stderr(&out).is_empty());
    }
}

#[test]
fn zero_byte_file_and_empty_lines() {
    let repo = TempRepo::new();
    repo.write("empty.txt", "");
    repo.write("blank.txt", "\nneedle\n\n");
    repo.write("spaces.txt", "   \n\t\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["path"], "blank.txt");
    assert_eq!(matches[0]["line"], 2);
    assert_eq!(matches[0]["col"], 1);
    assert_eq!(matches[0]["text"], "needle");

    // Empty files are still visited and searched (zero bytes).
    let records = parse_ndjson(&repo.run(&["needle", "--stats", "--json", "."]).stdout);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["files_visited"], 3);
    assert_eq!(stats["files_searched"], 3);
    // empty.txt = 0 bytes, blank.txt = 9 bytes, spaces.txt = 6 bytes
    assert_eq!(stats["bytes_searched"].as_u64().unwrap(), 9 + 6);
}

#[cfg(unix)]
#[test]
fn unreadable_file_warns_and_results_still_succeed() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return; // root can read 0000 files; nothing to test
    }
    let repo = TempRepo::new();
    let readable = repo.write("readable.txt", "needle readable\n");
    let unreadable = repo.write("unreadable.txt", "needle secret\n");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

    let out = repo.run(&["needle", "--threads", "1", "."]);
    // Restore permissions before asserting so cleanup is not affected by a failure.
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("readable.txt:1:1:needle readable\n"),
        "{text:?}"
    );
    assert!(!text.contains("unreadable.txt"), "{text:?}");
    assert_summary(&text, 1, "match", "scan");
    let err = stderr(&out);
    assert!(
        err.contains("seek: warning: cannot read unreadable.txt:"),
        "{err:?}"
    );
    assert!(
        err.to_lowercase().contains("permission denied"),
        "expected an OS permission error in {err:?}"
    );

    // Stats count the file as unreadable and the warning is included; JSON stays clean.
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = repo.run(&["needle", "--threads", "1", "--stats", "--json", "."]);
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["skipped"]["unreadable"], 1);
    assert_eq!(stats["warnings"], 1);
    assert_eq!(result_paths(&records), vec!["readable.txt"]);

    // Only an unreadable file: warning + exit 1.
    let repo = TempRepo::new();
    let only = repo.write("only.txt", "needle\n");
    std::fs::set_permissions(&only, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = repo.run(&["needle", "--threads", "1", "."]);
    std::fs::set_permissions(&only, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains("seek: warning: cannot read only.txt:"));
    let _ = readable;
}

#[cfg(unix)]
#[test]
fn unreadable_directory_warns_and_scan_continues() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let repo = TempRepo::new();
    repo.write("readable.txt", "needle here\n");
    repo.write("locked/secret.txt", "needle hidden\n");
    let locked = repo.path("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let out = repo.run(&["needle", "--threads", "1", "--json", "."]);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["readable.txt"]);
    let err = stderr(&out);
    assert!(err.contains("seek: warning:"), "{err:?}");
    assert!(
        err.to_lowercase().contains("permission denied"),
        "expected permission error in {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn warning_output_is_capped_at_ten_lines() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let repo = TempRepo::new();
    repo.write("found.txt", "needle\n");
    let mut locked = Vec::new();
    for i in 0..12 {
        let path = repo.write(&format!("locked_{i:02}.txt"), "needle\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        locked.push(path);
    }

    let out = repo.run(&["needle", "--threads", "1", "."]);
    for path in &locked {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("found.txt:1:1:needle\n"));
    let err = stderr(&out);
    let warning_lines: Vec<&str> = err
        .lines()
        .filter(|line| line.starts_with("seek: warning: cannot read"))
        .collect();
    assert_eq!(warning_lines.len(), 10, "stderr: {err}");
    let overflow: Vec<&str> = err
        .lines()
        .filter(|line| line.starts_with("seek: warning: … and "))
        .collect();
    assert_eq!(
        overflow,
        vec!["seek: warning: … and 2 more"],
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn fifo_is_ignored_without_blocking() {
    let repo = TempRepo::new();
    repo.write("normal.txt", "needle normal\n");
    let status = std::process::Command::new("mkfifo")
        .arg(repo.path("pipe.txt"))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    // If the FIFO were opened for reading the test would hang; it must be pruned.
    let out = repo.run(&["needle", "--threads", "1", "--json", "--stats", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["normal.txt"]);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["files_visited"], 1);

    // Name searches skip non-regular files as well.
    let out = repo.run(&["--file", "pipe", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");
}

#[test]
fn ext_filter_applies_to_single_file_roots() {
    let repo = TempRepo::new();
    repo.write("notes.txt", "needle\n");

    let out = repo.run(&["needle", "--ext", "rs", "notes.txt"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");

    let out = repo.run(&["needle", "--ext", "TXT", "notes.txt"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).starts_with("notes.txt:1:1:needle\n"));
}
