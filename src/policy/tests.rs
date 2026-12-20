use super::*;
use std::path::Path;

#[test]
fn sensitive_file_rules() {
    for name in [
        ".env",
        ".env.local",
        ".env.production",
        "server.pem",
        "tls.key",
        "bundle.p12",
        "bundle.pfx",
        "store.jks",
        "store.keystore",
        "vault.kdbx",
        "putty.ppk",
        "id_rsa",
        "id_rsa_old",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        ".netrc",
        "_netrc",
        ".npmrc",
        ".pypirc",
        ".htpasswd",
        ".pgpass",
        ".my.cnf",
        ".git-credentials",
        ".bash_history",
        ".zsh_history",
        ".python_history",
        ".history",
        "credentials",
        "credentials.json",
        "credentials.yml",
        "credentials.yaml",
        "secrets.yml",
        "secrets.yaml",
        "secrets.json",
        "service-account.json",
    ] {
        assert!(is_sensitive_file_name(name), "{name} should be sensitive");
    }
}

#[test]
fn sensitive_file_exceptions() {
    for name in [
        ".env.example",
        ".env.sample",
        ".env.template",
        ".env.dist",
        ".env.defaults",
        "id_rsa.pub",
        "id_ed25519.pub",
        "id_dsa.pub",
        "id_ecdsa.pub",
        "credentials.txt",
        "secrets.txt",
        "main.rs",
        "env",
    ] {
        assert!(
            !is_sensitive_file_name(name),
            "{name} should not be sensitive"
        );
    }
    assert!(is_sensitive_file_name(".env.example.local"));
}

#[test]
fn sensitive_dir_rules() {
    for name in [".ssh", ".gnupg", ".aws", ".kube", ".docker", "Keychains"] {
        assert!(is_sensitive_dir_name(name), "{name} should be sensitive");
    }
    assert!(!is_sensitive_dir_name("keychains"));
    assert!(!is_sensitive_dir_name(".SSH"));
}

#[test]
fn sensitive_rel_checks_every_component() {
    assert!(is_sensitive_rel(Path::new(".ssh/id_rsa"), false));
    assert!(is_sensitive_rel(Path::new("home/.aws/credentials"), false));
    assert!(is_sensitive_rel(Path::new("proj/.ssh"), true));
    assert!(is_sensitive_rel(Path::new(".env"), false));
    assert!(!is_sensitive_rel(Path::new("src/.env.example"), false));
    assert!(!is_sensitive_rel(Path::new("src/main.rs"), false));
    // A file (not a directory) named like a sensitive directory is allowed.
    assert!(!is_sensitive_rel(Path::new(".ssh"), false));
}

#[test]
fn default_skip_applies_to_directories_only() {
    assert!(is_default_skip_rel(Path::new("node_modules"), true));
    assert!(is_default_skip_rel(Path::new("a/node_modules/b.js"), false));
    assert!(!is_default_skip_rel(Path::new("node_modules"), false));
    assert!(!is_default_skip_rel(Path::new("src/target.rs"), false));
}

#[test]
fn default_skip_lists_expected_entries() {
    for name in [
        ".git",
        ".hg",
        ".svn",
        "node_modules",
        "vendor",
        "target",
        "dist",
        "build",
        "__pycache__",
        "Pods",
        "DerivedData",
    ] {
        assert!(is_default_skip_dir_name(name), "{name} should be skipped");
    }
    assert!(!is_default_skip_dir_name("src"));
}
