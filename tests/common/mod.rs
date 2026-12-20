//! Shared helpers for integration tests.
//!
//! Every test runs the compiled `seek` binary through `assert_cmd` with an
//! isolated `SEEK_DATA_DIR` so no test touches the real user data directory.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command as AssertCommand;
use serde_json::Value;
use tempfile::TempDir;

/// A temporary project tree plus its own isolated seek data directory.
pub struct TempRepo {
    _root_dir: TempDir,
    data_dir: TempDir,
    root: PathBuf,
}

impl TempRepo {
    pub fn new() -> Self {
        let root_dir = tempfile::tempdir().expect("create temp repo");
        let root = root_dir
            .path()
            .canonicalize()
            .expect("canonicalize temp repo");
        let data_dir = tempfile::tempdir().expect("create temp data dir");
        Self {
            _root_dir: root_dir,
            data_dir,
            root,
        }
    }

    /// Canonicalized project root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Isolated data directory passed as `SEEK_DATA_DIR`.
    pub fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    /// Absolute path of a repo-relative path.
    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Create a file (and parent directories) with the given bytes.
    pub fn write(&self, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(&path, content).expect("write fixture file");
        path
    }

    /// Create a directory (and parents).
    pub fn mkdir(&self, rel: &str) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(&path).expect("create fixture directory");
        path
    }

    /// Create a symlink at `rel` pointing to `target` (Unix only).
    #[cfg(unix)]
    pub fn symlink(&self, rel: &str, target: impl AsRef<Path>) -> PathBuf {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create symlink parent");
        }
        std::os::unix::fs::symlink(target, &path).expect("create symlink");
        path
    }

    /// Run `seek` with the repo root as the working directory.
    pub fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.root, args)
    }

    /// Run `seek` in an explicit working directory.
    pub fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        self.run_env(cwd, args, &[])
    }

    /// Run `seek` with extra environment variables.
    pub fn run_env(&self, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
        run_seek_with(self.data_dir(), cwd, args, envs)
    }
}

/// Set a file's modification time to `secs` seconds in the past (deterministic
/// non-racy fixtures for reconcile tests).
pub fn backdate(path: &Path, secs: u64) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open file for backdating");
    let when = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(secs))
        .expect("backdate duration");
    file.set_modified(when).expect("set modified time");
}

/// Backdate every regular file under `dir` recursively.
pub fn backdate_tree(dir: &Path, secs: u64) {
    for entry in fs::read_dir(dir).expect("read dir for backdating") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let file_type = entry.file_type().expect("file type");
        if file_type.is_dir() {
            backdate_tree(&path, secs);
        } else if file_type.is_file() {
            backdate(&path, secs);
        }
    }
}

/// Probe whether the filesystem containing `dir` distinguishes file-name case.
///
/// Used by tests that need two names differing only in case (case-insensitive
/// filesystems such as default macOS APFS cannot represent both).
pub fn fs_is_case_sensitive(dir: &Path) -> bool {
    let probe = dir.join(".seek-case-probe");
    let _ = std::fs::remove_dir_all(&probe);
    if std::fs::create_dir_all(&probe).is_err() {
        return true;
    }
    let sensitive = match std::fs::write(probe.join("lower"), b"") {
        Ok(()) => !probe.join("LOWER").exists(),
        Err(_) => true,
    };
    let _ = std::fs::remove_dir_all(&probe);
    sensitive
}

/// Path to the compiled `seek` binary under test (Cargo-provided path).
pub fn seek_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_seek"))
}

/// Run `seek` in the current process working directory (avoids ambient env).
pub fn run_seek(data_dir: &Path, args: &[&str]) -> Output {
    let cwd = std::env::current_dir().expect("current dir");
    run_seek_with(data_dir, &cwd, args, &[])
}

/// Run `seek` with isolated data dir, explicit cwd and extra environment.
pub fn run_seek_with(data_dir: &Path, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = AssertCommand::cargo_bin("seek").expect("seek binary is built for tests");
    cmd.current_dir(cwd);
    cmd.args(args);
    cmd.env("SEEK_DATA_DIR", data_dir);
    // The outer developer environment must not leak into assertions.
    cmd.env_remove("NO_COLOR");
    cmd.env_remove("CLICOLOR");
    cmd.env_remove("CLICOLOR_FORCE");
    cmd.env_remove("SEEK_DAEMON_IDLE_SECS");
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().expect("run seek")
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

pub fn code(output: &Output) -> i32 {
    output.status.code().expect("process exited normally")
}

/// Non-empty stdout lines, sorted (for order-independent comparisons).
pub fn sorted_lines(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect();
    lines.sort();
    lines
}

/// Parse NDJSON stdout into JSON values (one per non-empty line).
pub fn parse_ndjson(bytes: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(bytes).expect("NDJSON stdout is valid UTF-8");
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        out.push(
            serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("invalid NDJSON line {line:?}: {err}")),
        );
    }
    out
}

/// Records of a given `type` in order.
pub fn records_of<'a>(records: &'a [Value], kind: &str) -> Vec<&'a Value> {
    records
        .iter()
        .filter(|record| record["type"] == kind)
        .collect()
}

/// The final summary record of an NDJSON stream.
pub fn summary_of(records: &[Value]) -> &Value {
    let last = records.last().expect("NDJSON stream has a summary");
    assert_eq!(
        last["type"], "summary",
        "last NDJSON record must be summary"
    );
    last
}

/// Result paths (`match`/`file`/`dir`/`fuzzy` records), in order.
pub fn result_paths(records: &[Value]) -> Vec<String> {
    records
        .iter()
        .filter(|record| {
            matches!(
                record["type"].as_str(),
                Some("match" | "file" | "dir" | "fuzzy")
            )
        })
        .map(|record| {
            record["path"]
                .as_str()
                .expect("path is a string")
                .to_string()
        })
        .collect()
}

/// Assert that `keys` appear in `line` in this relative order (`"key":` matches).
#[track_caller]
pub fn assert_key_order(line: &str, keys: &[&str]) {
    let mut position = 0usize;
    for key in keys {
        let needle = format!("\"{key}\":");
        let found = line[position..]
            .find(&needle)
            .unwrap_or_else(|| panic!("key {key:?} not found after byte {position} in {line}"));
        position += found + needle.len();
    }
}

/// The text summary line of a text-mode run.
pub fn summary_line(stdout_text: &str) -> &str {
    stdout_text
        .lines()
        .rev()
        .find(|line| line.contains(" | elapsed: "))
        .unwrap_or_else(|| panic!("no summary line in output: {stdout_text:?}"))
}

/// Assert a text summary has the shape `{results} {noun} | {strategy} | elapsed: N.N ms`.
#[track_caller]
pub fn assert_summary(stdout_text: &str, expected_results: u64, noun: &str, strategy: &str) {
    let summary = summary_line(stdout_text);
    let prefix = format!("{expected_results} {noun} | {strategy} | elapsed: ");
    assert!(
        summary.starts_with(&prefix),
        "summary {summary:?} should start with {prefix:?}"
    );
    let rest = &summary[prefix.len()..];
    assert!(
        rest.ends_with(" ms"),
        "summary elapsed {rest:?} should end with ' ms'"
    );
    let number = &rest[..rest.len() - 3];
    assert!(
        number.parse::<f64>().is_ok(),
        "elapsed {number:?} should be a number"
    );
}
