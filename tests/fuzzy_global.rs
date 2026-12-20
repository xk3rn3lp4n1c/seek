//! Fuzzy path search and global multi-workspace tests (architecture §7, §13).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::*;
use seek::storage::RootId;
use serde_json::Value;

fn seek(data_dir: &Path, cwd: &Path, args: &[&str]) -> Output {
    run_seek_with(data_dir, cwd, args, &[])
}

fn selected_chars(path: &str, positions: &[u32]) -> String {
    let chars: Vec<char> = path.chars().collect();
    positions
        .iter()
        .map(|&index| {
            *chars
                .get(index as usize)
                .unwrap_or_else(|| panic!("position {index} out of range for {path:?}"))
        })
        .collect::<String>()
        .to_lowercase()
}

fn fuzzy_records(records: &[Value]) -> Vec<&Value> {
    records_of(records, "fuzzy")
}

fn assert_rank_order(records: &[Value]) {
    let hits = fuzzy_records(records);
    for pair in hits.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let score_a = a["score"].as_u64().unwrap();
        let score_b = b["score"].as_u64().unwrap();
        if score_a == score_b {
            let path_a = a["path"].as_str().unwrap();
            let path_b = b["path"].as_str().unwrap();
            assert!(
                (path_a.len(), path_a.as_bytes()) <= (path_b.len(), path_b.as_bytes()),
                "tie-break violated: {path_a:?} before {path_b:?}"
            );
        } else {
            assert!(
                score_a > score_b,
                "scores not descending: {score_a} < {score_b}"
            );
        }
    }
}

fn fuzzy_repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write(
        "app/Http/Controllers/UserController.php",
        "<?php class UserController {}\n",
    );
    repo.write(
        "app/Http/Controllers/TicketController.php",
        "<?php class TicketController {}\n",
    );
    repo.write("src/main.rs", "fn main() {}\n");
    repo.write("src/lib.rs", "pub fn lib() {}\n");
    repo.write("src/util/helpers.rs", "pub fn helper() {}\n");
    repo
}

#[test]
fn fuzzy_ranking_positions_targets_and_positions_are_unicode_scalar_indices() {
    let repo = fuzzy_repo();

    // Fuzzy path (scan source before any index exists).
    let out = repo.run(&["--fuzzy", "usrcontrlr", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let hits = fuzzy_records(&records);
    assert!(!hits.is_empty());
    let top = hits[0];
    assert_eq!(top["type"], "fuzzy");
    assert!(
        top["path"]
            .as_str()
            .unwrap()
            .ends_with("UserController.php"),
        "top hit: {}",
        top["path"]
    );
    assert_eq!(top["is_dir"], false);
    assert_eq!(top["root"], repo.root().to_string_lossy().as_ref());
    assert!(top["root_id"].is_null());
    assert!(
        top["abs_path"]
            .as_str()
            .unwrap()
            .starts_with(repo.root().to_string_lossy().as_ref())
    );
    // Positions are ascending Unicode-scalar indices that spell the needle.
    let path = top["path"].as_str().unwrap();
    let positions: Vec<u32> = top["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_u64().unwrap() as u32)
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(selected_chars(path, &positions), "usrcontrlr");
    for hit in &hits {
        let positions: Vec<u32> = hit["positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(
            selected_chars(hit["path"].as_str().unwrap(), &positions),
            "usrcontrlr"
        );
    }
    assert_rank_order(&records);
    let summary = summary_of(&records);
    assert_eq!(summary["query"]["target"], "fuzzy");
    assert_eq!(summary["mode"], "scan");
    assert_eq!(summary["freshness"], "live");
    assert_eq!(summary["roots"][0]["strategy"], "scan");

    // Case-insensitive always for fuzzy: mixed case needle matches the same.
    let out = repo.run(&["--fuzzy", "UsRCoNtRlR", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert!(fuzzy_records(&records).iter().any(|hit| {
        hit["path"]
            .as_str()
            .unwrap()
            .ends_with("UserController.php")
    }));

    // Multi-atom pattern.
    let out = repo.run(&["--fuzzy", "tctrl usr", "--json", "."]);
    assert_eq!(code(&out), 0);

    // Fuzzy file: basenames only, positions are scalar indices into display path.
    let out = repo.run(&["--fuzzy", "--file", "controller", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let hits = fuzzy_records(&records);
    assert_eq!(hits.len(), 2, "two controller files: {hits:?}");
    for hit in &hits {
        assert_eq!(hit["is_dir"], false);
        let path = hit["path"].as_str().unwrap();
        assert!(path.ends_with("Controller.php"), "{path}");
        let positions: Vec<u32> = hit["positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(selected_chars(path, &positions), "controller");
    }
    assert_eq!(summary_of(&records)["query"]["target"], "fuzzy_file");
    assert_rank_order(&records);

    // Fuzzy dir: directories only; display path has no trailing slash in JSON.
    let out = repo.run(&["--fuzzy", "--dir", "controllers", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let hits = fuzzy_records(&records);
    assert_eq!(hits.len(), 1);
    let hit = hits[0];
    assert_eq!(hit["is_dir"], true);
    assert_eq!(hit["path"], "app/Http/Controllers");
    let positions: Vec<u32> = hit["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_u64().unwrap() as u32)
        .collect();
    assert_eq!(
        selected_chars("app/Http/Controllers", &positions),
        "controllers"
    );
    assert_eq!(summary_of(&records)["query"]["target"], "fuzzy_dir");

    // Text output: directories get a trailing slash.
    let out = repo.run(&["--fuzzy", "--dir", "controllers", "."]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert_eq!(text.lines().next(), Some("app/Http/Controllers/"));
    assert_summary(&text, 1, "paths", "scan");

    // Directory basename matching, not the whole path for --dir/--file.
    let out = repo.run(&["--fuzzy", "--dir", "http", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(fuzzy_records(&records).len(), 1);
    assert_eq!(fuzzy_records(&records)[0]["path"], "app/Http");

    // --ext filters files for --fuzzy --file (and --fuzzy path).
    let out = repo.run(&["--fuzzy", "--file", "rs", "--ext", "rs", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let rs_hits = fuzzy_records(&records);
    assert!(!rs_hits.is_empty());
    for hit in &rs_hits {
        assert!(hit["path"].as_str().unwrap().ends_with(".rs"), "{hit}");
    }
    let out = repo.run(&["--fuzzy", "--file", "main", "--ext", "php", "--json", "."]);
    assert_eq!(code(&out), 1);
    let records = parse_ndjson(&out.stdout);
    assert!(fuzzy_records(&records).is_empty());
    assert_eq!(summary_of(&records)["results"], 0);
}

#[test]
fn fuzzy_default_limit_100_and_limit_zero_unlimited() {
    let repo = TempRepo::new();
    for i in 0..105 {
        repo.write(&format!("f_{i:03}.txt"), "content\n");
    }
    let out = repo.run(&["--fuzzy", "f", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(fuzzy_records(&records).len(), 100);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 100);
    assert_eq!(summary["limit_reached"], true);
    assert_rank_order(&records);

    let out = repo.run(&["--fuzzy", "--limit", "0", "--json", "f", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(fuzzy_records(&records).len(), 105);
    let summary = summary_of(&records);
    assert_eq!(summary["results"], 105);
    assert_eq!(summary["limit_reached"], false);
    assert_rank_order(&records);

    let out = repo.run(&["--fuzzy", "--limit", "3", "--json", "f", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(fuzzy_records(&records).len(), 3);
    assert_eq!(summary_of(&records)["limit_reached"], true);
}

#[test]
fn fuzzy_path_table_vs_scan_and_strict_mode_requirements() {
    let repo = TempRepo::new();
    repo.write(
        "app/Http/Controllers/UserController.php",
        "<?php class UserController {}\n",
    );
    repo.write(
        "app/Http/Controllers/TicketController.php",
        "<?php class TicketController {}\n",
    );

    // Unindexed: auto/scans walk; strict indexed requires an enrolled root.
    let out = repo.run(&["--fuzzy", "usrcontrlr", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(summary_of(&records)["mode"], "scan");
    assert_eq!(summary_of(&records)["freshness"], "live");
    assert!(summary_of(&records)["snapshot"].is_null());
    let out = repo.run(&["--fuzzy", "--mode", "indexed", "usrcontrlr", "."]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("--mode indexed requires an indexed root"),
        "{}",
        stderr(&out)
    );

    // Index the root: fuzzy uses the path table and reports indexed + snapshot.
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    for mode in ["indexed", "auto"] {
        let out = repo.run(&["--fuzzy", "--mode", mode, "usrcontrlr", "--json", "."]);
        assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
        let records = parse_ndjson(&out.stdout);
        let summary = summary_of(&records);
        assert_eq!(summary["mode"], "indexed", "mode={mode}");
        assert_eq!(summary["freshness"], "snapshot", "mode={mode}");
        assert_eq!(summary["snapshot"]["generation"], 1);
        assert_eq!(summary["roots"][0]["strategy"], "indexed");
        assert_eq!(summary["roots"][0]["generation"], 1);
        let hits = fuzzy_records(&records);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["path"], "app/Http/Controllers/UserController.php");
        assert_eq!(
            hits[0]["root_id"],
            RootId::from_path(repo.root()).to_hex().as_str()
        );
        let positions: Vec<u32> = hits[0]["positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(
            selected_chars(hits[0]["path"].as_str().unwrap(), &positions),
            "usrcontrlr"
        );
    }

    // New file after the build: scan sees it; table-backed auto/indexed do not
    // reconcile (fuzzy is heuristic, no false-negative requirement).
    repo.write(
        "app/Http/Controllers/DeployController.php",
        "<?php class DeployController {}\n",
    );
    let scan = parse_ndjson(
        &repo
            .run(&[
                "--fuzzy",
                "--file",
                "controller",
                "--mode",
                "scan",
                "--json",
                ".",
            ])
            .stdout,
    );
    let scan_paths: Vec<String> = fuzzy_records(&scan)
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        scan_paths
            .iter()
            .any(|p| p.ends_with("DeployController.php"))
    );
    for mode in ["auto", "indexed"] {
        let records = parse_ndjson(
            &repo
                .run(&[
                    "--fuzzy",
                    "--file",
                    "controller",
                    "--mode",
                    mode,
                    "--json",
                    ".",
                ])
                .stdout,
        );
        let paths: Vec<String> = fuzzy_records(&records)
            .iter()
            .map(|hit| hit["path"].as_str().unwrap().to_string())
            .collect();
        assert!(
            paths.iter().all(|p| !p.ends_with("DeployController.php")),
            "mode={mode} should use the table without reconcile: {paths:?}"
        );
    }

    // Policy compatibility is enforced for strict fuzzy indexed queries.
    let out = repo.run(&[
        "--fuzzy",
        "--hidden",
        "--mode",
        "indexed",
        "usrcontrlr",
        ".",
    ]);
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("was built without hidden files"),
        "{}",
        stderr(&out)
    );

    // Corrupt index: auto falls back to a scan with a warning; strict errors.
    let id = RootId::from_path(repo.root()).to_hex();
    let meta = repo
        .data_dir()
        .join("roots")
        .join(&id)
        .join("gen-0000000001")
        .join("meta.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
    value["schema_version"] = serde_json::json!(2);
    fs::write(&meta, serde_json::to_vec(&value).unwrap()).unwrap();

    let out = repo.run(&["--fuzzy", "--mode", "auto", "usrcontrlr", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("falling back to direct scan"));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(summary_of(&records)["mode"], "scan");
    assert_eq!(summary_of(&records)["freshness"], "live");
    assert_eq!(fuzzy_records(&records).len(), 1);

    let out = repo.run(&["--fuzzy", "--mode", "indexed", "usrcontrlr", "."]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("incompatible"), "{}", stderr(&out));
    assert!(stderr(&out).contains("seek index rebuild"));
}

struct Workspace {
    _workspace: tempfile::TempDir,
    data_dir: tempfile::TempDir,
    ws: PathBuf,
    root_a: PathBuf,
    root_b: PathBuf,
    id_a: String,
    id_b: String,
}

fn workspace() -> Workspace {
    let workspace_dir = tempfile::tempdir().unwrap();
    let ws = workspace_dir.path().canonicalize().unwrap();
    let data_dir = tempfile::tempdir().unwrap();
    let root_a = ws.join("a").join("app");
    let root_b = ws.join("b").join("app");
    fs::create_dir_all(root_a.join("src")).unwrap();
    fs::create_dir_all(root_b.join("src")).unwrap();
    fs::write(
        root_a.join("src/UserController.php"),
        "COMMON alpha\n<?php class UserController {}\n",
    )
    .unwrap();
    fs::write(root_a.join("README.md"), "COMMON readme\n").unwrap();
    fs::write(
        root_b.join("src/DeployController.php"),
        "COMMON beta\n<?php class DeployController {}\n",
    )
    .unwrap();
    let root_a = root_a.canonicalize().unwrap();
    let root_b = root_b.canonicalize().unwrap();
    let id_a = RootId::from_path(&root_a).to_hex();
    let id_b = RootId::from_path(&root_b).to_hex();
    Workspace {
        _workspace: workspace_dir,
        data_dir,
        ws,
        root_a,
        root_b,
        id_a,
        id_b,
    }
}

impl Workspace {
    fn add_both(&self) {
        let out = seek(
            self.data_dir.path(),
            &self.ws,
            &[
                "index",
                "add",
                &self.root_a.to_string_lossy(),
                &self.root_b.to_string_lossy(),
            ],
        );
        assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
        assert_eq!(stdout(&out).lines().count(), 2);
    }

    fn run(&self, args: &[&str]) -> Output {
        seek(self.data_dir.path(), &self.ws, args)
    }
}

fn normalized_paths(records: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = records
        .iter()
        .filter(|record| record["type"] != "summary")
        .map(|record| {
            let mut record = record.clone();
            if let Some(object) = record.as_object_mut() {
                object.remove("source");
            }
            serde_json::to_string(&record).unwrap()
        })
        .collect();
    out.sort();
    out
}

#[test]
fn global_content_fuzzy_prefixes_json_and_per_root_strategies() {
    let ws = workspace();
    ws.add_both();

    // Strict indexed global content: both roots valid → indexed snapshot.
    let records = parse_ndjson(
        &ws.run(&["--global", "--mode", "indexed", "COMMON", "--json"])
            .stdout,
    );
    let hits = records_of(&records, "match");
    assert_eq!(hits.len(), 3, "hits: {hits:?}");
    let mut paths: Vec<String> = hits
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "a/app/README.md",
            "a/app/src/UserController.php",
            "b/app/src/DeployController.php"
        ]
    );
    for hit in &hits {
        assert_eq!(hit["source"], "index");
        let path = hit["path"].as_str().unwrap();
        if path.starts_with("a/app/") {
            assert_eq!(hit["root"], ws.root_a.to_string_lossy().as_ref());
            assert_eq!(hit["root_id"], ws.id_a.as_str());
            assert!(
                hit["abs_path"]
                    .as_str()
                    .unwrap()
                    .starts_with(ws.root_a.to_string_lossy().as_ref())
            );
        } else {
            assert_eq!(hit["root"], ws.root_b.to_string_lossy().as_ref());
            assert_eq!(hit["root_id"], ws.id_b.as_str());
        }
    }
    let summary = summary_of(&records);
    assert_eq!(summary["mode"], "indexed");
    assert_eq!(summary["freshness"], "snapshot");
    assert_eq!(summary["snapshot"]["generation"], 1);
    assert_eq!(summary["query"]["global"], true);
    let roots = summary["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 2);
    for root in roots {
        assert_eq!(root["strategy"], "indexed");
        assert_eq!(root["generation"], 1);
        assert!(root["root_id"].is_string());
    }

    // Global auto (indexed+scan) equals global scan for content.
    let scan = parse_ndjson(
        &ws.run(&["--global", "--mode", "scan", "COMMON", "--json"])
            .stdout,
    );
    let auto = parse_ndjson(
        &ws.run(&["--global", "--mode", "auto", "COMMON", "--json"])
            .stdout,
    );
    assert_eq!(normalized_paths(&scan), normalized_paths(&auto));
    let auto_summary = summary_of(&auto);
    assert_eq!(auto_summary["mode"], "indexed+scan");
    assert_eq!(auto_summary["freshness"], "live");
    let auto_roots = auto_summary["roots"].as_array().unwrap();
    assert_eq!(auto_roots.len(), 2);
    for root in auto_roots {
        assert_eq!(root["strategy"], "indexed+scan");
        assert!(root["reconcile"].is_object());
    }

    // Global fuzzy uses root-prefixed haystacks and the path table.
    let records = parse_ndjson(
        &ws.run(&[
            "--global", "--fuzzy", "--mode", "indexed", "contrlr", "--json",
        ])
        .stdout,
    );
    let hits = fuzzy_records(&records);
    let mut paths: Vec<String> = hits
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "a/app/src/UserController.php",
            "b/app/src/DeployController.php"
        ]
    );
    for hit in &hits {
        let positions: Vec<u32> = hit["positions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(
            selected_chars(hit["path"].as_str().unwrap(), &positions),
            "contrlr"
        );
        assert!(hit["root_id"].is_string());
    }
    let summary = summary_of(&records);
    assert_eq!(summary["mode"], "indexed");
    assert_eq!(summary["freshness"], "snapshot");
    assert_eq!(summary["query"]["global"], true);
    let roots = summary["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 2);
    assert!(roots.iter().all(|root| root["strategy"] == "indexed"));

    // Global fuzzy scan walks both roots with the same prefixes.
    let scan = parse_ndjson(
        &ws.run(&["--global", "--fuzzy", "--mode", "scan", "contrlr", "--json"])
            .stdout,
    );
    let scan_paths: Vec<String> = fuzzy_records(&scan)
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(scan_paths.len(), 2);
    for path in &paths {
        assert!(
            scan_paths.contains(path),
            "missing {path} in {scan_paths:?}"
        );
    }
    assert_eq!(summary_of(&scan)["mode"], "scan");

    // Global conflicts with PATH arguments.
    let out = ws.run(&["--global", "COMMON", "."]);
    assert_eq!(code(&out), 2);
}

#[test]
fn global_missing_root_warns_and_strict_indexed_requires_all_valid() {
    let ws = workspace();
    ws.add_both();

    // Remove one root's generation: strict indexed --global fails listing it,
    // while auto uses per-root strategies (indexed+scan for A, scan for B).
    let gen_b = ws
        .data_dir
        .path()
        .join("roots")
        .join(&ws.id_b)
        .join("gen-0000000001");
    let backup = ws.ws.join("gen_b_backup");
    fs::rename(&gen_b, &backup).unwrap();

    let out = ws.run(&["--global", "--mode", "indexed", "COMMON", "--json"]);
    assert_eq!(code(&out), 2);
    let err = stderr(&out);
    assert!(
        err.contains(&format!("index for {} is", ws.root_b.display())),
        "stderr: {err}"
    );
    assert!(err.contains("seek index rebuild"), "stderr: {err}");
    // The healthy root is not listed as an offender.
    assert!(!err.contains(&format!("index for {} is", ws.root_a.display())));

    let records = parse_ndjson(
        &ws.run(&["--global", "--mode", "auto", "COMMON", "--json"])
            .stdout,
    );
    let summary = summary_of(&records);
    assert_eq!(summary["mode"], "indexed+scan");
    assert_eq!(summary["freshness"], "live");
    let roots = summary["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 2);
    let root_a = roots
        .iter()
        .find(|root| root["path"] == ws.root_a.to_string_lossy().as_ref())
        .unwrap();
    let root_b = roots
        .iter()
        .find(|root| root["path"] == ws.root_b.to_string_lossy().as_ref())
        .unwrap();
    assert_eq!(root_a["strategy"], "indexed+scan");
    assert!(root_a["reconcile"].is_object());
    assert_eq!(root_b["strategy"], "scan");
    assert!(root_b["generation"].is_null());
    assert!(root_b["reconcile"].is_null());
    // Results still include both roots.
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.contains(&"b/app/src/DeployController.php".to_string()),
        "{paths:?}"
    );
    assert!(paths.contains(&"a/app/README.md".to_string()), "{paths:?}");

    // Restore generation B for the missing-root disk tests below.
    fs::rename(&backup, &gen_b).unwrap();

    // Delete root B's directory from disk: scan warns and skips that root.
    let moved_root_b = ws.ws.join("b_gone");
    fs::rename(&ws.root_b, &moved_root_b).unwrap();
    let out = ws.run(&["--global", "--mode", "scan", "COMMON", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "root '{}' is missing on disk (skipped)",
            ws.root_b.display()
        )),
        "stderr: {err}"
    );
    let records = parse_ndjson(&out.stdout);
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.iter().all(|path| path.starts_with("a/app/")),
        "{paths:?}"
    );
    assert!(!paths.is_empty());

    // Fuzzy scan with a missing root also warns and continues.
    let out = ws.run(&["--global", "--fuzzy", "--mode", "scan", "contrlr", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains(&format!(
            "root '{}' is missing on disk (skipped)",
            ws.root_b.display()
        )),
        "stderr: {}",
        stderr(&out)
    );
    let records = parse_ndjson(&out.stdout);
    let paths: Vec<String> = fuzzy_records(&records)
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(paths, vec!["a/app/src/UserController.php"]);

    // Auto mode with a valid index for a root whose directory is gone still
    // reports the warning and returns verified/live results for the other root.
    let out = ws.run(&["--global", "--mode", "auto", "COMMON", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("is missing on disk (skipped)"),
        "stderr: {}",
        stderr(&out)
    );
    let records = parse_ndjson(&out.stdout);
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.iter().all(|path| path.starts_with("a/app/")),
        "{paths:?}"
    );

    // Strict indexed global with a missing directory but intact index: strict
    // snapshot only returns verified hits (root B's files are gone).
    let out = ws.run(&["--global", "--mode", "indexed", "COMMON", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths: Vec<String> = records_of(&records, "match")
        .iter()
        .map(|hit| hit["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        paths.iter().all(|path| path.starts_with("a/app/")),
        "{paths:?}"
    );
    assert_eq!(summary_of(&records)["freshness"], "snapshot");
    assert_eq!(summary_of(&records)["mode"], "indexed");
}

#[cfg(unix)]
#[test]
fn fuzzy_json_positions_index_into_escaped_path() {
    let repo = TempRepo::new();
    // Control character before the matched letters forces escaping to expand
    // the path (`\x1B`), shifting all later scalar indices.
    repo.write("a\x1bneedle.txt", "needle\n");

    let out = repo.run(&["--fuzzy", "needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let hits = fuzzy_records(&records);
    assert_eq!(hits.len(), 1, "{hits:?}");
    let hit = hits[0];
    let path = hit["path"].as_str().unwrap();
    assert_eq!(path, "a\\x1Bneedle.txt");
    let positions: Vec<u32> = hit["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_u64().unwrap() as u32)
        .collect();
    assert!(!positions.is_empty());
    let chars: Vec<char> = path.chars().collect();
    assert!(
        positions
            .iter()
            .all(|&index| (index as usize) < chars.len()),
        "positions {positions:?} must index into escaped path {path:?}"
    );
    assert_eq!(
        selected_chars(path, &positions),
        "needle",
        "positions {positions:?} should select the matched letters in the escaped path {path:?}"
    );
    // The first match position is after the 5-char `a\x1B` prefix (raw index 2).
    assert_eq!(positions[0], 5, "positions: {positions:?}");
}

/// NB9 regression: multi-root strict-indexed runs on different generations do
/// not report a single global snapshot record; freshness stays `snapshot`,
/// `snapshot` is null and the text summary omits the snapshot segment while
/// per-root generation data remains in `roots[]`.
#[test]
fn global_indexed_multi_root_differing_generations_omits_global_snapshot() {
    let ws = workspace();
    ws.add_both();
    let out = ws.run(&["index", "rebuild", ws.root_b.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));

    let records = parse_ndjson(
        &ws.run(&["--global", "--mode", "indexed", "COMMON", "--json"])
            .stdout,
    );
    let summary = summary_of(&records);
    assert_eq!(summary["mode"], "indexed");
    assert_eq!(summary["freshness"], "snapshot");
    assert!(
        summary["snapshot"].is_null(),
        "differing generations must not report one global snapshot: {summary}"
    );
    let roots = summary["roots"].as_array().unwrap();
    let mut generations: Vec<u64> = roots
        .iter()
        .map(|root| root["generation"].as_u64().unwrap())
        .collect();
    generations.sort_unstable();
    assert_eq!(generations, vec![1, 2], "{summary}");

    // Same generation on every root still reports the snapshot record.
    let out = ws.run(&["index", "rebuild", ws.root_a.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(
        &ws.run(&["--global", "--mode", "indexed", "COMMON", "--json"])
            .stdout,
    );
    let summary = summary_of(&records);
    assert_eq!(summary["freshness"], "snapshot");
    assert_eq!(summary["snapshot"]["generation"], 2, "{summary}");

    // Text summary omits the snapshot segment when generations differ.
    let out = ws.run(&["index", "rebuild", ws.root_b.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&ws.run(&["--global", "--mode", "indexed", "COMMON"]));
    let summary_line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap();
    assert!(summary_line.contains(" | indexed | "), "{summary_line}");
    assert!(!summary_line.contains("snapshot:"), "{summary_line}");
}
