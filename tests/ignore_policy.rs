//! Ignore-file, hidden, default-skip and symlink policy tests (architecture §4, §13).

mod common;

use std::path::Path;

use common::*;
use seek::policy::{FilterConfig, PathFilter};

#[test]
fn gitignore_respected_without_git_dir() {
    let repo = TempRepo::new();
    // No `.git` directory exists: `.gitignore` still applies (require_git(false)).
    repo.write(".gitignore", "ignored.txt\n*.log\n");
    repo.write("ignored.txt", "needle ignored\n");
    repo.write("app.log", "needle logged\n");
    repo.write("keep.txt", "needle keep\n");

    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["keep.txt"]);
    assert_eq!(summary_of(&records)["results"], 1);

    let text = stdout(&repo.run(&["needle", "."]));
    assert!(!text.contains("ignored.txt"));
    assert!(!text.contains("app.log"));
    assert_summary(&text, 1, "match", "scan");
}

#[test]
fn ancestor_gitignore_outside_git_repo_does_not_leak() {
    // Regression: a `*` rule in a home-directory `.gitignore` must not hide
    // files under a search root that is not inside any git repository.
    let repo = TempRepo::new();
    repo.write("home/.gitignore", "*\n");
    repo.write("home/project/src/a.txt", "needle here\n");

    for args in [
        vec!["needle", "--json", "home/project"],
        vec!["needle", "--json", "home/project/src"],
        vec!["needle", "--threads", "4", "--json", "home/project"],
    ] {
        let out = repo.run(&args);
        assert_eq!(code(&out), 0, "args {args:?} stderr: {}", stderr(&out));
        let records = parse_ndjson(&out.stdout);
        let paths = result_paths(&records);
        assert_eq!(paths.len(), 1, "args {args:?}: {paths:?}");
        assert!(paths[0].ends_with("a.txt"), "args {args:?}: {paths:?}");
    }

    // Searching from inside the project with `.` behaves the same.
    let out = repo.run_in(&repo.path("home/project"), &["needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["src/a.txt"]);
}

#[test]
fn repo_root_gitignore_applies_to_subdirectory_search() {
    let repo = TempRepo::new();
    repo.mkdir(".git");
    repo.write(".gitignore", "ignored.txt\n");
    repo.write("ignored.txt", "needle ignored root\n");
    repo.write("sub/ignored.txt", "needle ignored sub\n");
    repo.write("sub/kept.txt", "needle kept\n");

    let out = repo.run(&["needle", "--json", "sub"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths = result_paths(&records);
    assert_eq!(paths, vec!["sub/kept.txt"]);
}

#[test]
fn ancestor_gitignore_above_repo_root_does_not_leak() {
    let repo = TempRepo::new();
    repo.write("repo-parent/.gitignore", "*\n");
    repo.mkdir("repo-parent/repo/.git");
    repo.write("repo-parent/repo/src/a.txt", "needle here\n");

    let out = repo.run(&["needle", "--json", "repo-parent/repo/src"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths = result_paths(&records);
    assert_eq!(paths.len(), 1);
    assert!(paths[0].ends_with("a.txt"), "paths: {paths:?}");
}

#[test]
fn nested_gitignore_and_negation() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "*.tmp\n!keep.tmp\nroot.tmp\n");
    repo.write("keep.tmp", "needle keep\n");
    repo.write("drop.tmp", "needle drop\n");
    repo.write("root.tmp", "needle root\n");
    repo.write("sub/.gitignore", "nested.txt\n!nested.keep.txt\n");
    repo.write("sub/nested.txt", "needle nested\n");
    repo.write("sub/nested.keep.txt", "needle nested keep\n");
    repo.write("sub/ok.txt", "needle ok\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["keep.tmp", "sub/nested.keep.txt", "sub/ok.txt"]);

    // The nested `.gitignore` only applies inside `sub/`; root `.tmp` negation is unaffected.
    repo.write("nested.txt", "needle at root\n");
    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "keep.tmp",
            "nested.txt",
            "sub/nested.keep.txt",
            "sub/ok.txt"
        ]
    );
}

#[test]
fn dot_ignore_beats_gitignore() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "a.txt\nb.txt\n");
    // `.ignore` has higher precedence than `.gitignore`: its negation re-includes a.txt.
    repo.write(".ignore", "!a.txt\nc.txt\n");
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    repo.write("c.txt", "needle c\n");
    repo.write("d.txt", "needle d\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["a.txt", "d.txt"]);
}

#[test]
fn seekignore_has_highest_precedence() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "c.txt\n");
    repo.write(".ignore", "!b.txt\n");
    // `.seekignore` wins over both `.ignore` and `.gitignore`, for ignores and negations.
    // The comment line contains the query so the `.seekignore` file itself is a hit when visible.
    repo.write(".seekignore", "needle comment\nb.txt\n!c.txt\n");
    repo.write("b.txt", "needle b\n");
    repo.write("c.txt", "needle c\n");
    repo.write("d.txt", "needle d\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["c.txt", "d.txt"]);

    // `.seekignore` itself is hidden: it shows up only with --hidden (and is not sensitive).
    let records = parse_ndjson(&repo.run(&["needle", "--hidden", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec![".seekignore", "c.txt", "d.txt"]);
}

#[test]
fn git_info_exclude_is_respected() {
    let repo = TempRepo::new();
    repo.write(".git/info/exclude", "excluded.txt\n*.secret\n");
    repo.write("excluded.txt", "needle excluded\n");
    repo.write("api.secret", "needle secret\n");
    repo.write("keep.txt", "needle keep\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    assert_eq!(result_paths(&records), vec!["keep.txt"]);

    // `--no-ignore` disables `.git/info/exclude` too.
    let records = parse_ndjson(&repo.run(&["needle", "--no-ignore", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["api.secret", "excluded.txt", "keep.txt"]);
}

#[test]
fn no_ignore_disables_ignore_files_and_default_dirs() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "a.txt\n");
    repo.write(".ignore", "b.txt\n");
    repo.write(".seekignore", "c.txt\n");
    repo.write("a.txt", "needle a\n");
    repo.write("b.txt", "needle b\n");
    repo.write("c.txt", "needle c\n");
    repo.write("d.txt", "needle d\n");
    repo.write("node_modules/pkg/index.js", "needle nm\n");
    repo.write("target/debug/out.txt", "needle target\n");
    repo.write("vendor/lib/x.php", "needle vendor\n");
    repo.write(".hidden.txt", "needle hidden\n");

    // Default: only d.txt.
    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    assert_eq!(result_paths(&records), vec!["d.txt"]);

    // --no-ignore: ignore files and default-skip dirs are disabled, hidden filter stays.
    let records = parse_ndjson(&repo.run(&["needle", "--no-ignore", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "a.txt",
            "b.txt",
            "c.txt",
            "d.txt",
            "node_modules/pkg/index.js",
            "target/debug/out.txt",
            "vendor/lib/x.php",
        ]
    );

    // --no-ignore --hidden also includes the dotfile.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--no-ignore", "--hidden", "--json", "."])
            .stdout,
    );
    assert!(result_paths(&records).contains(&".hidden.txt".to_string()));
}

#[test]
fn hidden_files_and_directories() {
    let repo = TempRepo::new();
    repo.write("visible.txt", "needle visible\n");
    repo.write(".hidden.txt", "needle hidden file\n");
    repo.write(".hiddendir/inside.txt", "needle hidden dir\n");
    repo.write("src/.hidden_deep.txt", "needle hidden deep\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    assert_eq!(result_paths(&records), vec!["visible.txt"]);

    let records = parse_ndjson(&repo.run(&["needle", "--hidden", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            ".hidden.txt",
            ".hiddendir/inside.txt",
            "src/.hidden_deep.txt",
            "visible.txt",
        ]
    );
}

#[test]
fn default_skip_directories_are_pruned() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", "needle src\n");
    let skipped = [
        "node_modules/a/x.js",
        "vendor/a/x.php",
        "target/a/x.json",
        "dist/a/x.js",
        "build/a/x.o",
        "coverage/a/x.html",
        "__pycache__/x.pyc",
        "Pods/Pod.swift",
        "DerivedData/x",
        "obj/x",
        "_build/x",
        "deps/x",
        ".git/config",
        ".hg/store",
        ".svn/entries",
        ".idea/workspace.xml",
        ".vscode/settings.json",
        ".next/x",
        ".venv/x",
    ];
    for rel in skipped {
        repo.write(rel, "needle skipped\n");
    }

    // Only src/main.rs by default (hidden default-skip dirs are hidden as well).
    let out = repo.run(&["needle", "--hidden", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["src/main.rs"]);
    let stats = summary_of(&records);
    assert_eq!(stats["results"], 1);

    // `--hidden` must not un-skip default dirs; `--no-ignore --hidden` does.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--no-ignore", "--hidden", "--json", "."])
            .stdout,
    );
    let paths = result_paths(&records);
    assert_eq!(paths.len(), 1 + skipped.len(), "paths: {paths:?}");
    for rel in skipped {
        assert!(paths.contains(&rel.to_string()), "missing {rel}");
    }
}

#[test]
fn dot_git_is_skipped_even_with_hidden_and_stats_count_pruned() {
    let repo = TempRepo::new();
    repo.write(".git/config", "needle git\n");
    repo.write("node_modules/x.js", "needle nm\n");
    repo.write(".env", "needle env\n");
    repo.write("a.txt", "needle a\n");

    // .git and node_modules are DefaultDir-pruned; .env is Sensitive-pruned (hidden too).
    let out = repo.run(&["needle", "--hidden", "--stats", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["a.txt"]);
    let stats = &summary_of(&records)["stats"];
    assert_eq!(stats["pruned"]["default_dir"], 2);
    assert_eq!(stats["pruned"]["sensitive"], 1);
    assert_eq!(stats["pruned"]["symlink"], 0);
}

#[cfg(unix)]
#[test]
fn symlinks_are_skipped_by_default_and_followed_with_follow() {
    let outside = tempfile::tempdir().expect("outside dir");
    std::fs::write(outside.path().join("target.txt"), "needle target\n").unwrap();
    std::fs::create_dir_all(outside.path().join("dir")).unwrap();
    std::fs::write(outside.path().join("dir/inner.txt"), "needle inner\n").unwrap();

    let repo = TempRepo::new();
    repo.write("local.txt", "needle local\n");
    repo.symlink("link.txt", outside.path().join("target.txt"));
    repo.symlink("linkdir", outside.path());
    repo.symlink("broken.txt", outside.path().join("missing.txt"));

    // Default: symlinks are pruned; the broken symlink does not warn or crash.
    let out = repo.run(&["needle", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["local.txt"]);
    let stats = &summary_of(&records)["stats"];
    let _ = stats;

    // With --follow both the file and directory symlinks are traversed.
    let out = repo.run(&["needle", "--follow", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "link.txt",
            "linkdir/dir/inner.txt",
            "linkdir/target.txt",
            "local.txt"
        ]
    );

    // `--dir` with symlinked directory.
    let out = repo.run(&["--dir", "linkdir", "."]);
    assert_eq!(code(&out), 1);
    let out = repo.run(&["--dir", "linkdir", "--follow", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("linkdir/\n"));

    // Pruned symlink counter via --stats.
    let out = repo.run(&["needle", "--stats", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    let stats = &summary_of(&records)["stats"];
    assert!(stats["pruned"]["symlink"].as_u64().unwrap() >= 2);
}

#[cfg(unix)]
#[test]
fn symlink_loop_with_follow_terminates() {
    let repo = TempRepo::new();
    repo.write("a/needle.txt", "needle\n");
    repo.symlink("a/loop", repo.root());

    let out = repo.run(&["needle", "--follow", "--threads", "2", "--json", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    let paths = result_paths(&records);
    assert!(
        paths.contains(&"a/needle.txt".to_string()),
        "paths: {paths:?}"
    );
    // The loop entry itself must not recurse endlessly.
    assert!(paths.len() < 10, "unexpected loop expansion: {paths:?}");
}

#[test]
fn path_filter_matches_walker_policy() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "*.log\n");
    repo.write(".seekignore", "secret/\n");
    repo.write("src/.gitignore", "local.txt\n");
    repo.write("keep.txt", "x\n");
    repo.write("app.log", "x\n");
    repo.write("src/main.rs", "x\n");
    repo.write("src/local.txt", "x\n");
    repo.write("secret/x.txt", "x\n");
    repo.write(".env", "x\n");
    repo.write(".hidden", "x\n");
    repo.write("node_modules/x.js", "x\n");

    let cfg = FilterConfig::default();
    let mut filter = PathFilter::new(repo.root(), &cfg).unwrap();
    assert!(filter.allows(Path::new("keep.txt"), false));
    assert!(filter.allows(Path::new("src/main.rs"), false));
    assert!(!filter.allows(Path::new("app.log"), false));
    assert!(!filter.allows(Path::new("src/local.txt"), false));
    assert!(!filter.allows(Path::new("secret/x.txt"), false));
    assert!(!filter.allows(Path::new("secret"), true));
    assert!(!filter.allows(Path::new(".env"), false));
    assert!(!filter.allows(Path::new(".hidden"), false));
    assert!(!filter.allows(Path::new("node_modules"), true));
    assert!(!filter.allows(Path::new("node_modules/x.js"), false));

    // Per-thread clones behave identically.
    let mut clone = filter.clone_for_thread();
    assert!(clone.allows(Path::new("src/main.rs"), false));
    assert!(!clone.allows(Path::new("app.log"), false));
    assert!(!clone.allows(Path::new("secret/x.txt"), false));

    // --no-ignore: ignore files and default dirs are off; sensitive/hidden still apply.
    let cfg = FilterConfig {
        no_ignore: true,
        ..FilterConfig::default()
    };
    let mut filter = PathFilter::new(repo.root(), &cfg).unwrap();
    assert!(filter.allows(Path::new("app.log"), false));
    assert!(filter.allows(Path::new("secret/x.txt"), false));
    assert!(filter.allows(Path::new("node_modules/x.js"), false));
    assert!(!filter.allows(Path::new(".hidden"), false));
    assert!(!filter.allows(Path::new(".env"), false));

    // --hidden --include-sensitive: hidden and sensitive files are allowed.
    let cfg = FilterConfig {
        hidden: true,
        include_sensitive: true,
        ..FilterConfig::default()
    };
    let mut filter = PathFilter::new(repo.root(), &cfg).unwrap();
    assert!(filter.allows(Path::new(".hidden"), false));
    assert!(filter.allows(Path::new(".env"), false));
    assert!(!filter.allows(Path::new("app.log"), false));
    assert!(!filter.allows(Path::new("node_modules/x.js"), false));
    // Default-skip dirs remain pruned even with --hidden.
    assert!(!filter.allows(Path::new("node_modules"), true));
}

#[test]
fn path_filter_matches_walker_parent_semantics() {
    let cfg = FilterConfig::default();

    // Leaked-parent layout: an ancestor `.gitignore` of `*` outside any repo
    // must not filter paths.
    let leaked = TempRepo::new();
    leaked.write("home/.gitignore", "*\n");
    leaked.write("home/project/src/a.txt", "needle\n");
    let mut filter = PathFilter::new(&leaked.path("home/project"), &cfg).unwrap();
    assert!(filter.allows(Path::new("src/a.txt"), false));
    assert!(filter.allows(Path::new("src"), true));
    assert!(
        filter
            .clone_for_thread()
            .allows(Path::new("src/a.txt"), false)
    );

    // Git repo layout: the repo-root `.gitignore` applies inside `sub/`.
    let repo = TempRepo::new();
    repo.mkdir(".git");
    repo.write(".gitignore", "ignored.txt\n");
    repo.write("sub/ignored.txt", "needle\n");
    repo.write("sub/kept.txt", "needle\n");
    let mut filter = PathFilter::new(&repo.path("sub"), &cfg).unwrap();
    assert!(!filter.allows(Path::new("ignored.txt"), false));
    assert!(filter.allows(Path::new("kept.txt"), false));
}
