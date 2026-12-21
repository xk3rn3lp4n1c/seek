<p align="center">
  <img src="assets/logo.png" alt="Seek — local-first developer search" width="520">
</p>

# Seek

**Fast, local-first developer search for the command line.** Seek searches file contents, file names, directory names and fuzzy paths across one directory, several directories, or all of your enrolled projects — with fresh direct scans, an optional persistent index whose matches are always verified against the files on disk, a background index daemon, and an interactive terminal UI.

Written in Rust. Offline by design: no network access, no telemetry, no uploads.

```text
$ seek "TicketController"
routes/api.php:2:31:Route::apiResource('tickets', TicketController::class);
app/Http/Controllers/TicketController.php:2:7:class TicketController extends Controller
app/Http/Controllers/TicketController.php:4:38:public function index() { return TicketController::class; }

3 matches | indexed+scan | elapsed: 7.4 ms
```

---

## Why Seek

- **Two engines, one result semantics.** A parallel direct scan (fresh every time) and a persistent per-project index. In the default `auto` mode Seek uses the index for unchanged files and scans anything that changed — so it gets the speed-up without stale results. Strict `--mode indexed` gives you a snapshot and says so; `--mode scan` ignores the index entirely.
- **The index never lies.** The trigram index only produces *candidates*; every candidate is reopened and matched against its current bytes with the same code as a direct scan. An indexed search can miss a file created after the last index build (in `indexed` mode), but it never reports a stale match.
- **One tool for contents, names and paths.** `seek needle`, `seek --file Controller`, `seek --dir tests`, `seek --fuzzy usrcontrlr` — literal, `--regex`, `--ignore-case`, `--ext`, `--context`, `--limit`.
- **Script-friendly and human-friendly.** Colorized, greppable text by default; newline-delimited JSON (`--json`) with a summary record; `--stats`; exit codes 0/1/2 that behave like grep.
- **Private by default.** Hidden files, ignore files, build/dependency directories and a sensitive-path denylist (`.env*`, `*.pem`, `*.key`, `id_rsa*`, `.ssh/`, …) are excluded unless you opt out. The data directory is private to your user.

## Features in 0.1.0

- Recursive, parallel literal and regex content search with line-accurate results (`line`, 1-based byte `col`, snippet, `--context`).
- File-name and directory-name search (literal or regex, case-sensitive or `--ignore-case`).
- Fuzzy path search (`--fuzzy`, `--fuzzy --file`, `--fuzzy --dir`) with ranked results and a default limit of 100.
- Filters: `--ext`, `--hidden`, `--no-ignore`, `--include-sensitive`, `--follow`, `--max-file-size`, `--threads`, `--limit`, `--context`.
- Ignore handling: `.gitignore` (hybrid git semantics), `.git/info/exclude`, global git ignore, `.ignore`, `.seekignore`; default-skip for VCS, dependency and build directories.
- Persistent index per enrolled root: paths + metadata table, trigram index for literal content substrings, path table for names and fuzzy.
- Modes: `scan`, `indexed` (strict snapshot), `auto` (default; reconciled `indexed+scan`). Freshness (`live` / `snapshot`) is reported in text and JSON.
- Index management: `index add`, `list`, `status` (with metadata drift check), `rebuild`, `remove`, `clear` — with text and `--json` output.
- Global scope: `--global` searches every enrolled root.
- Background daemon (Unix only in 0.1.0): `daemon start|status|stop`, watches enrolled roots and applies debounced incremental updates; idle shutdown after 30 minutes by default.
- Interactive TUI (`--interactive`): live search, preview pane, filters, scrollable help and warnings overlays, editor integration.
- Output: color (auto/always/never, `NO_COLOR`), NDJSON, stats block, escaped control and bidi characters, clean broken-pipe handling.
- Reproducible benchmarks (see [docs/benchmarks.md](docs/benchmarks.md)).
- Container image on GitHub Container Registry: `ghcr.io/xk3rn3lp4n1c/seek` for `linux/amd64` and `linux/arm64` (tags `0.1.0`, `0.1`, `latest`).

---

## Requirements and build

- **Rust:** edition 2024, **Rust 1.91 or newer** (`rust-version = "1.91"`). The locked dependency graph requires it: `notify` 9.0.1 / `notify-types` 2.3.1 declare `rustc >= 1.91`, so older toolchains fail `cargo build --locked`. (The standard-library file-locking API used for index writer locks, `File::try_lock`, is stable since 1.89.) Developed and released with Rust 1.96.1.
- **Platforms:** macOS (Apple Silicon) is the primary target. Linux and Windows build and are exercised by CI (`cargo build --all-targets`, `cargo test`, `cargo build --release` on `macos-latest`, `ubuntu-latest`, `windows-latest`). The daemon is Unix-only in 0.1.0; everything else works on Windows.
- No configuration file, no database, no system service is required.

```bash
# Build a release binary at target/release/seek
cargo build --release

# Optional: install it on your PATH
install -m 755 target/release/seek ~/.local/bin/seek
# or: cargo install --path .

seek --version    # seek 0.1.0
seek --help
```

The binary is named `seek`, which collides with util-linux `seek(1)` on some Linux systems — use an explicit path in scripts.

Run the checks locally:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo bench -- --test      # criterion benches in test mode
```

### Container image (Docker / GHCR)

Published to GitHub Packages: [`ghcr.io/xk3rn3lp4n1c/seek`](https://github.com/xk3rn3lp4n1c/seek/packages) — `linux/amd64` and `linux/arm64`, tags `0.1.0`, `0.1` and `latest`. The image is built from the [`Dockerfile`](Dockerfile) by the `Package (GHCR)` workflow on `v*` tag pushes and manual dispatch.

```bash
docker pull ghcr.io/xk3rn3lp4n1c/seek:0.1.0        # also :0.1 and :latest

# one-off search (read-only mount is enough)
docker run --rm -v "$PWD:/work:ro" ghcr.io/xk3rn3lp4n1c/seek:0.1.0 "needle" .

# regex / filename search
docker run --rm -v "$PWD:/work:ro" ghcr.io/xk3rn3lp4n1c/seek:0.1.0 --regex "fn\s+main" .
docker run --rm -v "$PWD:/work:ro" ghcr.io/xk3rn3lp4n1c/seek:0.1.0 --file Controller --ext php,ts

# interactive TUI (writable mount + persistent data volume for index/daemon)
docker run --rm -it -e TERM=xterm-256color \
  -v "$PWD:/work" \
  -v seek-data:/home/seek/.local/share/seek \
  ghcr.io/xk3rn3lp4n1c/seek:0.1.0 --interactive
```

- The image runs as the non-root user `seek` (uid/gid `10001`, `HOME=/home/seek`, working directory `/work`). Arguments after the image name go straight to `seek`; use `--entrypoint sh` for a shell.
- Index and daemon data live in `/home/seek/.local/share/seek` (the Linux data directory; `SEEK_DATA_DIR` overrides it). Mount a volume there to keep them between containers.
- The daemon is a Unix-socket background process, so inside Docker it needs a long-lived container plus a persisted data volume rather than a one-off `docker run --rm`. One-off searches, `index add` and `--interactive` work without the daemon.
- Package versions and downloads: [github.com/xk3rn3lp4n1c/seek/packages](https://github.com/xk3rn3lp4n1c/seek/packages).

---

## Quickstart

```bash
# Content search: literal, case-sensitive, from the current directory
seek "TicketController"

# Another directory, or several
seek "authenticate" ~/Projects/sora
seek "authenticate" src tests

# Names, extensions, case, regex
seek --file controller
seek --dir Controllers
seek "middleware" --ext php,ts
seek "TODO" --ignore-case
seek --regex "TODO|FIXME"

# Fuzzy paths (ranked; default limit 100)
seek --fuzzy usrcontrlr
seek --fuzzy usrcontrlr --file
seek --fuzzy usrcontrlr --dir

# Output and integration
seek "UserController" --json
seek "UserController" --limit 20
seek "UserController" --context 3
seek "UserController" --stats
seek --interactive
```

Use `--` to search for a word that looks like a subcommand or flag:

```bash
seek -- index .          # search for the literal text "index"
seek -- -needle .        # search for "-needle"
```

### Execution modes

```bash
seek "authenticate" --mode scan                    # always scan the filesystem
seek "authenticate" --mode indexed ~/Projects/sora # fast snapshot from the index
seek "authenticate" --mode auto  ~/Projects/sora   # default: index + live reconcile
```

### Index lifecycle

```bash
seek index add ~/Projects/sora          # enroll the root and build generation 1
seek index list                         # all enrolled roots and their state
seek index status ~/Projects/sora       # details, policy, drift, daemon state
seek index rebuild ~/Projects/sora      # rebuild from current contents (non-destructive)
seek index remove ~/Projects/sora       # asks for confirmation; add --yes in scripts
seek index clear                        # remove every enrolled root (asks; --yes in scripts)
```

`index add` / `index rebuild` accept the index policy flags `--hidden`, `--no-ignore`, `--include-sensitive`, `--follow`, `--max-file-size <SIZE>`, `--threads <N>`. Note that `index rebuild` uses the policy given on its command line (defaults if none are given) — repeat your flags when rebuilding a non-default index.

Indexes live in a per-user data directory, never inside your projects:

| Platform | Data directory |
| --- | --- |
| macOS | `~/Library/Application Support/seek` |
| Linux | `$XDG_DATA_HOME/seek` (or `~/.local/share/seek`) |
| Windows | `%LOCALAPPDATA%\seek` |

Set `SEEK_DATA_DIR` to put it somewhere else (it must be an absolute path; relative values are rejected with exit 2).

### Daemon (Unix only in 0.1.0)

The daemon watches enrolled roots and keeps their index generations fresh in the background. It never runs queries; searches always run in your CLI process. A stopped daemon only means older snapshots for `--mode indexed`; `--mode auto` reconciles anyway.

```bash
seek daemon start
seek daemon status
seek daemon status --json
seek daemon stop
```

The daemon shuts down on its own after 30 minutes without activity (`SEEK_DAEMON_IDLE_SECS`, `0` = never). A search never starts it implicitly. On Windows the daemon commands return `error: daemon is not supported on this platform` (exit 2).

### Global scope

```bash
seek --global "authenticate"              # every enrolled root
seek --global --file Controller
seek --global --fuzzy tickcontrlr
```

`--global` displays paths prefixed with a unique root prefix (for example `sora/routes/api.php`), cannot be combined with positional `PATH` arguments, and with `--mode indexed` requires every enrolled root to have a valid, compatible index.

---

## Search modes and freshness

| `--mode` | What runs | Strategy in output | Freshness | When to use |
| --- | --- | --- | --- | --- |
| `scan` | Parallel walk of the filesystem and direct byte search. No index is read or written. | `scan` | `live` | One-off searches, regex / case-insensitive / short queries, directories that are not enrolled. |
| `indexed` | The root's published generation: trigram or name lookup produces candidates, each is reopened and verified against **current bytes**. No reconcile, so files added or changed after the build may be missing. Requires an enrolled root, a valid generation, a compatible policy, and (for content) a case-sensitive literal query of at least 3 bytes. Otherwise exit 2 with a hint. | `indexed` | `snapshot` (summary shows `snapshot: generation N, age Ns`) |
| `auto` *(default)* | If the root is enrolled with a valid generation and the query is eligible: reconcile against the live tree (metadata walk), verify unchanged index candidates, live-scan added and changed files. Otherwise a direct scan. A corrupt or incompatible index falls back to scan with a warning. | `indexed+scan` (or `scan`) | `live` |

- The index is a snapshot only in `indexed` mode, and every output makes that visible: the text summary gets a `| snapshot: generation 7, age 42s` segment and JSON has `"freshness":"snapshot"` plus a `"snapshot"` object.
- **The index can only cause false negatives in `indexed` mode — never stale matches.** Matches are always produced from the file's current bytes.
- **Eligibility:** content queries use the trigram index only when literal, case-sensitive and at least 3 bytes long. `--file` / `--dir` queries are always index-eligible (including regex). Fuzzy queries use the index's path table when a valid generation exists and are then reported as `indexed` + `snapshot`; otherwise they walk the filesystem.
- **Auto mode costs one metadata walk per query** (no file contents are read for unchanged candidates). That is the price of no false negatives. Strict `indexed` avoids the walk; the daemon keeps the generation fresh so `indexed` is recent.
- **Policy compatibility:** if the query is *looser* than the policy the index was built with — for example the index was built without hidden files and you query with `--hidden` — strict `indexed` cannot be correct and exits 2 naming the flag to use (or suggests rebuilding the index with it). Stricter queries are always fine.
- **Enrollment is explicit.** No search mode creates an index or enrolls a root; only `seek index add` does.
- **The daemon only rewrites generations.** Searches read the generation named by `current` directly from disk; the daemon never executes queries.

---

## Ignore and sensitive-file policy

Seek applies the same filters to scans, index builds and reconciliation. Precedence, first hit wins:

0. **The directory you pass as `PATH` is the filtering root.** Filters apply to entries *below* it (not to `PATH` itself or its ancestors), in every mode — so `seek needle node_modules/pkg` searches `pkg`, and `auto`/`indexed` agree with `scan`. A single-file `PATH` is still checked as a file (sensitive basename, size, binary, symlink policy).

1. **Sensitive paths** — excluded even with `--hidden` or `--no-ignore`; only `--include-sensitive` re-enables them.
2. **Hidden files and directories** (dotfiles) — unless `--hidden`.
3. **Default-skip directories** (`.git`, `.hg`, `.svn`, `.idea`, `.vscode`, `node_modules`, `bower_components`, `vendor`, `target`, `dist`, `build`, `out`, caches, virtualenvs, `Pods`, `DerivedData`, …) — unless `--no-ignore`.
4. **Ignore files** — `.seekignore` (highest) > `.ignore` > `.gitignore` > `.git/info/exclude` > global git ignore — unless `--no-ignore`.
   - Inside a Git repository, the repository's ignore files apply with ripgrep-style semantics (searching a subdirectory still honours the repository-root `.gitignore`; nothing above the repository is consulted).
   - Outside a Git repository, ignore files at or under the search root apply, but ancestor ignore files above the root do not.
5. **Symlinks** — skipped unless `--follow`.
6. **Non-regular files** (FIFOs, sockets, devices) — skipped.
7. **Extension filter** — files not matching `--ext`.
8. **Size** — files larger than `--max-file-size` (default `4M`; `0` = unlimited).
9. **Binary** — files with a NUL byte in their first 8192 bytes are skipped.

Sensitive-path denylist (case-sensitive basenames):

- **Directories:** `.ssh .gnupg .aws .azure .kube .docker .password-store .1password .secrets .pki .terraform.d Keychains`
- **Files:** `.env` and `.env.*` (except `.example`, `.sample`, `.template`, `.dist`, `.defaults`); `*.pem *.key *.p12 *.pfx *.jks *.keystore *.kdbx *.ppk`; `id_rsa* id_dsa* id_ecdsa* id_ed25519*` (except `*.pub`); `.netrc _netrc .npmrc .pypirc .htpasswd .pgpass .my.cnf .git-credentials .bash_history .zsh_history .python_history .history`; `credentials credentials.json credentials.yml credentials.yaml secrets.yml secrets.yaml secrets.json service-account.json`

`--include-sensitive` prints a warning and searches these paths. Remember that `.env` and `.ssh/` are also dotfiles: searching them requires both `--hidden` and `--include-sensitive`.

**Ignore rules are not a complete secret-detection mechanism.** They cover common cases only. Use `.seekignore` (`.gitignore` syntax, highest precedence) for project-specific exclusions, and see [docs/security.md](docs/security.md) for the full lists, caveats and residual risks.

---

## Output

**Text** (stdout; warnings and diagnostics on stderr):

- content match: `path:line:col:snippet` — `line` is 1-based; `col` is the **1-based byte offset** of the first match within the original line. One line per matching file line.
- context lines (`--context N`): `path-line-snippet`; groups are separated by `--`.
- `--file` / `--dir` / `--fuzzy`: one display path per line (directories end with `/`).
- summary line (stdout, last, only when there is at least one result), preceded by a blank line:
  `{N} {noun} | {strategy} | elapsed: {ms:.1} ms[ | snapshot: generation {g}, age {s}s]`
  with `noun` = `match`/`matches`, `files`, `dirs` or `paths` (fuzzy), and `strategy` = `scan`, `indexed` or `indexed+scan`.
- no results: nothing on stdout, exit 1.
- `--stats`: a stats block on stderr (mode, freshness, visited/searched files, skipped/pruned counts, index candidates/verified, timings).
- color: `--color auto` (default) colors only when stdout is a terminal, `NO_COLOR` is unset and `TERM` is not `dumb`; `--color always|never` force it.

**JSON** (`--json`): newline-delimited JSON on stdout, one compact object per line, no ANSI. Record types are `match`, `context`, `file`, `dir`, `fuzzy`, and a final `summary` (always printed, even for zero results) with `results`, `mode`, `freshness`, `limit_reached`, `elapsed_ms`, `query`, per-root `roots` (strategy, generation, reconcile counts), `snapshot`, `daemon`, and `stats` when `--stats` is given. Warnings stay on stderr. All string fields are escaped so JSON is inert when printed to a terminal.

**Escaping:** control characters (including ESC), invalid UTF-8 and bidi/zero-width direction marks in file names and content are rendered visibly escaped (`\x1B`, `\u{202E}`, `U+FFFD`) in text and JSON output so untrusted content cannot drive your terminal.

**Pipes:** `seek needle | head -5` stops cleanly when the pipe closes.

Full field tables and examples: [docs/cli.md](docs/cli.md#5-output-formats).

---

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | At least one result; successful command |
| `1` | No results, no fatal error; `index status` with a root not `ok`; declined confirmation prompt |
| `2` | Fatal error: bad arguments, invalid regex, empty query or query with a newline, missing path, unusable/ineligible `--mode indexed`, policy incompatibility, lock timeout, corrupt index in strict mode, missing `--yes` without a terminal, `--interactive` without a terminal, daemon unsupported |

Non-fatal per-file problems (unreadable file, a root missing on disk) are warnings on stderr (`seek: warning: …`, capped at 10 lines plus a count) and never change the exit code. The same codes apply to `index` and `daemon` commands; see [docs/cli.md](docs/cli.md#6-exit-codes).

---

## Security and privacy

- **Offline:** no HTTP client, no network sockets, no telemetry. The only IPC is a local Unix-domain socket for the daemon.
- **Only what you enroll:** indexes are created only by `seek index add <dir>` for the directories you name. Nothing else is indexed.
- **What the index stores:** under the private data directory — enrolled root paths, every indexed file/directory path with size and mtime (`files.bin`), trigram postings (`trigrams.bin`: which documents contain which 3-byte sequences), and metadata (`meta.json`). It does not store file contents, snippets or queries, but paths and trigram postings are sensitive. Search results themselves may contain secrets.
- **Permissions:** on Unix the data directory is `0700`, all data files and the daemon socket are `0600`; existing looser directories are tightened. Nothing is written outside the data directory (and the editor you launch from the TUI).
- **Sensitive files:** excluded by default (lists above); `--include-sensitive`, `--hidden` and `--no-ignore` widen the search and are your explicit choice.
- **Symlinks:** not followed by default. `--follow` can search (and index) files outside the root through links.
- **Terminal safety:** control characters and bidi overrides are escaped in text, JSON and TUI output.
- **Destructive operations:** `index remove` and `index clear` require `--yes` or an interactive `[y/N]` confirmation; they delete index data only, never your files.
- **Safe Rust:** the only `unsafe` in `src/` is three `libc::kill` wrappers in `src/daemon/client.rs` (process liveness probe, `SIGTERM`/`SIGKILL` for `daemon stop`; Unix only), each with a `// SAFETY:` comment — verify with `grep -rn unsafe src/`. Index files are bounds-checked and validated on every load.
- **Daemon IPC:** Unix socket `0600` in a `0700` directory; no network listener; any process running as your user can reach it. Not supported on Windows in 0.1.0.

Full threat notes, exact lists and residual risks: [docs/security.md](docs/security.md).

---

## Performance

Seek ships reproducible benchmarks rather than slogans: **no speedup is claimed without measurement.** The method, dataset, environment, index sizes and comparisons against `rg`/`fd`/`seek` modes are in [docs/benchmarks.md](docs/benchmarks.md), produced by `scripts/bench.sh` with `hyperfine` on a generated corpus (`examples/gen_corpus.rs`).

Things that determine your numbers:

- **Direct scan** cost is dominated by how many bytes pass the filters, the storage (warm cache vs cold), `--threads` and the pattern. Common literals use `memchr`/`memmem`; regexes use the `regex` crate.
- **Strict `indexed`** does a few positional reads per query trigram plus verification of candidate files (their bytes are read to confirm matches). Queries that match many files cost proportionally more; queries whose trigrams are rare or absent are cheap.
- **`auto`** adds a metadata walk per query — measured in directory entries, not bytes. It is the default because it never misses files.
- **The daemon** moves updates off the query path: with a running daemon, generations stay fresh and `indexed` results are recent. It keeps the postings in memory (hundreds of MB for a 500 MB corpus is the design estimate) and exits after 30 idle minutes.
- **Index size** is roughly 30–60 % of the indexed text for typical source (trigram index), plus about 100 bytes per file. `seek index status` shows actual sizes.

Nothing here is a measured claim for your machine; run `scripts/bench.sh` or read [docs/benchmarks.md](docs/benchmarks.md).

---

## Limitations and non-goals (0.1.0)

- **Content matching is line-oriented.** A query must not contain a newline; a match is reported per line with the column of its first match on that line. Multi-line regexes are not supported, and zero-length regex matches are discarded (a pattern matches the non-empty strings it can match: `^|TODO` still finds `TODO`).
- **Only literal, case-sensitive, ≥ 3-byte content queries use the trigram index.** Regex, case-insensitive and fuzzy content searches always scan (in every mode). `--ignore-case` literals fold ASCII only.
- **No content hashes.** Change detection uses size + mtime with a 1-second racy window; an edit that preserves both is invisible to reconcile and to the daemon until you run `index rebuild`. Indexed verification still matches current bytes, so results are never stale.
- **Binary detection is a NUL probe of the first 8 KiB.** Files with a later NUL are searched and rendered lossily. Invalid UTF-8 is searched as bytes.
- **Default size limit is 4 MiB per file** (`--max-file-size 0` removes it, at the cost of memory).
- **Daemon is Unix-only** in 0.1.0; Windows builds support scanning, indexing, global search and the TUI.
- **Sensitive lists are heuristics** (see [docs/security.md](docs/security.md#5-escape-hatches-and-their-caveats)); Seek is not a secret scanner.
- **Not included (V3+):** tree-sitter symbol extraction (search classes, functions, types), per-workspace configuration, relevance ranking beyond fuzzy, advanced query syntax, native installers and shell completions, Windows daemon.
- **Not goals:** cloud sync, remote or distributed index, AI/semantic search, language-server features, searching the whole computer by default, replacing grep/ripgrep for every use case.

---

## Status and roadmap

**0.1.0 — initial release.**

MVP (complete in 0.1.0):

- [x] Literal and regex recursive search; file-name, directory-name, extension and case filters
- [x] Ignore rules and sensitive-path exclusions
- [x] Streaming text and JSON output with documented exit codes
- [x] Persistent index: build, query, report status, rebuild, remove, clear
- [x] Direct scanning whenever indexed searching cannot preserve semantics
- [x] Live vs snapshot freshness reported in text and JSON
- [x] Automated tests for matching, ignore rules, index correctness and error handling
- [x] Reproducible benchmarks ([docs/benchmarks.md](docs/benchmarks.md))
- [x] Runs on macOS Apple Silicon; Linux and Windows builds validated in CI

V2 extras that are already in 0.1.0:

- [x] Trigram candidate filtering with exact verification
- [x] Fuzzy path matching and ranked results
- [x] Persistent path/name table usable in all modes
- [x] File watcher with debounced incremental updates
- [x] Background daemon with local IPC, idle shutdown and state reporting (Unix)
- [x] Multi-workspace `--global` scope
- [x] Interactive TUI with preview, filters and editor integration

Planned later (not in 0.1.0): symbol search via tree-sitter, per-workspace configuration, richer ranking/query syntax, shell completions, native packaging, Windows daemon.

See [CHANGELOG.md](CHANGELOG.md) for the release notes.

---

## Documentation

| Document | Contents |
| --- | --- |
| [docs/cli.md](docs/cli.md) | Complete CLI reference: every flag, modes, text/JSON output schemas, exit codes, index and daemon commands, TUI keybindings, environment variables, `--help` output |
| [docs/index-format.md](docs/index-format.md) | Data directory layout, `files.bin` / `trigrams.bin` byte layouts, trigram algorithm, publish/GC/recovery/locking, reconcile, incremental daemon updates, format versioning |
| [docs/security.md](docs/security.md) | Privacy model, what the index stores, permissions, exact sensitive/default-skip lists, escaping, IPC, residual risks |
| [docs/architecture.md](docs/architecture.md) | Engineering record: contracts, module map, design decisions and implementation notes for 0.1.0 |
| [docs/benchmarks.md](docs/benchmarks.md) | Benchmark method, dataset, measured numbers and comparisons |
| [docs/releasing.md](docs/releasing.md) | Release checklist: pre-flight checks, version bump locations, packaging, container image (GHCR), tagging, post-release checks and rollback |
| [CHANGELOG.md](CHANGELOG.md) | Release notes |

---

## Project structure

```text
seek/
├── Cargo.toml, Cargo.lock
├── README.md, CHANGELOG.md, RELEASE_NOTES.md, LICENSE, LICENSE-MIT, LICENSE-APACHE
├── Dockerfile, .dockerignore # multi-stage container image (rust:1.91 builder → debian:bookworm-slim runtime)
├── assets/logo.png          # project logo (README banner)
├── src/
│   ├── main.rs, lib.rs       # entry point: Cli::parse() → seek::run(cli) → exit code
│   ├── config.rs             # data directory (SEEK_DATA_DIR), defaults, size parsing, formatting helpers
│   ├── error.rs              # SeekError → exit code 2
│   ├── cli/                  # clap definitions: mod.rs, search_args.rs, index.rs, daemon.rs, tests.rs
│   ├── policy/               # sensitive/default-skip lists, FilterConfig/IndexPolicy, PathFilter
│   ├── scanner/              # walker configuration (walk.rs), parallel scan + LimitState (scan.rs), shared content matcher (content.rs)
│   ├── output/               # text/json writers, snippet + escaping, color/style, buffering
│   ├── search/               # options, query, events, summary, planner (plan.rs), engine, regex/literal/trigram/fuzzy, indexed/ verification
│   ├── storage/              # registry, locks, RootId; files/ (files.bin), trigrams/ (trigrams.bin), generation/ (publish/GC/open)
│   ├── indexer/              # build.rs, reconcile.rs, scope.rs, shared.rs, inspect.rs, commands/ (add/list/status/rebuild/remove/clear)
│   ├── watcher/              # notify wrapper, event mapping, debouncer
│   ├── daemon/               # lifecycle, protocol, client, memory/ (in-memory index), server/ (control loop, indexer state machine), transport_*
│   └── tui/                  # app/ (pure state machine), ui/ (rendering), worker.rs, editor.rs, mod.rs
├── tests/                    # integration tests (CLI, policy, index, recovery, fuzzy/global, TUI, daemon)
├── benches/                  # criterion benchmarks (literal, trigram, verify, fuzzy)
├── examples/gen_corpus.rs    # benchmark corpus generator
├── scripts/bench.sh          # reproducible benchmark script
├── docs/                     # documentation (see table above)
└── .github/workflows/       # ci.yml (fmt, clippy, tests on macOS/Linux/Windows, bench smoke), packages.yml (GHCR container image)
```

The crate is both a library (`seek`) and a binary (`seek`): CLI parsing lives in `src/cli/` and the engine in `src/search/`, so search behaviour is testable without spawning a process. Large modules are folder modules with a small `mod.rs` facade re-exporting the public API; function and type names are unchanged.

---

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option (see [LICENSE](LICENSE)).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual-licensed as above, without any additional terms or conditions.
