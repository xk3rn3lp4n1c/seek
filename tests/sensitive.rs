//! Sensitive-path policy tests (architecture §10, §13).

mod common;

use common::*;

const SENSITIVE_WARNING: &str = "seek: warning: --include-sensitive: searching files normally excluded (.env*, *.pem, *.key, id_rsa*, .ssh/, …); results may contain secrets";

#[test]
fn env_files_are_skipped_except_templates() {
    let repo = TempRepo::new();
    for name in [".env", ".env.local"] {
        repo.write(name, "needle secret\n");
    }
    for name in [
        ".env.example",
        ".env.sample",
        ".env.template",
        ".env.dist",
        ".env.defaults",
    ] {
        repo.write(name, "needle template\n");
    }

    // All `.env*` files are hidden: without --hidden nothing is matched.
    let out = repo.run(&["needle", "--hidden", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let out_default = repo.run(&["needle", "."]);
    assert_eq!(code(&out_default), 1, "dotfiles are hidden by default");

    // --hidden exposes dotfiles, but .env / .env.local stay excluded as sensitive.
    let records = parse_ndjson(&repo.run(&["needle", "--hidden", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            ".env.defaults",
            ".env.dist",
            ".env.example",
            ".env.sample",
            ".env.template",
        ]
    );

    // --include-sensitive re-enables the skipped .env files (and warns once).
    let out = repo.run(&["needle", "--hidden", "--include-sensitive", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(
        paths,
        vec![
            ".env",
            ".env.defaults",
            ".env.dist",
            ".env.example",
            ".env.local",
            ".env.sample",
            ".env.template",
        ]
    );
    assert_eq!(stderr(&out), format!("{SENSITIVE_WARNING}\n"));
}

#[test]
fn ssh_and_key_files_with_pub_exception() {
    let repo = TempRepo::new();
    // Non-hidden directory so the default (hidden-off) run sees the key files.
    repo.write("keys/id_rsa", "needle private\n");
    repo.write("keys/id_rsa.pub", "needle public\n");
    repo.write("keys/id_ed25519", "needle private\n");
    repo.write("keys/id_ed25519.pub", "needle public\n");
    repo.write("keys/id_dsa", "needle private\n");
    repo.write("keys/id_ecdsa", "needle private\n");
    repo.write("keys/id_rsa_backup", "needle private\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec!["keys/id_ed25519.pub", "keys/id_rsa.pub"]);

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--include-sensitive", "--json", "."])
            .stdout,
    );
    assert_eq!(result_paths(&records).len(), 7);
}

#[test]
fn certificate_and_credential_files_are_skipped() {
    let repo = TempRepo::new();
    let sensitive = [
        "creds/server.pem",
        "creds/tls.key",
        "creds/bundle.p12",
        "creds/bundle.pfx",
        "creds/store.jks",
        "creds/store.keystore",
        "creds/vault.kdbx",
        "creds/putty.ppk",
        "creds/credentials",
        "creds/credentials.json",
        "creds/credentials.yml",
        "creds/credentials.yaml",
        "creds/secrets.yml",
        "creds/secrets.yaml",
        "creds/secrets.json",
        "creds/service-account.json",
    ];
    for rel in sensitive {
        repo.write(rel, "needle secret\n");
    }
    repo.write("creds/keep.txt", "needle keep\n");

    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    assert_eq!(result_paths(&records), vec!["creds/keep.txt"]);

    let records = parse_ndjson(
        &repo
            .run(&["needle", "--include-sensitive", "--json", "."])
            .stdout,
    );
    assert_eq!(result_paths(&records).len(), sensitive.len() + 1);

    // Dotfile credential stores need --hidden to even be considered, then stay sensitive.
    for name in [
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".htpasswd",
        ".pgpass",
        ".my.cnf",
    ] {
        repo.write(name, "needle dot secret\n");
    }
    repo.write(".bash_history", "needle history\n");
    repo.write(".git-credentials", "needle git\n");
    let out = repo.run(&["needle", "--hidden", "."]);
    assert_eq!(
        stdout(&out).lines().filter(|l| l.starts_with('.')).count(),
        0,
        "{}",
        stdout(&out)
    );
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--hidden", "--include-sensitive", "--json", "."])
            .stdout,
    );
    for name in [
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".htpasswd",
        ".pgpass",
        ".my.cnf",
        ".bash_history",
        ".git-credentials",
    ] {
        assert!(
            result_paths(&records).contains(&name.to_string()),
            "missing {name}"
        );
    }
}

#[test]
fn sensitive_directories_are_pruned_regardless_of_hidden_or_no_ignore() {
    let repo = TempRepo::new();
    // Case-insensitive filesystems cannot hold both `Keychains` and `keychains`.
    let case_sensitive = fs_is_case_sensitive(repo.root());
    repo.write(".ssh/id_rsa", "needle key\n");
    repo.write(".ssh/config", "needle config\n");
    repo.write(".ssh/known_hosts", "needle hosts\n");
    repo.write(".aws/credentials", "needle aws\n");
    repo.write(".gnupg/secring.gpg", "needle gpg\n");
    repo.write("Keychains/login.keychain-db", "needle keychain\n");
    if case_sensitive {
        repo.write("keychains/notes.txt", "needle lowercase\n");
    }
    repo.write("normal/other.txt", "needle normal\n");

    let mut expected_default = vec!["normal/other.txt".to_string()];
    if case_sensitive {
        expected_default.push("keychains/notes.txt".to_string());
        expected_default.sort();
    }

    // Default: hidden dirs are skipped, `Keychains` is sensitive-pruned.
    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    let paths = result_paths(&records);
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(sorted, expected_default);

    // --hidden exposes dotfiles but not sensitive directories.
    let records = parse_ndjson(&repo.run(&["needle", "--hidden", "--json", "."]).stdout);
    let mut sorted = result_paths(&records);
    sorted.sort();
    assert_eq!(sorted, expected_default);

    // --no-ignore does not disable the sensitive denylist.
    let records = parse_ndjson(
        &repo
            .run(&["needle", "--hidden", "--no-ignore", "--json", "."])
            .stdout,
    );
    let mut sorted = result_paths(&records);
    sorted.sort();
    assert_eq!(sorted, expected_default);

    // --include-sensitive re-enables sensitive dirs and files.
    let out = repo.run(&["needle", "--hidden", "--include-sensitive", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    let mut sorted = result_paths(&records);
    sorted.sort();
    let mut expected = vec![
        ".aws/credentials".to_string(),
        ".gnupg/secring.gpg".to_string(),
        ".ssh/config".to_string(),
        ".ssh/id_rsa".to_string(),
        ".ssh/known_hosts".to_string(),
        "Keychains/login.keychain-db".to_string(),
        "normal/other.txt".to_string(),
    ];
    if case_sensitive {
        expected.push("keychains/notes.txt".to_string());
    }
    expected.sort();
    assert_eq!(sorted, expected);
    assert_eq!(
        stderr(&out)
            .lines()
            .filter(|l| *l == SENSITIVE_WARNING)
            .count(),
        1
    );
}

#[test]
fn sensitive_lists_are_case_sensitive() {
    let repo = TempRepo::new();
    // Case-insensitive filesystems merge names that differ only in case, so the
    // lowercase-vs-uppercase distinction can only be exercised on case-sensitive ones.
    let case_sensitive = fs_is_case_sensitive(repo.root());
    repo.write(".SSH/token", "needle upper ssh dir\n");
    repo.write("Keychains/login", "needle keychains\n");
    if case_sensitive {
        repo.write("keychains/login", "needle lowercase keychains\n");
    }

    // `.SSH` is not the sensitive directory `.ssh`; `Keychains` is; `keychains` is not.
    let records = parse_ndjson(&repo.run(&["needle", "--hidden", "--json", "."]).stdout);
    let mut paths = result_paths(&records);
    paths.sort();
    let mut expected = vec![".SSH/token".to_string()];
    if case_sensitive {
        expected.push("keychains/login".to_string());
    }
    expected.sort();
    assert_eq!(paths, expected);

    // File suffix rules are case-sensitive too: `CERT.PEM` is not `*.pem`.
    let repo = TempRepo::new();
    let case_sensitive = fs_is_case_sensitive(repo.root());
    repo.write("CERT.PEM", "needle upper pem\n");
    if case_sensitive {
        repo.write("cert.pem", "needle lower pem\n");
    }
    let records = parse_ndjson(&repo.run(&["needle", "--json", "."]).stdout);
    assert_eq!(result_paths(&records), vec!["CERT.PEM"]);
}

#[test]
fn no_ignore_never_disables_sensitive_paths() {
    let repo = TempRepo::new();
    repo.write(".env", "needle env\n");
    repo.write(".ssh/id_rsa", "needle key\n");
    repo.write("deploy/server.key", "needle key\n");
    repo.write("a.txt", "needle a\n");

    let out = repo.run(&["needle", "--no-ignore", "--hidden", "--json", "."]);
    assert_eq!(code(&out), 0);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records), vec!["a.txt"]);
}

#[test]
fn include_sensitive_warns_once_on_stderr() {
    let repo = TempRepo::new();
    repo.write("id_rsa", "needle key\n");
    repo.write("deploy/server.key", "needle key\n");
    repo.write("a.txt", "needle a\n");

    let out = repo.run(&["needle", "--include-sensitive", "."]);
    assert_eq!(code(&out), 0);
    assert_eq!(stderr(&out), format!("{SENSITIVE_WARNING}\n"));
    let text = stdout(&out);
    assert!(text.contains("id_rsa:1:1:needle key\n"), "{text:?}");
    assert!(
        text.contains("deploy/server.key:1:1:needle key\n"),
        "{text:?}"
    );
    assert_summary(&text, 3, "matches", "scan");

    // JSON mode keeps the warning as plain text on stderr; stdout stays pure NDJSON.
    let out = repo.run(&["needle", "--include-sensitive", "--json", "."]);
    assert_eq!(code(&out), 0);
    assert_eq!(stderr(&out), format!("{SENSITIVE_WARNING}\n"));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(result_paths(&records).len(), 3);
    assert!(!stdout(&out).contains("seek: warning"));

    // The warning counts as a warning in stats.
    let out = repo.run(&["needle", "--include-sensitive", "--stats", "--json", "."]);
    let records = parse_ndjson(&out.stdout);
    assert_eq!(summary_of(&records)["stats"]["warnings"], 1);
}

#[test]
fn name_searches_respect_sensitive_policy() {
    let repo = TempRepo::new();
    repo.write(".env", "content\n");
    repo.write(".env.example", "content\n");
    repo.write("id_rsa", "content\n");
    repo.write("id_rsa.pub", "content\n");
    repo.write(".ssh/config", "content\n");
    repo.mkdir(".ssh");
    repo.mkdir("Keychains");

    // `--file env --hidden`: only the non-sensitive template name matches.
    let records = parse_ndjson(
        &repo
            .run(&["--file", "env", "--hidden", "--json", "."])
            .stdout,
    );
    assert_eq!(result_paths(&records), vec![".env.example"]);

    // `--file id_rsa --hidden`: the private key name is sensitive, `.pub` is not.
    let records = parse_ndjson(
        &repo
            .run(&["--file", "id_rsa", "--hidden", "--json", "."])
            .stdout,
    );
    assert_eq!(result_paths(&records), vec!["id_rsa.pub"]);

    // Files inside sensitive directories are pruned for name searches too.
    let out = repo.run(&["--file", "config", "--hidden", "."]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "");

    // Directory name searches: `.ssh` and `Keychains` are not reported by default.
    let records = parse_ndjson(
        &repo
            .run(&["--dir", "ssh", "--hidden", "--json", "."])
            .stdout,
    );
    assert!(result_paths(&records).is_empty());
    let records = parse_ndjson(
        &repo
            .run(&["--dir", "eychain", "--hidden", "--json", "."])
            .stdout,
    );
    assert!(result_paths(&records).is_empty());

    // With --include-sensitive everything shows up again.
    let records = parse_ndjson(
        &repo
            .run(&[
                "--dir",
                "ssh",
                "--hidden",
                "--include-sensitive",
                "--json",
                ".",
            ])
            .stdout,
    );
    assert_eq!(result_paths(&records), vec![".ssh"]);
    let records = parse_ndjson(
        &repo
            .run(&[
                "--dir",
                "eychain",
                "--hidden",
                "--include-sensitive",
                "--json",
                ".",
            ])
            .stdout,
    );
    assert_eq!(result_paths(&records), vec!["Keychains"]);
    let records = parse_ndjson(
        &repo
            .run(&[
                "--file",
                "config",
                "--hidden",
                "--include-sensitive",
                "--json",
                ".",
            ])
            .stdout,
    );
    assert_eq!(result_paths(&records), vec![".ssh/config"]);
    let records = parse_ndjson(
        &repo
            .run(&[
                "--file",
                "env",
                "--hidden",
                "--include-sensitive",
                "--json",
                ".",
            ])
            .stdout,
    );
    let mut paths = result_paths(&records);
    paths.sort();
    assert_eq!(paths, vec![".env", ".env.example"]);
}

#[test]
fn explicit_sensitive_file_path_is_filtered_by_policy() {
    let repo = TempRepo::new();
    repo.write(".env", "needle=1\n");
    repo.write(".env.example", "needle=example\n");

    let out = repo.run(&["needle", "--hidden", ".env"]);
    assert_eq!(
        code(&out),
        1,
        "explicit single-file roots are classified too"
    );
    assert_eq!(stdout(&out), "");

    let out = repo.run(&["needle", "--hidden", "--include-sensitive", ".env"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).starts_with(".env:1:1:needle=1\n"),
        "{}",
        stdout(&out)
    );

    // A non-sensitive explicit file still works without flags (with --hidden for the dotfile).
    let out = repo.run(&["needle", "--hidden", ".env.example"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).starts_with(".env.example:1:1:needle=example\n"));
}
