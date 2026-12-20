//! Storage durability, corruption detection, recovery, GC and locking tests
//! (architecture §5.4, §6, §13).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::*;
use seek::storage::RootId;

fn root_id(repo: &TempRepo) -> String {
    RootId::from_path(repo.root()).to_hex()
}

fn gen_dir(repo: &TempRepo, id: &str, generation: u64) -> PathBuf {
    repo.data_dir()
        .join("roots")
        .join(id)
        .join(format!("gen-{generation:010}"))
}

fn current_gen(repo: &TempRepo, id: &str) -> u64 {
    fs::read_to_string(repo.data_dir().join("roots").join(id).join("current"))
        .expect("current pointer")
        .trim()
        .parse()
        .expect("numeric current")
}

fn patch_byte(path: &Path, offset: usize, byte: u8) {
    let mut bytes = fs::read(path).unwrap();
    assert!(offset < bytes.len(), "offset {offset} past {}", bytes.len());
    bytes[offset] = byte;
    fs::write(path, bytes).unwrap();
}

fn add_repo(repo: &TempRepo) -> String {
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    root_id(repo)
}

/// Assert strict indexed reports a corrupt/unusable index and auto falls back
/// to a live scan (with a warning for corrupt/incompatible states).
fn assert_indexed_errors_and_auto_falls_back(
    repo: &TempRepo,
    expect_stderr: &[&str],
    auto_warns: bool,
) {
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2, "indexed stdout: {}", stdout(&out));
    assert!(stdout(&out).is_empty());
    let err = stderr(&out);
    for needle in expect_stderr {
        assert!(
            err.contains(needle),
            "indexed stderr {err:?} missing {needle:?}"
        );
    }
    assert!(
        err.contains("seek index rebuild"),
        "indexed stderr should hint a rebuild: {err:?}"
    );

    let out = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&out), 0, "auto stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1, "auto should scan");
    let summary = summary_of(&records);
    assert_eq!(summary["mode"], "scan");
    assert_eq!(summary["freshness"], "live");
    assert_eq!(summary["roots"][0]["strategy"], "scan");
    assert!(summary["snapshot"].is_null());
    let err = stderr(&out);
    if auto_warns {
        assert!(
            err.contains("falling back to direct scan"),
            "auto stderr missing fallback warning: {err:?}"
        );
    }
}

fn fresh_indexed_repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle here\n");
    add_repo(&repo);
    repo
}

#[test]
fn corrupt_and_incompatible_generations_are_detected() {
    // Schema version mismatch → Incompatible.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let meta_path = gen_dir(&repo, &id, 1).join("meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["schema_version"] = serde_json::json!(2);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("incompatible schema version 2 (expected 1)"),
        "{}",
        stderr(&out)
    );
    let out = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&out), 0);
    assert!(stderr(&out).contains("incompatible"), "{}", stderr(&out));
    assert!(stderr(&out).contains("falling back to direct scan"));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["mode"], "scan");
    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("state:      incompatible"));

    // files.bin magic flipped.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let files = gen_dir(&repo, &id, 1).join("files.bin");
    patch_byte(&files, 0, b'X');
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "bad files.bin magic"], true);

    // files.bin truncated by one byte.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let files = gen_dir(&repo, &id, 1).join("files.bin");
    let bytes = fs::read(&files).unwrap();
    fs::write(&files, &bytes[..bytes.len() - 1]).unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt"], true);

    // files.bin header reserved field nonzero.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let files = gen_dir(&repo, &id, 1).join("files.bin");
    patch_byte(&files, 56, 1);
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "reserved"], true);

    // trigrams.bin bad magic.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let trigrams = gen_dir(&repo, &id, 1).join("trigrams.bin");
    patch_byte(&trigrams, 0, b'X');
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "bad magic"], true);

    // trigrams.bin truncated.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let trigrams = gen_dir(&repo, &id, 1).join("trigrams.bin");
    let bytes = fs::read(&trigrams).unwrap();
    fs::write(&trigrams, &bytes[..bytes.len() - 4]).unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt"], true);

    // trigrams.bin reserved header field.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let trigrams = gen_dir(&repo, &id, 1).join("trigrams.bin");
    patch_byte(&trigrams, 12, 1);
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "reserved"], true);

    // Invalid current pointer.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    fs::write(
        repo.data_dir().join("roots").join(&id).join("current"),
        b"not-a-generation\n",
    )
    .unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "current pointer"], true);

    // Missing generation directory.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    fs::remove_dir_all(gen_dir(&repo, &id, 1)).unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "missing"], true);

    // Truncated meta.json.
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let meta = gen_dir(&repo, &id, 1).join("meta.json");
    fs::write(&meta, b"{ truncated").unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "meta.json"], true);

    // Missing current pointer → Missing: strict errors with rebuild hint, auto
    // falls back silently (no warning for an unbuilt root).
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    fs::remove_file(repo.data_dir().join("roots").join(&id).join("current")).unwrap();
    assert_indexed_errors_and_auto_falls_back(&repo, &["missing a published generation"], false);
}

#[test]
fn corrupt_postings_detected_lazily_on_query() {
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let trigrams = gen_dir(&repo, &id, 1).join("trigrams.bin");
    let mut bytes = fs::read(&trigrams).unwrap();
    let postings_off = u64::from_le_bytes(bytes[56..64].try_into().unwrap()) as usize;
    // Overwrite every posting byte with a continuation byte so varint decoding
    // fails when the query touches a posting list. Headers remain valid, so the
    // generation still opens.
    for byte in &mut bytes[postings_off..] {
        *byte = 0x80;
    }
    fs::write(&trigrams, &bytes).unwrap();

    // The generation opens (status says ok), but queries detect corruption.
    let out = repo.run(&["index", "list", "--json"]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records[0]["roots"][0]["status"], "ok");

    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    let err = stderr(&out);
    assert!(err.contains("corrupt"), "stderr: {err}");
    assert!(err.contains("seek index rebuild"), "stderr: {err}");

    let out = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("falling back to direct scan"));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["mode"], "scan");
}

#[test]
fn out_of_range_posting_doc_ids_are_rejected_without_panicking() {
    // A corrupt posting list whose doc id is beyond `files.bin`'s doc count
    // must surface as a corrupt index (exit 2 strict, scan fallback in auto),
    // never as a panic (exit 101).
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let trigrams = gen_dir(&repo, &id, 1).join("trigrams.bin");
    let mut bytes = fs::read(&trigrams).unwrap();
    let postings_off = u64::from_le_bytes(bytes[56..64].try_into().unwrap()) as usize;
    let posting_count = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
    assert!(posting_count >= 1, "fixture should have trigram postings");
    // Each posting list holds the single doc id 0, delta-encoded as one byte
    // `0x00`. Replace every posting byte with `0x05` so decoders see doc id 5
    // while `files.bin` only has one document.
    for byte in &mut bytes[postings_off..] {
        *byte = 0x05;
    }
    fs::write(&trigrams, &bytes).unwrap();

    // Strict indexed content query: corrupt index, exit 2, rebuild hint.
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(
        code(&out),
        2,
        "stdout: {} stderr: {}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).is_empty());
    let err = stderr(&out);
    assert!(err.contains("corrupt"), "stderr: {err}");
    assert!(err.contains("seek index rebuild"), "stderr: {err}");
    assert!(err.contains("out of range"), "stderr: {err}");
    assert!(!err.contains("panicked"), "stderr: {err}");

    // Auto falls back to a live scan with a warning; result matches scan.
    let out = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("falling back to direct scan"),
        "stderr: {}",
        stderr(&out)
    );
    let auto_records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&auto_records, "match").len(), 1);
    assert_eq!(summary_of(&auto_records)["mode"], "scan");

    let scan_records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "scan", "--json", "."])
            .stdout,
    );
    assert_eq!(
        result_paths(&auto_records),
        result_paths(&scan_records),
        "auto fallback should equal scan"
    );

    // Indexed name queries never touch postings, but must not panic either.
    let out = repo.run(&["--file", "a.txt", "--mode", "indexed", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
}

#[test]
fn traversal_paths_in_files_bin_are_rejected() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", "needle\n");
    let id = add_repo(&repo);
    let files_path = gen_dir(&repo, &id, 1).join("files.bin");
    let mut bytes = fs::read(&files_path).unwrap();
    // Both strings are 11 bytes, keeping offsets valid; only the path content
    // becomes a traversal.
    let needle = b"src/main.rs";
    let evil = b"../evil.txt";
    let pos = bytes[64..]
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("stored path in blob")
        + 64;
    bytes[pos..pos + needle.len()].copy_from_slice(evil);
    fs::write(&files_path, &bytes).unwrap();

    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("corrupt"), "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("seek index rebuild"));

    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("state:      corrupt"));

    let out = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&out), 0);
    assert!(stderr(&out).contains("falling back to direct scan"));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["mode"], "scan");
}

#[test]
fn stale_tmp_dirs_are_cleaned_and_gc_keeps_two_generations() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    let id = add_repo(&repo);
    assert_eq!(current_gen(&repo, &id), 1);

    // Simulate a crashed build: a leftover `.tmp` directory and file.
    let leftover_dir = repo
        .data_dir()
        .join("roots")
        .join(&id)
        .join("gen-0000000099.tmp");
    fs::create_dir_all(leftover_dir.join("nested")).unwrap();
    fs::write(leftover_dir.join("nested/partial"), b"junk").unwrap();
    let leftover_file = repo
        .data_dir()
        .join("roots")
        .join(&id)
        .join("gen-0000000098.tmp");
    fs::write(&leftover_file, b"junk").unwrap();

    // The stale tmp does not confuse readers or the planner.
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 0);

    // Next build cleans stale tmp entries and publishes generation 2.
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 2);
    assert!(!leftover_dir.exists());
    assert!(!leftover_file.exists());
    assert!(gen_dir(&repo, &id, 1).is_dir());
    assert!(gen_dir(&repo, &id, 2).is_dir());

    // Third generation: GC removes generation 1, keeps current + previous.
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 3);
    assert!(!gen_dir(&repo, &id, 1).exists());
    assert!(gen_dir(&repo, &id, 2).is_dir());
    assert!(gen_dir(&repo, &id, 3).is_dir());
    let tmp_leftovers: Vec<_> = fs::read_dir(repo.data_dir().join("roots").join(&id))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(tmp_leftovers.is_empty(), "{tmp_leftovers:?}");

    // The published index is fully readable after GC.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "indexed", "--json", "."])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 1);
}

#[test]
fn concurrent_rebuilds_serialize_on_the_root_lock() {
    let repo = TempRepo::new();
    for i in 0..30 {
        repo.write(
            &format!("src/file_{i:02}.rs"),
            format!("fn f{i}() {{ needle value {i} }}\n"),
        );
    }
    let id = add_repo(&repo);

    let spawn_rebuild = || {
        let mut command = Command::new(seek_bin());
        command
            .arg("index")
            .arg("rebuild")
            .current_dir(repo.root())
            .env("SEEK_DATA_DIR", repo.data_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().expect("spawn concurrent rebuild")
    };
    let child_a = spawn_rebuild();
    let child_b = spawn_rebuild();
    let out_a = child_a.wait_with_output().unwrap();
    let out_b = child_b.wait_with_output().unwrap();

    let code_a = out_a.status.code().unwrap();
    let code_b = out_b.status.code().unwrap();
    let stderr_a = String::from_utf8_lossy(&out_a.stderr);
    let stderr_b = String::from_utf8_lossy(&out_b.stderr);

    let mut successes = 0;
    for (code, err) in [(code_a, stderr_a.as_ref()), (code_b, stderr_b.as_ref())] {
        if code == 0 {
            successes += 1;
        } else {
            // A lock timeout is acceptable only as the documented IndexBusy error.
            assert_eq!(code, 2, "unexpected exit {code}: {err}");
            assert!(
                err.contains("index busy") || err.contains("another seek process"),
                "unexpected failure: {err}"
            );
        }
    }
    assert!(successes >= 1, "at least one rebuild must succeed");

    // The final generation number reflects every successful rebuild and is readable.
    let final_gen = current_gen(&repo, &id);
    assert!(
        final_gen > successes as u64,
        "final generation {final_gen} < 1 + {successes}"
    );
    assert!(gen_dir(&repo, &id, final_gen).is_dir());
    let out = repo.run(&["index", "status", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records[0]["roots"][0]["state"], "ok");
    assert_eq!(records[0]["roots"][0]["generation"], final_gen);

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "indexed", "--json", "."])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 30);
}

/// Build a 64-byte `files.bin` header with the given fields (no body).
fn crafted_files_header(
    doc_count: u32,
    dir_count: u32,
    path_blob_off: u64,
    path_index_off: u64,
    meta_off: u64,
    total_len: u64,
) -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..8].copy_from_slice(b"SEEKFIL1");
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    bytes[12..16].copy_from_slice(&doc_count.to_le_bytes());
    bytes[16..20].copy_from_slice(&dir_count.to_le_bytes());
    bytes[24..32].copy_from_slice(&path_blob_off.to_le_bytes());
    bytes[32..40].copy_from_slice(&path_index_off.to_le_bytes());
    bytes[40..48].copy_from_slice(&meta_off.to_le_bytes());
    bytes[48..56].copy_from_slice(&total_len.to_le_bytes());
    bytes
}

/// B4 regression: malformed `files.bin` headers (overflowing offsets, huge
/// counts, unordered regions) are reported as corrupt without panicking/OOM,
/// and `auto` / `index status` degrade cleanly.
#[test]
fn malformed_files_header_is_corrupt_not_a_crash() {
    let cases = [
        // Original repro: doc_count=0, dir_count=16, path_index_off = 2^64-4.
        crafted_files_header(0, 16, 64, u64::MAX - 4, 64, 64),
        crafted_files_header(0, 16, 64, u64::MAX, u64::MAX, 64),
        // Huge doc/dir counts with a tiny file.
        crafted_files_header(u32::MAX, u32::MAX, 64, 64, 64, 64),
        crafted_files_header(64, 64, 64, 64, 64, 64),
        // Offsets out of order.
        crafted_files_header(0, 0, 64, 0, 0, 64),
        crafted_files_header(1, 0, 64, 76, 68, 92),
    ];
    for bytes in cases {
        let repo = fresh_indexed_repo();
        let id = root_id(&repo);
        let generation_dir = gen_dir(&repo, &id, 1);
        let files_path = generation_dir.join("files.bin");
        fs::write(&files_path, &bytes).unwrap();
        let meta_path = generation_dir.join("meta.json");
        let mut meta: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        meta["files_bytes"] = serde_json::json!(bytes.len() as u64);
        meta["doc_count"] = serde_json::json!(0);
        meta["dir_count"] = serde_json::json!(0);
        fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();

        assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt"], true);
        let out = repo.run(&["index", "status"]);
        assert_eq!(code(&out), 1, "status stdout: {}", stdout(&out));
        assert!(
            stdout(&out).contains("state:      corrupt"),
            "{}",
            stdout(&out)
        );
    }
}

/// B6 regression: `index rebuild` recovers from an unparseable `current`
/// pointer and writes `max_existing + 1`; readers still report corruption
/// until then.
#[test]
fn index_rebuild_recovers_corrupt_current_pointer() {
    let repo = fresh_indexed_repo();
    let id = root_id(&repo);
    let root_dir = repo.data_dir().join("roots").join(&id);
    fs::write(root_dir.join("current"), b"not-a-generation\n").unwrap();

    // Strict search errors; auto falls back to a live scan.
    assert_indexed_errors_and_auto_falls_back(&repo, &["corrupt", "current pointer"], true);

    // Rebuild succeeds over the corrupt pointer → generation 2.
    let out = repo.run(&["index", "rebuild", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 2);
    let out = repo.run(&["needle", "--mode", "indexed", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(records_of(&parse_ndjson(&out.stdout), "match").len(), 1);

    // A second corrupt pointer (empty file) recovers to max existing + 1 = 3.
    fs::write(root_dir.join("current"), b"").unwrap();
    let out = repo.run(&["index", "rebuild", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 3);

    // Missing pointer recovers to max existing + 1 = 4.
    fs::remove_file(root_dir.join("current")).unwrap();
    let out = repo.run(&["index", "rebuild", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 4);
}
