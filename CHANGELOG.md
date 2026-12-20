# Changelog

All notable changes to Seek are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Nothing yet.

## [0.1.0] - 2026-12-20

Initial release. Version 0.1.0 is the first cut of Seek and is not yet a long-term-stable
release: the CLI, output formats and on-disk index formats may still change in later 0.x
versions (index formats are versioned and incompatible indexes are reported, never
misread).

### Added

- **Direct scan search.** Recursive, parallel literal and regex content search with
  bounded worker concurrency (`--threads`), line-oriented matching, 1-based line numbers
  and 1-based byte columns, snippets with trimming/windowing, and `--context` with
  grep-style `--` group separators.
- **File and directory search.** `--file` and `--dir` (literal or `--regex`,
  case-sensitive or `--ignore-case`).
- **Filters.** `--ext` (comma-separated, repeatable), `--hidden`, `--no-ignore`,
  `--include-sensitive`, `--follow`, `--max-file-size` (binary K/M/G suffixes, default
  4M, `0` unlimited), `--limit` (`-m`, `0` unlimited), `--threads` (`-j`).
- **Ignore and security policy.** `.seekignore` (highest precedence), `.ignore`,
  `.gitignore`, `.git/info/exclude` and global git ignore with hybrid git semantics
  (repository-gated inside a git repo; no ancestor leakage outside one); default-skip
  directories for VCS, dependencies and build output; sensitive-path denylist for
  `.env*`, key/certificate files, SSH key prefixes, cloud/credential directories and
  history files; symlinks skipped unless `--follow`; NUL-probe binary detection.
- **Output formats.** Colorized text with `--color auto|always|never` and `NO_COLOR`;
  NDJSON (`--json`) with `match`, `context`, `file`, `dir`, `fuzzy` and `summary`
  records; `--stats` block on stderr and `stats` object in JSON; control-character and
  bidi-override escaping for all displayed text; warning cap; clean broken-pipe
  handling; exit codes 0 (results), 1 (no results), 2 (fatal error).
- **Persistent index.** Per-root enrollment via `seek index add`, immutable generations
  with atomic `current` publish, garbage collection, crash recovery and advisory writer
  locks. `files.bin` (path + metadata table) and `trigrams.bin` (sorted sparse trigram
  index with ULEB128 delta postings, 257-bucket directory, positional reads).
- **Index management commands.** `index add`, `index list [--json]`,
  `index status [PATH] [--json]` (with metadata drift check), `index rebuild`,
  `index remove [--yes]`, `index clear [--yes]`; confirmation required for destructive
  commands on non-terminals.
- **Search modes.** `--mode scan`, `--mode indexed` (strict snapshot; verified matches,
  explicit errors for unenrolled roots, invalid/incompatible indexes, ineligible queries
  and policy incompatibility) and `--mode auto` (default; metadata reconcile +
  verified index candidates + live scan of added/changed files). Freshness (`live` /
  `snapshot`) reported in text summaries and JSON.
- **Trigram candidate filtering** with exact verification against current file bytes,
  scope intersection, extension and path re-filtering, reorder-window parallel build and
  deterministic output.
- **Fuzzy path search.** `--fuzzy`, `--fuzzy --file`, `--fuzzy --dir`; ranked results,
  default limit 100, JSON `score`/`positions`/`is_dir`.
- **Global scope.** `--global` searches every enrolled root with unique display
  prefixes; per-root strategies in auto mode.
- **File watcher and daemon (Unix only).** `daemon start|status|stop` and hidden
  `daemon run`; notify-based recursive watching, 400 ms/2000 ms debounce, in-memory
  index state with full generation rewrite per flush, external-rebuild detection,
  startup reconcile, idle shutdown (`SEEK_DAEMON_IDLE_SECS`, default 1800 s), heartbeat
  `state.json`, daemon freshness in search summaries, and local NDJSON IPC over a 0600
  Unix socket.
- **Interactive TUI.** `--interactive` with live search, preview pane, filter toggles,
  extension prompt, help overlay, global scope toggle, editor integration
  (`$VISUAL`/`$EDITOR` table and platform opener), bracketed paste, and terminal
  restoration on exit or panic.
- **Security defaults.** Private data directory (0700 directories, 0600 files and
  socket on Unix), no network access or telemetry, `unsafe` confined to three audited
  `libc::kill` wrappers in the daemon client (Unix only), data directory override via
  `SEEK_DATA_DIR`.
- **Benchmarks and documentation.** Criterion benches for literal matching, trigram
  build/query, verification and fuzzy ranking; corpus generator and benchmark script;
  `README.md`, `docs/cli.md`, `docs/index-format.md`, `docs/security.md`,
  `docs/architecture.md`, `docs/benchmarks.md`; LICENSE (MIT OR Apache-2.0) with
  LICENSE-MIT and LICENSE-APACHE.

### Changed

- Nothing; this is the first release.

Version compare links will be added when a public repository URL is announced.

[Keep a Changelog]: https://keepachangelog.com/en/1.1.0/
[Semantic Versioning]: https://semver.org/spec/v2.0.0.html
