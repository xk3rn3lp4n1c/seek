# Changelog

All notable changes to Seek are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Container image on GitHub Container Registry (GHCR).**
  `ghcr.io/xk3rn3lp4n1c/seek`, published for `linux/amd64` and `linux/arm64`
  with tags `0.1.0`, `0.1` and `latest` by the `Package (GHCR)` workflow
  (`.github/workflows/packages.yml`) on `v*` tag pushes and manual
  `workflow_dispatch` (`version`, `push_latest`). Built from the multi-stage
  `Dockerfile` (`rust:1.91-slim-bookworm` builder → `debian:bookworm-slim`
  runtime; non-root user `seek`, uid 10001). Package page:
  <https://github.com/xk3rn3lp4n1c/seek/packages>.

### Changed

- **MSRV corrected to Rust 1.91.** `Cargo.toml` now declares
  `rust-version = "1.91"` (was `1.89`): the locked dependency graph requires
  it — `notify` 9.0.1 / `notify-types` 2.3.1 declare `rustc >= 1.91`, so a
  1.89 toolchain fails `cargo check --locked`. The writer locks'
  `File::try_lock` still needs only 1.89.

## [0.1.0] - 2026-12-21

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
- **TUI usability and accessibility pass.** Width-aware, theme-aware renderer
  (`ui::render_themed`): selected rows use a `▸` marker and reverse-video padding;
  content rows left-elide paths and fall back to a two-line path + windowed snippet
  layout in narrow panes; the header windows long input around the cursor; the ext
  prompt shows an `⏎ apply · Esc cancel` hint when wide enough; errors with results
  render as a banner above the body instead of a blank list. The status bar now
  leads with transient state (warnings, error, notices, strategy, elapsed, scope,
  CLI-seeded options) and middle-ellipsizes flags. `Ctrl+B` returns to the previous
  scope (or the CLI base scope) and leaves global mode; `F2` opens a scrollable
  warnings overlay; the help overlay scrolls with `↑`/`↓`/`PgUp`/`PgDn`; `Tab` below
  80 columns flashes a notice instead of toggling the preview; the preview title
  left-elides long paths and the highlighted line is windowed around the match;
  `NO_COLOR` disables TUI colors while keeping attribute highlights and selection
  markers; cycling into fuzzy uses the CLI default limit of 100 unless `--limit` is
  set; bracketed paste converts newlines to a single space and drops control
  characters.
- **Security defaults.** Private data directory (0700 directories, 0600 files and
  socket on Unix), no network access or telemetry, `unsafe` confined to three audited
  `libc::kill` wrappers in the daemon client (Unix only), data directory override via
  `SEEK_DATA_DIR`.
- **Project logo and README branding.** Added `assets/logo.png` (2172×724 PNG,
  dark-background mark) and a centered logo header at the top of `README.md`.
- **Benchmarks and documentation.** Criterion benches for literal matching, trigram
  build/query, verification and fuzzy ranking; corpus generator and benchmark script;
  `README.md`, `docs/cli.md`, `docs/index-format.md`, `docs/security.md`,
  `docs/architecture.md`, `docs/benchmarks.md`; LICENSE (MIT OR Apache-2.0) with
  LICENSE-MIT and LICENSE-APACHE.

### Changed

- **Security hardening.** `SEEK_DATA_DIR` must be an absolute path (relative values
  exit 2); explicit `--threads` values are clamped to `1..=256` (auto unchanged at
  `1..=32`); `index add`/`index rebuild --include-sensitive` print the warning to
  stderr; corrupt index data (out-of-range posting doc ids, malformed headers) never
  panics (`auto` falls back to scan, strict `indexed` exits 2 with a rebuild hint);
  reverse `--follow` queries (without `--follow` on a `--follow` index) filter
  symlinked ancestors; management command output, daemon log tails and fatal error
  messages are escaped; JSON fuzzy `positions` index into the emitted escaped
  `path`; the watcher channel is bounded (4096) and the debouncer caps pending sets
  at 100,000 entries (escalating to a root rescan); MSRV declared as
  `rust-version = "1.91"` (the locked dependency graph requires it:
  `notify` 9.0.1 / `notify-types` 2.3.1 declare `rustc >= 1.91`).
- **Module layout refactored into folder modules.** The 15 largest modules were
  split into focused folder modules (`cli/`, `policy/`, `scanner/`, `output/`,
  `search/` incl. `indexed/`, `storage/` incl. `files/`, `trigrams/`,
  `generation/`, `indexer/` incl. `commands/`, `daemon/` incl. `memory/` and
  `server/`, `tui/` incl. `app/` and `ui/`, `watcher/`), each with a small
  `mod.rs` facade re-exporting the same public paths. Function and type names
  are unchanged; the largest file is `src/scanner/scan.rs` (581 lines).
  `docs/architecture.md`, `docs/cli.md`, `docs/index-format.md`,
  `docs/security.md` and `README.md` now point at the new submodules.

### Fixed

- **Scoped `auto`/`indexed` now match `scan` for explicit `PATH`s.** A directory
  passed as `PATH` is the filtering root in every mode: hidden, ignore,
  default-skip and sensitive checks apply to entries below it, never to its
  own ancestors, and a single-file `PATH` keeps depth-0 classification
  (sensitive basename, symlink, extension, size). Reconciliation, candidate
  re-filtering and symlink-ancestor checks are all rooted at the scope
  directory, so `auto` and `indexed` behave like `scan` inside
  `node_modules/`, `.hidden/` or other normally pruned directories.
- **Regex zero-length alternatives no longer hide matches.** The parsed HIR is
  transformed to the non-empty-match language of the pattern (new direct
  `regex-syntax = "0.8"` dependency), so `^|TODO` finds `TODO` at column 1,
  `^TODO` stays anchored, `x*|word` finds `word`, and `(^|TODO)here` matches
  `here` at line start and `TODOhere` anywhere; a pattern that can only match
  the empty string matches nothing. Zero-length matches are still discarded
  as a backstop.
- **Exact `--limit` reporting.** `limit_reached` (JSON summary/stats, stats
  block, TUI status) is `true` only when a result was actually suppressed by
  `--limit`: exactly N results with `--limit N` reports false, an (N+1)th
  result that could not be emitted reports true.
- **Streaming indexed verification.** `--mode indexed`/`auto` verification now
  streams events in bounded batches and checks `--limit`/cancel per match, so
  limits, context suppression and early stop behave identically to `scan`.
- **Multi-root strict `indexed` snapshot.** When indexed roots are on
  different generations, `freshness` remains `"snapshot"` but JSON `snapshot`
  is `null` and the text summary omits the ` | snapshot: …` segment (per-root
  generations stay in `roots[]`); roots sharing a generation still report the
  shared record.
- **Corrupt index recovery and header hardening.** `index rebuild` (and daemon
  rebuilds) recover an unparseable or missing `current` pointer by treating it
  as generation 0 and publishing `max(existing gen-*) + 1`; readers still report
  the index as corrupt until then. `files.bin`/`trigrams.bin` header parsing
  uses overflow-checked, length-bounded arithmetic before any allocation, so
  malformed headers yield `IndexCorrupt` instead of a panic or oversized
  allocation.
- **Daemon startup serialization and retry.** Concurrent `daemon start`
  invocations are serialized with `daemon/daemon.start.lock` (held across the
  liveness check, stale cleanup, spawn and readiness wait, 15 s timeout). A
  startup reconcile publish that hits the root lock keeps its pending changes
  and moves the root to `watching` with a publish retry deadline instead of
  remaining in `building`.
- **`index remove`/`clear` partial-failure safety.** Entries whose writer lock
  cannot be taken or whose `roots/<id>/` directory cannot be removed stay
  enrolled and are reported as errors; the registry is saved with only the
  successful removals (exit 2 if anything failed).
- **TUI guards.** Preview results are `seq`-guarded so a stale preview load can
  never overwrite a newer selection; if terminal reactivation fails after an
  editor session the TUI restores what it can and quits with an error instead
  of drawing into a non-raw terminal.

Version compare links will be added when a public repository URL is announced.

[Keep a Changelog]: https://keepachangelog.com/en/1.1.0/
[Semantic Versioning]: https://semver.org/spec/v2.0.0.html
