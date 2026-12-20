#![cfg(unix)]
//! Filesystem watcher + background daemon integration tests (architecture
//! §8, §13).
//!
//! Every test uses its own `TempRepo` (project root + isolated `SEEK_DATA_DIR`)
//! and guards any spawned daemon with a `Drop` implementation that stops or
//! kills the process so no orphan processes remain.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::*;
use seek::config::AppPaths;
use seek::daemon::client::{CONNECT_TIMEOUT, DaemonClient, kill_process, pid_alive};
use seek::daemon::memory::MemoryIndex;
use seek::daemon::protocol::{ErrorCode, Response, StatusPayload, parse_response_line};
use seek::daemon::snapshot;
use seek::storage::RootId;
use seek::storage::generation::{Generation, OpenOutcome, next_generation};
use seek::storage::lock::RootLock;
use seek::watcher::debounce::{ChangeKind, Debouncer, MAX_LATENCY_MS, QUIET_WINDOW_MS};
use seek::watcher::{RawKind, debounce_change, map_event};

// ── helpers ────────────────────────────────────────────────────────────────

/// Stops the daemon in `Drop`; escalates to SIGKILL if graceful stop fails.
struct DaemonGuard {
    data_dir: PathBuf,
    pid: Option<u32>,
}

impl DaemonGuard {
    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let Some(pid) = self.pid else {
            return;
        };
        if !pid_alive(pid) {
            return;
        }
        let _ = run_seek_with(&self.data_dir, Path::new("/"), &["daemon", "stop"], &[]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if pid_alive(pid) {
            let _ = kill_process(pid);
        }
    }
}

fn parse_started_pid(output: &str) -> u32 {
    let rest = output
        .split("pid ")
        .nth(1)
        .unwrap_or_else(|| panic!("no pid in start output: {output:?}"));
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("non-numeric pid in start output: {output:?}"))
}

fn start_daemon(repo: &TempRepo, envs: &[(&str, &str)]) -> DaemonGuard {
    let mut all: Vec<(&str, &str)> = vec![("SEEK_DAEMON_IDLE_SECS", "120")];
    all.extend_from_slice(envs);
    let out = repo.run_env(repo.root(), &["daemon", "start"], &all);
    assert_eq!(
        code(&out),
        0,
        "daemon start failed: stdout={:?} stderr={:?}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(
        text.starts_with("daemon started (pid "),
        "unexpected start output: {text:?}"
    );
    DaemonGuard {
        data_dir: repo.data_dir().to_path_buf(),
        pid: Some(parse_started_pid(&text)),
    }
}

fn client(repo: &TempRepo) -> DaemonClient {
    DaemonClient::for_paths(&AppPaths::from_data_dir(repo.data_dir()), CONNECT_TIMEOUT)
}

fn root_id(repo: &TempRepo) -> String {
    RootId::from_path(repo.root()).to_hex()
}

fn status_json(repo: &TempRepo) -> serde_json::Value {
    let out = repo.run(&["daemon", "status", "--json"]);
    assert_eq!(code(&out), 0, "status failed: {}", stderr(&out));
    let records = parse_ndjson(&out.stdout);
    assert_eq!(records.len(), 1, "one JSON status line expected");
    records[0].clone()
}

fn wait_for_condition<F: FnMut() -> bool>(timeout: Duration, what: &str, mut cond: F) {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_root_state(repo: &TempRepo, id: &str, state: &str) {
    wait_for_condition(
        Duration::from_secs(10),
        &format!("root {id} state {state}"),
        || {
            client(repo).status().ok().is_some_and(|payload| {
                payload
                    .roots
                    .iter()
                    .any(|root| root.root_id == id && root.state == state)
            })
        },
    );
}

fn current_generation(repo: &TempRepo, id: &str) -> Option<u64> {
    fs::read_to_string(repo.data_dir().join("roots").join(id).join("current"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

/// Wait until the index generation is at least `min_gen`, calling the
/// synchronous `flush` IPC each round to pick up changes that have not yet
/// reached the debouncer quiet window.
fn flush_until_generation(repo: &TempRepo, id: &str, min_gen: u64, timeout: Duration) -> u64 {
    let deadline = Instant::now() + timeout;
    let mut last = 0u64;
    loop {
        if let Some(gen_a) = current_generation(repo, id) {
            last = gen_a;
            if gen_a >= min_gen {
                return gen_a;
            }
        }
        let mut daemon = client(repo);
        if let Ok(result) = daemon.flush(Some(id))
            && let Some(gen_a) = result.generation
        {
            last = gen_a;
            if gen_a >= min_gen {
                return gen_a;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for generation >= {min_gen} (last {last})"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Run an indexed search in JSON mode; returns result paths and the summary.
fn indexed_search(repo: &TempRepo, needle: &str) -> (Vec<String>, serde_json::Value) {
    let out = repo.run(&["--json", "--mode", "indexed", "--stats", needle, "."]);
    let records = parse_ndjson(&out.stdout);
    let summary = records
        .last()
        .cloned()
        .unwrap_or_else(|| panic!("missing summary in indexed search output: {records:?}"));
    let paths: Vec<String> = records
        .iter()
        .filter(|record| matches!(record["type"].as_str(), Some("match" | "file" | "dir")))
        .map(|record| {
            record["path"]
                .as_str()
                .expect("path is a string")
                .to_string()
        })
        .collect();
    (paths, summary)
}

/// Indexed `--file`/`--dir` name search returns only table records (no live
/// verification), so it reflects the published files/dirs tables directly.
fn indexed_names(repo: &TempRepo, needle: &str, dir: bool) -> Vec<String> {
    let target = if dir { "--dir" } else { "--file" };
    let out = repo.run(&["--json", "--mode", "indexed", target, needle, "."]);
    let records = parse_ndjson(&out.stdout);
    records
        .iter()
        .filter(|record| matches!(record["type"].as_str(), Some("file" | "dir")))
        .map(|record| {
            record["path"]
                .as_str()
                .expect("path is a string")
                .to_string()
        })
        .collect()
}

/// Poll `flush` until the index is at least `min_gen` and `predicate` holds.
///
/// Robust against watcher backends that deliver one logical change as several
/// debounced batches (for example create + modify for a new file).
fn wait_for_indexed_state<F: FnMut() -> bool>(
    repo: &TempRepo,
    id: &str,
    min_gen: u64,
    what: &str,
    mut predicate: F,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut daemon = client(repo);
        let _ = daemon.flush(Some(id));
        let generation = current_generation(repo, id).unwrap_or(0);
        if generation >= min_gen && predicate() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what} (generation {generation}, need >= {min_gen})"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn raw_request(socket: &Path, payload: &[u8]) -> Response {
    let mut stream = UnixStream::connect(socket).expect("connect to daemon socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream.write_all(payload).expect("write request");
    stream.flush().expect("flush request");
    let mut line = Vec::new();
    let mut reader = BufReader::new(&stream);
    reader.read_until(b'\n', &mut line).expect("read response");
    parse_response_line(&line).expect("valid response line")
}

// ── lifecycle, permissions, status ─────────────────────────────────────────

#[test]
fn daemon_start_status_stop_lifecycle_and_permissions() {
    let repo = TempRepo::new();
    let mut guard = start_daemon(&repo, &[]);
    let pid = guard.pid().unwrap();
    let daemon_dir = repo.data_dir().join("daemon");
    let socket = daemon_dir.join("seek.sock");

    // Socket and daemon directory permissions (architecture §10).
    assert!(socket.exists(), "socket must exist");
    assert_eq!(
        fs::metadata(&daemon_dir).unwrap().permissions().mode() & 0o777,
        0o700,
        "daemon dir must be 0700"
    );
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600,
        "socket must be 0600"
    );
    assert_eq!(
        fs::metadata(daemon_dir.join("daemon.pid"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(daemon_dir.join("state.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(daemon_dir.join("daemon.log").exists());
    assert_eq!(
        fs::read_to_string(daemon_dir.join("daemon.pid"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap(),
        pid
    );

    // Text status.
    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.starts_with(&format!("daemon: running (pid {pid}, uptime ")),
        "{text}"
    );
    assert!(
        text.contains(&format!("socket: {}", socket.display())),
        "{text}"
    );
    assert!(text.contains("idle timeout: 120s"), "{text}");
    assert!(text.contains("roots: none"), "{text}");
    assert_eq!(stderr(&out), "");

    // JSON status (empty registry).
    let json = status_json(&repo);
    let obj = json.as_object().unwrap();
    let expected_keys = [
        "pid",
        "version",
        "started_at_unix_ms",
        "uptime_ms",
        "socket",
        "idle_timeout_secs",
        "roots",
        "pending_total",
    ];
    assert_eq!(obj.len(), expected_keys.len());
    for key in expected_keys {
        assert!(obj.contains_key(key), "missing status key {key}");
    }
    assert_eq!(json["pid"], pid);
    assert_eq!(json["version"], "0.1.0");
    assert!(json["started_at_unix_ms"].as_u64().unwrap() > 0);
    assert!(json["uptime_ms"].is_u64());
    assert_eq!(json["socket"], socket.to_string_lossy().as_ref());
    assert_eq!(json["idle_timeout_secs"], 120);
    assert_eq!(json["roots"], serde_json::json!([]));
    assert_eq!(json["pending_total"], 0);

    // Second start is idempotent.
    let out = repo.run_env(
        repo.root(),
        &["daemon", "start"],
        &[("SEEK_DAEMON_IDLE_SECS", "120")],
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("daemon already running (pid {pid})\n")
    );

    // Stop.
    let out = repo.run(&["daemon", "stop"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "daemon stopped\n");
    guard.disarm();
    wait_for_condition(Duration::from_secs(5), "daemon process exit", || {
        !pid_alive(pid)
    });
    assert!(!socket.exists(), "socket removed on clean shutdown");
    assert!(!daemon_dir.join("daemon.pid").exists());
    assert!(!daemon_dir.join("state.json").exists());

    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "daemon: not running\n");
    assert_eq!(stderr(&out), "");
    let out = repo.run(&["daemon", "status", "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "daemon: not running\n");
    let out = repo.run(&["daemon", "stop"]);
    assert_eq!(code(&out), 0);
    assert_eq!(stdout(&out), "daemon not running\n");
}

#[test]
fn daemon_cleans_stale_socket_pid_and_state_on_start() {
    let repo = TempRepo::new();
    let daemon_dir = repo.data_dir().join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let socket = daemon_dir.join("seek.sock");
    // Bind then drop a listener to leave a stale socket file behind.
    {
        let _listener = UnixListener::bind(&socket).unwrap();
    }
    assert!(socket.exists(), "stale socket file should exist");
    fs::write(daemon_dir.join("daemon.pid"), "999999\n").unwrap();
    fs::write(
        daemon_dir.join("state.json"),
        "{\"pid\":999999,\"version\":\"0.1.0\",\"updated_at_unix_ms\":0,\"roots\":[]}\n",
    )
    .unwrap();

    let guard = start_daemon(&repo, &[]);
    let pid = guard.pid().unwrap();
    assert_ne!(pid, 999_999);
    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!("pid {pid}")),
        "{}",
        stdout(&out)
    );
    assert_eq!(
        client(&repo).status().unwrap().pid,
        pid,
        "daemon must be reachable after stale cleanup"
    );
    assert_eq!(
        fs::read_to_string(daemon_dir.join("daemon.pid"))
            .unwrap()
            .trim(),
        pid.to_string()
    );
    // Fresh state.json is now visible to snapshot().
    let paths = AppPaths::from_data_dir(repo.data_dir());
    assert!(snapshot(&paths).is_some());
    drop(guard);
}

#[test]
fn daemon_idle_shutdown_and_env_propagation() {
    let repo = TempRepo::new();
    let guard = start_daemon(&repo, &[("SEEK_DAEMON_IDLE_SECS", "1")]);
    let pid = guard.pid().unwrap();
    let daemon_dir = repo.data_dir().join("daemon");

    let payload = client(&repo).status().unwrap();
    assert_eq!(
        payload.idle_timeout_secs, 1,
        "idle env must propagate to child"
    );
    assert!(
        payload
            .socket
            .starts_with(&repo.data_dir().to_string_lossy().to_string()),
        "SEEK_DATA_DIR must propagate to the spawned daemon: {}",
        payload.socket
    );
    assert!(daemon_dir.join("seek.sock").exists());

    wait_for_condition(Duration::from_secs(10), "idle shutdown", || !pid_alive(pid));
    wait_for_condition(
        Duration::from_secs(5),
        "cleanup after idle shutdown",
        || !daemon_dir.join("seek.sock").exists(),
    );
    assert!(!daemon_dir.join("daemon.pid").exists());
    assert!(!daemon_dir.join("state.json").exists());
    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 1);
    assert_eq!(stdout(&out), "daemon: not running\n");
    drop(guard);

    // SEEK_DAEMON_IDLE_SECS=0 disables idle shutdown.
    let repo2 = TempRepo::new();
    let guard2 = start_daemon(&repo2, &[("SEEK_DAEMON_IDLE_SECS", "0")]);
    assert_eq!(client(&repo2).status().unwrap().idle_timeout_secs, 0);
    std::thread::sleep(Duration::from_millis(1400));
    let out = repo2.run(&["daemon", "status"]);
    assert_eq!(code(&out), 0, "idle timeout 0 must never shut down");
    drop(guard2);
}

// ── watcher-driven incremental updates ─────────────────────────────────────

#[test]
fn daemon_applies_create_modify_delete_and_publishes_generations() {
    let repo = TempRepo::new();
    repo.write("src/a.txt", "needle alpha\n");
    repo.write("b.txt", "other content here\n");
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let id = root_id(&repo);
    let guard = start_daemon(&repo, &[]);
    wait_root_state(&repo, &id, "watching");
    let base = current_generation(&repo, &id).expect("current generation");

    // Create.
    repo.write("src/c.txt", "needle gamma\n");
    wait_for_indexed_state(&repo, &id, base + 1, "new file indexed", || {
        indexed_search(&repo, "gamma")
            .0
            .iter()
            .any(|p| p.ends_with("src/c.txt"))
    });
    let gen_a = current_generation(&repo, &id).unwrap();
    let (_, summary) = indexed_search(&repo, "gamma");
    assert_eq!(summary["freshness"], "snapshot");
    assert_eq!(summary["daemon"]["running"], true);
    assert!(summary["daemon"]["generation"].as_u64().unwrap() >= gen_a);
    assert!(summary["snapshot"]["generation"].as_u64().unwrap() >= gen_a);

    // Modify: new trigrams must become searchable through the index.
    repo.write("src/a.txt", "needle delta\n");
    wait_for_indexed_state(&repo, &id, gen_a + 1, "modified file indexed", || {
        indexed_search(&repo, "delta")
            .0
            .iter()
            .any(|p| p.ends_with("src/a.txt"))
    });
    let gen_b = current_generation(&repo, &id).unwrap();
    // The old content no longer matches (verification reads live bytes and the
    // new trigram is indexed).
    let (paths, _) = indexed_search(&repo, "alpha");
    assert!(paths.is_empty(), "{paths:?}");

    // Delete: the document is dropped from the files table.
    fs::remove_file(repo.path("src/c.txt")).unwrap();
    wait_for_indexed_state(&repo, &id, gen_b + 1, "deleted file dropped", || {
        !indexed_names(&repo, "c.txt", false)
            .iter()
            .any(|p| p == "src/c.txt")
    });
    let gen3 = current_generation(&repo, &id).unwrap();
    let (paths, _) = indexed_search(&repo, "gamma");
    assert!(paths.is_empty(), "{paths:?}");

    // Status reflects a healthy root with no pending work once events settle.
    wait_for_condition(Duration::from_secs(5), "root status idle", || {
        client(&repo).status().ok().is_some_and(|status| {
            status.roots.iter().any(|root| {
                root.root_id == id
                    && root.state == "watching"
                    && root.pending == 0
                    && root.generation.is_some_and(|g| g >= gen3)
            })
        })
    });
    let status = client(&repo).status().unwrap();
    let root = status
        .roots
        .iter()
        .find(|root| root.root_id == id)
        .expect("enrolled root in status");
    assert_eq!(root.state, "watching");
    assert_eq!(root.pending, 0);
    assert!(root.generation.unwrap() >= gen3);
    assert!(root.last_flush_unix_ms.is_some());
    assert!(root.last_event_unix_ms.is_some());
    assert!(root.last_error.is_none());
    drop(guard);
}

#[test]
fn daemon_handles_directory_rename_and_gitignore_edits() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "ignored.txt\n");
    repo.write("dir/a.txt", "needle one\n");
    repo.write("keep.txt", "needle keep\n");
    repo.write("ignored.txt", "needle ignored\n");
    // Backdate files so the initial index build is not racy.
    backdate_tree(repo.root(), 10);
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let id = root_id(&repo);
    let guard = start_daemon(&repo, &[]);
    wait_root_state(&repo, &id, "watching");
    let base = current_generation(&repo, &id).unwrap();

    let (paths, _) = indexed_search(&repo, "needle");
    assert!(paths.iter().any(|p| p == "dir/a.txt"), "{paths:?}");
    assert!(
        paths.iter().all(|p| p != "ignored.txt"),
        "ignored file must not be indexed: {paths:?}"
    );

    // Rename the directory.
    fs::rename(repo.path("dir"), repo.path("dir2")).unwrap();
    wait_for_indexed_state(&repo, &id, base + 1, "renamed directory indexed", || {
        let (paths, _) = indexed_search(&repo, "one");
        paths.iter().any(|p| p == "dir2/a.txt") && paths.iter().all(|p| p != "dir/a.txt")
    });
    let gen_a = current_generation(&repo, &id).unwrap();
    // Directory search sees the renamed directory in the index tables.
    wait_for_condition(Duration::from_secs(5), "renamed dir in table", || {
        indexed_names(&repo, "dir2", true)
            .iter()
            .any(|p| p == "dir2")
    });
    assert!(
        indexed_names(&repo, "dir", true).iter().all(|p| p != "dir"),
        "old directory entry must be dropped"
    );

    // Editing .gitignore triggers a full rescan/reconcile.
    repo.write(".gitignore", "");
    wait_for_indexed_state(&repo, &id, gen_a + 1, "ignored file indexed", || {
        indexed_search(&repo, "ignored")
            .0
            .iter()
            .any(|p| p == "ignored.txt")
    });
    let gen_b = current_generation(&repo, &id).unwrap();

    // Ignoring a directory again drops its documents.
    repo.write(".gitignore", "dir2/\n");
    wait_for_indexed_state(&repo, &id, gen_b + 1, "ignored dir dropped", || {
        indexed_names(&repo, "a.txt", false)
            .iter()
            .all(|p| p != "dir2/a.txt")
            && indexed_search(&repo, "one").0.is_empty()
    });
    drop(guard);
}

#[test]
fn daemon_reload_after_index_add_remove_and_rebuild() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle alpha\n");
    assert_eq!(code(&repo.run(&["index", "add", "."])), 0);
    let id1 = root_id(&repo);

    let other = tempfile::tempdir().unwrap();
    let other_root = other.path().canonicalize().unwrap();
    fs::write(other_root.join("o.txt"), "needle omega\n").unwrap();
    let id2 = RootId::from_path(&other_root).to_hex();

    let guard = start_daemon(&repo, &[]);
    wait_root_state(&repo, &id1, "watching");
    assert_eq!(client(&repo).status().unwrap().roots.len(), 1);

    // `index add` notifies the daemon (reload IPC + roots.json mtime poll).
    let out = repo.run(&["index", "add", other_root.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    wait_root_state(&repo, &id2, "watching");
    let status = client(&repo).status().unwrap();
    assert_eq!(status.roots.len(), 2);
    let root2 = status
        .roots
        .iter()
        .find(|root| root.root_id == id2)
        .expect("new root in daemon status");
    assert_eq!(
        root2.name,
        other_root.file_name().unwrap().to_string_lossy()
    );

    // The newly added root is watched: create a file and flush. Capture the
    // current generation first (the daemon may have republished racy files
    // during startup), so the wait targets a genuinely newer generation.
    let root2_base = current_generation(&repo, &id2).unwrap_or(1);
    fs::write(other_root.join("new.txt"), "needle fresh\n").unwrap();
    let gen2 = flush_until_generation(&repo, &id2, root2_base + 1, Duration::from_secs(10));
    let out = run_seek_with(
        repo.data_dir(),
        &other_root,
        &["--json", "--mode", "indexed", "fresh", "."],
        &[],
    );
    let records = parse_ndjson(&out.stdout);
    let summary = records.last().unwrap();
    assert_eq!(summary["results"], 1, "{records:?}");
    assert!(summary["snapshot"]["generation"].as_u64().unwrap() >= gen2);

    // `index remove` notifies the daemon; the root disappears from status.
    let out = repo.run(&["index", "remove", other_root.to_str().unwrap(), "--yes"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    wait_for_condition(Duration::from_secs(10), "root removed from daemon", || {
        client(&repo).status().ok().is_some_and(|payload| {
            payload.roots.len() == 1 && payload.roots.iter().all(|root| root.root_id != id2)
        })
    });

    // `index rebuild` while the daemon runs; the daemon picks up the on-disk
    // generation and keeps watching.
    repo.write("b.txt", "needle beta\n");
    let out = repo.run(&["index", "rebuild", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let rebuilt = current_generation(&repo, &id1).unwrap();
    assert!(
        rebuilt >= 3,
        "rebuild publishes a new generation: {rebuilt}"
    );
    wait_for_condition(
        Duration::from_secs(10),
        "daemon picks up rebuilt generation",
        || {
            client(&repo).status().ok().is_some_and(|payload| {
                payload
                    .roots
                    .iter()
                    .find(|root| root.root_id == id1)
                    .is_some_and(|root| {
                        root.state == "watching"
                            && root.generation.is_some_and(|gen_a| gen_a >= rebuilt)
                    })
            })
        },
    );
    let (paths, summary) = indexed_search(&repo, "beta");
    assert!(paths.iter().any(|p| p == "b.txt"), "{paths:?}");
    assert!(summary["snapshot"]["generation"].as_u64().unwrap() >= rebuilt);
    drop(guard);
}

// ── IPC robustness ──────────────────────────────────────────────────────────

#[test]
fn daemon_rejects_malformed_unknown_and_oversized_requests() {
    let repo = TempRepo::new();
    let guard = start_daemon(&repo, &[]);
    let pid = guard.pid().unwrap();
    let socket = repo.data_dir().join("daemon/seek.sock");

    let cases: &[&[u8]] = &[
        b"not json\n",
        b"{}\n",
        b"\n",
        b"[]\n",
        b"{\"cmd\":\"bogus\"}\n",
        b"{\"cmd\":\"flush\",\"root\":123}\n",
        b"{\"cmd\":\"flush\",\"root\":true}\n",
        b"\"just a string\"\n",
    ];
    for payload in cases {
        let response = raw_request(&socket, payload);
        assert!(!response.ok, "{payload:?} should fail");
        let error = response.error.expect("error payload");
        assert_eq!(error.code, ErrorCode::BadRequest, "{payload:?}: {error:?}");
        assert!(
            !error.message.is_empty(),
            "{payload:?}: empty error message"
        );
        assert!(response.result.is_none());
    }

    // Unknown root id -> bad_request.
    let response = raw_request(
        &socket,
        b"{\"cmd\":\"flush\",\"root\":\"ffffffffffffffff\"}\n",
    );
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().code, ErrorCode::BadRequest);

    // Oversized line (> 64 KiB) -> error response, connection closed.
    let stream = UnixStream::connect(&socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let writer_thread = std::thread::spawn(move || {
        let payload = vec![b'a'; 100_000];
        let _ = writer.write_all(&payload);
        let _ = writer.write_all(b"\n");
        let _ = writer.flush();
    });
    let mut line = Vec::new();
    let mut reader = BufReader::new(&stream);
    reader.read_until(b'\n', &mut line).expect("error response");
    let response = parse_response_line(&line).expect("valid error response");
    assert!(!response.ok);
    let error = response.error.expect("error payload");
    assert_eq!(error.code, ErrorCode::BadRequest);
    assert!(error.message.contains("exceeds"), "{error:?}");
    let _ = writer_thread.join();

    // Valid requests still work and the daemon is healthy.
    let response = raw_request(&socket, b"{\"cmd\":\"ping\"}\n");
    assert!(response.ok, "{response:?}");
    assert_eq!(response.result.as_ref().unwrap()["pong"], true);
    let status = client(&repo).status().unwrap();
    assert_eq!(status.pid, pid);
    drop(guard);
}

// ── status payload, state.json, snapshot ───────────────────────────────────

#[test]
fn daemon_status_json_state_file_and_snapshot_freshness() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle alpha\n");
    backdate_tree(repo.root(), 10);
    assert_eq!(code(&repo.run(&["index", "add", "."])), 0);
    let id = root_id(&repo);
    let guard = start_daemon(&repo, &[]);
    wait_root_state(&repo, &id, "watching");
    let generation_before = current_generation(&repo, &id).unwrap_or(1);

    // Create a file and flush so a publish has happened (last_flush recorded).
    repo.write("b.txt", "needle beta\n");
    let gen_after =
        flush_until_generation(&repo, &id, generation_before + 1, Duration::from_secs(10));

    let json = status_json(&repo);
    let obj = json.as_object().unwrap();
    let expected_keys = [
        "pid",
        "version",
        "started_at_unix_ms",
        "uptime_ms",
        "socket",
        "idle_timeout_secs",
        "roots",
        "pending_total",
    ];
    assert_eq!(obj.len(), expected_keys.len());
    for key in expected_keys {
        assert!(obj.contains_key(key), "missing status key {key}");
    }
    let roots = json["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    let root = roots[0].as_object().unwrap();
    let root_keys = [
        "root_id",
        "path",
        "name",
        "state",
        "generation",
        "pending",
        "last_event_unix_ms",
        "last_flush_unix_ms",
        "last_error",
    ];
    assert_eq!(root.len(), root_keys.len());
    for key in root_keys {
        assert!(root.contains_key(key), "missing root status key {key}");
    }
    assert_eq!(root["root_id"], id.as_str());
    assert_eq!(root["path"], repo.root().to_string_lossy().as_ref());
    assert_eq!(
        root["name"],
        repo.root().file_name().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(root["state"], "watching");
    let generation = root["generation"].as_u64().unwrap();
    assert!(generation >= gen_after);
    assert_eq!(root["pending"], 0);
    assert!(root["last_error"].is_null());
    assert!(root["last_flush_unix_ms"].is_u64());
    let payload: StatusPayload = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(payload.pid, guard.pid().unwrap());

    // Text status lists the root.
    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(
        text.contains(&format!("{} ({id}) watching", repo.root().display())),
        "{text}"
    );

    // state.json heartbeat document.
    let state_path = repo.data_dir().join("daemon/state.json");
    let state: serde_json::Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    let state_obj = state.as_object().unwrap();
    for key in ["pid", "version", "updated_at_unix_ms", "roots"] {
        assert!(state_obj.contains_key(key), "state.json missing {key}");
    }
    assert_eq!(state_obj.len(), 4);
    let state_root = state["roots"][0].as_object().unwrap();
    let state_root_keys = [
        "root_id",
        "path",
        "state",
        "generation",
        "pending",
        "last_flush_unix_ms",
        "last_error",
    ];
    assert_eq!(state_root.len(), state_root_keys.len());
    for key in state_root_keys {
        assert!(
            state_root.contains_key(key),
            "state.json root missing {key}"
        );
    }
    let updated = state["updated_at_unix_ms"].as_u64().unwrap();
    let now = seek::storage::now_unix_ms();
    assert!(
        now.saturating_sub(updated) < 15_000,
        "heartbeat must be fresh"
    );

    // snapshot(): fresh heartbeat + live pid -> Some.
    let paths = AppPaths::from_data_dir(repo.data_dir());
    let snap = snapshot(&paths).expect("daemon snapshot");
    assert!(snap.running);
    assert!(
        snap.generation
            .is_some_and(|snapshot_gen| snapshot_gen >= generation)
    );
    assert_eq!(snap.pending_changes, 0);

    // Stale heartbeat -> None.
    let mut stale = state.clone();
    stale["updated_at_unix_ms"] = serde_json::json!(now.saturating_sub(20_000));
    fs::write(&state_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(
        snapshot(&paths).is_none(),
        "stale heartbeat must be ignored"
    );

    // Dead pid -> None.
    let mut dead = state.clone();
    dead["pid"] = serde_json::json!(999_999u32);
    dead["updated_at_unix_ms"] = serde_json::json!(now);
    fs::write(&state_path, serde_json::to_vec(&dead).unwrap()).unwrap();
    assert!(snapshot(&paths).is_none(), "dead pid must be ignored");

    drop(guard);
    // Daemon stopped: state removed -> None.
    assert!(snapshot(&paths).is_none());
}

// ── lock contention ─────────────────────────────────────────────────────────

#[test]
fn daemon_and_cli_rebuild_lock_contention_reports_index_busy() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle alpha\n");
    assert_eq!(code(&repo.run(&["index", "add", "."])), 0);
    let id_hex = root_id(&repo);
    let id = RootId::from_hex(&id_hex).unwrap();
    let guard = start_daemon(&repo, &[]);
    wait_root_state(&repo, &id_hex, "watching");

    let paths = AppPaths::from_data_dir(repo.data_dir());
    let held = RootLock::acquire_for(&paths, id, repo.root(), Duration::from_millis(50)).unwrap();
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(
        code(&out),
        2,
        "rebuild must fail with IndexBusy while the lock is held: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let err = stderr(&out);
    assert!(err.contains("index busy"), "{err}");
    assert!(err.contains("seek daemon stop"), "{err}");
    drop(held);

    // Once the lock is released the rebuild succeeds while the daemon runs.
    let out = repo.run(&["index", "rebuild"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).starts_with("Indexed "), "{}", stdout(&out));
    drop(guard);
}

// ── pure debouncer / watcher mapping / batch apply with synthetic changes ──

#[test]
fn debouncer_coalesces_synthetic_raw_changes_with_injected_clock() {
    let mut debouncer = Debouncer::new();
    let (rel, kind) = debounce_change(RawKind::Upsert(PathBuf::from("src/a.rs")));
    debouncer.record(rel, kind, 1_000);
    let (rel, kind) = debounce_change(RawKind::Remove(PathBuf::from("src/a.rs")));
    debouncer.record(rel, kind, 1_100);
    assert_eq!(debouncer.next_deadline(), Some(1_500));
    let (rel, kind) = debounce_change(RawKind::RescanDir(PathBuf::from("src")));
    debouncer.record(rel, kind, 1_200);
    let (rel, kind) = debounce_change(RawKind::Upsert(PathBuf::from("src/b.rs")));
    debouncer.record(rel, kind, 1_250);
    // RescanDir dominates pending changes under src.
    assert_eq!(debouncer.len(), 1);
    assert_eq!(debouncer.next_deadline(), Some(1_650));
    assert!(!debouncer.is_due(1_649));
    assert!(debouncer.is_due(1_650));
    assert_eq!(
        debouncer.take(),
        vec![(
            PathBuf::from("src"),
            ChangeKind::RescanDir(PathBuf::from("src"))
        )]
    );
    assert_eq!(QUIET_WINDOW_MS, 400);
    assert_eq!(MAX_LATENCY_MS, 2000);

    let (rel, kind) = debounce_change(RawKind::RescanDir(PathBuf::from("x")));
    debouncer.record(rel, kind, 2_000);
    let (rel, kind) = debounce_change(RawKind::RescanRoot);
    debouncer.record(rel, kind, 2_100);
    assert_eq!(
        debouncer.take(),
        vec![(PathBuf::from(""), ChangeKind::RescanRoot)]
    );
}

#[test]
fn watcher_event_mapping_uses_filesystem_state() {
    let repo = TempRepo::new();
    repo.write("a.txt", "hello\n");
    repo.mkdir("sub");
    let root = repo.root();

    // Existing file -> Upsert.
    let mut event = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File));
    event.paths = vec![root.join("a.txt")];
    assert_eq!(
        map_event(root, &event),
        vec![RawKind::Upsert(PathBuf::from("a.txt"))]
    );

    // Existing directory -> RescanDir.
    let mut event =
        notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::Folder));
    event.paths = vec![root.join("sub")];
    assert_eq!(
        map_event(root, &event),
        vec![RawKind::RescanDir(PathBuf::from("sub"))]
    );

    // Removed/non-existent path -> Remove.
    let mut event = notify::Event::new(notify::EventKind::Remove(notify::event::RemoveKind::File));
    event.paths = vec![root.join("gone.txt")];
    assert_eq!(
        map_event(root, &event),
        vec![RawKind::Remove(PathBuf::from("gone.txt"))]
    );

    // Path outside the root -> ignored.
    let mut event = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File));
    event.paths = vec![PathBuf::from("/definitely/outside/file.txt")];
    assert!(map_event(root, &event).is_empty());

    // Ignore files -> RescanRoot.
    for ignore in [".gitignore", ".ignore", ".seekignore", ".git/info/exclude"] {
        let mut event =
            notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any));
        event.paths = vec![root.join(ignore)];
        assert_eq!(
            map_event(root, &event),
            vec![RawKind::RescanRoot],
            "{ignore}"
        );
    }

    // Access events -> ignored.
    let mut event = notify::Event::new(notify::EventKind::Access(notify::event::AccessKind::Read));
    event.paths = vec![root.join("a.txt")];
    assert!(map_event(root, &event).is_empty());

    // need_rescan -> RescanRoot.
    let mut event = notify::Event::new(notify::EventKind::Other);
    event.attrs.set_flag(notify::event::Flag::Rescan);
    assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);

    // Rename event with both paths: the old path is removed, the new path is upserted.
    let mut event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
        notify::event::RenameMode::Both,
    )));
    event.paths = vec![root.join("old.txt"), root.join("a.txt")];
    assert_eq!(
        map_event(root, &event),
        vec![
            RawKind::Remove(PathBuf::from("old.txt")),
            RawKind::Upsert(PathBuf::from("a.txt")),
        ]
    );
}

#[test]
fn in_memory_batch_apply_with_synthetic_raw_changes_publishes_generation() {
    let repo = TempRepo::new();
    repo.write(".gitignore", "ignored.txt\n");
    repo.write("a.txt", "needle alpha\n");
    repo.write("dir/b.txt", "needle beta\n");
    backdate_tree(repo.root(), 10);
    let out = repo.run(&["index", "add", "."]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let id_hex = root_id(&repo);
    let id = RootId::from_hex(&id_hex).unwrap();
    let paths = AppPaths::from_data_dir(repo.data_dir());
    let generation = match Generation::open_current(&paths.root_dir(&id), id).unwrap() {
        OpenOutcome::Valid(generation) => generation,
        other => panic!("expected valid generation, got {}", other.state_str()),
    };
    let mut memory =
        MemoryIndex::from_generation(&generation, generation.meta.policy.clone()).unwrap();
    assert_eq!(memory.doc_count(), 2);
    assert_eq!(memory.dir_count(), 1);
    drop(generation);

    // Mutate the tree and apply synthetic RawChanges through the debouncer types.
    repo.write("a.txt", "needle delta\n");
    repo.write("c.txt", "needle gamma\n");
    repo.write("newdir/x.txt", "needle xray\n");
    repo.write("ignored.txt", "needle ignored\n");
    fs::remove_file(repo.path("dir/b.txt")).unwrap();
    let raw = vec![
        RawKind::Upsert(PathBuf::from("a.txt")),
        RawKind::Upsert(PathBuf::from("c.txt")),
        RawKind::Remove(PathBuf::from("dir/b.txt")),
        RawKind::Upsert(PathBuf::from("ignored.txt")),
        RawKind::RescanDir(PathBuf::from("newdir")),
    ];
    let changes: Vec<(PathBuf, ChangeKind)> = raw.into_iter().map(debounce_change).collect();
    let applied = memory.apply_changes(repo.root(), &changes).unwrap();
    assert!(applied >= 4, "applied={applied}");
    assert!(memory.doc(b"c.txt").is_some());
    assert!(memory.doc(b"newdir/x.txt").is_some());
    assert!(memory.doc(b"ignored.txt").is_none());
    assert!(memory.doc(b"dir/b.txt").is_none());
    assert!(memory.dir_paths().any(|path| path == b"newdir"));

    // Publish under the root lock and verify the generation on disk.
    let lock = RootLock::acquire_for(&paths, id, repo.root(), Duration::from_millis(200)).unwrap();
    let next = next_generation(&paths.root_dir(&id)).unwrap();
    let published = memory
        .write_generation(&paths, repo.root(), id, next, "test")
        .unwrap();
    drop(lock);
    assert_eq!(published.generation, next);
    let reopened = match Generation::open_current(&paths.root_dir(&id), id).unwrap() {
        OpenOutcome::Valid(generation) => generation,
        other => panic!("expected valid generation, got {}", other.state_str()),
    };
    assert_eq!(reopened.generation, next);
    assert_eq!(reopened.meta.built_by, "test");
    assert_eq!(reopened.meta.doc_count, memory.doc_count() as u64);
    assert_eq!(reopened.meta.dir_count, memory.dir_count() as u64);
    drop(reopened);

    // Indexed search sees the published changes.
    let (found, summary) = indexed_search(&repo, "gamma");
    assert!(found.iter().any(|p| p == "c.txt"), "{found:?}");
    assert_eq!(summary["snapshot"]["generation"].as_u64().unwrap(), next);
    let (found, _) = indexed_search(&repo, "xray");
    assert!(found.iter().any(|p| p == "newdir/x.txt"), "{found:?}");
    let (found, _) = indexed_search(&repo, "beta");
    assert!(found.is_empty(), "{found:?}");
    let (found, _) = indexed_search(&repo, "ignored");
    assert!(found.is_empty(), "{found:?}");

    // RescanRoot after unignoring ignored.txt picks up the newly allowed file.
    repo.write(".gitignore", "");
    let applied = memory
        .apply_changes(repo.root(), &[(PathBuf::new(), ChangeKind::RescanRoot)])
        .unwrap();
    assert!(applied >= 1, "applied={applied}");
    assert!(memory.doc(b"ignored.txt").is_some());
    let lock = RootLock::acquire_for(&paths, id, repo.root(), Duration::from_millis(200)).unwrap();
    let next2 = next_generation(&paths.root_dir(&id)).unwrap();
    memory
        .write_generation(&paths, repo.root(), id, next2, "test")
        .unwrap();
    drop(lock);
    let (found, _) = indexed_search(&repo, "ignored");
    assert!(found.iter().any(|p| p == "ignored.txt"), "{found:?}");
}

#[test]
fn daemon_status_escapes_control_characters_in_root_paths() {
    let repo = TempRepo::new();
    let evil = "evil\x1b]0;PWNED\x07root";
    repo.write(&format!("{evil}/needle.txt"), "needle here\n");
    let out = repo.run(&["index", "add", evil]);
    assert_eq!(code(&out), 0, "stderr: {:?}", stderr(&out));
    assert!(!out.stdout.contains(&0x1b) && !out.stdout.contains(&0x07));

    let guard = start_daemon(&repo, &[]);
    wait_for_condition(
        Duration::from_secs(10),
        "daemon status to list the root",
        || {
            client(&repo)
                .status()
                .ok()
                .is_some_and(|payload| payload.roots.iter().any(|root| root.path.contains(evil)))
        },
    );

    let out = repo.run(&["daemon", "status"]);
    assert_eq!(code(&out), 0, "stderr: {:?}", stderr(&out));
    for (label, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
        assert!(
            !bytes.contains(&0x1b),
            "daemon status {label} leaked raw ESC: {:?}",
            String::from_utf8_lossy(bytes)
        );
        assert!(
            !bytes.contains(&0x07),
            "daemon status {label} leaked raw BEL: {:?}",
            String::from_utf8_lossy(bytes)
        );
    }
    assert!(
        stdout(&out).contains("evil\\x1B]0;PWNED\\x07root"),
        "escaped path expected: {:?}",
        stdout(&out)
    );
    drop(guard);
}

#[test]
fn daemon_start_tightens_loose_daemon_lock_permissions() {
    let repo = TempRepo::new();
    let daemon_dir = repo.data_dir().join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let lock = daemon_dir.join("daemon.lock");
    fs::write(&lock, b"").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();

    let guard = start_daemon(&repo, &[]);
    assert_eq!(
        fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
        0o600,
        "daemon.lock should be tightened to 0600 on daemon start"
    );
    drop(guard);
}

/// B5 regression: when the startup reconcile has changes to publish but the
/// root writer lock is held, the daemon must not stay stuck in `building`; it
/// moves to `watching` with the pending publish and retries until the lock is
/// released, after which generation advances and `flush` succeeds.
#[test]
fn daemon_startup_publish_busy_retries_after_root_lock_release() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle alpha\n");
    backdate_tree(repo.root(), 30);
    assert_eq!(code(&repo.run(&["index", "add", "."])), 0);
    let id_hex = root_id(&repo);
    let id = RootId::from_hex(&id_hex).unwrap();
    // A new file created after the build makes startup reconcile dirty.
    repo.write("b.txt", "needle beta\n");
    backdate_tree(repo.root(), 3);

    let paths = AppPaths::from_data_dir(repo.data_dir());
    let held = RootLock::acquire_for(&paths, id, repo.root(), Duration::from_millis(50)).unwrap();
    let guard = start_daemon(&repo, &[]);

    // The publish is blocked by the lock but the root must leave `building`.
    wait_root_state(&repo, &id_hex, "watching");
    wait_for_condition(
        Duration::from_secs(5),
        "pending startup publish visible while lock held",
        || {
            client(&repo).status().ok().is_some_and(|payload| {
                payload.roots.iter().any(|root| {
                    root.root_id == id_hex && root.generation == Some(1) && root.pending >= 1
                })
            })
        },
    );
    // Flush reports busy rather than an internal `building` error.
    let err = client(&repo)
        .flush(Some(&id_hex))
        .expect_err("flush must not publish while the root lock is held");
    assert!(
        format!("{err:?}").to_lowercase().contains("busy")
            || err.to_string().to_lowercase().contains("busy"),
        "unexpected flush error: {err:?}"
    );

    // Release the lock: the retry timer publishes generation 2 without any
    // explicit flush, and a later flush succeeds.
    drop(held);
    wait_for_condition(
        Duration::from_secs(10),
        "daemon retry publishes generation 2 after lock release",
        || current_generation(&repo, &id_hex).is_some_and(|generation| generation >= 2),
    );
    wait_root_state(&repo, &id_hex, "watching");
    let result = client(&repo)
        .flush(Some(&id_hex))
        .expect("flush succeeds after the lock is released");
    assert_eq!(result.generation, Some(2));
    let (found, _) = indexed_search(&repo, "needle");
    assert!(
        found.iter().any(|path| path.ends_with("b.txt")),
        "new file missing from published index: {found:?}"
    );
    let status = repo.run(&["daemon", "status"]);
    assert_eq!(code(&status), 0, "stderr: {}", stderr(&status));
    assert!(
        !stdout(&status).contains("building"),
        "daemon stuck building: {}",
        stdout(&status)
    );
    drop(guard);
}

/// NB7 regression: concurrent `daemon start` invocations are serialized by the
/// start lock; exactly one starts the daemon and the others report the live
/// daemon instead of unlinking its socket/pid/state files.
#[test]
fn concurrent_daemon_starts_spawn_a_single_live_daemon() {
    let repo = TempRepo::new();
    repo.write("a.txt", "needle alpha\n");
    let workers = 4usize;
    let barrier = std::sync::Barrier::new(workers);
    let outputs: Vec<std::process::Output> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let barrier = &barrier;
                let repo = &repo;
                scope.spawn(move || {
                    barrier.wait();
                    repo.run_env(
                        repo.root(),
                        &["daemon", "start"],
                        &[("SEEK_DAEMON_IDLE_SECS", "120")],
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut started_pid = None;
    let mut started = 0usize;
    let mut already = 0usize;
    for out in &outputs {
        assert_eq!(
            code(out),
            0,
            "daemon start failed: stdout={:?} stderr={:?}",
            stdout(out),
            stderr(out)
        );
        let text = stdout(out);
        if text.starts_with("daemon started (pid ") {
            started += 1;
            started_pid = Some(parse_started_pid(&text));
        } else if text.starts_with("daemon already running (pid ") {
            already += 1;
        } else {
            panic!("unexpected start output: {text:?}");
        }
    }
    assert_eq!(started, 1, "exactly one start should spawn: {outputs:?}");
    assert_eq!(already, workers - 1);
    let pid = started_pid.expect("started pid");
    let mut guard = DaemonGuard {
        data_dir: repo.data_dir().to_path_buf(),
        pid: Some(pid),
    };
    assert!(pid_alive(pid), "spawned daemon is not alive");
    // The live daemon serves status and its pid file still points at it.
    let payload = client(&repo).status().expect("daemon status after race");
    assert_eq!(payload.pid, pid);
    let pid_file = AppPaths::from_data_dir(repo.data_dir()).daemon_pid_path();
    assert_eq!(
        fs::read_to_string(&pid_file)
            .expect("pid file")
            .trim()
            .parse::<u32>()
            .unwrap(),
        pid
    );
    let out = repo.run(&["daemon", "stop"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    guard.disarm();
}
