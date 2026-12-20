//! `seek index add|list|status|rebuild|remove|clear` integration tests
//! (architecture §2.6, §5, §13).

mod common;

use std::fs;
use std::path::Path;

use common::*;
use seek::storage::RootId;
use serde_json::Value;

fn add_repo(repo: &TempRepo) -> String {
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "index add failed: stderr={}", stderr(&out));
    let line = stdout(&out);
    assert!(
        line.starts_with("Indexed "),
        "unexpected add output: {line:?}"
    );
    RootId::from_path(repo.root()).to_hex()
}

fn root_name(repo: &TempRepo) -> String {
    repo.root()
        .file_name()
        .expect("repo root has a name")
        .to_string_lossy()
        .into_owned()
}

fn gen_dir(repo: &TempRepo, id: &str, generation: u64) -> std::path::PathBuf {
    repo.data_dir()
        .join("roots")
        .join(id)
        .join(format!("gen-{generation:010}"))
}

fn current_gen(repo: &TempRepo, id: &str) -> u64 {
    let text = fs::read_to_string(repo.data_dir().join("roots").join(id).join("current"))
        .expect("read current pointer");
    text.trim().parse().expect("current is a number")
}

#[test]
fn index_add_builds_registry_generation_and_layout() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", "fn main() { let needle = 1; }\n");
    repo.write("a.txt", "needle here\n");
    repo.write("empty.txt", "");
    repo.write("tiny.txt", "ab");

    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "");
    let id = RootId::from_path(repo.root()).to_hex();
    let line = stdout(&out);
    let expected_prefix = format!("Indexed {} (id {id}) — ", repo.root().display());
    assert!(
        line.starts_with(&expected_prefix),
        "add line {line:?} should start with {expected_prefix:?}"
    );
    assert!(line.contains("4 files"), "{line:?}");
    assert!(line.contains("trigrams"), "{line:?}");
    assert!(line.trim_end().ends_with(" s"), "{line:?}");

    // Data layout (§5.1).
    let roots_json = repo.data_dir().join("roots.json");
    assert!(roots_json.is_file());
    let doc: Value = serde_json::from_slice(&fs::read(&roots_json).unwrap()).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["roots"][0]["id"], id.as_str());
    assert_eq!(doc["roots"][0]["name"], root_name(&repo).as_str());
    assert_eq!(
        doc["roots"][0]["path"],
        repo.root().to_string_lossy().as_ref()
    );
    assert!(doc["roots"][0]["added_at_unix_ms"].as_u64().unwrap() > 0);

    let root_dir = repo.data_dir().join("roots").join(&id);
    assert_eq!(
        fs::read_to_string(root_dir.join("current")).unwrap().trim(),
        "1"
    );
    let first = gen_dir(&repo, &id, 1);
    for name in ["meta.json", "files.bin", "trigrams.bin"] {
        assert!(first.join(name).is_file(), "{name} missing");
    }
    let meta: Value = serde_json::from_slice(&fs::read(first.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["schema_version"], 1);
    assert_eq!(meta["root_id"], id.as_str());
    assert_eq!(meta["generation"], 1);
    assert_eq!(meta["doc_count"], 4);
    assert_eq!(meta["dir_count"], 1);
    assert_eq!(meta["built_by"], "cli");
    assert!(meta["built_at_unix_ms"].as_u64().unwrap() > 0);
    assert!(meta["trigram_count"].as_u64().unwrap() > 0);
    assert_eq!(meta["policy"]["hidden"], false);
    assert_eq!(meta["policy"]["max_file_size"], 4 * 1024 * 1024);

    // Private permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| {
            fs::metadata(path)
                .unwrap_or_else(|err| panic!("metadata {}: {err}", path.display()))
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(repo.data_dir()), 0o700);
        assert_eq!(mode(&roots_json), 0o600);
        assert_eq!(mode(&root_dir), 0o700);
        assert_eq!(mode(&first), 0o700);
        for name in ["meta.json", "files.bin", "trigrams.bin"] {
            assert_eq!(mode(&first.join(name)), 0o600, "{name} mode");
        }
        assert_eq!(mode(&root_dir.join("current")), 0o600);
    }
    // No in-progress tmp dirs remain.
    let leftovers: Vec<_> = fs::read_dir(&root_dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "tmp leftovers: {leftovers:?}");
}

#[test]
fn index_list_and_status_text_and_json() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", "needle\n");
    repo.write("src/lib.rs", "nothing\n");
    let id = add_repo(&repo);

    // index list text.
    let out = repo.run(&["index", "list"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    let header = text.lines().next().unwrap();
    for column in [
        "ID",
        "NAME",
        "PATH",
        "FILES",
        "SIZE",
        "GENERATION",
        "UPDATED",
        "STATUS",
    ] {
        assert!(
            header.contains(column),
            "header {header:?} missing {column}"
        );
    }
    let row = text.lines().nth(1).unwrap();
    assert!(row.contains(&id), "{row:?}");
    assert!(row.contains(&root_name(&repo)), "{row:?}");
    assert!(row.contains("ok"), "{row:?}");
    assert!(row.contains('2'), "{row:?}");
    assert_eq!(stderr(&out), "");

    // index list JSON.
    let records = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    assert_eq!(records.len(), 1);
    let roots = records[0]["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    let root = &roots[0];
    assert_eq!(root["id"], id.as_str());
    assert_eq!(root["name"], root_name(&repo).as_str());
    assert_eq!(root["path"], repo.root().to_string_lossy().as_ref());
    assert_eq!(root["doc_count"], 2);
    assert_eq!(root["generation"], 1);
    assert_eq!(root["status"], "ok");
    assert!(root["index_bytes"].as_u64().unwrap() > 0);
    assert!(root["built_at_unix_ms"].as_u64().unwrap() > 0);

    // index status text.
    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains(&format!(
        "root:       {} (id {id}, name {})",
        repo.root().display(),
        root_name(&repo)
    )));
    assert!(text.contains("state:      ok"));
    assert!(text.contains("generation: 1 (built "));
    assert!(text.contains(", by cli, "));
    assert!(text.contains("documents:  2 files, 1 dirs, "));
    assert!(text.contains("trigrams:   "));
    assert!(text.contains("posting entries"));
    assert!(text.contains("index:      "));
    assert!(text.contains("files.bin "));
    assert!(text.contains("trigrams.bin "));
    assert!(text.contains(
        "policy:     hidden=false no_ignore=false include_sensitive=false follow_links=false max_file_size=4M"
    ));
    assert!(text.contains("drift:      changed="));
    assert!(text.contains("metadata check "));
    assert!(text.contains("seek index rebuild"));
    assert!(text.contains("daemon:     not running"));
    assert!(text.contains(&format!("data dir:   {}", repo.data_dir().display())));

    // index status JSON.
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    let doc = &records[0];
    assert_eq!(doc["data_dir"], repo.data_dir().to_string_lossy().as_ref());
    let root = &doc["roots"][0];
    assert_eq!(root["root_id"], id.as_str());
    assert_eq!(root["name"], root_name(&repo).as_str());
    assert_eq!(root["path"], repo.root().to_string_lossy().as_ref());
    assert_eq!(root["state"], "ok");
    assert_eq!(root["generation"], 1);
    assert_eq!(root["meta"]["doc_count"], 2);
    assert_eq!(root["meta"]["root_id"], id.as_str());
    assert!(root["index_bytes"].as_u64().unwrap() > 0);
    assert!(root["drift"]["changed"].is_number());
    assert!(root["drift"]["added"].is_number());
    assert!(root["drift"]["removed"].is_number());
    assert!(root["drift"]["unchanged"].is_number());
    assert!(root["daemon"].is_null());

    // Selectors: id, name, inside path all resolve to the same root.
    let name = root_name(&repo);
    for selector in [id.as_str(), name.as_str(), "src"] {
        let out = repo.run(&["index", "status", selector]);
        assert_eq!(code(&out), 0, "selector {selector}: {}", stderr(&out));
        assert!(stdout(&out).contains("state:      ok"));
    }
    // Unknown selector is fatal.
    let out = repo.run(&["index", "status", "missing-root"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("not enrolled"), "{}", stderr(&out));
}

#[test]
fn index_add_refuses_duplicates_nested_files_and_missing_paths() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    repo.mkdir("sub");
    let id = add_repo(&repo);

    // Exact duplicate.
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 2);
    assert!(stdout(&out).is_empty());
    assert!(
        stderr(&out).contains("conflicts with enrolled root"),
        "{}",
        stderr(&out)
    );
    let _ = &id;

    // Nested inside an enrolled root.
    let out = repo.run(&["index", "add", "sub"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("conflicts with enrolled root"));

    // Containing an enrolled root (parent directory).
    let out = repo.run(&["index", "add", ".."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("conflicts with enrolled root"));

    // A file is not a directory.
    let out = repo.run(&["index", "add", "a.txt"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("not a directory"));

    // Missing path.
    let out = repo.run(&["index", "add", "does-not-exist"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("path not found"));

    // Multiple roots in one invocation: processed in order; a later failure
    // still adds the earlier ones and exits 2.
    let repo2 = TempRepo::new();
    repo2.mkdir("one");
    repo2.mkdir("two");
    repo2.write("one/x.txt", "x");
    repo2.write("two/y.txt", "y");
    let out = repo2.run(&["index", "add", "one", "two", "missing"]);
    assert_eq!(code(&out), 2);
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "two add lines expected: {text:?}");
    assert!(lines[0].contains("/one "));
    assert!(lines[1].contains("/two "));
    assert!(stderr(&out).contains("path not found"));
    let records = parse_ndjson(&repo2.run(&["index", "list", "--json"]).stdout);
    assert_eq!(records[0]["roots"].as_array().unwrap().len(), 2);
}

#[test]
fn index_rebuild_increments_generation_and_gc_keeps_two() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    let id = add_repo(&repo);
    assert_eq!(current_gen(&repo, &id), 1);

    repo.write("b.txt", "needle two\n");
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).starts_with("Indexed "));
    assert_eq!(current_gen(&repo, &id), 2);
    assert!(gen_dir(&repo, &id, 1).is_dir());
    assert!(gen_dir(&repo, &id, 2).is_dir());

    // Rebuild via a path inside the root resolves to the root.
    repo.write("c.txt", "needle three\n");
    let out = repo.run(&["index", "rebuild", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(current_gen(&repo, &id), 3);
    // GC keeps current (3) and previous (2), removes 1.
    assert!(gen_dir(&repo, &id, 3).is_dir());
    assert!(gen_dir(&repo, &id, 2).is_dir());
    assert!(!gen_dir(&repo, &id, 1).exists());

    // Rebuilt generation sees the new files in strict indexed mode.
    let records = parse_ndjson(
        &repo
            .run(&[
                "needle",
                "--mode",
                "indexed",
                "--max-file-size",
                "1K",
                "--json",
                ".",
            ])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 3);

    // Unknown rebuild target is an error.
    let out = repo.run(&["index", "rebuild", "does-not-exist"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("not enrolled"));
}

#[test]
fn index_remove_and_clear_need_confirmation_and_delete_data() {
    // Two independent roots share one isolated data directory.
    let workspace = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();
    let root_a = workspace.path().join("alpha");
    let root_b = workspace.path().join("beta");
    fs::create_dir_all(&root_a).unwrap();
    fs::create_dir_all(&root_b).unwrap();
    fs::write(root_a.join("a.txt"), "needle\n").unwrap();
    fs::write(root_b.join("b.txt"), "needle\n").unwrap();
    let root_a = root_a.canonicalize().unwrap();
    let root_b = root_b.canonicalize().unwrap();
    let id_a = RootId::from_path(&root_a).to_hex();
    let id_b = RootId::from_path(&root_b).to_hex();

    let out = run_seek_with(
        data_dir.path(),
        &root_a,
        &["index", "add", &root_a.to_string_lossy()],
        &[],
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let out = run_seek_with(
        data_dir.path(),
        &root_a,
        &["index", "add", &root_b.to_string_lossy()],
        &[],
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let roots_dir = data_dir.path().join("roots");
    assert!(roots_dir.join(&id_a).is_dir());
    assert!(roots_dir.join(&id_b).is_dir());

    // Non-TTY without --yes refuses (exit 2) and changes nothing.
    let out = run_seek_with(data_dir.path(), &root_a, &["index", "remove", &id_a], &[]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    assert!(roots_dir.join(&id_a).is_dir());

    let out = run_seek_with(data_dir.path(), &root_a, &["index", "clear"], &[]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("--yes"));
    assert!(roots_dir.join(&id_a).is_dir());

    // Remove by id removes the registry entry and its root directory.
    let out = run_seek_with(
        data_dir.path(),
        &root_a,
        &["index", "remove", &id_a, "--yes"],
        &[],
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("Removed "));
    assert!(!roots_dir.join(&id_a).exists());
    let records = parse_ndjson(
        &run_seek_with(data_dir.path(), &root_a, &["index", "list", "--json"], &[]).stdout,
    );
    assert_eq!(records[0]["roots"].as_array().unwrap().len(), 1);

    // Remove by unique name.
    let out = run_seek_with(
        data_dir.path(),
        &root_a,
        &["index", "remove", "beta", "--yes"],
        &[],
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(!roots_dir.join(&id_b).exists());
    let records = parse_ndjson(
        &run_seek_with(data_dir.path(), &root_a, &["index", "list", "--json"], &[]).stdout,
    );
    assert!(records[0]["roots"].as_array().unwrap().is_empty());

    // Clear --yes removes all roots but keeps locks/ and daemon/.
    for root in [&root_a, &root_b] {
        let out = run_seek_with(
            data_dir.path(),
            &root_a,
            &["index", "add", &root.to_string_lossy()],
            &[],
        );
        assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    }
    assert!(data_dir.path().join("locks").is_dir());
    assert!(data_dir.path().join("daemon").is_dir());
    let out = run_seek_with(data_dir.path(), &root_a, &["index", "clear", "--yes"], &[]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("Cleared 2"), "{}", stdout(&out));
    let records = parse_ndjson(
        &run_seek_with(data_dir.path(), &root_a, &["index", "list", "--json"], &[]).stdout,
    );
    assert!(records[0]["roots"].as_array().unwrap().is_empty());
    let leftover: Vec<_> = fs::read_dir(&roots_dir).unwrap().flatten().collect();
    assert!(leftover.is_empty(), "root dirs left: {leftover:?}");
    assert!(data_dir.path().join("locks").is_dir());
    assert!(data_dir.path().join("daemon").is_dir());
    let registry: Value =
        serde_json::from_slice(&fs::read(data_dir.path().join("roots.json")).unwrap()).unwrap();
    assert!(registry["roots"].as_array().unwrap().is_empty());
}

#[test]
fn index_policy_respected_and_status_drift_counts() {
    let repo = TempRepo::new();
    repo.write("keep.txt", "needle\n");
    repo.write("src/lib.rs", "needle\n");
    repo.write(".hidden.txt", "needle\n");
    repo.write(".env", "needle secret\n");
    repo.write("node_modules/pkg/index.js", "needle\n");
    backdate_tree(repo.root(), 30);

    // Default policy: hidden/sensitive/default-skip dirs excluded.
    let id = add_repo(&repo);
    let records = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    assert_eq!(records[0]["roots"][0]["doc_count"], 2);
    assert_eq!(records[0]["roots"][0]["id"], id.as_str());

    // With a non-racy tree the drift check is clean.
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    let drift = &records[0]["roots"][0]["drift"];
    assert_eq!(drift["changed"], 0, "drift: {drift}");
    assert_eq!(drift["added"], 0, "drift: {drift}");
    assert_eq!(drift["removed"], 0, "drift: {drift}");
    assert_eq!(drift["unchanged"], 2, "drift: {drift}");
    let text = stdout(&repo.run(&["index", "status"]));
    assert!(
        text.contains("drift:      changed=0 new=0 removed=0"),
        "{text}"
    );

    // New file, modified file, removed file.
    repo.write("new.txt", "needle new\n");
    repo.write("keep.txt", "needle modified and longer\n");
    let _ = fs::remove_file(repo.path("src/lib.rs"));
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    let drift = &records[0]["roots"][0]["drift"];
    assert_eq!(drift["added"], 1, "drift: {drift}");
    assert_eq!(drift["changed"], 1, "drift: {drift}");
    assert_eq!(drift["removed"], 1, "drift: {drift}");
    assert_eq!(drift["unchanged"], 0, "drift: {drift}");
    let text = stdout(&repo.run(&["index", "status"]));
    assert!(
        text.contains("drift:      changed=1 new=1 removed=1"),
        "{text}"
    );

    // Rebuild with broader policy includes hidden, sensitive and node_modules.
    let out = repo.run(&[
        "index",
        "rebuild",
        "--hidden",
        "--no-ignore",
        "--include-sensitive",
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    // keep.txt, new.txt, .hidden.txt, .env, node_modules/pkg/index.js
    assert_eq!(records[0]["roots"][0]["doc_count"], 5);
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    let policy = &records[0]["roots"][0]["meta"]["policy"];
    assert_eq!(policy["hidden"], true);
    assert_eq!(policy["no_ignore"], true);
    assert_eq!(policy["include_sensitive"], true);
}

#[test]
fn index_status_reports_corrupt_missing_and_incompatible() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    let id = add_repo(&repo);
    let gen_path = gen_dir(&repo, &id, 1);

    // Corrupt files.bin magic.
    let files_path = gen_path.join("files.bin");
    let good_files = fs::read(&files_path).unwrap();
    let mut bad = good_files.clone();
    bad[0] = b'X';
    fs::write(&files_path, &bad).unwrap();

    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 1, "stdout: {}", stdout(&out));
    assert!(stdout(&out).contains("state:      corrupt"));
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    assert_eq!(records[0]["roots"][0]["state"], "corrupt");
    assert!(records[0]["roots"][0]["meta"].is_null());
    assert!(records[0]["roots"][0]["generation"].is_null());
    let list = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    assert_eq!(list[0]["roots"][0]["status"], "corrupt");
    assert!(list[0]["roots"][0]["doc_count"].is_null());

    // Missing current pointer → state missing.
    fs::write(&files_path, &good_files).unwrap();
    fs::remove_file(repo.data_dir().join("roots").join(&id).join("current")).unwrap();
    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("state:      missing"));
    let records = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    assert_eq!(records[0]["roots"][0]["status"], "missing");

    // Restore pointer; schema_version 2 → incompatible.
    fs::write(
        repo.data_dir().join("roots").join(&id).join("current"),
        "1\n",
    )
    .unwrap();
    let meta_path = gen_path.join("meta.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["schema_version"] = serde_json::json!(2);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("state:      incompatible"));
    let records = parse_ndjson(&repo.run(&["index", "status", "--json"]).stdout);
    assert_eq!(records[0]["roots"][0]["state"], "incompatible");
    let list = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    assert_eq!(list[0]["roots"][0]["status"], "incompatible");
}

#[test]
fn index_add_file_count_excludes_binary_and_too_large_docs_as_table_rows() {
    // Binary and oversized files are skipped for trigrams but remain table docs
    // only if they pass the metadata policy (size is enforced by policy).
    let repo = TempRepo::new();
    repo.write("bin.dat", b"abc\0def");
    repo.write("big.txt", vec![b'a'; 2048]);
    repo.write("small.txt", "needle\n");
    let out = repo.run(&["index", "add", ".", "--max-file-size", "1K"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&repo.run(&["index", "list", "--json"]).stdout);
    // big.txt is pruned by the walker (TooLarge); bin.dat and small.txt are docs.
    assert_eq!(records[0]["roots"][0]["doc_count"], 2);
    let text = stdout(&repo.run(&["index", "status"]));
    assert!(text.contains("max_file_size=1K"), "{text}");
    // Binary file is a doc with has_trigrams=false; only small.txt yields hits.
    let records = parse_ndjson(
        &repo
            .run(&[
                "needle",
                "--mode",
                "indexed",
                "--max-file-size",
                "1K",
                "--json",
                ".",
            ])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 1);
}

#[test]
fn indexed_and_auto_respect_limit_and_context() {
    let repo = TempRepo::new();
    for i in 0..4 {
        repo.write(
            &format!("file_{i}.txt"),
            format!("before {i}\nneedle line {i}\nafter {i}\n"),
        );
    }
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    // --limit stops indexed verification and reports limit_reached.
    let out = repo.run(&["needle", "--mode", "indexed", "--limit", "1", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 1);
    assert_eq!(summary["limit_reached"], true);
    assert_eq!(summary["stats"], Value::Null);
    assert_eq!(summary["freshness"], "snapshot");

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "auto", "--limit", "2", "--json", "."])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 2);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 2);
    assert_eq!(summary["limit_reached"], true);
    assert_eq!(summary["mode"], "indexed+scan");

    // Text mode stops at the limit as well.
    let text = stdout(&repo.run(&["needle", "--mode", "indexed", "--limit", "1", "."]));
    assert_eq!(
        text.lines().filter(|line| line.contains("needle")).count(),
        1
    );
    let summary = summary_line(&text);
    assert!(
        summary.starts_with("1 match | indexed | elapsed: "),
        "{summary:?}"
    );
    assert!(
        summary.contains(" | snapshot: generation 1, age "),
        "strict indexed text summary needs the snapshot segment: {summary:?}"
    );

    // --context produces the same match/context stream as a direct scan.
    let context_records = |mode: &str| -> Vec<(String, Option<u64>, String)> {
        let out = repo.run(&[
            "needle",
            "--mode",
            mode,
            "--context",
            "1",
            "--threads",
            "1",
            "--json",
            ".",
        ]);
        assert_eq!(code(&out), 0, "mode {mode} stderr: {}", stderr(&out));
        let records = parse_ndjson(&out.stdout);
        let mut rows: Vec<(String, Option<u64>, String)> = records
            .iter()
            .filter_map(|record| match record["type"].as_str() {
                Some("match") => Some((
                    record["path"].as_str().unwrap().to_string(),
                    record["line"].as_u64(),
                    format!("match:{}", record["text"].as_str().unwrap()),
                )),
                Some("context") => Some((
                    record["path"].as_str().unwrap().to_string(),
                    record["line"].as_u64(),
                    format!("ctx:{}", record["text"].as_str().unwrap()),
                )),
                _ => None,
            })
            .collect();
        rows.sort();
        rows
    };
    let scan_rows = context_records("scan");
    assert_eq!(scan_rows.len(), 12, "4 files x (match + 2 context)");
    assert_eq!(context_records("indexed"), scan_rows);
    assert_eq!(context_records("auto"), scan_rows);

    // Text context output: groups use `--` between files and `path-line-text`.
    let text = stdout(&repo.run(&[
        "needle",
        "--mode",
        "indexed",
        "--context",
        "1",
        "--threads",
        "1",
        ".",
    ]));
    assert!(text.contains("-1-before 0"), "{text}");
    assert!(text.contains(":2:1:needle line 0"), "{text}");
    assert!(text.contains("-3-after 0"), "{text}");
    assert!(text.contains("\n--\n"), "context groups separated: {text}");
}

#[test]
fn include_sensitive_index_builds_print_warning_once() {
    let repo = TempRepo::new();
    repo.write("keep.txt", "needle\n");
    repo.write(".env", "needle secret\n");

    let out = repo.run(&["index", "add", ".", "--include-sensitive", "--hidden"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert_eq!(
        err.matches("warning: --include-sensitive").count(),
        1,
        "stderr: {err:?}"
    );
    assert!(err.contains("results may contain secrets"), "{err:?}");

    let out = repo.run(&["index", "rebuild", "--include-sensitive", "--hidden"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert_eq!(
        err.matches("warning: --include-sensitive").count(),
        1,
        "stderr: {err:?}"
    );

    // A build without the flag stays quiet.
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "");
}

#[test]
fn relative_seek_data_dir_is_rejected() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle\n");
    for args in [
        vec!["index", "list"],
        vec!["index", "add", "."],
        vec!["needle", "."],
    ] {
        let out = run_seek_with(Path::new("relative-data-dir"), repo.root(), &args, &[]);
        assert_eq!(code(&out), 2, "{args:?} stdout: {}", stdout(&out));
        let err = stderr(&out);
        assert!(
            err.contains("SEEK_DATA_DIR must be an absolute path"),
            "{args:?} stderr: {err:?}"
        );
        assert!(!repo.path("relative-data-dir").exists());
    }
}

#[cfg(unix)]
#[test]
fn management_output_escapes_control_characters_in_paths() {
    fn assert_inert(bytes: &[u8], what: &str) {
        let text = String::from_utf8_lossy(bytes);
        assert!(!bytes.contains(&0x1b), "{what} leaked raw ESC: {text:?}");
        assert!(!bytes.contains(&0x07), "{what} leaked raw BEL: {text:?}");
    }

    let repo = TempRepo::new();
    let evil = "evil\x1b]0;PWNED\x07root";
    repo.write(&format!("{evil}/needle.txt"), "needle here\n");

    // index add result line.
    let out = repo.run(&["index", "add", evil]);
    assert_eq!(code(&out), 0, "stderr: {:?}", stderr(&out));
    assert_inert(&out.stdout, "index add stdout");
    assert_inert(&out.stderr, "index add stderr");
    let text = stdout(&out);
    assert!(
        text.contains("evil\\x1B]0;PWNED\\x07root"),
        "escaped path expected in add output: {text:?}"
    );

    // index list table.
    let out = repo.run(&["index", "list"]);
    assert_eq!(code(&out), 0, "stderr: {:?}", stderr(&out));
    assert_inert(&out.stdout, "index list stdout");
    assert_inert(&out.stderr, "index list stderr");
    let text = stdout(&out);
    assert!(
        text.contains("evil\\x1B]0;PWNED\\x07root"),
        "escaped path expected in list output: {text:?}"
    );

    // index status detail.
    let out = repo.run(&["index", "status"]);
    assert_eq!(code(&out), 0, "stderr: {:?}", stderr(&out));
    assert_inert(&out.stdout, "index status stdout");
    assert_inert(&out.stderr, "index status stderr");
    let text = stdout(&out);
    assert!(
        text.contains("evil\\x1B]0;PWNED\\x07root"),
        "escaped path expected in status output: {text:?}"
    );

    // Fatal error message (missing path with ESC/BEL).
    let bad = "/missing\x1b[31mERR\x07";
    let out = repo.run(&["needle", bad]);
    assert_eq!(code(&out), 2);
    assert_inert(&out.stdout, "fatal error stdout");
    assert_inert(&out.stderr, "fatal error stderr");
    let err = stderr(&out);
    assert!(
        err.contains("error: path not found: /missing\\x1B[31mERR\\x07"),
        "escaped fatal error expected: {err:?}"
    );

    // Per-root failure inside `index add` is escaped too.
    let out = repo.run(&["index", "add", bad]);
    assert_eq!(code(&out), 2);
    assert_inert(&out.stderr, "index add error stderr");
    assert!(
        stderr(&out).contains("\\x1B[31mERR\\x07"),
        "{}",
        stderr(&out)
    );
}
