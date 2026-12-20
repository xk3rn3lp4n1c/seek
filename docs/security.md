# Seek security & privacy

Seek is a local-first developer search tool. This page describes what it stores, where, what it deliberately excludes, what it does **not** protect you from, and how to reduce risk. It reflects the 0.1.0 implementation (`src/policy/`, `src/config.rs`, `src/output/`, `src/storage/` (`files/`, `trigrams/`, `generation/`, `lock.rs`), `src/daemon/`, `src/scanner/`).

**One-sentence version:** Seek never sends anything over the network, excludes many common secret-bearing files by default and keeps its data directory private to your user, but it is a search tool, not a secret scanner — anything inside the directories you search (or enroll in an index) can be found, printed in results, and (as paths, metadata and trigram postings) stored in the index.

---

## 1. Offline by design

- Seek has no HTTP client, opens no network sockets and collects no telemetry or analytics. The only IPC is a Unix-domain socket used by the `daemon` subcommands (see [§8](#8-ipc-and-the-daemon)).
- Nothing is uploaded, synchronized or shared between machines.
- The only side effect outside its data directory is the editor or platform opener launched from the TUI when you press `Enter` on a file (`$VISUAL`/`$EDITOR` or the platform's default opener). Searches, index builds and the daemon never modify the searched trees.

---

## 2. What the index stores, and where

All persistent state lives in one per-user data directory (architecture §5.1):

| Platform | Default data directory |
| --- | --- |
| macOS | `~/Library/Application Support/seek` |
| Linux | `$XDG_DATA_HOME/seek`, falling back to `~/.local/share/seek` |
| Windows | `%LOCALAPPDATA%\seek` |

Set `SEEK_DATA_DIR` to override the location (it must be an absolute path: relative values are rejected with exit 2; the daemon inherits it when started by `seek daemon start`). Nothing is created until an index or daemon command runs.

| Path | Contents |
| --- | --- |
| `roots.json` | Enrolled roots: root id, absolute canonical path, display name, enrollment time |
| `roots/<root_id>/current` | Number of the active generation (plain text) |
| `roots/<root_id>/gen-NNNNNNNNNN/meta.json` | Root path, generation number, build time and duration, builder (`cli`/`daemon`), document/dir/byte/trigram/posting counts, file sizes, and the **index policy** |
| `roots/<root_id>/gen-NNNNNNNNNN/files.bin` | Every indexed **file and directory path** (root-relative), plus each file's size, modification time and a "has trigrams" flag |
| `roots/<root_id>/gen-NNNNNNNNNN/trigrams.bin` | Sorted index of every distinct 3-byte sequence in indexed file contents and, for each, the list of document ids that contain it |
| `locks/roots.lock`, `locks/root-<id>.lock` | Advisory writer lock files (empty) |
| `daemon/daemon.lock`, `daemon/daemon.start.lock`, `daemon/daemon.pid` | Singleton lock, start-serialization lock and process id |
| `daemon/state.json` | Daemon heartbeat: pid, version, timestamps, per-root state, generation, pending count, last error |
| `daemon/daemon.log` | Daemon diagnostics (tracing output), truncated on each `daemon start` |
| `daemon/seek.sock` | IPC Unix-domain socket (Unix only) |

**What is *not* stored:** file contents, line snippets, search queries, result sets, file hashes, or anything from files that were not indexed. The index is a snapshot of an enrolled root as of its last build, not an index of your whole computer.

**But the index is still sensitive.** It reveals:

- the full list of indexed paths, sizes and modification times (including files you would not want a colleague to know exist, e.g. under a directory you enrolled);
- which files contain a given 3-byte sequence (trigram postings). An attacker who can read `trigrams.bin` and `files.bin` can test whether a particular 3-byte sequence — including fragments of a password or key — occurs in a particular file, and can infer a lot from the key set and posting sizes. Trigram keys are stored unencrypted and unfiltered (every 3-byte window of every indexed file, except windows containing a newline).

So treat the data directory with the same care as the indexed trees themselves. Use `seek index clear` or `seek index remove` to delete index data; the indexed source trees are untouched.

### 2.1 Permissions

- On Unix, the data directory and its subdirectories are created **0700** (`roots/`, `locks/`, `daemon/`). If an existing directory has looser permissions it is tightened to 0700 when Seek sets up the layout (`ensure_layout` / directory creation).
- Every file Seek creates there is created **0600**; files opened for writing (including lock files and `daemon.lock`) have looser existing permissions tightened to 0600: `roots.json`, `meta.json`, `files.bin`, `trigrams.bin`, `current`, lock files, `daemon.pid`, `state.json`, `daemon.log`, and the IPC socket (`0600` inside the 0700 `daemon/` directory). Files that are only **read** (existing index files, `state.json`, `daemon.log` when printing a tail) are not chmod'ed by readers; they keep whatever permissions they already had until a writer next creates or opens them.
- On Windows, file-system permissions are inherited from the user profile (`%LOCALAPPDATA%`); Seek does not add ACLs.
- Registry, lock and pointer writes are atomic (temporary file, fsync, rename) so a crash cannot leave a half-written `roots.json` or `current`.

---

## 3. What is excluded by default

Filtering is applied identically to direct scans, index builds and reconciliation, with this precedence (first hit wins):

1. Sensitive paths (below) — unless `--include-sensitive`.
2. Hidden files and directories (dotfiles) — unless `--hidden`.
3. Default-skip directories (below) — unless `--no-ignore`.
4. Ignore files: `.seekignore` (highest) > `.ignore` > `.gitignore` > `.git/info/exclude` > global git ignore — unless `--no-ignore`.
5. Symbolic links — unless `--follow`.
6. Anything that is not a regular file or directory (FIFO, socket, device).
7. Files whose extension is not in `--ext` (when given).
8. Files larger than `--max-file-size` (default 4 MiB; `0` = unlimited).
9. Before opening: files with a NUL byte in their first 8192 bytes are treated as binary and skipped.

### 3.1 Ignore-file semantics

Seek uses git's ignore syntax with a hybrid repository rule (`src/scanner/walk.rs::in_git_repo`, `configure_walk_builder`):

- **Inside a Git repository** (a `.git` directory *or* file exists at the search root or any of its ancestors): the repository's `.gitignore` files apply with ripgrep-style semantics — searching a subdirectory of a repository still honours the repository-root `.gitignore` (and nested ones on the way down). Parent directories above the repository are never consulted.
- **Outside any Git repository:** ignore files at or below the search root apply (including the search root's own `.gitignore`, `.ignore` and `.seekignore`), but ignore files in ancestor directories above the root are **not** loaded. This prevents, for example, a `*` in a home-directory `.gitignore` from silently hiding a whole project.
- `.git/info/exclude` and the user's global git ignore file apply inside repositories. `.seekignore` uses the same syntax as `.gitignore` and takes precedence over `.ignore` and `.gitignore`.
- Ignore files are resolved as a snapshot per search. In `--mode indexed` (no reconciliation) they are re-read from the working tree at query time; edit an ignore file and the next query sees it.

### 3.2 Sensitive-path denylist

Excluded **even with `--hidden` or `--no-ignore`**; re-enabled only by `--include-sensitive` (which prints a warning to stderr). Matching is on the basename, case-sensitive.

**Sensitive directories (pruned with their contents):**

```text
.ssh  .gnupg  .aws  .azure  .kube  .docker  .password-store  .1password
.secrets  .pki  .terraform.d  Keychains
```

**Sensitive files — exact names:**

```text
.netrc  _netrc  .npmrc  .pypirc  .htpasswd  .pgpass  .my.cnf  .git-credentials
.bash_history  .zsh_history  .python_history  .history
credentials  credentials.json  credentials.yml  credentials.yaml
secrets.yml  secrets.yaml  secrets.json  service-account.json
```

**Sensitive files — pattern rules:**

| Rule | Excluded | Not excluded |
| --- | --- | --- |
| Dotenv files | `.env`; `.env.<anything>` | `.env.example`, `.env.sample`, `.env.template`, `.env.dist`, `.env.defaults` (and only those exact suffixes: `.env.example.local` **is** excluded) |
| Key/certificate/secret stores (suffix) | `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.jks`, `*.keystore`, `*.kdbx`, `*.ppk` | anything else |
| SSH key prefixes | `id_rsa*`, `id_dsa*`, `id_ecdsa*`, `id_ed25519*` | any `*.pub` (e.g. `id_rsa.pub`) |

The exact lists live in `src/policy/lists.rs` (`SENSITIVE_DIRS`, `SENSITIVE_FILE_NAMES`, `SENSITIVE_FILE_SUFFIXES`, `SENSITIVE_KEY_PREFIXES`, `ENV_ALLOWED_SUFFIXES`) and are covered by unit tests.

Remember that the hidden filter is separate: `.env` and `.ssh/` are dotfiles, so `--include-sensitive` **alone** does not search them — you need `--hidden --include-sensitive`. `--no-ignore` does not imply `--hidden`.

When `--include-sensitive` is active on a search, this warning is printed once to stderr:

```text
seek: warning: --include-sensitive: searching files normally excluded (.env*, *.pem, *.key, id_rsa*, .ssh/, …); results may contain secrets
```

For an index, the equivalent is `seek index add <path> --include-sensitive` (stored as `include_sensitive: true` in `meta.json` and in `index status`). `index add` and `index rebuild` print the same warning once to stderr when `--include-sensitive` is given.

### 3.3 Default-skip directories

VCS metadata, build output and dependency directories are skipped unless `--no-ignore` is given (for a search) or the index was built with `--no-ignore`:

```text
.git  .hg  .svn  .idea  .vscode  node_modules  bower_components  vendor  target
dist  build  out  .next  .nuxt  .svelte-kit  .output  .cache  .parcel-cache
.turbo  .gradle  .venv  venv  __pycache__  .tox  .mypy_cache  .pytest_cache
.ruff_cache  .terraform  Pods  DerivedData  .dart_tool  coverage  .nyc_output
obj  _build  deps  elm-stuff  .elixir_ls
```

`.git` is skipped both as a default-skip directory and because it is hidden, so it is never searched even with `--hidden`; `--no-ignore` alone does not reveal hidden directories, and `--hidden` alone still skips default-skip directories. Only `--hidden --no-ignore` together search inside `.git`, `node_modules`, `target`, etc.

---

## 4. `.seekignore`

`.seekignore` is a per-directory ignore file with `.gitignore` syntax and the highest precedence among ignore files (it overrides `.ignore` and `.gitignore` rules, including negations). Use it to keep project-specific secrets or noise out of both scans and indexes without touching `.gitignore`:

```gitignore
# .seekignore
*.local
fixtures/credentials/
config/production.*
```

- It is read regardless of whether it is hidden, so a `.seekignore` at the search root is always active (unless `--no-ignore`).
- `--no-ignore` disables `.seekignore` along with every other ignore source. Sensitive-path rules still apply.
- An index records the ignore outcome, not the rules: after editing `.seekignore`, run `seek index rebuild` (or let the daemon notice the change — it triggers a full reconcile of that root) so previously indexed files disappear from the index.
- `.seekignore` cannot re-include sensitive paths: the sensitive denylist is evaluated before ignore files. Use `--include-sensitive` for that.

---

## 5. Escape hatches and their caveats

| Flag | Effect | Caveat |
| --- | --- | --- |
| `--include-sensitive` | Disables the sensitive-path denylist for this search (or for an index build with `index add`/`index rebuild`). | Results may contain live credentials, keys and history files. A warning is printed. Pair with `--limit` and a tight `PATH` when possible. |
| `--hidden` | Includes dotfiles and dot-directories. | Exposes `.git` history (when combined with `--no-ignore`), `.env` (with `--include-sensitive`), editor/IDE state, shell caches and caches in general. |
| `--no-ignore` | Disables `.gitignore`, `.ignore`, `.seekignore`, `.git/info/exclude`, the global git ignore and the default-skip directory list. | Searches `node_modules`, `vendor`, `target`, build output and anything the repository deliberately ignores. Large slowdowns and much larger indexes. Sensitive paths are still excluded. |
| `--follow` | Follows symbolic links. | A link inside the root can point anywhere, so `--follow` can search (and with `index add --follow` index) files **outside** the enrolled root. The walker detects link loops, but not links to unrelated trees. Only use it on trees you control. |
| `--max-file-size 0` | No size limit. | A single huge file is read into memory entirely; results and (for indexing) memory and index size grow accordingly. |
| `--threads N` | Worker threads (clamped to 1..=256; `0` = auto, capped at 32). | No security effect; bounded memory per thread by `--max-file-size`. A huge `N` is clamped instead of aborting on thread-pool creation. |

**Ignore rules are not a complete secret-detection mechanism.** The sensitive list covers common locations and names (`.env`, key files, cloud credentials, shell history), nothing more. It will not catch:

- secrets in ordinary files: config files with embedded passwords, `docker-compose.yml`, CI workflow files, `.envrc` (not matched — only `.env` and `.env.*` are), `*.p8`, `*.cer`, `*.der`, `*.asc`, `*.ovpn`, `*.mobileprovision`, `*.tfstate`, `*.tfvars`;
- secrets in files with different names in unusual directories (a `prod.env` or `keys/production.txt`);
- credentials in source code, test fixtures, logs, database dumps, or committed history;
- anything inside an archive or binary blob (binaries are skipped only when a NUL byte appears in the first 8192 bytes).

It can also over-exclude harmless files (`*.key` named non-key files, `credentials.json` example data). If your tree contains secrets outside the defaults, add `.seekignore` rules, keep sensitive trees out of enrolled roots, and prefer searching narrow paths over whole home directories.

---

## 6. Symbolic links

- Symlinks are **never followed by default**: a symlink entry is skipped (counted as `symlink` in the `pruned` stats) and is not indexed. This prevents loops and prevents search from escaping the search root through links.
- `--follow` (and `index add --follow`) enables the walker's link following with loop detection. As noted above, links may lead outside the root. An index built with `--follow` records `follow_links: true`; strict `--mode indexed` with `--follow` against an index built without it is an error.
- The reverse (query **without** `--follow` on an index built with it) is allowed but does **not** follow symlinks: for every indexed candidate, the query checks that each ancestor directory component under the enrolled root is a real directory (an `lstat` that rejects symlinked ancestors), and checks the final component itself for symlinks (`--file`/`--dir` hits and fuzzy path-table hits are filtered the same way). Files reached through a symlinked ancestor are therefore never returned by `--mode indexed`, `--mode auto` or `--global` unless the query itself passes `--follow`; `--mode auto` stays equal to `--mode scan`.
- Enrolled root paths are canonicalized before being stored. Candidate paths read from an index are validated on load: relative, forward-slash separated, no `..` or `.` components, no absolute or empty components, and every parsed component must be a normal component; on non-Unix platforms the stored bytes `\` and `:` (path separators / drive prefixes on the host) are rejected as well. Files are opened as `enrolled_root.join(rel_path)`.

---

## 7. Terminal output, escaping and binary data

Search output frequently contains attacker-influenced text (file names and contents of repositories you did not write). Seek escapes it before it reaches a terminal or a JSON stream (`src/output/snippet.rs::escape_display`, shared by text output, JSON, warnings, the TUI, management command output (`index add/list/status/remove/clear`, `daemon start/status`), daemon log tails and fatal `error:` messages):

- UTF-8 decoding is lossy: invalid bytes become `U+FFFD`.
- Every Unicode control character becomes `\xNN` (code point ≤ U+007F, e.g. ESC → `\x1B`, DEL → `\x7F`) or `\u{NNNN}` (for example NEL `U+0085` → `\u{0085}`).
- Bidirectional-override and zero-width direction marks are escaped as `\u{NNNN}` so text cannot visually reorder a displayed line: `U+202A`–`U+202E`, `U+2066`–`U+2069`, `U+200E`, `U+200F`.
- Tabs are kept in CLI output and expanded to spaces in the TUI; newlines cannot appear in output fields (one record per line).
- JSON output contains no ANSI escapes, and every JSON string field is escaped by the same routine, so `--json` output printed to a terminal is inert too. Match `ranges` are byte offsets into the escaped `text`, and fuzzy `positions` are Unicode-scalar indices into the escaped `path` (remapped when escaping expands a character, e.g. ESC → `\x1B`).
- The TUI escapes all file names, preview text and snippets before rendering; the only raw terminal sequences are ratatui's own styling.

This means a file containing `\x1b]52;…` (OSC 52 clipboard write) or carriage-return tricks cannot inject terminal commands through Seek's output. It does not make the *content* safe to act on: a snippet can still contain text that looks like a prompt or instructions, and non-ASCII homoglyphs are not normalized.

**Binary files.** A file is skipped as binary when a NUL byte occurs in its first 8192 bytes. There is no UTF-8 validity heuristic: invalid UTF-8 is searched and rendered lossily, and a file whose first NUL appears after 8192 bytes is searched as text (escaped on output). Empty files and files shorter than 3 bytes are indexed as documents but contribute no trigrams.

---

## 8. IPC and the daemon

- The daemon communicates over **one Unix-domain socket**: `<data_dir>/daemon/seek.sock`. It is created inside the 0700 `daemon/` directory with mode **0600** (and re-created if a stale socket is found: a socket that refuses connections is unlinked; one that accepts is treated as a running daemon).
- There is **no TCP listener, no network protocol, no remote access, and no authentication token**: access control is the file-system permission on the socket. Any process running as the same user can send `ping`, `status`, `flush`, `reload` or `shutdown`. Treat other processes running as your user as trusted.
- Request handling is deliberately small: one JSON request line (max 64 KiB) per connection, 2-second read timeout, fixed command set (`ping`, `status`, `shutdown`, `flush`, `reload`), one JSON response line. Parse errors, oversized lines and unknown commands get an error response and the connection is closed; a connection that sends data without a terminating newline (or sends nothing) hits the read timeout and is closed silently, and connections are served one at a time by the control loop (a slow client can delay other requests until its 2-second read timeout or the `flush`/`reload` acknowledgement timeout).
- The daemon does not execute queries and never returns file contents over IPC. It only reports state and counters.
- The daemon inherits the environment of `seek daemon start` (including `SEEK_DATA_DIR`), runs with the user's privileges, has no privileged helper and never elevates.
- **Windows:** the daemon is not supported in 0.1.0. `daemon start|status|stop|run` fail with `error: daemon is not supported on this platform` (exit 2). Scanning, indexing, global search and the TUI work without it.
- `daemon/state.json` and `daemon/daemon.log` are 0600 like all other data files; they contain paths and error messages, not file contents.

---

## 9. Destructive and state-changing commands

| Command | Effect | Confirmation |
| --- | --- | --- |
| `seek index add <PATH>...` | Enrolls directories and writes index generations under `roots/<id>/`. | None (non-destructive to the tree). Only directories you name explicitly. |
| `seek index rebuild [PATH]` | Publishes a new generation, garbage-collects old ones. | None (non-destructive). |
| `seek index remove <PATH>... [--yes]` | Deletes the registry entry and the whole `roots/<id>/` directory. | Prompts `Remove index for <path> (id …)? [y/N]` unless `--yes`. Without a terminal on stdin, `--yes` is **required** (exit 2 otherwise). |
| `seek index clear [--yes]` | Same for every enrolled root; writes an empty registry. | Prompts `Remove all N enrolled roots and their indexes? [y/N]` unless `--yes`; `--yes` required without a terminal. |
| `seek daemon start` / `stop` | Starts/stops the background process and its watcher. | None. `stop` is graceful (`shutdown`, then `SIGTERM` after the wait). |
| `seek --interactive`, `Enter` | Suspends the TUI and launches `$VISUAL`/`$EDITOR`/opener on the selected file. | None (the editor is a program you configured). |

Confirmation answers are read from stdin; only `y`/`yes` (case-insensitive) confirm, anything else declines (exit 1, nothing removed). Removing or clearing an index never deletes source files. No search command writes to a searched tree, and no command writes outside the data directory except an editor launched from the TUI.

---

## 10. Implementation safety (Rust)

- The crate is **safe Rust apart from three audited calls in one file**. `grep -rn unsafe src/` finds exactly three `unsafe` blocks, all in `src/daemon/client.rs`, all Unix-only and all plain `libc::kill(pid, sig)` calls: `pid_alive` (`kill(pid, 0)`, an existence/permission probe that delivers no signal and treats `EPERM` as alive), `terminate_process` (`SIGTERM`, used by `daemon stop` only after its graceful wait times out) and `kill_process` (`SIGKILL`, used only by test guards). Each has a `// SAFETY:` comment; `pid` is validated to `1..=i32::MAX` before the call and no pointers or memory are involved. Non-Unix builds compile stubs that return `false`. Any future `unsafe` must be isolated and justified the same way.
- Dependencies that touch OS interfaces — `ignore` (directory traversal, hidden/ignore handling), `notify` (file watching), `ratatui`/`crossterm` (terminal control), `dirs` (data directory) — encapsulate their own `unsafe` internally and are used through their safe APIs only. `libc` (Unix only) is used solely for the three `kill` calls listed above.
- Performance-sensitive operations use safe crates rather than hand-written SIMD: `memchr`/`memmem` for literal search, `regex` for regular expressions, `rayon` for parallelism, `blake3` for root ids.
- Index files are validated on every load (magic bytes, versions, lengths, bounds, path validity, sort order, posting counts against `meta.json`); all header count/offset arithmetic is overflow-checked and each computed region is checked against the actual file length before any allocation, so malformed `files.bin`/`trigrams.bin` headers are rejected as `IndexCorrupt` (never a panic or oversized allocation). Posting lists are decoded lazily, and every decoded doc id is bounds-checked against `files.bin`'s doc count before it is used (out-of-range ids are reported as `corrupt index`, not asserted on); `files.bin` accessors are also panic-free for bad ids. A corrupt file never yields results and never panics: strict `--mode indexed` exits 2 with a rebuild hint, `auto` falls back to direct scan with a warning. Readers never repair; `index rebuild` (or a daemon rebuild) recovers a corrupt or unparseable `current` pointer by publishing generation `max(existing gen-*) + 1`, treating the bad pointer as 0. `daemon.log` tail output after a failed `daemon start` reads at most the last 64 KiB and escapes each line.
- The watcher → indexer channel is bounded (4096 messages); overflow drops fine-grained events and enqueues a whole-root rescan, and each root's debouncer collapses a pending set of 100 000 distinct paths into a root rescan.
- Parser, formatter and state-machine logic (CLI, TUI `App::update`, index readers) is covered by unit and integration tests in `tests/`.

---

## 11. Threat notes and residual risks

| Concern | Status |
| --- | --- |
| Network exfiltration | None: no network code, no telemetry, no remote logging. |
| Data at rest | Index is unencrypted; paths, sizes, mtimes and trigram postings are protected only by OS file permissions (0700/0600) and the security of your user account. Disk encryption is the mitigation for a stolen machine. |
| Index content inference | Trigram postings can reveal whether a 3-byte sequence occurs in a file. Do not enroll roots whose existence or vocabulary is sensitive; use `.seekignore` and `index remove`/`clear`. |
| Secret files found by search | Sensitive denylist, default-skip dirs and `.seekignore` reduce exposure but are heuristics (see §5). Searching with `--include-sensitive`, `--hidden` or `--no-ignore` widens what can appear on stdout, in JSON, in the TUI preview and in terminal scrollback or pipes. |
| Terminal escape injection | Mitigated: control characters and bidi/zero-width direction marks are escaped in search text, JSON, TUI, management/daemon command output, daemon log tails and fatal error messages. Homoglyphs and prompt-injection-style text are not sanitized. |
| Symlink escape | Default is safe (links not followed, including indexed candidates with symlinked ancestors). `--follow` can read files outside the root; use only on trusted trees. |
| Symlink race (TOCTOU) | The walker and index verifier check symlink status before opening; a local attacker who can modify the tree concurrently with a scan could swap a path between check and open. Seek does not use `O_NOFOLLOW` across all opens. This only matters when scanning directories writable by other users. |
| Malicious files | Invalid UTF-8, NUL bytes, huge lines, missing trailing newlines and files that disappear or shrink while being read are handled without panics. Size (`--max-file-size`, default 4 MiB) and candidate-count (`MAX_CANDIDATES = 4_000_000`) limits bound memory per file and per query; `--max-file-size 0` removes the per-file bound. |
| Stale results in `--mode indexed` | Strict snapshot mode can miss added/changed files (it never reports stale matches, because every candidate is verified against current bytes). Use `--mode auto` (default) or the daemon for freshness; a summary in `indexed` mode always says `snapshot`. |
| Undetected content changes | Change detection uses `(size, mtime)` plus a 1-second racy window against the build time; no content hash is stored. An edit that preserves both size and mtime (or a deliberate timestamp rollback) is invisible to reconcile and to the daemon. Strict `indexed` verification still matches candidates against current bytes, so results are never stale, but such a file can be missed until the next `seek index rebuild`. |
| Daemon trusted by same user | Any process as your user can query/stop/reload the daemon over the 0600 socket. No privilege separation is attempted. |
| Process signalling by pid | `daemon stop` sends `SIGTERM` (then `SIGKILL`) to the pid reported by the daemon's `shutdown` reply (falling back to `daemon.pid` / `state.json`), and `daemon start`/`status` report the pid from those files. Pids are range-checked (`1..=i32::MAX`) but not otherwise authenticated, so pid reuse by another process of the same user is a theoretical race. `kill(pid, 0)` never delivers a signal. |
| `SEEK_DATA_DIR` / `$VISUAL` / `$EDITOR` | `SEEK_DATA_DIR` must be absolute (relative values are rejected with exit 2) but is otherwise respected as given. Do not run Seek with environment variables controlled by an untrusted party: `SEEK_DATA_DIR` redirects where index data is read/written, and `$VISUAL`/`$EDITOR` are executed on `Enter` in the TUI (the program is launched directly, not through a shell, so extra arguments are not shell-interpreted). |
| Command name collision | The binary is named `seek`, which collides with util-linux `seek(1)` on some Linux systems. Scripts should use an explicit path. |
| Shared data directory between versions | `schema_version` / `SCHEMA_VERSION` is 1. An index written by a newer, incompatible Seek is reported as `incompatible` and is never opened; `index rebuild` replaces it. |

---

## 12. Checklist for sensitive repositories

1. Enroll only the directories you need (`seek index add ~/work/project`), never a home directory.
2. Add a `.seekignore` for project-specific secrets and generated files (it wins over `.gitignore`).
3. Leave the defaults on: hidden files, ignore rules and the sensitive-path list are all on unless you disable them.
4. Avoid `--include-sensitive`, `--hidden` and `--no-ignore` for routine searches; when you need them, narrow `PATH` and use `--limit`.
5. Do not use `--follow` on trees containing links you do not control.
6. Treat `~/Library/Application Support/seek` (or `$SEEK_DATA_DIR`) like a cache of your source tree, because it is one. Use `seek index clear` to remove it.
7. Check `seek index status` to see what is enrolled and which policy each index was built with.
