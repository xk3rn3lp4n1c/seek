# seek v0.1.0 — 2026-12-21

**Local developer search: fresh direct scans, a verified persistent index, and an interactive TUI — private by default, no network, no configuration.**

`seek` is a command-line search tool for source trees. It combines a fast parallel
scanner with a per-root persistent trigram index, background incremental updates
via a daemon and file watcher, fuzzy path search, multi-workspace global scope and
an interactive TUI. Version 0.1.0 is the first release: the CLI, output formats and
on-disk index formats may still change in later 0.x releases (on-disk formats are
versioned, and incompatible indexes are reported, never misread).

## Highlights

### Fast direct scan

- Recursive, parallel literal and regex content search with bounded worker
  concurrency (`--threads`), line-oriented matching, 1-based line numbers and
  1-based byte columns.
- Snippets with trimming/windowing, and `--context` with grep-style `--` group
  separators.
- File and directory name search via `--file` and `--dir` (literal or `--regex`,
  case-sensitive or `--ignore-case`).
- Filters: `--ext` (comma-separated, repeatable), `--hidden`, `--no-ignore`,
  `--include-sensitive`, `--follow`, `--max-file-size` (binary K/M/G suffixes,
  default `4M`, `0` unlimited), `--limit`/`-m` (`0` unlimited), `--threads`/`-j`.

### Persistent, verified index

- Per-root enrollment with `seek index add`; immutable generations with atomic
  `current` publish, garbage collection, crash recovery and advisory writer locks.
- On-disk layout: `files.bin` (path + metadata table) and `trigrams.bin` (sorted
  sparse trigram index with ULEB128 delta postings, 257-bucket directory,
  positional reads via `pread`, no mmap).
- Trigram candidate filtering with **exact verification against current file
  bytes**: the index only narrows candidates, so an indexed search can miss a file
  created after the last build in strict mode, but it never reports a stale match.

### Search modes: `scan`, `indexed`, `auto`

- `--mode scan` — direct live scan, no index required.
- `--mode indexed` — strict snapshot of the published generation (no reconcile);
  every candidate is reopened and verified. Explicit errors for unenrolled roots,
  invalid/incompatible indexes, ineligible queries (for content: case-sensitive
  literal of at least 3 bytes) and policy incompatibility.
- `--mode auto` (default) — metadata reconcile + verified index candidates + live
  scan of added/changed files.
- Freshness (`live` vs `snapshot`) is reported in text summaries and JSON, so you
  always know which guarantee you got.

### Index management commands

- `index add`, `index list [--json]`, `index status [PATH] [--json]` (with metadata
  drift check), `index rebuild`, `index remove [--yes]`, `index clear [--yes]`.
- Destructive commands require confirmation on non-terminals.

### Fuzzy path search

- `--fuzzy`, `--fuzzy --file`, and `--fuzzy --dir`: ranked results, default limit
  100, JSON `score`/`positions`/`is_dir`.

### Global multi-workspace search

- `--global` searches every enrolled root with unique display prefixes and per-root
  strategies in `auto` mode.

### Daemon and file watcher (Unix)

- `daemon start|status|stop` and hidden `daemon run`.
- `notify`-based recursive watching with 400 ms / 2000 ms debounce, in-memory index
  state with a full generation rewrite per flush, external-rebuild detection,
  startup reconcile, idle shutdown (`SEEK_DAEMON_IDLE_SECS`, default 1800 s),
  heartbeat `state.json`, daemon freshness in search summaries, and local NDJSON
  IPC over a `0600` Unix socket.

### Interactive TUI

- `--interactive` with live search, preview pane, filter toggles, extension prompt,
  help overlay, global scope toggle, editor integration (`$VISUAL`/`$EDITOR` and
  platform opener), bracketed paste, and terminal restoration on exit or panic.
- Accessibility and usability pass: width- and theme-aware rendering, `▸` selection
  marker with reverse-video padding, left-elided paths and two-line narrow layouts,
  cursor-windowed input, scrollable help and warnings overlays (`F2`), `Ctrl+B`
  previous-scope toggle, and a status bar that leads with transient state.
  `NO_COLOR` disables colors while keeping attribute highlights and selection
  markers.

### Output formats for humans and scripts

- Colorized text with `--color auto|always|never` and `NO_COLOR`.
- NDJSON (`--json`) with `match`, `context`, `file`, `dir`, `fuzzy` and `summary`
  records.
- `--stats` block on stderr and a `stats` object in JSON.
- Control-character and bidi-override escaping for all displayed text, warning cap,
  clean broken-pipe handling, and exit codes `0` (results), `1` (no results), `2`
  (fatal error).

### Safety and privacy

- Ignore policy with hybrid git semantics: `.seekignore` (highest precedence),
  `.ignore`, `.gitignore`, `.git/info/exclude` and global git ignore. Rules are
  repository-gated inside a git repo and never leak from ancestors outside one.
- Default-skip directories for VCS, dependencies and build output (`.git`,
  `node_modules`, `vendor`, `target`, `dist`, `build`, caches, virtualenvs, …).
- Sensitive-path denylist for `.env*`, key/certificate files, SSH key prefixes,
  cloud/credential directories and history files; symlinks skipped unless
  `--follow`; NUL-probe binary detection.
- Private data directory (`0700` directories, `0600` files and socket on Unix), no
  network access or telemetry, data directory override via `SEEK_DATA_DIR`
  (absolute paths only). `unsafe` is confined to three audited `libc::kill`
  wrappers in the Unix daemon client.

### Benchmarks and documentation

- Criterion benches for literal matching, trigram build/query, verification and
  fuzzy ranking; deterministic synthetic corpus generator; reproducible benchmark
  harness (`scripts/bench.sh`).
- Documentation: `README.md`, `docs/cli.md`, `docs/architecture.md`,
  `docs/index-format.md`, `docs/security.md`, `docs/benchmarks.md`,
  `docs/releasing.md`.

## Performance

All figures below are **measured** by `scripts/bench.sh` and documented in
[`docs/benchmarks.md`](docs/benchmarks.md), not projections. Environment: Apple M2
Pro (12 logical cores), macOS 27.2.1 (Darwin arm64), `rustc 1.96.1`, warm filesystem
cache, synthetic corpora generated by `examples/gen_corpus.rs`, stdout redirected to
`/dev/null`, median of 7 timed runs (2 warm-up runs discarded). `rg` is ripgrep
16.0.0 with `rg -F` (case-sensitive literal).

### Content search — `workspace` corpus (3,897 searchable text files, 23.7 MiB text)

| Query (matches) | `rg -F` | `seek --mode scan` | `seek --mode indexed` | `seek --mode auto` |
| --- | ---: | ---: | ---: | ---: |
| `authenticate` (80) | 84.57 ms | 84.74 ms | **6.65 ms** (0.08×) | 28.09 ms (0.33×) |
| `TODO` (609) | 81.73 ms | 80.28 ms | **17.74 ms** (0.22×) | 40.03 ms (0.49×) |
| `zzzz_no_such_identifier` (0) | 83.19 ms | 82.25 ms | **5.06 ms** (0.06×) | 26.59 ms (0.32×) |
| `naïve_controller` (12, UTF-8) | 81.66 ms | 82.67 ms | **6.52 ms** (0.08×) | 28.71 ms (0.35×) |

`--mode scan` tracks `rg -F` within run-to-run noise (0.98×–1.01×). Indexed mode is
faster on every query; rare and no-match terms benefit most, while the common term
`TODO` pays for reopening and verifying many candidate files. `--mode auto` is
dominated by the metadata reconcile walk (~20–25 ms on 3,900 docs) and is always
slower than strict `indexed` but usually faster than a full scan.

### Index build and size

| Metric | `workspace` | `laravel` |
| --- | ---: | ---: |
| Indexed documents / text | 3,900 docs (3,897 text + 3 binary metadata-only), 23.7 MiB | 466 docs, 2.0 MiB |
| `seek index add` (wall) | 212.2 ms | 78.5 ms |
| `seek index rebuild` (median) | 183.0 ms | 51.8 ms |
| Index metadata (`index_bytes`) | 3.14 MiB (`files.bin` 0.31 MiB + `trigrams.bin` 2.83 MiB) | 0.44 MiB |
| On-disk after add (`du -sk`) | 3,236 KiB (3.16 MiB) | 472 KiB (0.46 MiB) |

After rebuilds the data directory holds the current and previous generation, so
`du -sk` reads 6.31 MiB on `workspace`; `index_bytes` in `meta.json` /
`index status` is the per-generation size. The build amortizes after about 3
repeated searches on this corpus (212 ms build vs ~62–78 ms saved per indexed
query).

### Other measurements

- **Filename search** (`--file Controller`, 151 files, `workspace`): scan 25.35 ms
  vs indexed 16.32 ms vs auto 38.79 ms. Comparison against `fd` is **N/A** because
  `fd` was not installed on the benchmark host.
- **Peak RSS** (`workspace`): `seek --mode indexed` 6.70–7.44 MiB, `seek --mode
  scan` 8.77–9.75 MiB, `rg -F` 7.45–7.50 MiB.
- **First match** (`--limit 1`, `authenticate` on `workspace`): `seek --mode scan`
  6.32 ms, `seek --mode indexed` 5.69 ms, `rg -q` 7.36 ms. Note that when stdout is
  a pipe (e.g. `| head -1`), text output is flushed in 32 KiB blocks, so the first
  line at a pipe waits for the buffer or search end; see `docs/benchmarks.md` §7.3.
- **Correctness**: all 8 content-query result sets and the `--file` set were
  identical across `rg -F`, `seek scan`, `seek indexed` and `seek auto` (compared as
  sorted `(path, line)` sets from NDJSON); `auto` reported `indexed+scan` for every
  query with no silent fallback.

**Benchmark caveats:** numbers come from a single Apple M2 Pro laptop with a warm
filesystem cache (cold-cache numbers are not reported), on **synthetic** corpora
generated from templates with a compact vocabulary (low trigram diversity, dense
postings — index size and posting counts are not representative of real
repositories). `hyperfine` was not installed, so timing uses the harness's built-in
Python `time.perf_counter` loop; `fd` was unavailable. No speedup is guaranteed on
other machines, corpora or queries — re-run `scripts/bench.sh` to measure your own.

## Fixes (since the pre-release development snapshots)

- **Scoped `auto`/`indexed` now match `scan` for explicit `PATH`s.** A directory
  passed as `PATH` is the filtering root in every mode: hidden, ignore, default-skip
  and sensitive checks apply below it, never to its ancestors, so `auto`/`indexed`
  behave like `scan` inside `node_modules/`, `.hidden/` or other normally pruned
  directories.
- **Regex zero-length alternatives no longer hide matches.** `^|TODO` finds `TODO`
  at column 1, `^TODO` stays anchored, `x*|word` finds `word`, and a pattern that
  can only match the empty string matches nothing.
- **Exact `--limit` reporting.** `limit_reached` is `true` only when a result was
  actually suppressed by `--limit`.
- **Streaming indexed verification.** Indexed/auto verification streams events in
  bounded batches and checks `--limit`/cancel per match, matching `scan` behavior.
- **Multi-root strict `indexed` snapshot.** Mixed-generation roots keep
  `freshness: "snapshot"` with `snapshot: null` in JSON and omit the shared
  snapshot segment in text output; per-root generations stay in `roots[]`.
- **Corrupt index recovery and header hardening.** `index rebuild` recovers an
  unparseable or missing `current` pointer; malformed `files.bin`/`trigrams.bin`
  headers are length- and overflow-checked before allocation, returning
  `IndexCorrupt` instead of panicking. `auto` falls back to scan; strict `indexed`
  exits 2 with a rebuild hint.
- **Daemon startup serialization and retry.** Concurrent `daemon start` calls are
  serialized with `daemon/daemon.start.lock`; a startup reconcile publish blocked by
  the root lock keeps pending changes and retries instead of stalling in `building`.
- **`index remove`/`clear` partial-failure safety.** Entries that cannot be removed
  (writer lock held, directory removal failure) stay enrolled and are reported;
  successful removals are still saved, with exit 2 if anything failed.
- **TUI guards.** Preview loads are sequence-guarded against stale overwrites; if
  terminal reactivation fails after an editor session the TUI restores what it can
  and exits with an error rather than drawing into a non-raw terminal.
- **Security hardening.** `SEEK_DATA_DIR` must be absolute; explicit `--threads`
  values are clamped to `1..=256`; corrupt index data never panics; reverse
  `--follow` queries filter symlinked ancestors; management output, daemon logs and
  fatal errors are escaped; JSON fuzzy `positions` index into the emitted escaped
  path; watcher channel bounded at 4096 with a 100,000-entry debouncer cap; MSRV
  declared as `rust-version = "1.91"` (required by the locked dependency graph:
  `notify` 9.0.1 / `notify-types` 2.3.1 declare `rustc >= 1.91`).

## Installation

### Prebuilt binary (macOS Apple Silicon)

This release attaches `seek-v0.1.0-aarch64-apple-darwin.tar.gz`, its
`seek-v0.1.0-aarch64-apple-darwin.tar.gz.sha256` checksum file, and the Cargo
package archive `seek-0.1.0.crate`.

```bash
# 1. Download the tarball and checksum file from the v0.1.0 release assets, then:
shasum -a 256 -c seek-v0.1.0-aarch64-apple-darwin.tar.gz.sha256
# (on Linux, use: sha256sum -c seek-v0.1.0-aarch64-apple-darwin.tar.gz.sha256)

# 2. Extract
tar -xzf seek-v0.1.0-aarch64-apple-darwin.tar.gz

# 3. Install on your PATH
install -m 755 seek-v0.1.0-aarch64-apple-darwin/seek ~/.local/bin/seek

seek --version   # seek 0.1.0
```

The archive contains the `seek` binary, `README.md`, `CHANGELOG.md`,
`RELEASE_NOTES.md`, the license files (`LICENSE`, `LICENSE-MIT`, `LICENSE-APACHE`),
and the documentation under `docs/`.

### Container image (Docker / GHCR)

Published to GitHub Packages: [`ghcr.io/xk3rn3lp4n1c/seek`](https://github.com/xk3rn3lp4n1c/seek/packages)
— `linux/amd64` and `linux/arm64`, tags `0.1.0`, `0.1` and `latest`.

```bash
docker pull ghcr.io/xk3rn3lp4n1c/seek:0.1.0        # also :0.1 and :latest
docker run --rm -v "$PWD:/work:ro" ghcr.io/xk3rn3lp4n1c/seek:0.1.0 "needle" .
```

The image runs as the non-root user `seek` (uid 10001, `HOME=/home/seek`, working
directory `/work`); arguments after the image name go straight to `seek`, and
`--entrypoint sh` gives a shell. Index and daemon data live in
`/home/seek/.local/share/seek` (override with `SEEK_DATA_DIR`), so mount a volume
there to keep them. The daemon is a Unix-socket background process and needs a
long-lived container with a persisted data volume, not a `docker run --rm`
one-off; one-off searches, `index add` and `--interactive` work without it. The
image is built from `Dockerfile` by the `Package (GHCR)` workflow on `v*` tag
pushes and manual dispatch.

### Build from source (all platforms)

Requirements: **Rust 1.91 or newer** (edition 2024; required by the locked
dependency graph — `notify` 9.0.1 / `notify-types` 2.3.1 declare `rustc >= 1.91`
— and developed and verified with Rust 1.96.1) and a C linker (Xcode
command-line tools on macOS, `build-essential` or equivalent on Linux). No
configuration file, database or system service is required.

```bash
cargo build --release --locked
# binary: target/release/seek

# optional install
install -m 755 target/release/seek ~/.local/bin/seek
# or: cargo install --path .
```

The release also attaches the `cargo package` archive `seek-0.1.0.crate`
(`tar -xzf seek-0.1.0.crate` then `cargo build --release --locked` inside the
extracted `seek-0.1.0/` directory, or install from a checkout with
`cargo install --path .`).

### Platform notes

- **Prebuilt binary:** macOS arm64 (Apple Silicon) only for 0.1.0.
- **Container image:** `linux/amd64` and `linux/arm64` on GHCR
  (`ghcr.io/xk3rn3lp4n1c/seek:0.1.0`).
- **Linux and Windows:** build from source with Cargo; CI builds and tests on
  macOS, Ubuntu and Windows.
- **Daemon:** Unix only in 0.1.0. On Windows, `daemon start|status|stop|run` return
  `error: daemon is not supported on this platform`; scanning, indexing, global
  search and the TUI work.
- **Name collision:** the binary is named `seek`, which collides with util-linux
  `seek(1)` on some Linux systems — use an explicit path in scripts.
- **Data directory:** macOS `~/Library/Application Support/seek`, Linux
  `$XDG_DATA_HOME/seek` or `~/.local/share/seek`, Windows `%LOCALAPPDATA%\seek`;
  override with `SEEK_DATA_DIR` (absolute path only). It is safe to delete: indexes
  are rebuilt by `seek index add`.

## Known limitations

- **macOS-first prebuilt:** 0.1.0 ships a prebuilt native binary only for
  `aarch64-apple-darwin`. Linux `amd64`/`arm64` users can use the GHCR container
  image; other platforms build from source.
- **Daemon is `cfg(unix)` only:** file watching and background incremental updates
  are unavailable on Windows in 0.1.0.
- **Strict `indexed` is a snapshot:** `--mode indexed` does not reconcile the
  filesystem, so files added or changed after the build can be missed until you
  rebuild or use `auto`. It never reports stale matches because every candidate is
  verified against current bytes.
- **Change detection is metadata-based:** size + mtime with a 1-second racy window;
  no content hashes. An edit that preserves both size and mtime is invisible to
  reconcile and the daemon until `index rebuild`.
- **Benchmarks are warm-cache and synthetic:** measured only on one Apple M2 Pro
  host with a warm filesystem cache; cold-cache numbers are not reported. `fd` and
  `hyperfine` were unavailable and are marked **N/A**. The synthetic corpora have a
  compact vocabulary and low trigram diversity, so index-size ratios and posting
  counts should not be extrapolated to real repositories. No speedup guarantees.
- **Ignore rules are not a secret scanner:** the sensitive-path denylist (`.env*`,
  `*.pem`, `*.key`, `id_rsa*`, credential directories, …) and default skip rules
  are best-effort convenience guards, not a security boundary. `--include-sensitive`
  deliberately overrides them. Do not rely on `seek` to keep secrets out of output
  or indexes; protect secret files with filesystem permissions.
- **0.x stability:** CLI flags, output formats and on-disk index formats may change
  in later 0.x releases. Incompatible indexes are reported with a rebuild hint,
  never misread.
- **Not included in 0.1.0:** tree-sitter symbol extraction, per-workspace
  configuration files, relevance ranking beyond fuzzy, advanced query syntax,
  native installers and shell completions.

## Full changelog

The complete list of additions and changes is in the
[0.1.0 section of `CHANGELOG.md`](CHANGELOG.md#010---2026-12-21), with release
process and rollback details in [`docs/releasing.md`](docs/releasing.md) and
benchmark methodology in [`docs/benchmarks.md`](docs/benchmarks.md).
