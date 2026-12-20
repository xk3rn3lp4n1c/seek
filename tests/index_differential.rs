//! Differential tests: `--mode auto` output == `--mode scan` output under
//! random filesystem mutations; strict indexed results are never stale; scope,
//! file/dir searches and policy compatibility (architecture §6.3, §6.4, §13).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::time::SystemTime;

use common::*;
use seek::storage::RootId;
use serde_json::Value;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn normalized_results(records: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = records
        .iter()
        .filter(|record| {
            matches!(
                record["type"].as_str(),
                Some("match" | "file" | "dir" | "fuzzy")
            )
        })
        .map(|record| {
            let mut record = record.clone();
            if let Some(object) = record.as_object_mut() {
                // `source` legitimately differs between live scan and index verification.
                object.remove("source");
            }
            serde_json::to_string(&record).unwrap()
        })
        .collect();
    out.sort();
    out
}

fn run_mode(repo: &TempRepo, base_args: &[&str], mode: &str) -> std::process::Output {
    let mut args: Vec<&str> = base_args.to_vec();
    args.push("--mode");
    args.push(mode);
    repo.run(&args)
}

/// Compare scan/auto/indexed for the same query. Returns the scan result set.
#[track_caller]
fn compare_modes(repo: &TempRepo, base_args: &[&str]) -> Vec<String> {
    let scan_out = run_mode(repo, base_args, "scan");
    let auto_out = run_mode(repo, base_args, "auto");
    let indexed_out = run_mode(repo, base_args, "indexed");

    let scan_records = parse_ndjson(&scan_out.stdout);
    let auto_records = parse_ndjson(&auto_out.stdout);
    let indexed_records = parse_ndjson(&indexed_out.stdout);

    let scan = normalized_results(&scan_records);
    let auto = normalized_results(&auto_records);
    let indexed = normalized_results(&indexed_records);

    assert_eq!(
        auto,
        scan,
        "auto != scan for {base_args:?}\nauto stderr: {}\nscan stderr: {}",
        stderr(&auto_out),
        stderr(&scan_out)
    );
    // Auto must never emit duplicates.
    let mut deduped = auto.clone();
    deduped.dedup();
    assert_eq!(
        deduped, auto,
        "auto emitted duplicate results for {base_args:?}"
    );

    for record in &indexed {
        assert!(
            scan.contains(record),
            "strict indexed returned stale/unknown record {record} for {base_args:?}"
        );
    }
    let scan_summary = summary_of(&scan_records);
    let auto_summary = summary_of(&auto_records);
    assert_eq!(auto_summary["mode"], "indexed+scan");
    assert_eq!(auto_summary["freshness"], "live");
    assert!(auto_summary["snapshot"].is_null());
    let auto_root = &auto_summary["roots"][0];
    assert_eq!(auto_root["strategy"], "indexed+scan");
    assert!(auto_root["generation"].as_u64().is_some());
    assert!(auto_root["reconcile"].is_object());
    assert_eq!(scan_summary["mode"], "scan");
    assert_eq!(scan_summary["freshness"], "live");

    let indexed_summary = summary_of(&indexed_records);
    assert_eq!(indexed_summary["mode"], "indexed");
    assert_eq!(indexed_summary["freshness"], "snapshot");
    assert!(indexed_summary["snapshot"]["generation"].as_u64().is_some());
    assert_eq!(indexed_summary["roots"][0]["strategy"], "indexed");
    assert!(indexed_summary["roots"][0]["reconcile"].is_null());
    assert!(
        matches!(code(&scan_out), 0 | 1),
        "scan code: {}",
        code(&scan_out)
    );
    assert!(matches!(code(&auto_out), 0 | 1));
    assert!(matches!(code(&indexed_out), 0 | 1));
    scan
}

fn seed_repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write("root.txt", "alpha at root\n");
    repo.write("src/main.rs", "fn main() { alpha(); }\n");
    repo.write("src/lib.rs", "alpha beta\n");
    repo.write("src/util/helper.txt", "nothing here\n");
    repo.write("src/sub/c.txt", "alpha nested\n");
    repo.write("docs/readme.md", "alpha docs\n");
    repo.write("docs/guide.md", "beta guide\n");
    backdate_tree(repo.root(), 30);
    repo
}

#[test]
fn auto_matches_scan_after_random_mutations() {
    let repo = seed_repo();
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for (rel, content) in [
        ("root.txt", "alpha at root\n"),
        ("src/main.rs", "fn main() { alpha(); }\n"),
        ("src/lib.rs", "alpha beta\n"),
        ("src/util/helper.txt", "nothing here\n"),
        ("docs/readme.md", "alpha docs\n"),
        ("docs/guide.md", "beta guide\n"),
    ] {
        files.insert(rel.to_string(), content.to_string());
    }
    let mut rng = Rng::new(0xC0FF_EE00_1234_5678);
    let mut renamed = 0usize;

    for step in 0..14 {
        match rng.below(6) {
            0 => {
                // Create a new file under a fresh directory.
                let name = format!("src/new_{step}/file_{step}.txt");
                let content = if rng.below(2) == 0 {
                    format!("alpha fresh {step}\n")
                } else {
                    format!("beta only {step}\n")
                };
                repo.write(&name, &content);
                files.insert(name, content);
            }
            1 => {
                // Modify an existing file.
                if let Some((rel, _)) = files.iter().nth(rng.below(files.len())) {
                    let rel = rel.clone();
                    let content = format!("alpha modified {step}\nsecond line\n");
                    repo.write(&rel, &content);
                    files.insert(rel, content);
                }
            }
            2 => {
                // Delete an existing file.
                if !files.is_empty() {
                    let rel = files.keys().nth(rng.below(files.len())).cloned().unwrap();
                    let _ = fs::remove_file(repo.path(&rel));
                    files.remove(&rel);
                }
            }
            3 => {
                // Rename an existing file.
                if !files.is_empty() {
                    let rel = files.keys().nth(rng.below(files.len())).cloned().unwrap();
                    let content = files.get(&rel).cloned().unwrap();
                    renamed += 1;
                    let new_rel = format!("src/renamed_{renamed}.txt");
                    let src = repo.path(&rel);
                    let dst = repo.path(&new_rel);
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent).unwrap();
                    }
                    if fs::rename(&src, &dst).is_ok() {
                        files.remove(&rel);
                        files.insert(new_rel, content);
                    }
                }
            }
            4 => {
                // Create a directory with a file.
                let dir = format!("mods/mod_{step}");
                let rel = format!("{dir}/mod_{step}.rs");
                let content = "alpha in module\n".to_string();
                repo.write(&rel, &content);
                files.insert(rel, content);
            }
            _ => {
                // Remove a whole directory tree.
                let candidates = ["src/util", "mods", "docs"];
                let dir = candidates[rng.below(candidates.len())];
                let path = repo.path(dir);
                if path.is_dir() {
                    let _ = fs::remove_dir_all(&path);
                    let prefix = format!("{dir}/");
                    files.retain(|rel, _| !rel.starts_with(&prefix));
                }
            }
        }

        // Content differential after every mutation: subdir scope and full root.
        compare_modes(&repo, &["alpha", "--json", "src"]);
        compare_modes(&repo, &["alpha", "--json", "."]);
        if step % 3 == 2 {
            compare_modes(&repo, &["--file", "file", "--json", "."]);
            compare_modes(&repo, &["--dir", "d", "--json", "."]);
            compare_modes(&repo, &["--file", "main", "--json", "src"]);
        }
    }
}

#[test]
fn reconcile_counts_sources_and_no_duplicates() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    repo.write("c.txt", "needle c\n");
    backdate_tree(repo.root(), 30);
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let summary = summary_of(&records);
    let reconcile = &summary["roots"][0]["reconcile"];
    assert_eq!(reconcile["changed"], 0, "reconcile: {reconcile}");
    assert_eq!(reconcile["added"], 0);
    assert_eq!(reconcile["removed"], 0);
    assert_eq!(reconcile["unchanged"], 3);
    let matches = records_of(&records, "match");
    assert_eq!(matches.len(), 3);
    for hit in &matches {
        assert_eq!(
            hit["source"], "index",
            "unchanged doc should be index-verified"
        );
    }
    // No duplicate records.
    let normalized = normalized_results(&records);
    let mut deduped = normalized.clone();
    deduped.dedup();
    assert_eq!(deduped.len(), 3);
    assert_eq!(normalized.len(), 3);
    // Stats carry reconcile counts too.
    let stats_records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "auto", "--json", "--stats", "."])
            .stdout,
    );
    let stats = &summary_of(&stats_records)["stats"];
    assert_eq!(stats["reconcile"]["unchanged"], 3);
    assert_eq!(stats["sorted_candidates"], 3);
    assert_eq!(stats["verified"], 3);

    // Added file → live scanned, source "scan".
    repo.write("d.txt", "needle d fresh\n");
    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let summary = summary_of(&records);
    assert_eq!(summary["roots"][0]["reconcile"]["added"], 1);
    assert_eq!(summary["roots"][0]["reconcile"]["changed"], 0);
    assert_eq!(summary["roots"][0]["reconcile"]["removed"], 0);
    let d_hits: Vec<&Value> = records_of(&records, "match")
        .into_iter()
        .filter(|hit| hit["path"] == "d.txt")
        .collect();
    assert_eq!(d_hits.len(), 1);
    assert_eq!(d_hits[0]["source"], "scan");
    assert_eq!(records_of(&records, "match").len(), 4);

    // Modified file → changed, live scanned.
    repo.write("a.txt", "needle a modified longer\n");
    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let summary = summary_of(&records);
    assert_eq!(summary["roots"][0]["reconcile"]["changed"], 1);
    assert_eq!(summary["roots"][0]["reconcile"]["added"], 1);
    assert_eq!(summary["roots"][0]["reconcile"]["removed"], 0);
    let a_hit = records_of(&records, "match")
        .into_iter()
        .find(|hit| hit["path"] == "a.txt")
        .unwrap();
    assert_eq!(a_hit["source"], "scan");
    assert_eq!(a_hit["text"], "needle a modified longer");

    // Removed file → excluded from verification and not live-scanned.
    let _ = fs::remove_file(repo.path("b.txt"));
    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let summary = summary_of(&records);
    assert_eq!(summary["roots"][0]["reconcile"]["removed"], 1);
    // a.txt is still changed relative to the published generation (auto mode
    // never rewrites the index).
    assert_eq!(summary["roots"][0]["reconcile"]["changed"], 1);
    assert!(
        records_of(&records, "match")
            .iter()
            .all(|hit| hit["path"] != "b.txt")
    );
    assert_eq!(records_of(&records, "match").len(), 3);

    // mtime-only change (same bytes and size) still counts as changed.
    let c_path = repo.path("c.txt");
    let file = fs::OpenOptions::new().write(true).open(&c_path).unwrap();
    file.set_modified(SystemTime::now()).unwrap();
    drop(file);
    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let summary = summary_of(&records);
    assert_eq!(summary["roots"][0]["reconcile"]["changed"], 2);
    assert_eq!(records_of(&records, "match").len(), 3);
    // Strict indexed still verifies live bytes and finds the unchanged match.
    let indexed = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "indexed").stdout);
    // a.txt and c.txt match; the deleted b.txt is skipped silently.
    assert_eq!(records_of(&indexed, "match").len(), 2);
    assert_eq!(summary_of(&indexed)["freshness"], "snapshot");
}

#[test]
fn racy_files_are_treated_as_changed() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    // Not backdated: both mtimes are within the racy window of the build.
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "auto").stdout);
    let reconcile = &summary_of(&records)["roots"][0]["reconcile"];
    assert_eq!(reconcile["changed"], 2, "racy docs: {reconcile}");
    assert_eq!(reconcile["unchanged"], 0, "racy docs: {reconcile}");
    // Racy docs are live-scanned by auto; results still complete.
    assert_eq!(records_of(&records, "match").len(), 2);
    let scan = parse_ndjson(&run_mode(&repo, &["needle", "--json", "."], "scan").stdout);
    assert_eq!(normalized_results(&records), normalized_results(&scan));
}

#[test]
fn strict_indexed_errors_and_policy_compatibility() {
    let repo = TempRepo::new();
    repo.write("needle.txt", "needle\n");
    repo.write(".hidden.txt", "needle hidden\n");
    repo.write(".env", "needle secret\n");
    let root = repo.root().to_string_lossy().into_owned();

    // Unenrolled root.
    let out = repo.run(&["needle", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(stdout(&out).is_empty());
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "--mode indexed requires an indexed root: '{root}' is not inside an enrolled root (run 'seek index add {root}')"
        )),
        "stderr: {err}"
    );

    let id = RootId::from_path(repo.root()).to_hex();
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    // Query eligibility errors (literal CS ≥ 3 bytes only).
    for args in [
        vec!["ne", "--mode", "indexed", "."],
        vec!["needle", "--mode", "indexed", "--regex", "."],
        vec!["needle", "--mode", "indexed", "--ignore-case", "."],
    ] {
        let out = repo.run(&args);
        assert_eq!(code(&out), 2, "{args:?}");
        let err = stderr(&out);
        assert!(
            err.contains(
                "--mode indexed requires a case-sensitive literal query of at least 3 bytes without --regex/--ignore-case/--fuzzy; use --mode auto"
            ),
            "{args:?} stderr: {err}"
        );
    }

    // Policy incompatibility: each looser flag names itself and the rebuild.
    let hidden_err = format!(
        "index for {root} was built without hidden files; use --mode auto (reconciles live) or run 'seek index rebuild {root} --hidden'"
    );
    let out = repo.run(&["needle", "--hidden", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains(&hidden_err), "{}", stderr(&out));

    let out = repo.run(&["needle", "--no-ignore", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("with ignore rules enabled"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains(&format!("seek index rebuild {root} --no-ignore")));

    let out = repo.run(&["needle", "--include-sensitive", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("without sensitive paths"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("--include-sensitive"));

    let out = repo.run(&["needle", "--follow", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("without following symlinks"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("--follow"));

    let out = repo.run(&["needle", "--max-file-size", "0", "--mode", "indexed", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("with a maximum file size"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("--max-file-size 0"));

    // Auto mode works around the policy gap by reconciling live.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--hidden", "--mode", "auto", "--json", "."])
            .stdout,
    );
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.iter().any(|p| p == ".hidden.txt"), "{paths:?}");
    assert!(
        summary_of(&records)["roots"][0]["reconcile"]["added"]
            .as_u64()
            .unwrap()
            >= 1
    );

    // A stricter query policy is allowed.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--ext", "txt", "--mode", "indexed", "--json", "."])
            .stdout,
    );
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(records_of(&records, "match")[0]["path"], "needle.txt");

    // Name queries (literal or regex) are always index-eligible.
    let records = parse_ndjson(
        &repo
            .run(&[
                "--file", "--regex", "^needle", "--mode", "indexed", "--json", ".",
            ])
            .stdout,
    );
    let files: Vec<String> = records_of(&records, "file")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(files, vec!["needle.txt"]);

    // Auto falls back to a direct scan for content queries the trigram index
    // cannot answer (regex, case-insensitive, shorter than 3 bytes).
    for args in [
        vec!["needle", "--mode", "auto", "--regex", "--json", "."],
        vec!["needle", "--mode", "auto", "--ignore-case", "--json", "."],
        vec!["ne", "--mode", "auto", "--json", "."],
    ] {
        let out = repo.run(&args);
        assert_eq!(code(&out), 0, "{args:?} stderr: {}", stderr(&out));
        let records = parse_ndjson(&out.stdout);
        let summary = summary_of(&records);
        assert_eq!(summary["mode"], "scan", "{args:?}");
        assert_eq!(summary["freshness"], "live", "{args:?}");
        assert_eq!(summary["roots"][0]["strategy"], "scan", "{args:?}");
        assert!(summary["snapshot"].is_null(), "{args:?}");
    }

    drop(id);

    // Rebuild with --hidden: without --hidden the query must not return hidden
    // files (index is looser than the query); with --hidden it does.
    let out = repo.run(&["index", "rebuild", "--hidden"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--mode", "indexed", "--json", "."])
            .stdout,
    );
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paths, vec!["needle.txt"]);

    let out = repo.run(&["--file", "hidden", "--mode", "indexed", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert!(records_of(&records, "file").is_empty());
    assert_eq!(code(&out), 1);

    let out = repo.run(&["--file", "hidden", "--mode", "auto", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert!(records_of(&records, "file").is_empty());
    assert_eq!(code(&out), 1);

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--hidden", "--mode", "indexed", "--json", "."])
            .stdout,
    );
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.contains(&".hidden.txt".to_string()), "{paths:?}");
    assert!(paths.contains(&"needle.txt".to_string()), "{paths:?}");

    let records = parse_ndjson(
        &repo
            .run(&[
                "--file", "hidden", "--hidden", "--mode", "indexed", "--json", ".",
            ])
            .stdout,
    );
    let files: Vec<String> = records_of(&records, "file")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(files, vec![".hidden.txt"]);
}

#[test]
fn scope_queries_subdirectories_and_single_files() {
    let repo = seed_repo();
    let id = RootId::from_path(repo.root()).to_hex();
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    // Subdirectory scope.
    let scan = compare_modes(&repo, &["alpha", "--json", "src"]);
    assert!(!scan.is_empty());
    for record in &scan {
        let record: Value = serde_json::from_str(record).unwrap();
        assert!(
            record["path"].as_str().unwrap().starts_with("src/"),
            "scope leak: {record}"
        );
    }
    let records = parse_ndjson(&run_mode(&repo, &["alpha", "--json", "src"], "indexed").stdout);
    let hit = records_of(&records, "match")[0].clone();
    let hit_rel = hit["path"].as_str().unwrap();
    assert_eq!(
        hit["abs_path"],
        repo.path(hit_rel).to_string_lossy().as_ref()
    );
    assert_eq!(hit["root"], repo.path("src").to_string_lossy().as_ref());
    assert_eq!(hit["root_id"], id.as_str());
    let summary = summary_of(&records);
    assert_eq!(
        summary["roots"][0]["path"],
        repo.path("src").to_string_lossy().as_ref()
    );

    // Trailing-slash and `./` display cleaning.
    compare_modes(&repo, &["alpha", "--json", "./src/"]);
    let records = parse_ndjson(&run_mode(&repo, &["alpha", "--json", "./src/"], "indexed").stdout);
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.iter().all(|p| p.starts_with("src/")), "{paths:?}");

    // Single-file scope.
    let scan = compare_modes(&repo, &["alpha", "--json", "src/main.rs"]);
    assert_eq!(scan.len(), 1);
    let records =
        parse_ndjson(&run_mode(&repo, &["alpha", "--json", "src/main.rs"], "indexed").stdout);
    let hit = &records_of(&records, "match")[0];
    assert_eq!(hit["path"], "src/main.rs");
    assert_eq!(hit["source"], "index");
    assert_eq!(
        hit["root"],
        repo.path("src/main.rs").to_string_lossy().as_ref()
    );
    assert_eq!(
        summary_of(&records)["roots"][0]["path"],
        repo.path("src/main.rs").to_string_lossy().as_ref()
    );
    let records =
        parse_ndjson(&run_mode(&repo, &["alpha", "--json", "src/main.rs"], "auto").stdout);
    assert_eq!(records_of(&records, "match").len(), 1);
    assert_eq!(summary_of(&records)["mode"], "indexed+scan");

    // Name searches inside a scope.
    let scan = compare_modes(&repo, &["--file", "a", "--json", "src"]);
    assert!(!scan.is_empty());
    let records =
        parse_ndjson(&run_mode(&repo, &["--file", "a", "--json", "src"], "indexed").stdout);
    for hit in records_of(&records, "file") {
        assert!(hit["path"].as_str().unwrap().starts_with("src/"));
    }
    // Single-file PATH with --file returns that file.
    let records = parse_ndjson(
        &run_mode(
            &repo,
            &["--file", "main", "--json", "src/main.rs"],
            "indexed",
        )
        .stdout,
    );
    let files = records_of(&records, "file");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "src/main.rs");

    // Directory search under a subdir scope excludes the search root itself.
    let scan = compare_modes(&repo, &["--dir", "s", "--json", "src"]);
    let records =
        parse_ndjson(&run_mode(&repo, &["--dir", "s", "--json", "src"], "indexed").stdout);
    let dirs: Vec<String> = records_of(&records, "dir")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(dirs, vec!["src/sub"]);
    assert!(!scan.is_empty());

    let scan = compare_modes(&repo, &["--dir", "s", "--json", "."]);
    assert!(scan.iter().any(|record| record.contains("\"src\"")));
    let records = parse_ndjson(&run_mode(&repo, &["--dir", "s", "--json", "."], "indexed").stdout);
    let dirs: Vec<String> = records_of(&records, "dir")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(dirs.contains(&"src".to_string()), "{dirs:?}");

    // --dir on a single-file PATH finds nothing.
    let out = run_mode(
        &repo,
        &["--dir", "main", "--json", "src/main.rs"],
        "indexed",
    );
    assert_eq!(code(&out), 1);
    let out = run_mode(&repo, &["--dir", "main", "--json", "src/main.rs"], "auto");
    assert_eq!(code(&out), 1);
    let out = run_mode(&repo, &["--dir", "main", "--json", "src/main.rs"], "scan");
    assert_eq!(code(&out), 1);
}

#[cfg(unix)]
#[test]
fn without_follow_ignores_symlinked_ancestors_from_follow_index() {
    let repo = TempRepo::new();
    repo.write("inside.txt", "needle inside\n");
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "needle secret\n").unwrap();
    repo.symlink("linkdir", outside.path());

    // The index is built with --follow, so it records linkdir/secret.txt.
    let out = repo.run(&["index", "add", ".", "--follow"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    // Strict indexed content query WITHOUT --follow must not reach the file
    // through the symlinked ancestor directory.
    let out = repo.run(&["needle", "--mode", "indexed", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths = result_paths(&records);
    assert!(
        !paths.iter().any(|path| path.contains("linkdir")),
        "indexed without --follow followed a symlinked ancestor: {paths:?}"
    );
    assert!(paths.iter().any(|path| path == "inside.txt"), "{paths:?}");

    // Auto mode equals scan mode (neither follows symlinks).
    let auto = repo.run(&["needle", "--mode", "auto", "--json", "."]);
    assert_eq!(code(&auto), 0, "stderr: {}", stderr(&auto));
    let scan = repo.run(&["needle", "--mode", "scan", "--json", "."]);
    assert_eq!(code(&scan), 0, "stderr: {}", stderr(&scan));
    let mut auto_paths = result_paths(&parse_ndjson(&auto.stdout));
    let mut scan_paths = result_paths(&parse_ndjson(&scan.stdout));
    auto_paths.sort();
    scan_paths.sort();
    assert_eq!(
        auto_paths, scan_paths,
        "auto must match scan without --follow"
    );
    assert!(
        !auto_paths.iter().any(|path| path.contains("linkdir")),
        "{auto_paths:?}"
    );

    // Name query on the index table: strict indexed without --follow.
    for args in [
        vec!["--file", "secret", "--mode", "indexed", "--json", "."],
        vec!["--file", "secret", "--mode", "auto", "--json", "."],
    ] {
        let out = repo.run(&args);
        let records = parse_ndjson(&out.stdout);
        assert!(
            records_of(&records, "file").is_empty(),
            "{args:?} returned a symlinked hit: {:?}",
            result_paths(&records)
        );
    }

    // Fuzzy path-table hits are filtered the same way.
    let out = repo.run(&["--fuzzy", "secret", "--mode", "indexed", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert!(
        records_of(&records, "fuzzy").is_empty(),
        "fuzzy indexed without --follow leaked a symlinked path: {:?}",
        result_paths(&records)
    );

    // Querying WITH --follow against the --follow index may return the file.
    let out = repo.run(&["needle", "--follow", "--mode", "indexed", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths = result_paths(&records);
    assert!(
        paths
            .iter()
            .any(|path| path.contains("linkdir") && path.ends_with("secret.txt")),
        "{paths:?}"
    );
}

/// B1 regression: an explicitly passed PATH is the filtering root. `--mode
/// auto` must match `--mode scan` for directories and single files inside
/// default-skip, hidden, gitignored and sensitive directories.
#[test]
fn explicit_path_inside_excluded_directory_matches_scan() {
    let repo = TempRepo::new();
    repo.mkdir(".git");
    repo.write(".gitignore", "ignored/\n");
    repo.write(".env", "NEEDLE=secret\n");
    repo.write("node_modules/pkg/a.js", "const NEEDLE = 1;\n");
    repo.write(".hidden/sub/x.txt", "NEEDLE hidden\n");
    repo.write("ignored/deep/y.txt", "NEEDLE ignored\n");
    repo.write("vendor/lib.rs", "NEEDLE vendor\n");
    repo.write("src/main.rs", "NEEDLE root\n");
    backdate_tree(repo.root(), 30);
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    // Explicit directories: content, --file and --dir queries.
    let dirs: [(&str, &str, Option<&str>); 4] = [
        ("node_modules", "a.js", Some("pkg")),
        (".hidden", "x.txt", Some("sub")),
        ("ignored", "y.txt", Some("deep")),
        ("vendor", "lib.rs", None),
    ];
    for (dir, file_name, subdir) in dirs {
        compare_modes(&repo, &["NEEDLE", "--json", dir]);
        compare_modes(&repo, &["--file", file_name, "--json", dir]);
        if let Some(subdir) = subdir {
            compare_modes(&repo, &["--dir", subdir, "--json", dir]);
        }
    }

    // Explicit single-file paths inside each excluded directory.
    for file in [
        "node_modules/pkg/a.js",
        ".hidden/sub/x.txt",
        "ignored/deep/y.txt",
        "vendor/lib.rs",
    ] {
        compare_modes(&repo, &["NEEDLE", "--json", file]);
        compare_modes(
            &repo,
            &[
                "--file",
                &file[file.rfind('/').unwrap() + 1..],
                "--json",
                file,
            ],
        );
    }

    // Sanity: the ordinary full-root query still excludes all of them.
    let records = parse_ndjson(
        &repo
            .run(&["NEEDLE", "--mode", "auto", "--json", "."])
            .stdout,
    );
    let paths = result_paths(&records);
    assert_eq!(paths, vec!["src/main.rs".to_string()], "{paths:?}");

    // Explicit sensitive file roots are still rejected by depth-0
    // classification in both scan and auto.
    let scan = repo.run(&["NEEDLE", "--mode", "scan", "--json", ".env"]);
    let auto = repo.run(&["NEEDLE", "--mode", "auto", "--json", ".env"]);
    assert!(records_of(&parse_ndjson(&scan.stdout), "match").is_empty());
    assert!(records_of(&parse_ndjson(&auto.stdout), "match").is_empty());
    assert_eq!(code(&scan), code(&auto));
}
