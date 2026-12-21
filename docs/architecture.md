# Seek — Architecture & Implementation Plan (MVP + V2)

Single source of truth for implementers. Product spec: `seek-rust-cli-specification.md`. Everything below is a decision, not an option; rationale is given only where a trade-off matters.

Conventions: `rel_path` always means root-relative, `/`-separated bytes with no leading `./`. "Result record" = one emitted match line, file, dir, or fuzzy hit. Rust 1.96.1, edition 2024. Binary name `seek`, crate `seek`.

---

## 1. Cargo layout & module tree

Single crate, lib + bin. All features are compiled in (no cargo features; daemon transport is `cfg(unix)`-gated).

**Module layout (current).** The 15 largest modules were split into folder modules with a small facade `mod.rs` that re-exports the public paths (`crate::scanner::walk_builder`, `crate::search::Engine`, `crate::output::Writer`, …), so callers are unchanged. The largest file in `src/` is `src/scanner/scan.rs` at 581 lines; every other file stays at or below ~580 lines.

```text
/Users/reverydigital/WORKS/seek/
├── Cargo.toml, Cargo.lock, .gitignore (/target, .DS_Store), README.md, LICENSE, LICENSE-MIT, LICENSE-APACHE, CHANGELOG.md
├── assets/logo.png          # README banner
├── src/
│   ├── main.rs            # Cli::parse() → seek::run(cli) → ExitCode
│   ├── lib.rs             # `pub mod …` for all modules + `pub fn run(cli: Cli) -> i32`
│   ├── config.rs          # AppPaths, SEEK_DATA_DIR (must be absolute), constants (MAX_THREADS, MAX_AUTO_THREADS, DEFAULT_MAX_FILE_SIZE, FUZZY_DEFAULT_LIMIT, SNIPPET_MAX_BYTES, parse_size, format helpers)
│   ├── error.rs           # SeekError (thiserror) + Result<T> + exit_code()
│   ├── cli/               # clap derive
│   │   ├── mod.rs         # facade (re-exports), Cli, Command, IndexPolicyArgs
│   │   ├── search_args.rs # SearchArgs, SearchMode, ColorMode, Target flags
│   │   ├── index.rs       # IndexAction, IndexCommand
│   │   ├── daemon.rs      # DaemonAction
│   │   └── tests.rs
│   ├── policy/            # traversal policy
│   │   ├── mod.rs         # facade re-exports
│   │   ├── lists.rs       # sensitive lists, default-skip dirs, warnings, name predicates
│   │   ├── filter.rs      # FilterConfig, IndexPolicy, PathFilter (IncrementalIgnore)
│   │   └── tests.rs
│   ├── scanner/           # traversal and shared content matching
│   │   ├── mod.rs         # facade re-exports
│   │   ├── walk.rs        # WalkBuilder setup, in_git_repo, configure_walk_builder, classify_entry, read_candidate, display helpers
│   │   ├── scan.rs        # LimitState, ScanContext, scan_parallel, ScanOutcome (parallel walker + bounded channel)
│   │   └── content.rs     # FileItem, FileSearchOutcome, search_content (shared by scan + indexed verification)
│   ├── output/            # text/JSON writers over EventSink
│   │   ├── mod.rs         # facade re-exports
│   │   ├── style.rs       # SGR helpers, color decision (NO_COLOR, TERM)
│   │   ├── snippet.rs     # SnippetView, format_snippet, format_context_line, escape_display/escape_text/escape_path
│   │   ├── json.rs        # NDJSON records + summary/stats serialization
│   │   ├── text.rs        # text records, summary line, stats block
│   │   └── writer.rs (+ writer/tests.rs) # Writer, EventSink impl, buffering/flush policy
│   ├── search/            # facade mod.rs re-exports the public API
│   │   ├── mod.rs         # public re-exports (Query, SearchOptions, Engine, Freshness, Stats, …)
│   │   ├── options.rs     # SearchOptions, SearchMode, ExecMode, Target, ColorMode, validation, from_cli, effective_threads, filter_config
│   │   ├── query.rs       # Query, ContentMatcher, NameMatcher
│   │   ├── events.rs      # SearchRoot, DisplayPath, SearchEvent, EventSink, EventSource
│   │   ├── summary.rs     # Freshness, SnapshotInfo, Stats, RunSummary, RootOutcome, merge_stats
│   │   ├── plan.rs        # plan_detailed, Strategy, policy_incompatibility, root prefixes
│   │   ├── engine.rs      # Engine (pool + run orchestration, fuzzy ranking, summary/freshness assembly)
│   │   ├── execute.rs     # ScopeFilter, emit helpers, ancestors_are_real_dirs, fuzzy candidates, metadata checks
│   │   ├── literal.rs     # LiteralMatcher (memmem), CI literal via regex
│   │   ├── regex.rs       # RegexMatcher + non-empty-language HIR transform (regex-syntax)
│   │   ├── trigram.rs     # extract_trigrams, query_trigrams, MAX_CANDIDATES, intersection helpers
│   │   ├── fuzzy.rs       # FuzzyQuery, fuzzy_search / fuzzy_rank_with_pool (nucleo-matcher)
│   │   └── indexed/       # indexed execution (candidate verification + live-scan fallback)
│   │       ├── mod.rs
│   │       ├── verify.rs  # reconcile_for_query, streaming verification (bounded batches, limit/cancel per match), run_file_targets
│   │       ├── content.rs # execute_indexed_content (trigram candidates + verify + auto live scan)
│   │       └── names.rs   # execute_indexed_names (--file / --dir, literal/regex)
│   ├── storage/           # persistent index storage
│   │   ├── mod.rs         # RootId, read_at/write helpers, fsync helpers, rel-path validation, storage constants
│   │   ├── registry.rs    # roots.json: Registry, EnrolledRoot
│   │   ├── lock.rs        # RootLock (exclusive, polled try_lock), RegistryLock, DEFAULT_LOCK_TIMEOUT
│   │   ├── files/         # files.bin (FilesTable)
│   │   │   ├── mod.rs     # facade re-exports + format docs
│   │   │   ├── table.rs   # FilesTable types, accessors, validation
│   │   │   ├── parse.rs   # from_bytes: bounds/overflow-checked header + table parsing
│   │   │   ├── write.rs   # write()
│   │   │   └── tests.rs
│   │   ├── trigrams/      # trigrams.bin
│   │   │   ├── mod.rs     # facade re-exports + format docs
│   │   │   ├── builder.rs # TrigramIndexBuilder
│   │   │   ├── reader.rs  # TrigramIndexReader, Candidates, open/lookup/candidates
│   │   │   ├── varint.rs  # ULEB128 encode/decode (overflow-checked)
│   │   │   └── tests.rs
│   │   └── generation/    # generation lifecycle
│   │       ├── mod.rs     # facade re-exports
│   │       ├── meta.rs    # GenerationMeta, dir names, next_generation, read_current
│   │       ├── open.rs    # Generation, OpenOutcome, open_current/load
│   │       ├── publish.rs # begin_tmp, publish, gc, cleanup_tmp
│   │       └── tests.rs
│   ├── indexer/           # facade mod.rs re-exports build/reconcile/Scope/run_command
│   │   ├── mod.rs         # public re-exports
│   │   ├── scope.rs       # Scope, scope_for_path (root-relative scope + root_rel/path_from_root)
│   │   ├── shared.rs      # shared command helpers (progress line, build_enrolled_root, confirm, error reporting)
│   │   ├── inspect.rs     # root inspection / drift for index list & status
│   │   ├── commands/
│   │   │   ├── mod.rs
│   │   │   ├── add.rs
│   │   │   ├── list.rs
│   │   │   ├── status.rs
│   │   │   ├── rebuild.rs
│   │   │   ├── remove.rs
│   │   │   └── clear.rs
│   │   ├── build.rs       # build_index / build_enrolled_root → GenerationWriter pipeline
│   │   └── reconcile.rs   # reconcile() metadata diff, ReconcileDiff/LiveEntry, RACY_MARGIN_NS, live_single_file
│   ├── watcher/           # notify wrapper → debounced batches
│   │   ├── mod.rs         # public re-exports, watcher setup, WatchMessage
│   │   ├── events.rs      # RawChange/RawKind, channel capacity, debounce_change
│   │   ├── map.rs         # notify event → RawKind mapping
│   │   └── debounce.rs    # Debouncer (quiet/max windows, path coalescing, RescanEscalation)
│   ├── daemon/            # facade mod.rs re-exports run_command/snapshot
│   │   ├── mod.rs         # public re-exports, run_command() dispatch, snapshot()
│   │   ├── lifecycle.rs   # start/status/stop, daemon.start.lock serialization, log tail
│   │   ├── protocol.rs    # Request/Response/StatusPayload/StateFile (serde, newline JSON)
│   │   ├── client.rs      # DaemonClient (connect/request), pid liveness (unsafe kill wrappers)
│   │   ├── memory/        # in-memory index state
│   │   │   ├── mod.rs     # MemoryIndex facade
│   │   │   ├── state.rs   # in-memory doc/dir/trigram structures
│   │   │   ├── load.rs    # from_generation
│   │   │   ├── apply.rs   # apply_changes (Upsert/Remove/RescanDir/RescanRoot)
│   │   │   └── publish.rs # write_generation (dense ids, posting remap, publish)
│   │   ├── server/
│   │   │   ├── mod.rs     # control loop + thread wiring
│   │   │   ├── state.rs   # RootPhase, RootRuntime, timing constants
│   │   │   ├── control.rs # socket accept loop, IPC request handling
│   │   │   ├── lifecycle.rs # daemon run entry, singleton lock, startup/shutdown
│   │   │   └── indexer/
│   │   │       ├── mod.rs   # Indexer struct + thread loop
│   │   │       ├── events.rs # watcher events → debouncer, watcher failure handling
│   │   │       ├── flush.rs # IPC flush handling
│   │   │       ├── roots.rs # per-root state machine: init, rebuild, apply reconcile, publish
│   │   │       └── timers.rs # due batch/publish/retry timers
│   │   ├── transport_unix.rs        # UnixListener/UnixStream, 0700 dir / 0600 socket
│   │   └── transport_unsupported.rs # cfg(not(unix)): all calls → SeekError::DaemonUnsupported
│   └── tui/
│       ├── mod.rs         # run(paths, initial_opts) -> Result<i32>, TerminalGuard (restore/reactivate), event loop
│       ├── worker.rs      # search thread + preview loader, channels, cancel flag
│       ├── editor.rs      # editor_command() table ($VISUAL/$EDITOR)
│       ├── app/           # pure state machine
│       │   ├── mod.rs     # facade re-exports (App, AppEvent, Command, Update)
│       │   ├── state.rs   # App, AppEvent, Command, Update, ResultRow, PreviewState, constants
│       │   ├── input.rs   # InputState editing, paste insertion
│       │   ├── keys.rs    # keymap + overlay key handling
│       │   ├── update.rs  # App::update, preview scheduling (preview_seq guard), search lifecycle
│       │   └── helpers.rs # small state helpers
│       └── ui/
│           ├── mod.rs     # render / render_themed, pane layout
│           ├── theme.rs   # Theme::from_env (NO_COLOR presence-based)
│           ├── text.rs    # span/escaping/width helpers
│           ├── header.rs  # query/ext prompt line
│           ├── results.rs # result rows (selection marker, elision, two-line fallback)
│           ├── preview.rs # preview pane rendering
│           ├── status.rs  # status bar + fit_status
│           └── overlays.rs # help/warnings overlays
├── tests/   (see §13)  common/mod.rs, cli_search.rs, cli_index.rs, ignore_policy.rs, sensitive.rs, edge_cases.rs,
│                       trigram_properties.rs, index_differential.rs, storage_recovery.rs, watcher_daemon.rs, fuzzy_global.rs, tui_state.rs
├── benches/ common/mod.rs, literal.rs, trigram.rs, verify.rs, fuzzy.rs
├── examples/gen_corpus.rs
├── scripts/bench.sh
├── docs/ architecture.md, cli.md, index-format.md, security.md, benchmarks.md
└── .github/workflows/ci.yml
```

Module ownership is per work package (§12). WP1 creates every module file, with compiling stubs in files owned by later packages. §12 names the original single-file modules; the folder split in §16 is purely structural (function/type names and public re-export paths are unchanged).

---

## 2. CLI contract

### 2.1 Grammar

```text
seek [SEARCH OPTIONS] <QUERY> [PATH]...        # default command (search)
seek --interactive [SEARCH OPTIONS] [QUERY] [PATH]...
seek index add <PATH>... [INDEX POLICY OPTIONS]
seek index list [--json]
seek index status [PATH] [--json]
seek index rebuild [PATH] [INDEX POLICY OPTIONS]
seek index remove <PATH>... [--yes]
seek index clear [--yes]
seek daemon start
seek daemon status [--json]
seek daemon stop
seek daemon run            # hidden internal entry, foreground
```

- `Cli { #[command(subcommand)] command: Option<Command>, #[command(flatten)] search: SearchArgs }` with `args_conflicts_with_subcommands = true`, `arg_required_else_help = true`.
- If the first token equals `index` or `daemon`, it is the subcommand. To search for those words: `seek -- index .` (documented in `--help` and README).
- `--` ends option parsing (query may start with `-` then).
- `-h/--help`, `-V/--version` (`seek 0.1.0`). clap usage errors and `--help` exit codes: clap defaults (2 / 0).

### 2.2 Search flags

| Flag | Short | Type / values | Default | Rules |
|---|---|---|---|---|
| `QUERY` | | positional | required unless `--interactive` | non-empty, must not contain `\n` (exit 2) |
| `PATH...` | | positional paths | `.` | conflicts with `--global` |
| `--regex` | | flag | off | conflicts with `--fuzzy` |
| `--file` | | flag | off | name target; conflicts with `--dir` and `--context` |
| `--dir` | | flag | off | dir target; conflicts with `--file`, `--context`, `--ext` |
| `--fuzzy` | | flag | off | fuzzy path target; conflicts with `--regex`, `--context`; compatible with `--file` (basename) / `--dir` (dirname) |
| `--ignore-case` | `-i` | flag | off | content: ASCII folding; names: Unicode lowercase; fuzzy: always CI |
| `--ext <LIST>` | | comma list, repeatable | none | e.g. `php,ts`; leading `.` stripped; lowercased; files only; conflicts with `--dir` |
| `--limit <N>` | `-m` | usize | 0 = unlimited (fuzzy: 100) | `--limit 0` with `--fuzzy` = unlimited |
| `--context <N>` | `-C` | usize | 0 | content only |
| `--hidden` | `-H` | flag | off | include dotfiles/dirs (sensitive list still applies) |
| `--no-ignore` | | flag | off | disables `.gitignore`/`.git/info/exclude`/global gitignore/`.ignore`/`.seekignore` and default-skip dirs (§4) |
| `--include-sensitive` | | flag | off | disables sensitive-path denylist (loud warning on stderr) |
| `--follow` | | flag | off | follow symlinks |
| `--max-file-size <SIZE>` | | `1024`, `4K`, `4M`, `1G` (binary multiples, case-insens.) | `4M` | `0` = unlimited |
| `--threads <N>` | `-j` | usize | 0 = auto (`available_parallelism().clamp(1, 32)`) | explicit `N` is clamped to `1..=256` (`MAX_THREADS`) |
| `--mode <MODE>` | | `scan\|indexed\|auto` | `auto` | not allowed with `--interactive` |
| `--global` | | flag | off | search all enrolled roots; conflicts with `PATH...` |
| `--json` | | flag | off | NDJSON on stdout; conflicts with `--interactive` |
| `--stats` | | flag | off | stats block on stderr (text) / `"stats"` in JSON summary |
| `--color <WHEN>` | | `auto\|always\|never` | `auto` | conflicts with `--no-color` |
| `--no-color` | | flag | | alias for `--color never` |
| `--interactive` | | flag | off | TUI; conflicts with `--json` |

Target selection: `Target = Content` (default) | `FileName` (`--file`) | `DirName` (`--dir`) | `FuzzyPath` (`--fuzzy`, or `--fuzzy --file` → `FuzzyFile`, `--fuzzy --dir` → `FuzzyDir`; carried as `Target::{FuzzyPath, FuzzyFile, FuzzyDir}`).

Index policy options for `index add` / `index rebuild` (set `IndexPolicy`, stored in `meta.json`): `--hidden`, `--no-ignore`, `--include-sensitive`, `--follow`, `--max-file-size <SIZE>`, `--threads <N>`. Defaults: all off, 4M.

### 2.3 Output formats (text mode)

Definitions:
- `display_path` = `join(clean(arg), rel)` where `clean` strips trailing `/` and leading `./`, `.` → empty; on Windows `\` → `/`. Single-file `PATH` argument: display = `clean(arg)`.
- `--global`: `display_path = "{root_prefix}/{rel}"`; `root_prefix` = enrolled root basename if unique among the queried roots, else shortest trailing component sequence unique among them (e.g. `b/app`).
- `col` = **1-based byte offset** of the first match within the line (CRLF: the `\r` is not part of the line). Matches are non-overlapping, leftmost-first. One result record **per matching line**; `col` is the first match on that line.

Content search (`Target::Content`), context = 0:
```text
app/Http/Controllers/TicketController.php:14:7:class TicketController extends Controller
routes/api.php:32:31:Route::apiResource('tickets', TicketController::class);

2 matches | indexed | elapsed: 2.4 ms
```
- `snippet`: line minus `\r\n`, leading/trailing ASCII whitespace trimmed, decoded lossily, control-escaped (§10), tabs kept. If trimmed line > `SNIPPET_MAX_BYTES` (400): window = 120 bytes before the first match, up to 400 bytes total, snapped to char boundaries, prefixed/suffixed with `…`. `col` always refers to the full original line.
- Context lines (`--context N > 0`): match line as above; context line `{path}-{line}-{snippet}`; a line containing `--` is printed before each new group after the first output line of the stream (groups = merged overlapping/adjacent windows, grep semantics).
- `--file` / `--dir`: one line per hit: `{display_path}` (dirs with trailing `/`). `--fuzzy*`: ranked `{display_path}` lines (dirs with `/`).
- Summary line (always last, stdout): `{N} {noun} | {strategy} | elapsed: {ms:.1} ms` with optional 4th segment:
  - `noun`: `match`/`matches` (N==1/else), `files`, `dirs`, `paths` (fuzzy).
  - `strategy` ∈ `scan` | `indexed` | `indexed+scan`.
  - 4th segment only when freshness is snapshot with a shared snapshot record: ` | snapshot: generation {g}, age {secs}s` (omitted when strict-indexed roots are on different generations).
  - Example: `2 matches | indexed+scan | elapsed: 8.1 ms`.
- `--color`: `auto` = stdout is TTY && `NO_COLOR` unset && `TERM != "dumb"`; `--json` never colors. Styles: path bold cyan, line/col green, separators default, match ranges bold red, context lines dim, summary dim, `--` dim.
- Output is streaming; `BufWriter` flushed per event when stdout is a TTY, else every ≥32 KiB and at end. `BrokenPipe` ⇒ stop silently, exit 0 if ≥1 result else 1.
- Exit codes: `0` ≥1 result; `1` no results and no fatal error; `2` fatal error (bad args, bad regex, query contains `\n`, path missing, `--mode indexed` ineligible/unindexed/incompatible, lock timeout, corrupt index in strict mode). Non-fatal per-file problems never change the exit code; warnings to stderr, capped at 10 lines + `seek: warning: … and N more`.
- No results: no stdout lines at all (summary is printed only when N>0 in text mode; exit 1 prints nothing to stdout). JSON mode always prints the summary line, even for 0 results.

### 2.4 JSON mode (NDJSON, no ANSI, compact, one object per line, stdout)

Common fields on every result: `type`, `path` (display), `abs_path`, `root` (abs search root), `root_id` (string or null).

| `type` | Fields in order |
|---|---|
| `match` | `type,path,line,col,text,ranges,abs_path,root_id,root,source` — `ranges`: `[[start,end],…]` byte offsets **into `text`** (after trim/window/escape); `source`: `"scan"` \| `"index"` |
| `context` | `type,path,line,text,abs_path,root_id,root` |
| `file` | `type,path,abs_path,root_id,root,name,ext,size,mtime_ms` (`ext` = lowercase without dot or null) |
| `dir` | `type,path,abs_path,root_id,root,name` (no trailing slash in `path`, it is a dir record) |
| `fuzzy` | `type,path,abs_path,root_id,root,score,positions,is_dir` — `positions` = ascending Unicode-scalar indices into the emitted (escaped) `path` (remapped when escaping expands a character) |
| `summary` | last line, see below |

```json
{"type":"summary","results":2,"mode":"indexed","freshness":"snapshot","limit_reached":false,"elapsed_ms":2.41,
 "query":{"text":"TicketController","target":"content","regex":false,"ignore_case":false,"mode":"indexed","global":false},
 "roots":[{"root_id":"3f9c2a1b7d4e5f60","path":"/Users/x/proj","strategy":"indexed","generation":7,"generation_age_ms":4210,"reconcile":null}],
 "snapshot":{"generation":7,"built_at_unix_ms":1797777900123,"age_ms":4210},
 "daemon":{"running":true,"pending_changes":0,"generation":7},
 "stats":{…Stats fields, present only with --stats…}}
```
`freshness`: `"live"` | `"snapshot"`. `snapshot` is non-null only for strict `indexed` runs whose roots all share the same generation; when indexed roots are on different generations, `freshness` is still `"snapshot"` but `snapshot` is `null` (per-root `generation`/`generation_age_ms` remain in `roots[]`) and the text summary omits the ` | snapshot: …` segment. `reconcile` is `{"changed":1,"added":3,"removed":0,"unchanged":4206}` for `indexed+scan` roots. `daemon` is null when unknown. `limit_reached`: true only when a result was actually suppressed by `--limit` (exactly N results with `--limit N` → false; an (N+1)th result that could not be emitted → true). JSON mode writes **no** human summary line and no stats block; warnings stay on stderr as text.

### 2.5 Stats (text block, stderr, `--stats`)

```text
seek stats:
  mode: indexed+scan | freshness: live | limit reached: no | threads: 8
  visited: 4210 files, 490 dirs | searched: 312 files, 18.4 MiB
  skipped: ext=0 too_large=1 binary=2 unreadable=0
  pruned: sensitive=3 default_dir=2 symlink=1
  index: 48 candidates, 48 verified, new=3 changed=1 removed=0
  elapsed: 8.1 ms (walk 3.2, scan 2.6, verify 1.1, index 1.2)
```
(The `Stats` struct in §3 is the single source for both renderings.)

### 2.6 Subcommands

- `index add <PATH>...`: canonicalize each; must exist and be a dir; refuse if equal to, inside, or containing an enrolled root; acquire registry lock + root writer lock; build; print to stdout `Indexed /abs/path (id 3f9c2a1b7d4e5f60) — 4210 files, 187332 trigrams, 18.2 MiB, 1.83 s`. Multiple paths processed in order; exit 2 if any failed. Progress lines to stderr only when stderr is a TTY (≤ 4 Hz, cleared before exit). `--include-sensitive` prints `seek: warning: --include-sensitive: …` once to stderr before the build (also for `index rebuild`); `--threads N` is clamped to `1..=256`.
- `index list [--json]`: table `ID  NAME  PATH  FILES  SIZE  GENERATION  UPDATED  STATUS` (`STATUS` ∈ `ok|corrupt|incompatible|missing`). JSON: `{"roots":[{id,name,path,doc_count,index_bytes,generation,built_at_unix_ms,status}]}`. Exit 0.
- `index status [PATH] [--json]`: resolves one root (by canonical path, exact id, or unique name) or all roots; validates generation, runs a metadata drift check with the index policy, reports daemon. Text block:
```text
root:       /Users/x/Projects/sora (id 3f9c2a1b7d4e5f60, name sora)
state:      ok
generation: 7 (built 2026-12-20 21:40:03, 42s ago, by cli, 1.83s)
documents:  4210 files, 512 dirs, 43.1 MiB text
trigrams:   187332 distinct, 8912345 posting entries
index:      18.2 MiB (files.bin 412 KiB, trigrams.bin 17.8 MiB)
policy:     hidden=false no_ignore=false include_sensitive=false follow_links=false max_file_size=4M
drift:      changed=3 new=1 removed=0 (metadata check 38 ms) — run 'seek index rebuild' or start the daemon
daemon:     running (pid 1234, pending 0) | not running
data dir:   /Users/x/Library/Application Support/seek
```
  Exit 0 if all selected roots are `ok`, 1 if any is not ok, 2 error. JSON: `{roots:[{root_id,name,path,state,generation,meta,index_bytes,drift,daemon}],data_dir}`.
- `index rebuild [PATH]`: no PATH = all roots; PATH must be enrolled (or inside an enrolled root → resolves to that root). Non-destructive, no prompt. Takes root writer lock (waits ≤ 5 s then `IndexBusy`). Notifies daemon best-effort (`Reload`). Recovery: an unparseable/missing `current` is treated as generation 0 when computing the next generation (`max over existing gen-*`), so rebuild recovers a corrupt pointer; readers still report Corrupt until then.
- `index remove <PATH>... [--yes]`: selectors as in `status`; requires `--yes` or TTY confirmation `Remove index for /path (id …)? [y/N]`; non-TTY without `--yes` ⇒ exit 2. Removes registry entry, deletes `roots/<id>/`, notifies daemon. A root whose lock cannot be taken or whose directory cannot be removed stays enrolled (and is reported as an error); the registry is saved for the successful removals only.
- `index clear [--yes]`: same confirmation for all roots; removes `roots/<id>/` dirs and rewrites `roots.json` with the entries that failed (lock/removal) kept enrolled; keeps `locks/` and (non-running) `daemon/`.
- `daemon start`: idempotent; prints `daemon started (pid N, socket <path>)` or `daemon already running (pid N)`. Concurrent starts are serialized with `daemon/daemon.start.lock` (held across liveness check → stale cleanup → spawn → readiness wait). Waits for readiness (IPC `ping` every 25 ms up to 5 s); failure prints last 10 lines of `daemon.log` to stderr, exit 2.
- `daemon status [--json]`: text `daemon: running (pid N, uptime 12m 04s)` + socket + idle timeout + per-root lines (`watching | building | error | missing`, generation, pending, last flush); or `daemon: not running`. Exit 0 running, 1 not running, 2 error. JSON = `StatusPayload` (§8).
- `daemon stop`: not running → `daemon not running` exit 0. Else send `shutdown`, wait ≤ 10 s for process exit, print `daemon stopped`. On non-unix platforms: `daemon start|status|stop|run` → stderr `error: daemon is not supported on this platform` exit 2.
- `--interactive`: TUI; requires stdout+stdin TTY and `TERM` not empty/dumb (else exit 2). CLI filter flags (`--regex`, `--ignore-case`, `--ext`, `--hidden`, `--file`, `--dir`, `--fuzzy`, `--global`, `--no-ignore`, `--follow`) seed initial TUI state. `--mode` with `--interactive` → exit 2. Exit 0 on quit.

### 2.7 `--mode` semantics (normative)

Let *indexed-eligible content query* = literal, case-sensitive, no regex/fuzzy, query byte length ≥ 3, target `Content`. Name queries (`--file`/`--dir`, literal or regex) are always index-eligible. Fuzzy uses the index path table whenever a valid generation exists.

| `--mode` | root state | behaviour |
|---|---|---|
| `scan` | any | direct scan |
| `indexed` | valid, compatible | snapshot: trigram/lookup candidates → open & verify each against **current bytes** (no reconcile); fresh files may be missing; summary shows `snapshot: …` and `freshness:"snapshot"` |
| `indexed` | not enrolled | error exit 2: `error: --mode indexed requires an indexed root: '<path>' is not inside an enrolled root (run 'seek index add <path>')` |
| `indexed` | corrupt/incompatible/missing gen | exit 2 with hint `seek index rebuild <root>` |
| `indexed` | query not eligible | exit 2: `error: --mode indexed requires a case-sensitive literal query of at least 3 bytes without --regex/--ignore-case/--fuzzy; use --mode auto` (for `--file/--dir` this never triggers) |
| `indexed` | query policy looser than index policy | exit 2 naming the flag and the `rebuild` command (§6.4) |
| `auto` | valid & compatible | `indexed+scan`: reconcile metadata → live scan of added+changed files → verified index candidates (unchanged only) → merge; `freshness:"live"` |
| `auto` | any problem | silent fallback to `scan` (one stderr warning for corrupt/incompatible) |

`--mode indexed --global`: every enrolled root must be valid and compatible, else exit 2 listing offenders. `--mode auto --global`: per-root decision (indexed+scan where usable, scan otherwise).

---

## 3. Core library API (contracts; module paths per §1, public items re-exported by each folder's `mod.rs`)

```rust
// ── search/ (options.rs, query.rs, events.rs, summary.rs, plan.rs, engine.rs, execute.rs) ──
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")] pub enum SearchMode { Scan, Indexed, Auto }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum ExecMode { Scan, Indexed, IndexedScan } // Display: "scan" | "indexed" | "indexed+scan"
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Target { Content, FileName, DirName, FuzzyPath, FuzzyFile, FuzzyDir }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum ColorMode { Auto, Always, Never }

#[derive(Clone, Debug)]
pub struct SearchOptions {
  pub query: String, pub target: Target, pub regex: bool, pub ignore_case: bool,
  pub paths: Vec<PathBuf>,          // empty + !global => ["."]
  pub global: bool, pub ext: Vec<String>, pub hidden: bool, pub no_ignore: bool,
  pub include_sensitive: bool, pub follow_links: bool, pub max_file_size: u64, // 0 = unlimited
  pub threads: usize,               // 0 = auto
  pub limit: usize,                 // 0 = unlimited (fuzzy default resolved to 100 by from_cli)
  pub context: usize, pub mode: SearchMode, pub json: bool, pub color: ColorMode, pub stats: bool,
}
impl SearchOptions { pub fn from_cli(a: &crate::cli::SearchArgs) -> Result<Self>; pub fn validate(&self) -> Result<()>; pub fn effective_threads(&self) -> usize; pub fn filter_config(&self) -> FilterConfig; }

#[derive(Clone, Debug)] pub struct Query;                       // opaque compiled form
impl Query {
  pub fn literal(needle: &str, ignore_case: bool) -> Result<Self>;
  pub fn regex(pattern: &str, ignore_case: bool) -> Result<Self>;
  pub fn fuzzy(needle: &str) -> Result<Self>;
  pub fn raw(&self) -> &str;
  pub fn indexed_literal(&self) -> Option<&[u8]>;               // Some iff literal && !ignore_case && len >= 3
}

#[derive(Clone, Debug)] pub struct SearchRoot { pub abs_path: PathBuf, pub display_prefix: String, pub root_id: Option<RootId>, pub enrolled_root: Option<PathBuf> }
#[derive(Clone, Debug)] pub struct DisplayPath { pub display: String, pub abs: PathBuf, pub root: PathBuf, pub root_id: Option<RootId> }

#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum EventSource { Scan, Index }
pub enum SearchEvent {
  GroupStart,
  Match(MatchEvent), Context(ContextEvent), File(FileEvent), Dir(DirEvent), Fuzzy(FuzzyEvent),
  Warning(WarningEvent),
}
pub struct MatchEvent { pub path: DisplayPath, pub line: u64, pub col: u64, pub ranges: Vec<(u32, u32)>, // byte ranges in line_bytes
                        pub line_bytes: Vec<u8>, pub source: EventSource }
pub struct ContextEvent { pub path: DisplayPath, pub line: u64, pub bytes: Vec<u8> }
pub struct FileEvent { pub path: DisplayPath, pub size: u64, pub mtime_ms: i64, pub ext: Option<String>, pub source: EventSource }
pub struct DirEvent { pub path: DisplayPath, pub source: EventSource }
pub struct FuzzyEvent { pub path: DisplayPath, pub score: u32, pub positions: Vec<u32>, pub is_dir: bool }
pub struct WarningEvent { pub message: String, pub path: Option<PathBuf> }

pub trait EventSink { fn on_event(&mut self, ev: SearchEvent) -> std::ops::ControlFlow<()>; }   // Break = stop early (EPIPE, TUI cancel)

#[derive(Clone, Debug)] pub enum Freshness { Live, Snapshot(Option<SnapshotInfo>) } // None = snapshot without a shared record (multi-root, differing generations)
pub struct SnapshotInfo { pub generation: u64, pub built_at_unix_ms: u64, pub age: Duration }
#[derive(Clone, Debug)] pub struct DaemonFreshness { pub running: bool, pub pending_changes: u64, pub generation: Option<u64> }

#[derive(Clone, Debug, Default)] pub struct SkipCounts { pub ext: u64, pub too_large: u64, pub binary: u64, pub unreadable: u64 }
#[derive(Clone, Debug, Default)] pub struct PruneCounts { pub sensitive: u64, pub default_dir: u64, pub symlink: u64 }
#[derive(Clone, Copy, Debug, Default)] pub struct ReconcileCounts { pub changed: u64, pub added: u64, pub removed: u64, pub unchanged: u64 }

#[derive(Clone, Debug, Default)]
pub struct Stats { pub files_visited: u64, pub dirs_visited: u64, pub files_searched: u64, pub bytes_searched: u64,
  pub skipped: SkipCounts, pub pruned: PruneCounts, pub sorted_candidates: u64, pub verified: u64, pub reconcile: Option<ReconcileCounts>,
  pub matches: u64, pub elapsed: Duration, pub elapsed_walk: Duration, pub elapsed_scan: Duration, pub elapsed_verify: Duration, pub elapsed_index: Duration,
  pub threads: usize, pub limit_reached: bool, pub warnings: u64 }

pub struct RootOutcome { pub root_id: Option<RootId>, pub path: PathBuf, pub strategy: ExecMode, pub generation: Option<u64>, pub generation_age_ms: Option<u64>, pub reconcile: Option<ReconcileCounts> }
pub struct RunSummary { pub results: u64, pub mode: ExecMode, pub freshness: Freshness, pub limit_reached: bool, pub elapsed: Duration,
  pub roots: Vec<RootOutcome>, pub daemon: Option<DaemonFreshness>, pub stats: Stats }

pub struct Engine<'a> { /* paths: &'a AppPaths, pool: rayon::ThreadPool (built once) */ }
impl Engine<'_> {
  pub fn new(paths: &AppPaths, threads: usize) -> Self;
  pub fn search(&self, opts: &SearchOptions, sink: &mut dyn EventSink) -> Result<RunSummary>;
  pub fn collect(&self, opts: &SearchOptions, cap: usize) -> Result<(Vec<SearchEvent>, RunSummary)>;  // TUI/tests convenience
}
// internal planner (search/plan.rs): enum Strategy { Scan, Index { generation: u64, reconcile: bool } }
// pub(super) fn plan_detailed(opts, paths) -> Result<PlanResult>;  + policy_incompatibility, root prefixes

// ── scanner/ (walk.rs, scan.rs, content.rs) ─────────────────────────────────────────────
pub const BINARY_PROBE_LEN: usize = 8192;
pub enum SkipReason { Sensitive, DefaultDir, Symlink, NonRegular, Ext, TooLarge, Binary, Unreadable }
pub fn walk_builder(root: &Path, f: &FilterConfig) -> ignore::WalkBuilder;        // all filters configured identically for scan, index and reconcile
pub fn classify_entry(entry: &ignore::DirEntry, f: &FilterConfig) -> Option<SkipReason>; // pre-open rules (policy-level)
pub struct FileContent { pub bytes: Vec<u8>, pub size: u64, pub mtime_ns: i64 }
pub fn read_candidate(path: &Path, max_file_size: u64) -> Result<FileContent, SkipReasonOrIo>; // stat, size check, read, NUL probe → Binary
pub enum FileItem<'a> { GroupStart, Match { line: u64, col: u64, ranges: &'a [(u32, u32)], line_bytes: &'a [u8] }, Context { line: u64, bytes: &'a [u8] } }
pub struct FileSearchOutcome { pub bytes_searched: u64, pub matches: u64 }
/// The one file-matching routine shared by scan and indexed verification.
pub fn search_content(content: &[u8], matcher: &ContentMatcher, context: usize, emit: &mut dyn FnMut(FileItem<'_>) -> ControlFlow<()>) -> FileSearchOutcome;
pub fn scan_parallel(root: &SearchRoot, opts: &SearchOptions, ctx: &ScanContext) -> ScanOutcome;   // walker + bounded event channel; LimitState shared with indexed verification

// ── output/ (style.rs, snippet.rs, json.rs, text.rs, writer.rs) ───────────────────────────
pub struct Writer<W: Write, E: Write> { /* config: json, color, context>0, stats, buffer, counts, stats, started: Instant */ }
impl Writer<StdoutLock<'static>, StderrLock<'static>> { pub fn stdio(opts: &SearchOptions) -> Self; }
impl<W: Write, E: Write> EventSink for Writer<W, E>;
impl Writer { pub fn finish(&mut self, summary: &RunSummary) -> Result<()>; }  // summary line (text or JSON), stats block, flush
pub struct SnippetView { pub text: String, pub ranges: Vec<(u32, u32)> }
pub fn format_snippet(line: &[u8], ranges: &[(u32, u32)]) -> SnippetView;      // trim, window, lossy, escape — shared by text/JSON/TUI
pub fn format_context_line(line: &[u8]) -> String;
pub fn escape_display(bytes: &[u8], expand_tabs: Option<usize>) -> String;     // §10

// ── cli/ (mod.rs, search_args.rs, index.rs, daemon.rs) / lib.rs ──────────────────────────
pub fn seek::run(cli: Cli) -> i32;   // None => search or tui; Index(a) => indexer::run_command; Daemon(a) => daemon::run_command
```

`main.rs`: `fn main() -> ExitCode { ExitCode::from(seek::run(Cli::parse())) }`.

---

## 4. Traversal, ignore, and policy rules (`src/policy/`, `src/scanner/`)

`FilterConfig` = `{ hidden, no_ignore, include_sensitive, follow_links, max_file_size, ext, threads }` (derived from `SearchOptions` or `IndexPolicy`; `policy/filter.rs`).

**Explicit PATH is the filtering root in every mode.** A directory passed as `PATH` is the walk root for scans, reconcile and indexed candidate re-filtering (`ScopeFilter`): hidden / ignore / default-skip / sensitive checks apply to path components *below* that root, and the explicit root's own ancestors are never classified (so `seek needle node_modules/pkg` searches `pkg` even though `node_modules` would normally be pruned, exactly as a direct scan does). A single-file `PATH` still gets depth-0 classification of its own basename (sensitive file name, symlink, non-regular, extension, size) but no ancestor checks. `auto` and `indexed` match `scan` for these paths (the scope root is derived from `Scope::root_rel()`).

**WalkBuilder configuration** (one builder per root, never multi-root — gives root attribution, correct override/ignore anchoring, and Windows drive safety). Implemented in `src/scanner/walk.rs::configure_walk_builder(builder, root, f)`:
`WalkBuilder::new(root)`, `.threads(n)`, `.hidden(!hidden)`, `.ignore(!no_ignore)`, `.git_ignore(!no_ignore)`, `.git_global(!no_ignore)`, `.git_exclude(!no_ignore)`, git anchoring selected by `in_git_repo(root)` (below), `.follow_links(follow_links)`, `.max_filesize(None)` (we enforce size ourselves for exact stats), `.add_custom_ignore_filename(".seekignore")` unless `no_ignore`, `.overrides(policy_overrides(root)?)` not used (sensitive handled in `classify_entry`), `.filter_entry(move |e| classify_entry(e, &cfg).is_none())`.
`--no-ignore` removes `.seekignore` too.

**Git semantics are hybrid (as implemented; the earlier note "`require_git(false)` everywhere" was outdated).** `in_git_repo(root)` is true when a `.git` entry (directory *or* file, so worktrees and submodules count) exists at `root` or any ancestor. Inside a git repository: `.parents(true)` + `.require_git(true)` — gitignore semantics are gated to the repository; ancestors above the repository boundary are not consulted, and the repository-root `.gitignore` (plus nested ones) applies even when the search root is a subdirectory of the repo. Outside a git repository: `.parents(false)` + `.require_git(false)` — ignore files at or under the search root (including the root's own `.gitignore`) still apply, but ancestor `.gitignore` files above the search root are never loaded (a `*` in a home-directory `.gitignore` cannot hide a project). `tests/ignore_policy.rs` locks both halves of this behaviour.

**Classification precedence** (`SkipReason`, first hit wins; identical for walk, reconcile, and PathFilter):
1. `Sensitive` — sensitive directory (prunes) or sensitive file basename (§10 list), unless `include_sensitive`.
2. hidden — handled by the ignore crate (`hidden(!hidden)`).
3. `DefaultDir` — dir basename in default-skip list, unless `no_ignore` (list in §10).
4. ignore files — the ignore crate (`.ignore` > `.gitignore` > `.git/info/exclude` > global gitignore; `.seekignore` highest).
5. `Symlink` — entry is a symlink and `!follow_links` (excluded from results and index).
6. `NonRegular` — not a regular file/dir (FIFO, socket, device).
7. `Ext` — files only: `ext` list non-empty and file extension (lowercased) not in it / missing. Directories never filtered by ext.
8. `TooLarge` — file `len() > max_file_size` (when non-zero).
9. `Binary` — first `min(len, 8192)` bytes contain `0x00`. (No UTF-8 heuristic; invalid UTF-8 is searched and rendered lossily.)
10. `Unreadable` — any `io::Error` on open/read (warning + count, never fatal).

`files_visited` = regular files that passed 1–8; `files_searched` = opened and searched successfully.

`PathFilter` (candidate re-filtering without walking; used by indexed execution through `ScopeFilter`, daemon batches):
```rust
pub struct PathFilter { /* per-thread: ignore::IncrementalIgnore (from WalkBuilder::build_matchers()[0]) + FilterConfig */ }
impl PathFilter { pub fn new(root: &Path, cfg: &FilterConfig) -> Result<Self>; pub fn clone_for_thread(&self) -> Self;
  pub fn allows(&mut self, rel: &Path, is_dir: bool) -> bool; }   // components: Sensitive/DefaultDir/hidden rules, then matcher.matched(rel, is_dir).is_ignore() == false
```
(`ignore::IncrementalIgnore::matched(&mut self, rel, is_dir) -> IncrementalMatch` with `.is_ignore()`; it applies hidden detection and ignore files. Sensitive/default-dir checks run first on the rel-path components. `PathFilter::new` is given the scope root — the explicit `PATH` directory, or the parent directory for a single-file scope (`ScopeFilter::new` in `search/execute.rs`); `ScopeFilter::allows` strips the scope prefix so `rel` is relative to that root. For a single-file scope no `PathFilter` is built: only the basename is checked against the sensitive-file rule. Candidate symlink status is re-checked by `symlink_metadata` during verification; without `--follow`, symlinked ancestors *below* the scope root reject the candidate.)
Fallback if `IncrementalIgnore` misbehaves on a platform: implement `allows` with `Override` + cached `Gitignore` chain; the signature stays.

**Matching semantics (normative).** Matching is **line-oriented**: files are split on `\n`; a trailing `\r` is stripped from each line; lines are matched independently. Queries containing `\n` are rejected (exit 2). Literal needles containing `\r` are allowed. Regex: `regex::bytes::RegexBuilder::new(pattern).case_insensitive(ignore_case).unicode(true).multi_line(false).dot_matches_new_line(false).crlf(false)`; anchors are line anchors; `\n` in a pattern never matches. Zero-length matches are discarded, and because of that the compiled regex matches the **non-empty language** of the pattern: `RegexMatcher::new` parses the pattern with `regex_syntax` (same flags), transforms the HIR (`non_empty_hir` in `search/regex.rs`) to remove every path that can only match the empty string while preserving anchors, look-arounds and leftmost-first order, and recompiles it (falling back to the original if the transform/recompile fails, in which case zero-length matches are still filtered after matching). Consequences: `^|TODO` finds `TODO` at column 1 of `TODO here`, `^TODO` stays anchored, `(^|TODO)here` matches `here` at line start and `TODOhere` anywhere, `x*|word` finds `word`; a pattern that can only match the empty string matches nothing. `--ignore-case` literal compiles to `RegexBuilder::new(&regex::escape(needle)).case_insensitive(true).unicode(false)` (ASCII folding). Literal case-sensitive uses `memchr::memmem::Finder::into_owned` over the **whole file buffer** for candidate positions, then maps positions to lines (`memrchr(b'\n')`), next search starts at `match_end`. Both produce `Vec<(line_no, Vec<(u32,u32)>)>` per file. Output: groups with context as in §2.3 (lines classified as match/context from the full per-file map).

---

## 5. Storage & index format

### 5.1 Locations (`config.rs::AppPaths`)

Base dir: `SEEK_DATA_DIR` if set (tests, power users; must be an absolute path — a relative value is rejected with exit 2), else `dirs::data_dir()/seek` → macOS `~/Library/Application Support/seek`, Linux `$XDG_DATA_HOME|~/.local/share/seek`, Windows `%LOCALAPPDATA%\seek`. Created 0700 (`DirBuilderExt::mode`), existing dir with looser mode is chmod'ed to 0700 (unix). Every file written 0600 (`OpenOptionsExt::mode(0o600)`), sockets 0600. Nothing is stored outside `data_dir`.

```text
<data_dir>/
├── roots.json                      # Registry (0600, tmp+rename)
├── roots/<root_id>/
│   ├── current                     # "7\n" (tmp+rename, fsync)
│   ├── gen-0000000007/             # immutable once published
│   │   ├── meta.json               # GenerationMeta
│   │   ├── files.bin               # FilesTable
│   │   └── trigrams.bin            # TrigramIndex
│   ├── gen-0000000007.tmp/         # in-progress build (removed on recovery)
│   └── gen-0000000006/             # previous generation kept for concurrent readers
├── locks/roots.lock, root-<root_id>.lock
└── daemon/daemon.lock, daemon.start.lock, daemon.pid, daemon.log, daemon/state.json, seek.sock   (0700 dir)
```
`RootId` = 16 lowercase hex chars = first 8 bytes of `blake3(canonical_path_bytes)`; `pub struct RootId(pub [u8; 8])` in `storage/mod.rs`.

`roots.json`:
```json
{ "schema_version": 1, "roots": [ { "id": "3f9c2a1b7d4e5f60", "path": "/Users/x/Projects/sora", "name": "sora", "added_at_unix_ms": 1797777777000 } ] }
```
The `current` file is the only source of truth for the active generation.

`meta.json` (`GenerationMeta`):
```json
{ "schema_version": 1, "root_id": "3f9c2a1b7d4e5f60", "root_path": "/Users/x/Projects/sora", "generation": 7,
  "built_at_unix_ms": 1797777900123, "built_at_unix_ns": 1797777900123456789, "build_duration_ms": 1830, "built_by": "cli",
  "doc_count": 4210, "dir_count": 512, "total_bytes": 43123456, "trigram_count": 187332, "posting_count": 8912345,
  "files_bytes": 421888, "trigrams_bytes": 18665472,
  "policy": { "hidden": false, "no_ignore": false, "include_sensitive": false, "follow_links": false, "max_file_size": 4194304 } }
```
No content hash is stored (decision): change detection uses `(size, mtime_ns)` + racy-window (§6.3); a hash would add a full extra read at index time or per reconcile with no correctness gain over verification-on-open. Reserved flag bits in `files.bin` leave room for one later.

### 5.2 `files.bin` — little-endian binary (`storage/files/`: table.rs, parse.rs, write.rs)

```text
[0..64) Header
   0..8   magic  "SEEKFIL1"
   8..12  version u32 = 1
  12..16  doc_count u32
  16..20  dir_count u32
  20..24  flags u32 = 0
  24..32  path_blob_off u64 (= 64)
  32..40  path_index_off u64
  40..48  meta_off u64
  48..56  total_len u64   (== file length)
  56..64  reserved u64 = 0
path blob      : paths concatenated: docs (doc id 0..doc_count, ascending rel_path bytes), then dirs (ascending)
path index     : [u32; doc_count + dir_count + 1], cumulative offsets relative to path_blob_off
doc meta       : doc_count × 24 bytes: size u64, mtime_ns i64, flags u32 (bit0 = has_trigrams), reserved u32 = 0
```
Doc id = position in docs array; docs are sorted by rel_path bytes, so scopes are doc-id ranges (`doc_range_for_scope`: bisect for `scope` and `scope + 0xFF` semantics, i.e. prefix match on `scope/`). Paths are stored as raw OS bytes on Unix (lossy-decoded only for display/fuzzy) and UTF-8 on Windows. `FilesTable::from_bytes`/`load` performs overflow-checked arithmetic on every header count and offset (counts are checked against the file length before any allocation) and rejects: bad magic/version/flags/reserved, overlapping or out-of-range header regions, non-monotonic offsets, empty paths, absolute paths, `..` components, `total_len` mismatch, unknown doc-meta flags → `IndexCorrupt` (never a panic or oversized allocation). Empty files and 1–2-byte files are docs with `has_trigrams = false`.

API: `FilesTable::load(&Path) -> Result<FilesTable>`, `write(&Path, &[DocRecord], &[DirRecord])`, `doc_count()`, `dir_count()`, `doc_path(u32) -> &[u8]`, `doc(u32) -> DocRef`, `dir_path(u32) -> &[u8]`, `lookup_doc(&[u8]) -> Option<u32>`, `doc_range_for_scope(&str) -> Range<u32>`, `validate()`. Readers load the whole table (≈ 60–100 B per path in memory; 6 MB for 100k files).

### 5.3 `trigrams.bin` — sorted sparse index + delta-varint postings (`storage/trigrams/`: builder.rs, reader.rs, varint.rs)

```text
[0..64) Header
   0..8   magic  "SEEKTRG1"
   8..12  version u32 = 1
  12..16  reserved u32 = 0
  16..24  entry_count u64
  24..32  posting_count u64        (total doc ids)
  32..40  dir_off u64 (= 64)
  40..48  keys_off u64             (= 64 + 257*8)
  48..56  offs_off u64             (= keys_off + 4*entry_count)
  56..64  postings_off u64         (= align8(offs_off + 8*(entry_count+1)))
directory : [u64; 257]  dir[b] = first key index whose top byte (tri >> 16) >= b; dir[256] = entry_count
keys      : [u32; entry_count] ascending; every key < 2^24
offsets   : [u64; entry_count + 1] absolute file offsets; offsets[entry_count] = file length; postings for entry i = [offsets[i], offsets[i+1])
postings  : per entry: doc ids ascending, delta-encoded ULEB128 (first value = doc id, then doc[i]-doc[i-1])
```
Lookup: `pread` directory once (2 KB) → for each unique query trigram binary-search `keys` inside its bucket via 4-byte `read_at` (≤ 16 probes) → read `offsets[i..i+2]` → byte range. No mmap; `cfg`-gated `read_at` helper (`std::os::unix::fs::FileExt::read_exact_at` / `std::os::windows::fs::FileExt::seek_read`).

```rust
pub struct TrigramIndexReader { /* File, header, dir: [u64; 257] */ }
impl TrigramIndexReader {
  pub fn open(path: &Path, expected_entries: Option<u64>) -> Result<Self>;   // magic/version/bounds validated
  pub fn posting_range(&self, tri: u32) -> Result<Option<(u64, u64)>>;       // byte range + doc count
  /// Intersection of posting lists for `tris` (unique). Ok(None) = "no candidates / too many" (§6.2).
  pub fn candidates(&self, tris: &[u32], max_candidates: usize) -> Result<Candidates>;
}
pub enum Candidates { Empty, Docs(Vec<u32>), TooMany { smallest: u64 } }
pub struct TrigramIndexBuilder { /* HashMap<u32, PostingList{last_doc: u32, bytes: Vec<u8>}>, postings_count */ }
impl TrigramIndexBuilder {
  pub fn new() -> Self;
  /// Docs MUST be added in strictly increasing doc-id order (aggregator guarantees, §6.1).
  pub fn add_doc(&mut self, doc: u32, sorted_unique_trigrams: &[u32]);
  pub fn finish(self, path: &Path) -> Result<TrigramStats>;   // keys sorted; header; BufWriter; fsync by caller
}
```
Memory during build: `HashMap` entry + min-heap alloc ≈ 56 B per distinct trigram + postings bytes (≤ 2.5 B per pair). Estimate: index ≈ **30–60 % of indexed text bytes** (typical source: ~1.5–2.5 B per distinct (trigram, doc) pair), `files.bin` ≈ 100 B/file. Document the numbers in `index status` so users can judge. Future optimizations (not now): roaring/block compression, 16-bit local doc ids.

### 5.4 Generation lifecycle, atomic publish, recovery, locking (`storage/generation/`: meta.rs, open.rs, publish.rs; `lock.rs`)

- `Generation::open_current(root_dir, root_id) -> Result<OpenOutcome>`; `OpenOutcome::{Valid(Generation), Missing, Corrupt(String), Incompatible{found: u32, expected: u32}}`. Validates: `current` parses; `gen-N/meta.json` exists, `schema_version == SCHEMA_VERSION(1)`, `root_id` matches; `files.bin`/`trigrams.bin` headers + lengths validate (`FilesTable::validate`, overflow-checked header arithmetic, bounds checks). Incompatible = schema mismatch only.
- `Generation::load(root_dir, gen, root_id)` opens files; on failure of any file after `current` was read (GC race), re-read `current` once.
- **Publish** (caller holds `RootLock`): `next_generation` = `max(current, highest gen-* dir) + 1`; an unparseable or missing `current` is treated as 0 for this calculation only (`generation/meta.rs::next_generation`). Build into `roots/<id>/gen-NNNNNNNNNN.tmp/`; write files, `sync_all` each, write `meta.json` last, fsync dir; `rename(tmp, gen-NNNNNNNNNN)`; write `current.tmp` (`"{N}\n"`), fsync, `rename(current.tmp, current)` (Windows: retry up to 20×50 ms on sharing violation), fsync root dir; GC every `gen-*` except new current and previous (errors ignored, retried next publish); remove stale `*.tmp`.
- **Recovery**: any `open` ignores `*.tmp`; a crashed build leaves only a `.tmp` dir which the next writer deletes. A corrupt/unparseable `current` or invalid gen: `open_current` returns `Corrupt`/`Missing`; readers never repair. `index rebuild` or `index add`/daemon rebuild writes `max over existing gen-* + 1` (unparseable `current` treated as 0) and the broken generation is GC'd; this is the documented recovery path for a corrupt pointer.
- **Locks** (std `File::try_lock`, stable since 1.89; polled): `RootLock::acquire(root_id, timeout)`: exclusive lock on `locks/root-<id>.lock`; poll `try_lock()` every 25 ms up to `timeout` (default 5 s) → `SeekError::IndexBusy(root, "another seek process is updating this index")`. `RegistryLock` on `locks/roots.lock`, same pattern. Readers take no locks. Daemon singleton = exclusive `daemon/daemon.lock` held for process lifetime. Lock files are never deleted.
- Registry writes: read → modify → write `roots.json.tmp` → fsync → rename, under `RegistryLock`.

---

## 6. Indexer, trigram algorithm, planner, reconcile, freshness

### 6.1 Build pipeline (`indexer/build.rs`)

`build_index(root_abs, root_id, gen, policy, threads, progress) -> Result<BuildReport>` (caller passes a `RootLock` guard and the target generation number; function writes `gen.tmp` + publishes via `storage::generation::publish`).

- **Phase A (metadata walk, parallel):** `scanner::walk_builder(root, policy.filter_config())` → collect `(rel_path, size, mtime_ns)` for every visited regular file (after `classify_entry`), plus every visited directory (non-root, after filters; ext list is empty for indexing; binary/too-large apply to files). Sort both by rel_path bytes. Empty-file/short docs still get doc ids. `mtime_ns` from `metadata.modified()` converted to Unix ns (pre-1970 clamp to 0; Windows 100 ns units).
- **Phase B (content, bounded):** rayon over docs with `ThreadPool(num_threads(threads))`: per doc: `read_candidate` (size recheck, read, NUL probe). If skipped → mark doc `has_trigrams=false` and record reason (doc stays in table with metadata). Else `trigram::extract_trigrams(bytes) -> Vec<u32>` (sorted, unique). Send `(doc_id, tris)` over a bounded `crossbeam_channel` (`bounded(2 * threads)`). Aggregator thread holds a reorder window (`BTreeMap<u32, Vec<u32>>`), pops consecutive doc ids in order, and calls `TrigramIndexBuilder::add_doc` → postings stay ascending (delta encoding valid), memory bounded to `HashMap` + channel window. Bytes are dropped after extraction (peak per-thread buffer ≤ `max_file_size`).
- **Phase C (write):** `FilesTable::write`, `TrigramIndexBuilder::finish`, `meta.json`, publish (§5.4). `BuildReport { generation, doc_count, dir_count, trigram_count, posting_count, text_bytes, files_bytes, trigrams_bytes, duration, skipped: SkipCounts, pruned: PruneCounts }`.
- Determinism: same tree + policy ⇒ identical `files.bin`; `trigrams.bin` identical (keys sorted, doc order fixed).

### 6.2 Trigram extraction, candidate intersection, verification (`search/trigram.rs`)

- **Bytes trigrammed:** raw content bytes, every window `i..i+3`, encoded `t = (b[i]<<16)|(b[i+1]<<8)|b[i+2]`. No case folding (CI queries never use the index). Windows containing `0x0A` are **not indexed** (queries cannot contain `\n`, so nothing is lost; slightly smaller index). Per doc, trigrams are deduplicated (sorted unique) so each posting list is a strictly increasing set of doc ids.
- **Query trigrams:** distinct trigrams of the query bytes in ascending order (`len-2` of them; ≥ 1 since len ≥ 3).
- **Intersection:** for each query trigram read posting byte range; missing entry ⇒ `Candidates::Empty` immediately. Sort lists by byte length ascending; decode the smallest into `Vec<u32>` (bail `TooMany{smallest}` if its doc count > `MAX_CANDIDATES = 4_000_000`; treated as not eligible → scan). For each remaining list, stream-decode varints and merge against the current candidate vec (linear merge, reusing buffers). Result `Docs(Vec<u32>)` ascending.
- **Scope & filters:** intersect doc ids with `doc_range_for_scope(scope)` (two binary searches), then drop docs failing `--ext` (on path suffix) and `PathFilter::allows(rel, false)`.
- **Verification:** rayon parallel over candidates; per doc: `abs = root.join(rel)`; `symlink_metadata` (skip if symlink and `!follow_links` — candidate became a link); `open` + `read_candidate` (size may have changed: use the *current* size; if now > `max_file_size` → skip; if now binary → skip); `search_content(current_bytes, matcher, context, emit)` → `Match` events with `source = EventSource::Index`. Failures to open (deleted) are counted `verified_missing` and skipped silently (strict snapshot) or counted as removed. Candidates are **always** verified against live bytes: the index never produces a false positive, only (in snapshot mode) a false negative for files changed after the build.
- **`--limit` / `--context` (streaming):** identical to scan. Verification streams events in bounded batches through a channel to the sink thread and checks the shared `LimitState` per match: `try_reserve()` claims a result slot (a result that cannot be reserved marks `limit_reached` and stops that file), cancel (broken pipe / TUI cancel) is checked before emitting, and `--context` lines are dropped once the budget is full. Exactly N results with `--limit N` leaves `limit_reached=false`; the (N+1)th candidate match that is suppressed sets it true. Same semantics for `--file`/`--dir` indexed hits and live-scan fallbacks.
- **Cost model:** lookup ~O(k log n) preads; verification cost ∝ total bytes of candidate files. Common terms degrade gracefully (candidates ≈ matched docs).

### 6.3 Planner, auto mode, reconcile (`search/plan.rs`, `indexer/reconcile.rs`)

`plan(opts, paths)`:
1. Resolve search roots: `--global` → every enrolled root (`Registry`), sorted by path, each with its unique `root_prefix`; else canonicalize each `PATH` (dedupe by canonical path, keep first). Missing PATH → `PathNotFound` (exit 2). A file PATH is allowed (single-file root; indexed only if inside an enrolled root).
2. Enrollment: for each root, find the enrolled root that is the longest ancestor (`Registry::enrolled_ancestor(path)`); compute `scope` = rel subpath of the enrolled root (`""` if equal, `Some("sub/dir")` if inside, `Some("file.rs")` + `file_only` if the PATH is a file). No enrollment → `root_id = None`.
3. Eligibility per §2.7 → `Strategy::Scan` or `Strategy::Index { generation, reconcile }`.
4. `ExecMode` overall: any Index with reconcile ⇒ `IndexedScan`; else any Index ⇒ `Indexed`; else `Scan`. `Freshness::Live` if `Scan`/`IndexedScan`; `Snapshot` if `Indexed` with at least one index root and no scan-only root (mixed ⇒ `Live`).

**Reconcile** (`indexer/reconcile.rs`, shared by auto mode and daemon):
```rust
pub struct LiveEntry { pub rel_path: Vec<u8>, pub size: u64, pub mtime_ns: i64 }
pub struct ReconcileDiff { pub changed: Vec<u32>, pub added: Vec<LiveEntry>, pub removed: Vec<u32>, pub counts: ReconcileCounts }
pub fn reconcile(gen: &Generation, root_abs: &Path, scope: &Scope, cfg: &FilterConfig, threads: usize) -> Result<ReconcileDiff>;
pub const RACY_MARGIN_NS: i64 = 1_000_000_000;
```
Walk the filesystem from the scope root (`enrolled_root/scope.root_rel()`, i.e. the explicit `PATH` directory; for a single-file scope the file is classified directly by `live_single_file` with only basename/depth-0 rules) with the **query's** `FilterConfig` (metadata only; parallel), producing live entries sorted by rel_path (`Vec<LiveEntry>` + dir list for `--dir`). Ancestors above the scope root are never walked or classified, so a `PATH` inside a hidden/ignored/default-skip directory is reconciled exactly as a direct scan would search it. Merge-join `against `FilesTable` docs:
- *unchanged*: same rel_path, `size` equal, `mtime_ns` equal, and `mtime_ns + RACY_MARGIN_NS < meta.built_at_unix_ns` (files modified within 1 s of the build are "racy" → treated as changed, git-style).
- *changed*: present both, size or mtime differ, or racy.
- *added*: live only. *removed*: index only.

**Auto (`indexed+scan`) execution order:** (1) reconcile; (2) verify index candidates **excluding** docs in `changed ∪ removed`; (3) live-scan `added ∪ changed` (parallel, same code as scan) — these are stat'ed/read again at scan time, so TOCTOU behaves like plain scan; (4) emit summary with `reconcile` counts. Results: index-verified first, then live results; both streaming. Nothing is ever reported twice.

**Name index queries** (`--file`/`--dir`, any literal/regex/case mode): iterate `FilesTable` docs (files) or dirs within scope range; `--ext` filter for files; match against basename bytes: literal CS (`memmem`), literal CI (Unicode lowercase of lossy name vs lowercase needle), regex (`RegexMatcher`). Auto mode: reconcile; drop index hits that are removed/changed (for `--dir`: removed dirs), and test added/changed entries live. Strict indexed: snapshot. Regex on names is supported in indexed and auto modes (regex on basename only).

### 6.4 Strict-indexed policy compatibility

Query config must be a **subset** of the index policy's allowed file set, else strict snapshot could miss allowed files → exit 2 with the specific flag. Rules (query vs `meta.policy`): `hidden` (query true, index false → error); `follow_links` (true/false → error); `no_ignore` (true/false → error); `include_sensitive` (true/false → error); `max_file_size` (query 0 and index ≠ 0 → error; query > index > 0 → error). Query stricter than policy is fine (candidates are re-filtered by `PathFilter`). `--ext` always fine. Error template: `error: index for /root was built without hidden files; use --mode auto (reconciles live) or run 'seek index rebuild /root --hidden'`.

### 6.5 Freshness reporting

- `scan` / `indexed+scan` ⇒ `Live` (no snapshot segment; JSON `"freshness":"live"`).
- `indexed` ⇒ `Snapshot(Some { generation, built_at_unix_ms, age })` ⇒ text summary appends ` | snapshot: generation 7, age 42s`; JSON adds `"snapshot"` + root `generation`.
- Multi-root strict `indexed` with roots on **different** generations ⇒ `Snapshot(None)`: JSON `freshness` is still `"snapshot"` but `snapshot` is `null`, the text summary omits the ` | snapshot: …` segment, and per-root `generation`/`generation_age_ms` remain in `roots[]`. Roots sharing one generation report that generation's record (the first root's built_at/age).
- `daemon` object in summary: from `daemon::snapshot(paths)` (reads `daemon/state.json`, checks pid liveness via `kill(pid, 0)`; fresh if `updated_at` < 15 s old) → `DaemonFreshness`. Never blocks on IPC during search.

---

## 7. Fuzzy search & global/multi-workspace semantics

**Fuzzy** (`search/fuzzy.rs`, nucleo-matcher 0.3.1):
- `FuzzyQuery::new(needle)`: `Pattern::new(needle, CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy)` (whitespace splits atoms; no `^ $ ' !` syntax). Built once; per-thread `Matcher::new(Config::DEFAULT)` (≈135 KB heap each; use `rayon` `map_init` or a small pool of matchers).
- Candidate haystacks by target: `FuzzyPath` → `"{rel}"`; `FuzzyFile` → basename of file docs; `FuzzyDir` → basenames of dirs (and files for `FuzzyPath` only). In global mode: `"{root_prefix}/{rel}"`. Non-UTF-8 names are matched as lossy strings (documented).
- Sources: valid generation → path table; `--mode scan` → filesystem walk collecting paths only; `--mode auto` uses the path table without reconcile (fuzzy is heuristic, no false-negative requirement). **Rule:** any use of the path table is reported as strategy `indexed` + `freshness: snapshot` (with the snapshot summary segment); `scan` is reported only when no table was used. `--mode indexed` requires a valid index (else exit 2).
- Scoring: `pattern.score(Utf32Str::new(haystack, &mut buf), &mut matcher) -> Option<u32>` in parallel (`None` dropped); sort by `(score desc, path len asc, path bytes asc)`; take `limit` (default 100, `--limit 0` unlimited). Only for the final top-N compute `pattern.indices(...)` → sorted deduped char indices → `positions` (Unicode-scalar indices into the raw display path; in JSON they are remapped into the emitted escaped `path` by `escape_display_remap_positions`). `ranges` not used for fuzzy.
- `--file`/`--dir` filters (`--ext` for `FuzzyFile`/`FuzzyPath` on files) apply before scoring; scope applies.

**Global / multi-workspace** (`--global`):
- Roots = all registry entries, disjoint by construction (nested enrollments refused). Display path = `{root_prefix}/{rel}`; `root` = enrolled abs path; `root_id` always set.
- Strategy: per-root `auto`/`indexed` as in §2.7. `scan` mode: walk all roots in parallel (one `WalkParallel` per root, bounded by `threads`).
- A root whose directory is missing during scan → warning `root '/x' is missing on disk (skipped)`, continue; if a root's index is valid but files are gone, strict `indexed` returns only verified hits.
- `--dir`, `--file`, `--fuzzy`, `--ext`, `--limit`, `--context`, `--json` all work; `--global` conflicts with positional PATH (exit 2, also enforced by clap).
- Non-global with several PATHs: each becomes a root with its own display prefix; dedupe identical canonical paths.

---

## 8. Watcher & daemon

**Role:** the daemon is an **index-maintenance process only** — it watches enrolled roots, applies debounced incremental updates and publishes generations; it does **not** execute queries. CLI/TUI always run `Engine` locally against the published generation. Rationale: one result-semantics implementation, tiny IPC surface, a dead daemon degrades freshness but never breaks search; freshness is visible through generation and flush times.

**Lifecycle** (`daemon/lifecycle.rs`):
- `start`: `AppPaths::ensure_layout`; acquire the exclusive `daemon/daemon.start.lock` (polled up to 15 s; timeout → `error: timed out waiting for another 'seek daemon start' to finish`, exit 2) and hold it across the entire sequence so concurrent starts cannot both decide "not running" and unlink each other's socket. Then: if `daemon.lock` not obtainable (`try_lock` WouldBlock) → read pid, print `daemon already running (pid N)`, exit 0. Otherwise remove stale `seek.sock`/`daemon.pid`/`daemon/state.json` left by a dead process; spawn `current_exe() daemon run` with `stdin=null`, `stdout/stderr = daemon.log` (truncate), `process_group(0)` (unix), env inherited (so `SEEK_DATA_DIR` propagates); poll `ping` every 25 ms up to 5 s; on success print pid (from pid file) and socket path; on failure print `daemon.log` tail and exit 2.
- `run` (foreground/hidden): acquire `daemon.lock` exclusively (else exit 2 `another daemon is already running`); write `daemon.pid` (`"{pid}\n"`); on unix bind `daemon/seek.sock` (if exists: try connect → success means running → exit; else unlink), chmod 0600; write initial `state.json`. Threads: *control* (main; accept loop), *watcher-io* (owns notify watcher, forwards to channel), *indexer* (owns `HashMap<RootId, RootState>`, debouncer, publishes, heartbeats). Shutdown (IPC `shutdown`, idle timeout, or `SIGTERM` default-kill leaving stale files that `start` cleans): stop watcher, join indexer after pending flush, remove socket/pid/state files, exit 0.
- `status`: via IPC `status` (connect timeout 500 ms); not running → text/exit 1. `stop`: IPC `shutdown`, wait up to 10 s on pid liveness (`kill(pid,0)`), escalate to SIGTERM, print result.
- Stale socket/pid: any failed `connect` (ENOENT/ECONNREFUSED) or `daemon.lock` being free marks the old state stale; `start`/`run` clean it.
- Idle shutdown: default `IDLE_TIMEOUT = 1800 s` (override `SEEK_DAEMON_IDLE_SECS`, `0` = never): exit when no watch events, no IPC requests, no pending changes, and no root building for that period. Timer resets on any activity. Idle shutdown releases the in-memory index (daemon RSS ≈ `4 B × posting pairs + ~60 B × distinct trigrams`, e.g. 150–300 MB for a 500 MB corpus).

**Indexer state machine (per root):** `Watching { generation, pending } | Building | Error { message, retry_at } | Missing`. Startup: reload registry; for each root: `open_current`; missing/corrupt/incompatible → full build; valid → load in-memory state from `files.bin` + `trigrams.bin` (decode postings into `HashMap<u32, Vec<u32>>`, doc ids = table ids; next new doc id = `doc_count + k`), run full reconcile diff; apply as one batch; if `changed + added + removed > FULL_REBUILD_THRESHOLD` (`max(2000, doc_count / 4)`) → full rebuild instead; publish if dirty. If that startup publish cannot take the root lock (`IndexBusy`), the root keeps `dirty` and a `publish_retry_at` deadline and transitions to `Watching` (not stuck in `Building`) so the timer tick retries the publish; non-busy publish errors move it to `Error`. Then `watcher::start(root)` → `Watching`.

**Incremental update strategy — decision: in-memory state + full generation rewrite per flush.**
- Batch apply: coalesce raw changes into a `HashMap<PathBuf(rel), ChangeKind>` with `ChangeKind ∈ {Upsert, Remove, RescanDir(rel), RescanRoot}`; `RescanDir`/`RescanRoot` dominate `Upsert` under the same prefix. Apply: `Remove` → drop docs under prefix (and dirs); `Upsert` → stat via `PathFilter` (with index policy): missing/excluded/binary/too-large → remove or ignore; else read, extract, replace doc (update metadata, remove old trigrams from lists, add new with the same doc id); new doc → new id at end. `RescanDir` → walk that subtree with the walker, diff against state under prefix. At publish time, sort doc states by rel_path, assign dense ids, remap postings through a `Vec<u32>` id map (sorted/deduped per trigram) and feed `TrigramIndexBuilder` in ascending doc order (required by the delta encoding, §5.3).
- Publish: `RootLock::try_lock`; if the on-disk `current` generation > the daemon's baseline generation (external rebuild happened) → discard memory state and reload/reconcile from disk; else write new generation (same `GenerationWriter` as `indexer::build`) and publish. On any error → `Error { message, retry_at = now + 5 s }`, schedule full rebuild.
- Why not a delta log: readers would have to merge base + tombstones/deltas across files with compaction and crash-recovery rules; the rewrite path reuses the single, already-tested publish/read code and keeps every generation self-consistent. Cost is bounded by debounce and index size (10–50 MB rewrite ≈ tens to a few hundred ms off the query path). Escape hatches: rebuild threshold, `Flush` on demand, idle shutdown.
- Debounce: per root quiet window `400 ms`, max latency `2000 ms` (`watcher/debounce.rs::Debouncer { pending, first_at, last_at }`, driven by `crossbeam_channel::select!` with `recv_timeout(min(next quiet deadline, next max deadline, 500 ms housekeeping tick))`).

**Watcher mapping** (`watcher/mod.rs`, notify 9, `recommended_watcher` = FSEvents on macOS, inotify on Linux, ReadDirectoryChangesW on Windows; one watcher, `watch(root, Recursive)` per root, `update_paths` when the registry changes):
- `EventKind::Access(_)` → ignore. `event.need_rescan()` → `RescanRoot`. For each `event.paths`: strip root; skip if outside; if basename ∈ {`.gitignore`, `.ignore`, `.seekignore`} or path contains `.git/info/exclude` → `RescanRoot`; `Remove(_)` or path no longer exists → `Remove(rel)`; existing dir → `RescanDir(rel)` (root itself → `RescanRoot`); else → `Upsert(rel)`. Watcher errors / `MaxFilesWatch` → root `Error`, stop watching, fall back to reconcile every 60 s.

**IPC protocol** (`daemon/protocol.rs`, NDJSON, unix socket only): one request line then one response line per connection; server read timeout 2 s, max request line 64 KiB (longer → error response + close); connections are accepted and served one at a time by the control loop (slow clients block others until the 2 s read timeout or an acknowledgement timeout, documented in `docs/security.md` §8). Requests:
```json
{"cmd":"ping"}
{"cmd":"status"}
{"cmd":"shutdown"}
{"cmd":"flush","root":null|"<root_id>"}
{"cmd":"reload"}
```
Responses: `{"ok":true,"result":{...}}` or `{"ok":false,"error":{"code":"busy|bad_request|internal","message":"..."}}`. `status.result` (`StatusPayload`, also `daemon status --json`):
```json
{"pid":1234,"version":"0.1.0","started_at_unix_ms":1797777000000,"uptime_ms":240000,"socket":"/Users/x/Library/Application Support/seek/daemon/seek.sock","idle_timeout_secs":1800,
 "roots":[{"root_id":"3f9c2a1b7d4e5f60","path":"/Users/x/Projects/sora","name":"sora","state":"watching","generation":7,"pending":0,"last_event_unix_ms":1797777901000,"last_flush_unix_ms":1797777901500,"last_error":null}],
 "pending_total":0}
```
`flush` waits for the indexer to apply pending changes (synchronously, ack channel) and returns `{root_id, generation, applied, duration_ms}`. `reload` re-reads `roots.json` (CLI sends it best-effort after add/rebuild/remove/clear); daemon also re-reads when `roots.json` mtime changes (checked each 500 ms tick). `state.json` (heartbeat every flush + every 5 s, tmp+rename 0600): `{pid, version, updated_at_unix_ms, roots:[{root_id, path, state, generation, pending, last_flush_unix_ms, last_error}]}`. Transport abstraction: `transport_unix.rs` / `transport_unsupported.rs` (`#[cfg(unix)]`), `DaemonClient::{connect, request}`, `daemon::snapshot(paths) -> Option<DaemonFreshness>`.

**CLI ↔ daemon concurrency:** writer locks serialize `index rebuild`/`index add` vs daemon flushes (timeout 5 s → `IndexBusy` with hint `seek daemon stop`). `index remove`/`clear` send `reload`; a daemon seeing a removed root stops its watcher.

---

## 9. TUI design (`src/tui/`)

**Entry:** `tui::run(paths, initial: SearchOptions) -> Result<i32>`; checks `std::io::IsTerminal` on stdin/stdout and `TERM` not empty/`dumb`. `ratatui::init()` (raw mode, alt screen, panic hook restores terminal) + `TerminalGuard` (Drop → `ratatui::restore()`). On macOS/Linux raw mode maps `Ctrl+C` to a key event; `Ctrl+C` always quits. The runtime calls `App::set_viewport(cols, rows)` at startup (from `terminal.size()`) and on every `Event::Resize`; the app defaults to 120×30 before the first report.

**Layout & rendering:** header input line (query `> query█` or prompt `ext> php,ts█` with the `⏎ apply · Esc cancel` hint when wide enough), both horizontally windowed around the cursor with a leading `…` when the head scrolls out. Body: results list (~45 %) | preview (~55 %), the preview drawn only when the terminal is at least `PREVIEW_MIN_COLS = 80` columns wide and `preview_enabled`; below 80 columns `Tab` does not toggle the pane and sets a transient notice (`preview needs ≥80 cols (widen the terminal)`). When `status` is an error while results are still present, an escaped wrapped error banner (up to 3 lines) is drawn above the body; the status bar keeps the last completed summary's strategy and elapsed. Results rows: 2-column selection marker (`▸ ` when selected, padded with reverse video to the pane width), content rows `{path}:{line}:{col}:{snippet}` with left-elided paths (`…/tail`, `…basename`) and a two-line fallback (path+suffix line, indented snippet windowed around the match) when a row does not fit on one line; matched text bold+underline (+red when colored), fuzzy matches bold+underline (+yellow when colored), dir rows end with `/`. Status bar priority order: `{N results[, limit reached]} | [N warnings (F2)] | [error: …] | [!include-sensitive] | [notice] | {strategy | [searching…] | ready} | [elapsed] | target | [in: <dir> (Ctrl+B back)] | [ctx/limit/threads/max-size] | flags | F1 help`. On narrow widths `fit_status` middle-ellipsizes the flags list first, then drops low-priority parts in a fixed order, then tail-ellipsizes what remains. `ext=` is omitted from flags for `Target::DirName`. Colors are controlled by `ui::Theme` (`Theme::from_env()` is presence-based on `NO_COLOR`); with `NO_COLOR` set no fg/bg colors are emitted, only bold/reverse/underline attributes and the `▸` marker. F1 = help overlay, F2 = warnings overlay: centered bordered popups (max 84×28, `Clear` behind) with a position/key footer and scrollable content (`OVERLAY_PAGE_ENTRIES = 5`).

**State (`app.rs`, pure):**
```rust
pub struct App { pub input: InputState /* text, cursor, prompt: Option<PromptKind>, prompt_text, prompt_cursor */, pub results: Vec<ResultRow>, pub selected: usize, pub scroll: usize,
  pub preview: PreviewState /* Empty|Loading{path}|File{path,lines,highlight_line,ranges,truncated}|Dir{path,entries}|Binary{path,size}|Error(String) */, pub preview_enabled: bool,
  pub filters: FilterState /* target, regex, ignore_case, ext: Vec<String>, hidden, no_ignore, follow, global */, pub scope: ScopeState /* local_paths, history: Vec<Vec<PathBuf>> */,
  pub status: StatusState /* Idle|Searching|Done(RunSummary)|Error(String) */, pub seq: u64, pub show_help: bool, pub base: SearchOptions,
  pub clock_ms: u64, pub query_due_ms: Option<u64>, pub preview_due_ms: Option<u64>, pub preview_seq: u64, pub preview_accepting: bool,
  pub warnings: Vec<String>, pub viewport_rows: usize, pub last_summary: Option<RunSummary>, pub show_warnings: bool, pub warnings_scroll: usize,
  pub help_scroll: usize, pub notice: Option<String>, pub viewport_width: u16, pub viewport_height: u16 }
pub enum AppEvent { Key(KeyEvent), Paste(String), Resize, Tick, SearchUpdate(Update), Preview(PreviewState) }
pub enum Update { Batch { seq: u64, events: Vec<SearchEvent> }, Done { seq: u64, summary: RunSummary }, Failed { seq: u64, message: String } }
pub enum Command { StartSearch { seq: u64, opts: SearchOptions }, CancelSearch, LoadPreview { seq: u64, path: PathBuf, line: Option<u64>, ranges: Vec<(u32,u32)> }, OpenEditor { abs: PathBuf, line: Option<u64>, col: Option<u64> }, SuspendForEditor, ResetSearch, Quit }
impl App { pub fn new(base: SearchOptions) -> Self; pub fn update(&mut self, ev: AppEvent) -> Vec<Command>; pub fn set_viewport(&mut self, width: u16, height: u16); pub fn preview_visible(&self) -> bool; }   // no terminal, no threads
```
Constants: `TUI_RESULT_CAP = 5000`, `QUERY_DEBOUNCE_MS = 120`, `PREVIEW_DEBOUNCE_MS = 80`, `TICK_MS = 30`, `PAGE_ROWS = 15`, `MAX_WARNINGS = 20`, `OVERLAY_PAGE_ENTRIES = 5`, `DEFAULT_VIEWPORT_WIDTH = 120`, `DEFAULT_VIEWPORT_HEIGHT = 30`, `PREVIEW_MIN_COLS = 80`.

**Keybindings:**

| Key | Action |
|---|---|
| printable chars / Backspace / Delete / Left / Right / Home / End | edit query (→ debounced `StartSearch` after 120 ms); clearing the query clears results |
| Paste (`AppEvent::Paste`) | insert into the query/prompt: `\n`/`\r` become a single space, other control chars dropped; ignored while an overlay is open |
| Esc | close an open overlay; else cancel prompt; else clear query if non-empty |
| ↑ / Ctrl+P, ↓ / Ctrl+N | move selection (→ debounced preview load 80 ms) |
| PgUp / Ctrl+U, PgDn / Ctrl+D | move 15 rows |
| Enter | ext prompt: apply comma/whitespace-separated ext list (leading `.` stripped, lowercased, deduped; empty clears); content/file/fuzzy-file row: `OpenEditor{abs, line, col}`; dir row: push current scope to `scope.history`, set local scope to that dir, leave global mode and re-search |
| Tab | toggle preview; below 80 columns does not toggle and sets `notice = "preview needs ≥80 cols (widen the terminal)"` (cleared by the next key) |
| Ctrl+F | cycle target: Content → FileName → DirName → FuzzyPath → Content (turning regex off when fuzzy is selected); cycling into fuzzy uses `FUZZY_DEFAULT_LIMIT = 100` when `base.limit == 0`, an explicit `--limit` is kept and capped at 5000 |
| Ctrl+R | toggle regex (switches FuzzyPath → Content first) |
| Ctrl+T | toggle ignore-case |
| Ctrl+G | toggle global scope (all enrolled roots; local scope restored on off) |
| Ctrl+B | leave global mode and pop `scope.history`, or restore the CLI base scope (`base.paths`, default `.`) when history is empty; other filters untouched; no search if nothing changed |
| Ctrl+E | ext prompt (`ext> php,ts`), Enter applies / empty clears; Esc cancels |
| Ctrl+K | toggle hidden |
| Ctrl+O | refresh (re-run search; also picks up new index generations) |
| Ctrl+W | reset all filters and scope to the initial ones (query kept; `ResetSearch` + re-search) |
| F1 | toggle help overlay (resets `help_scroll` to 0 when opening) |
| F2 | toggle warnings overlay (resets `warnings_scroll` to 0 when opening) |
| Ctrl+C | quit (cancels search, restores terminal) |

Overlay key handling — help overlay: `↑`/`↓` scroll 1 entry, `PgUp`/`PgDn` scroll 5 (`OVERLAY_PAGE_ENTRIES`), `Esc` and `F1` close, `Ctrl+C` quits; every other key (including `F2` and paste) is swallowed. Warnings overlay: `↑`/`↓` scroll 1 warning, `PgUp`/`PgDn` scroll 5, `Esc` and `F2` close, `F1` opens help on top, `Ctrl+C` quits; every other key (including paste) is swallowed. `Ctrl+C` and `F1` are handled before overlay-specific branches, so `Ctrl+C` always quits and `F1` always toggles help.

**Search worker (`worker.rs`):** one long-lived thread + `crossbeam_channel` (`command_tx`, `update_tx`); each `StartSearch` bumps `seq`, sets the previous `Arc<AtomicBool>` cancel flag (checked by the sink → `ControlFlow::Break`), and runs `Engine::search` with a channel sink that pushes `Update::Batch` every 250 events or 50 ms (whichever first), then `Done`. UI drops updates whose `seq != self.seq`. TUI result cap: `TUI_RESULT_CAP = 5000` rows (`opts.limit` set to min(limit, cap); when `base.limit == 0`, `opts.limit` is `FUZZY_DEFAULT_LIMIT` for fuzzy targets and `TUI_RESULT_CAP` otherwise; TUI always uses `SearchMode::Auto`, `threads = effective_threads()`). Preview worker: separate thread; `LoadPreview` carries `seq` from `App::preview_seq` (incremented on every schedule, reset of the preview state) and `App::update` ignores any `Preview` result whose `seq` does not match the current `preview_seq` (or when previews are not accepting), so a stale/out-of-order preview load can never overwrite a newer selection; reads ≤ `PREVIEW_MAX_BYTES = 262_144`, ≤ 10 000 lines, renders via `format_context_line` with tabs expanded to 4 spaces, binary → `Binary{size}`, dir → up to 200 names sorted. The preview pane title left-elides the path keeping the basename and `(N lines[, truncated])` / `(N entries[, truncated])` suffix; the highlighted line is windowed around its match ranges with `…`; preview events are ignored while `preview_visible()` is false. Editor round-trip: `TerminalGuard::restore()` before launch; `TerminalGuard::reactivate()` re-enters raw mode/alternate screen/bracketed paste marking the guard active first and calling `restore()` on any partial failure; if reactivation fails the TUI reports `failed to restore terminal` and quits instead of drawing into a non-raw terminal.

**Editor (`editor.rs`):** `pub fn editor_command(path: &Path, line: Option<u64>, col: Option<u64>) -> (String, Vec<String>)`: program = first whitespace token of `$VISUAL` else `$EDITOR` (extra tokens kept as leading args), resolution by program basename: `vim|vi|nvim` → `+{line} {file}`; `nano|micro` → `+{line} {file}`; `emacs` → `+{line}:{col} {file}`; `hx|helix` → `{file}:{line}:{col}`; `code|cursor|codium` → `--goto {file}:{line}:{col}`; `subl|zed|zeditor` → `{file}:{line}:{col}`; anything else → `{file}`. No env → platform opener: macOS `open -t {file}`, Linux `xdg-open {file}`, Windows `cmd /C start "" {file}`. Flow: `SuspendForEditor` → `ratatui::restore()` → `Command::new(prog).args(args).status()` (inherit stdio) → `ratatui::init()` → full redraw, preview reload.

**Safety & testability:** all file text and names go through `output::escape_display` before becoming `Span`s; ratatui never receives raw control bytes. `ui::render(frame: &mut Frame, app: &App)` delegates to the width-aware, theme-aware `ui::render_themed(frame, app, &Theme)` (`Theme::from_env()` in production, explicit `Theme::colored()`/`Theme::plain()` in tests); both are pure. Tests use `Terminal::new(TestBackend::new(100, 30))` + `terminal.draw(|f| ui::render_themed(f, &app, &theme))` and assert on `buffer` contents (helper `buffer_text`), and drive `App::update` with synthetic `AppEvent::Key`s asserting `Command`s.

---

## 10. Security & privacy (`policy/`, `output/`, `config.rs`)

- **Sensitive directories** (case-sensitive basename match; excluded even with `--hidden`/`--no-ignore`; re-enabled only by `--include-sensitive`): `.ssh .gnupg .aws .azure .kube .docker .password-store .1password .secrets .pki .terraform.d Keychains`.
- **Sensitive files** (basename rules): `.env`, `.env.*` **except** suffixes `.example .sample .template .dist .defaults`; `*.pem *.key *.p12 *.pfx *.jks *.keystore *.kdbx *.ppk`; `id_rsa* id_dsa* id_ecdsa* id_ed25519*` except `*.pub`; `.netrc _netrc .npmrc .pypirc .htpasswd .pgpass .my.cnf .git-credentials .bash_history .zsh_history .python_history .history`; `credentials credentials.json credentials.yml credentials.yaml secrets.yml secrets.yaml secrets.json service-account.json`.
- **Default-skip directories** (VCS/build/deps; disabled by `--no-ignore`): `.git .hg .svn .idea .vscode node_modules bower_components vendor target dist build out .next .nuxt .svelte-kit .output .cache .parcel-cache .turbo .gradle .venv venv __pycache__ .tox .mypy_cache .pytest_cache .ruff_cache .terraform Pods DerivedData .dart_tool coverage .nyc_output obj _build deps elm-stuff .elixir_ls`.
- `--include-sensitive` prints `seek: warning: --include-sensitive: searching files normally excluded (.env*, *.pem, *.key, id_rsa*, .ssh/, …); results may contain secrets` to stderr once. `index add`/`index rebuild` print the same warning once to stderr when `--include-sensitive` is given.
- **Symlinks:** never followed by default; symlink entries are skipped in scans and not indexed. `--follow` opts in (ignore crate loop detection; documented that it can leave the root). Roots are canonicalized; index rel paths validated (no `..`, not absolute) on load; file opens use `root.join(rel)`.
- **Escaping** (`escape_display(bytes, expand_tabs: Option<usize>)`): decode UTF-8 lossily; `\t` → kept (CLI) or spaces (TUI); every `char::is_control()` (C0, DEL, C1) → `\xNN` (≤ U+007F) or `\u{NNNN}`; bidi/zero-width spoofing chars `U+202A..=U+202E`, `U+2066..=U+2069`, `U+200E`, `U+200F` → `\u{NNNN}`; invalid bytes → `U+FFFD`. Applied to paths, snippets, context lines, warnings, and all JSON string fields (so JSON printed to a terminal is also inert). JSON output never contains ANSI.
- **Permissions:** data dir 0700, all files 0600 (including `daemon/daemon.start.lock`), socket 0600 inside 0700 dir, dirs created with `DirBuilderExt::mode(0o700)`. Registry/data never world-readable. Document in README and `docs/security.md` that the index contains paths/metadata and trigram postings from indexed files (and search results may contain secrets).
- **Offline:** no HTTP client, no telemetry, no network listeners; IPC is a unix-domain socket only. Windows: daemon disabled.
- **Destructive ops:** `index remove` / `index clear` need `--yes` or TTY confirmation; non-TTY w/o `--yes` → exit 2. `index rebuild`/`add` never prompt. Index scope = only explicitly enrolled dirs; auto mode never creates an index implicitly.
- Safe Rust only; no `unsafe` expected (`libc` calls are safe wrappers; document any `unsafe` in one place with `// SAFETY:`).

---

## 11. Dependencies (`Cargo.toml`)

```toml
[package] name = "seek"; version = "0.1.0"; edition = "2024"; rust-version = "1.91"; license = "MIT OR Apache-2.0"; default-run = "seek"
[profile.release] lto = "thin"; codegen-units = 1

[dependencies]
clap = { version = "4.6", features = ["derive", "wrap_help"] }
ignore = "0.4.35"                      # needs >=0.4.35 for build_matchers()/IncrementalIgnore
memchr = "2.8"
regex = "1.13"
regex-syntax = "0.8"                   # HIR transform for non-empty regex language (search/regex.rs)
rayon = "1.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
notify = "9.0"                         # default features: macos_fsevent. Do NOT enable macos_kqueue
nucleo-matcher = "0.3.1"
ratatui = "0.30"                       # default features: crossterm 0.29 backend; use ratatui::crossterm re-export (no direct crossterm dep)
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["fmt", "env-filter"] }   # daemon log only
thiserror = "2.0"
blake3 = "1.8"                         # RootId derivation
dirs = "7.0"
crossbeam-channel = "0.5"              # select! in watcher/debounce, TUI worker, daemon

[target.'cfg(unix)'.dependencies]
libc = "0.2"                           # kill(pid, SIGTERM/0), geteuid

[dev-dependencies]
tempfile = "3"; assert_cmd = "2"; predicates = "3"; criterion = { version = "0.8", features = ["html_reports"] }

[[bench]] name = "trigram"; harness = false     # + literal, verify, fuzzy
```
Explicitly **not** used: `anyhow` (thiserror everywhere), `sha2`, `memmap2` (pread is sufficient; revisit after profiling), `walkdir`, `bstr`, `owo-colors`/`anstyle` (≈40 lines of SGR helpers in `output/style.rs`), `tantivy`, `tree-sitter`. Risks: `ratatui 0.30` is newly modularized — pin the minor; `nucleo-matcher::Matcher` costs ~135 KB per instance and must be reused per thread; `ignore 0.4.35` `IncrementalIgnore` is new — pin `>=0.4.35, <0.5`; `Cargo.lock` committed.

---

## 12. Implementation sequencing (5 work packages)

Rules for all packages: edit only owned files (if a cross-file change is unavoidable, keep it minimal and list it in the handoff); run with an isolated `CARGO_TARGET_DIR=target/<wp>` to avoid cargo lock contention between parallel agents; run `cargo fmt` before finishing; verification for each WP = `cargo build --all-targets`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` (all with the isolated target dir). WP1 creates all module files (stubs for WP2–WP4 so the tree always compiles) and the final `cli.rs` contract.

**WP1 — Foundation, CLI, direct scan (no dependencies).**
Owns: `Cargo.toml`, `.gitignore`, `src/main.rs`, `lib.rs`, `cli.rs`, `config.rs`, `error.rs`, `policy.rs`, `scanner.rs`, `output.rs`, `search/mod.rs`, `search/literal.rs`, `search/regex.rs`, `tests/common/mod.rs`, `tests/cli_search.rs`, `tests/ignore_policy.rs`, `tests/sensitive.rs`, `tests/edge_cases.rs`.
Delivers: complete `Cli`/`SearchArgs`/`IndexAction`/`DaemonAction` per §2; `SearchOptions::from_cli`; scan execution for Content/FileName/DirName (literal + regex), threads, limit, context, JSON, color, stats, exit codes; `Writer`; `policy` lists + `PathFilter`; stubs: `search/trigram.rs`, `search/fuzzy.rs` (types only), `storage/*`, `indexer/*`, `watcher/*`, `daemon/*` (`run_command` → "not implemented" exit 2; `snapshot()` → None), `tui/*` (`run` → error).
Verification: all WP1 tests green; `seek "needle" .`, `seek --json`, `seek --file`, `seek --dir`, `--context`, `--limit`, exit codes.

**WP2 — Storage, indexer, trigram, indexed/auto search, fuzzy, global, index commands.** Depends on WP1 (may edit `search/mod.rs`, `lib.rs`, `policy.rs` minimally).
Owns: `src/storage/*`, `src/indexer/*`, `src/search/trigram.rs`, `src/search/fuzzy.rs`, `tests/cli_index.rs`, `tests/trigram_properties.rs`, `tests/index_differential.rs`, `tests/storage_recovery.rs`, `tests/fuzzy_global.rs`, `benches/{common/mod.rs,trigram.rs,verify.rs,fuzzy.rs,literal.rs}`.
Contracts consumed: WP1 §3. Contracts produced for WP3/WP4: `storage::{registry, generation, files, trigrams, lock}` and `indexer::{build_index, reconcile, IndexPolicy, IndexBuildOptions}` exactly as in §5–§6.
Delivers: binary formats, publish/GC/locking, `index add|list|status|rebuild|remove|clear`, planner + all `--mode` semantics, reconcile + freshness + summary segment, fuzzy targets, `--global`, trigram benches.
Verification: all tests; manual: `seek index add .`, edit file, `seek q --mode indexed` vs `--mode auto` vs `--mode scan`, corrupt a byte → fallback.

**WP3 — Watcher, daemon, IPC (parallel with WP4).** Depends on WP2.
Owns: `src/watcher/*`, `src/daemon/*`, `tests/watcher_daemon.rs` (`#![cfg(unix)]`). Does not edit `search/mod.rs` (hook `daemon::snapshot` is already called there).
Delivers: §8 in full; `daemon start|status|stop|run`; debounce; incremental apply + publish; state.json; reload; idle shutdown; flush; unix-only.
Verification: daemon tests (start/stop, perms, incremental latency ≤ debounce+flush, stale socket, malformed IPC, idle shutdown with `SEEK_DAEMON_IDLE_SECS=1`); `cargo test` stability (daemon tests use `SEEK_DATA_DIR` tempdirs and unique temp roots only).

**WP4 — TUI (parallel with WP3).** Depends on WP2 (fuzzy, `Engine::collect`).
Owns: `src/tui/*`, `tests/tui_state.rs`.
Delivers: §9; `tui::run`; keybindings; preview; editor; TestBackend tests; TerminalGuard.
Verification: `tui_state.rs` (keys → commands; render snapshots; escaping; editor table); manual smoke script in README (`seek --interactive`, type, Tab, Enter in `$EDITOR=vim`, Ctrl+C leaves terminal sane).

**WP5 — Hardening, benchmarks, docs, CI.** Depends on WP1–WP4.
Owns: `benches/*` (final), `examples/gen_corpus.rs`, `scripts/bench.sh`, `docs/*`, `README.md`, `CHANGELOG.md`, `LICENSE`, `.github/workflows/ci.yml`, plus small perf/memory fixes anywhere (flagged in commit messages).
Delivers: `docs/cli.md` (verbatim §2), `docs/index-format.md` (verbatim §5–§6 byte layouts), `docs/architecture.md` (this document), `docs/security.md`, `docs/benchmarks.md` with measured numbers on a generated corpus + rg/fd comparison, CI (macos-latest, ubuntu-latest, windows-latest: fmt, clippy `-D warnings`, `cargo test`, `cargo build --release`; bench smoke `cargo bench -- --test`), acceptance-criteria checklist from the spec, Linux/Windows compile validation.

Dependency graph: `WP1 → WP2 → {WP3 ∥ WP4} → WP5`. WP3/WP4 in separate worktrees/branches, merged after each passes.

---

## 13. Testing & benchmark plan

### 13.1 Unit / integration matrix (`tests/`, `cargo test`)

| Area | Cases |
|---|---|
| Literal/regex matching | single/multi matches per line, overlapping (`aa` in `aaaa` → 2), CRLF, no trailing newline, final line, empty lines, anchors `^$`, alternation, zero-length regex discarded, `--ignore-case` ASCII (é not folded), regex + `-i`, invalid regex → exit 2, query with `\n` → exit 2, empty query → exit 2, long line window/`…`/col correctness, invalid UTF-8 line → U+FFFD, non-UTF-8 filename (unix) |
| Ignore rules | nested `.gitignore`, negation, `.ignore` beats `.gitignore`, `.seekignore` highest, `.git/info/exclude`, `--no-ignore` disables all + default dirs, hidden default, `--hidden` includes dotfiles, `.git` skipped even with `--hidden`, `require_git(false)` (gitignore outside git repo) |
| Sensitive | `.env` skipped, `.env.example`/`.env.dist` included, `id_rsa` skipped, `id_rsa.pub` included, `*.pem`/`*.key` skipped, `.ssh/` pruned with and without `--hidden`, `--no-ignore` still excludes sensitive, `--include-sensitive` includes `.env` + warning text |
| Files | binary (NUL) skipped, NUL after 8192 bytes searched, huge file skipped by `--max-file-size` (and `0` = unlimited), unreadable file (skip when euid==0) → warning + stats + exit code from other files, symlink skipped by default, `--follow` follows (unix), FIFO ignored, missing path exit 2, file-as-PATH, empty dir → exit 1, `--ext php,ts` case-insens + leading dot, `--ext` + `--dir` conflict |
| CLI/output | help snapshot, conflicts (clap) exit 2, `index` escaped via `--`, JSON schema per record type, no ANSI in JSON, `--color always` contains ESC only when allowed, `--no-color`, `NO_COLOR`, summary format incl. singular/plural and snapshot segment, `--context` groups and `--` separators, `--stats` block, NL in snippet escaped, exit codes 0/1/2, EPIPE (`| head -1`) clean exit |
| Trigram unit | `extract_trigrams` (sorted, unique, len<3 → none, newline trigrams skipped), varint round-trip (0, 127, 128, u32::MAX), posting merge intersection, `posting_range` bounds, index builder with 0 docs |
| Trigram properties | seeded random corpus (small alphabet + newlines, 50–300 docs) × 300 random needles (len 3–8): `Candidates::Docs` ⊇ brute-force matching docs; indexed+verify result set == scan result set (path,line,col); no-match needle → `Empty` or zero verified; needle containing newline never reaches index path |
| Index correctness | build → verify `files.bin`/`trigrams.bin` via both readers; doc ordering; scope bisect; `index add` duplicate error; nested/containing/inside refusal; `list`/`status` text+json; `remove`/`clear` confirmation (`--yes`, non-TTY refusal); selector by path/id/name; missing root → state `missing` |
| Differential (auto == scan) | random tree ops (create/modify/delete/rename) between index and query; `--mode auto` output set == `--mode scan` output set; `--mode indexed` finds unchanged files, never reports stale matches, may miss new files; strict policy compat errors; index built with `--hidden` queried without `--hidden` never returns hidden files; scope queries (subdir, single file inside root) |
| Reconcile | mtime-only change, size-only change, racy file (mtime ≥ build time) rescanned, added, removed, dir→file, ignored-file changes excluded, counts in summary JSON |
| Storage recovery | schema_version=2 → Incompatible; truncated/flipped `files.bin`, `trigrams.bin`, bad magic, bad `current`, missing gen dir → Corrupt; `auto` falls back to scan with warning, `indexed` exit 2; leftover `*.tmp` cleaned; GC retains current+previous; two concurrent `index rebuild` processes → one publishes at a time, final index valid (lock); rel path `../x` in files.bin → Corrupt |
| Fuzzy | `usrcontrlr` matches `app/Http/Controllers/UserController.php`; exact-basename outranks scattered; `--fuzzy --file`, `--fuzzy --dir`; multi-atom `tctrl usr`; scores sorted, tie-break; positions ASCII; default limit 100; `--fuzzy --regex` conflict |
| Global | two roots: prefixes unique/shortened, JSON root fields, conflicts with PATH, per-root strategies, missing root warning, `--mode indexed --global` requires all valid, fuzzy global haystack |
| Daemon (unix) | start/status/stop/run; second start; stale socket+pid recovery; socket 0600 dir 0700; create/modify/delete → `flush` → generation+1 and content visible in auto/indexed; `.gitignore` edit → full reconcile; rename dir; overflow `need_rescan` → reconcile (unit-test batch application with synthetic `RawChange`s); `reload` after `index add`/`remove`; idle shutdown (`SEEK_DAEMON_IDLE_SECS=1`); malformed/oversized request; unknown cmd; `daemon status --json` schema; daemon + CLI rebuild lock contention → `IndexBusy` |
| TUI (headless) | `App::update` scripted key sequences → commands; debounce timing via injected `Tick`; stale `seq` updates dropped; TestBackend render assertions (query, rows, status bar, preview, help overlay); control chars in content/paths escaped; `editor_command` table incl. fallback; cancel flag stops worker |

Determinism helpers: `tests/common/mod.rs` provides `TempRepo` (creates dirs/files from a spec, canonicalized), `run_seek(data_dir, args) -> Output`, `sorted_lines(stdout)`, `parse_ndjson(stdout)`. Tests set `SEEK_DATA_DIR` to a tempdir; `--threads 1` or sorted comparison for scan order.

### 13.2 Benchmarks (`benches/`, criterion 0.8)

- `literal.rs`: `LiteralMatcher` + CI regex `find` on 1–16 MiB buffers, needle lengths 3/8/32, hit/no-hit; `Throughput::Bytes`.
- `trigram.rs`: build `TrigramIndexBuilder` from synthetic corpus (e.g. 50k docs / 20 MB: `examples/gen_corpus.rs` generator also usable in-memory); query path: trigram extraction + `candidates()` + verify for rare (≈10 docs), medium (≈1k), common (≈20k), and absent trigram; report candidates and verified counts.
- `verify.rs`: `search_content` per-file throughput on 64 KB files (literal 5 bytes; regex `TODO|FIXME`).
- `fuzzy.rs`: 100k synthetic paths, patterns `usrcontrlr`, `tctrl`, `src main rs`.
- `scripts/bench.sh`: builds `--release`, generates corpus, runs `hyperfine --warmup 3` (if installed): `rg -F --color never <term> .` vs `seek <term> --mode scan --no-color .`; `fd <term> .` vs `seek --file <term> --mode scan --no-color .`; `seek <term> --mode indexed --no-color .`; `seek index rebuild .`; cold/warm, time-to-first-result (`| head -1`), record median/p95 + index size + RSS (`/usr/bin/time -l`) into `docs/benchmarks.md`. No speed claims before measurement.

### 13.3 Local verification checklist (per WP and final)

`cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`; `cargo test`; `cargo test --release`; `cargo build --release`; `cargo bench -- --test`; `cargo doc --no-deps`; manual smoke: `--help`, scan/indexed/auto/fuzzy/global/json/context/stats, `index` lifecycle, daemon lifecycle, TUI session, `| head` pipe; Linux/Windows compile (`cargo check --target x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc` where toolchain available; CI on push).

---

## 14. Risks & gotchas

| Risk | Mitigation |
|---|---|
| ignore crate filter ordering: `filter_entry` vs built-in hidden/ignore/max-filesize | Our counters rely only on what `filter_entry` and our own post-open checks see; `max_filesize` is ours, not the builder's. Sensitive/default-dir live in `filter_entry` (never in overrides, whose precedence/whitelist semantics would leak). Tests lock the precedence table (§4) |
| `IncrementalIgnore` is new API (0.4.35); cached ignore files never refresh | Pin version; snapshot-per-query semantics documented; `PathFilter` isolated behind 3 methods so a fallback (`Override` + `Gitignore` chain) doesn't ripple |
| Sensitive list false negatives/positives (`.env.example`, `*.key` named non-key files) | Patterns are explicit and unit-tested; `--include-sensitive` is the documented escape hatch; docs state ignore rules are not a secret scanner |
| Binary detection heuristic (NUL in first 8 KiB) | Documented; files with later NULs are searched and rendered lossily; no crash on invalid UTF-8 |
| Strict `--mode indexed` surprises (stale snapshot) | Clear `snapshot: …` summary segment, `freshness` in JSON, `--mode auto` as default and in docs/examples; compatibility errors explain the fix |
| mtime granularity / metadata-blind edits | nanosecond mtime + size + racy-git window (`RACY_MARGIN_NS` vs `built_at_unix_ns`); auto mode rescans racy files; documented limitation of indexed snapshot |
| Index size blow-up (trigrams ≈ 30–60 % of text) on minified/generated files | `--max-file-size` cap, default-skip dirs, `.seekignore` guidance, `index status` shows sizes, `index remove/clear` |
| Daemon memory (in-memory postings) | Idle shutdown (30 min), rebuild threshold, lazy start (never auto-started by search), RSS documented |
| Watch backend differences (FSEvents dir-level events & latency, inotify limits, Windows rename quirks, no cursors across restarts) | Every dir event → `RescanDir`; `need_rescan()` → full reconcile; startup always reconciles; watcher error → periodic reconcile + `Error` state surfaced in `daemon status` |
| Windows: no unix socket (daemon unsupported), `rename` over open `current`, delete of open generations, path separators/case-insensitive FS | Daemon `cfg(unix)` with stub; retry loops for rename/delete; forward-slash display; all path logic via `Path`/bytes helpers; Windows builds validated in CI without daemon |
| TUI terminal corruption on panic/editor | `ratatui::init()` panic hook + `TerminalGuard` Drop; suspend/restore around editor; escaping of all control bytes before rendering |
| EPIPE/streaming buffering with `| head` | Engine stops on sink `Break`; `BrokenPipe` → silent clean exit; TTY vs pipe flush policy |
| Cargo target lock contention between parallel agents | `CARGO_TARGET_DIR=target/<wp>` per package |
| Auto mode cost on huge repos (metadata walk per query) | Documented (reconcile is the price of no false negatives); daemon keeps generation fresh so age is visible; strict `indexed` remains the fast path |
| `seek` binary name collides with util-linux `seek(1)` | Packaging/docs note; rename is a one-line `[[bin]]` change if publishing |
| `nucleo-matcher` per-thread 135 KB + panics > 2^32 codepoints | Reuse matchers per thread; paths are bounded |
| Mismatch between `output::format_snippet` consumers (CLI/TUI/JSON) | Single implementation + shared tests for ranges in escaped coordinates |
| `ignore` hidden filter + `.seekignore` | `.seekignore` is read regardless of `hidden`; it appears in results only with `--hidden` (not sensitive); acceptable and tested |

---

## 15. Documentation deliverables (WP5)

`README.md` (install, quickstart, command overview, modes + freshness table, exit codes, security summary, limits, performance caveat), `docs/cli.md` (this §2 verbatim + `--help` capture), `docs/index-format.md` (§5–§6 byte layouts, varint, publish protocol, policy compatibility), `docs/architecture.md` (this document), `docs/security.md` (§10 lists, permissions, escaping, threat notes), `docs/benchmarks.md` (method, dataset, measured numbers, rg/fd comparisons, index sizes), `CHANGELOG.md`.

All of the above were delivered for 0.1.0, together with `LICENSE`, `LICENSE-MIT` and `LICENSE-APACHE` (dual MIT OR Apache-2.0, matching `Cargo.toml`).

---

## 16. Implementation notes (0.1.0)

The plan above is kept as the engineering record. This section lists the places where the released 0.1.0 code differs from, or adds detail beyond, the plan. Each item was verified against the source (and, where user-facing, by running the built binary) at release time. Where the two disagree, `docs/cli.md`, `docs/security.md` and `docs/index-format.md` follow the code.

1. **Walker git semantics are hybrid, not `require_git(false)` everywhere (§4).** `scanner::in_git_repo(root)` is true when a `.git` entry (directory or file) exists at `root` or any ancestor. `scanner::configure_walk_builder` then sets `parents(true)` + `require_git(true)` inside a repository (ignore rules gated to the repository; the repo-root `.gitignore` applies to subdirectory searches; ancestors above the repo are excluded) and `parents(false)` + `require_git(false)` outside one (ignore files at/under the search root apply; ancestor `.gitignore` files above the root are never loaded). The §4 paragraph has been rewritten accordingly; `tests/ignore_policy.rs` locks all four cases.

2. **Minimum toolchain is Rust 1.91.** `Cargo.toml` declares `rust-version = "1.91"` (edition 2024). The binding constraint is the locked dependency graph: `notify` 9.0.1 and `notify-types` 2.3.1 declare `rustc >= 1.91`, so a 1.89 toolchain fails `cargo check --locked`, while `cargo +1.91 check --locked --target x86_64-unknown-linux-gnu --bin seek` passes. The writer locks' `std::fs::File::try_lock`/`unlock` (stable since Rust 1.89) already required 1.89; the former `#[allow(clippy::incompatible_msrv)]` allows were removed. The header of this document names Rust 1.96.1, the toolchain used to develop and release. The `Dockerfile` builder is `rust:1.91-slim-bookworm` (item 18). `README.md` documents 1.91+ as the requirement.

3. **`index rebuild` replaces the stored policy.** `index_rebuild` builds the `IndexPolicy` from its command-line flags only (`IndexPolicy::from_args`); it does not inherit the policy recorded in `meta.json`. `seek index rebuild <root>` with no policy flags rebuilds with the defaults (`hidden=false no_ignore=false include_sensitive=false follow_links=false max_file_size=4M`). To keep a non-default policy, pass the flags again (e.g. `seek index rebuild <root> --hidden`). Documented in `docs/cli.md` §7.4. The plan's `index rebuild [PATH] [INDEX POLICY OPTIONS]` grammar is unchanged.

4. **`index add` / `index rebuild` print the full 16-hex root id.** The output line is `Indexed /abs/path (id 3f9c2a1b7d4e5f60) — N files, N trigrams, <size>, N.NN s`; the 8-hex shorthand in the §2.6 example is not used. `index list`/`index status` timestamps (`UPDATED`, `built …`) are formatted in UTC (`config::format_unix_ms`).

5. **Exit codes refined for management commands.** `index status` exits 1 when any selected root is not `ok` (0 when all are, 2 on error). `index remove` and `index clear` exit 1 when a confirmation prompt is declined (nothing is removed); `index clear` on an empty registry prints nothing and exits 0. `index add` and `index rebuild` continue with the remaining paths/roots after an error and exit 2 if any failed. `index list` always exits 0 when the registry is readable, even if roots are missing/corrupt/incompatible. `index add` reports a conflicting (equal, nested or containing) root as an error for that path.

6. **`NO_COLOR` is presence-based.** Auto color is disabled whenever `NO_COLOR` is present in the environment, including when set to an empty string (`output.rs` checks `env::var_os("NO_COLOR").is_none()`). This is stricter than the no-color.org convention ("non-empty value"). `--color always` still colors; `--json` never does.

7. **`--limit` is optional and resolved in `SearchOptions::from_cli`.** The CLI field is `Option<usize>`; `None` becomes `100` for fuzzy targets (`FUZZY_DEFAULT_LIMIT`) and `0` (unlimited) for content/file/dir targets. An explicit `--limit 0` is unlimited for every target, including fuzzy. `limit_reached` is true only when a result was actually suppressed by `--limit` (item 17(c)).

8. **Fuzzy auto mode reports a snapshot.** For fuzzy targets `plan_auto_root` sets `reconcile = false`, so no reconcile walk runs; if any queried root used the index path table the summary is `indexed` + `snapshot` (per §7). A mixed run (some roots from the path table, some walked) reports `indexed` with `live` freshness because one root was scan-only, matching the engine's general rule (snapshot only when every root is strict-indexed).

9. **TUI constants and details verified.** `TUI_RESULT_CAP = 5000` (an explicit `--limit` is capped at 5000; when `--limit` is unset/0 the TUI uses `FUZZY_DEFAULT_LIMIT = 100` for fuzzy targets and 5000 otherwise, including when `Ctrl+F` cycles into fuzzy mid-session); query debounce 120 ms; preview debounce 80 ms; `PAGE_ROWS = 15`; `TICK_MS = 30`; `MAX_WARNINGS = 20`; `OVERLAY_PAGE_ENTRIES = 5`; `PREVIEW_MIN_COLS = 80`; `DEFAULT_VIEWPORT_WIDTH = 120`, `DEFAULT_VIEWPORT_HEIGHT = 30`; `App::set_viewport` is called at startup and on resize and gates preview visibility/scheduling. The preview pane is not drawn when the terminal is narrower than 80 columns and `Tab` below 80 columns does not toggle it (it sets the transient notice `preview needs ≥80 cols (widen the terminal)`). Preview reads are capped at 256 KiB and 10,000 lines with directories listed up to 200 names; a binary preview renders `Binary file (<size> bytes) — preview unavailable`; a truncated file marks the preview title with `, truncated` and shows `… (truncated)`; the highlighted preview line is windowed around its match ranges with `…`. `NO_COLOR` is presence-based and disables all TUI colors (`ui::Theme::from_env`), leaving bold/reverse/underline attributes and the `▸` selection marker (`render_themed` is the testable entry point). The help and warnings overlays are centered, cleared popups with a position/key footer and are scrollable (`↑`/`↓` one entry, `PgUp`/`PgDn` five entries); `F1` toggles help, `F2` toggles warnings, `Esc` closes, `Ctrl+C` always quits, other keys (and paste) are swallowed. `Ctrl+F` turns regex off when it cycles into fuzzy; `Ctrl+R` from fuzzy switches to content with regex on and does not toggle it back off. `Ctrl+B` leaves global mode and pops the scope history or restores the CLI base scope. `--mode` and `--json` conflict with `--interactive` at the clap level (`--mode`'s default value does not trigger the conflict).

10. **Daemon user-facing details verified against the implementation.** `daemon status` text is:
    `daemon: running (pid N, uptime 12m 04s)` / `socket: <path>` / `idle timeout: 1800s` / `roots:` followed by lines `  <path> (<root_id>) <state> generation=<N|-> pending=<N> last_flush=<YYYY-MM-DD HH:MM:SS UTC|never>[ error=<message>]`, or `roots: none`. When the daemon is not running, `daemon status` (with or without `--json`) prints `daemon: not running` and exits 1. `daemon start` on a failed start prints the last 10 lines of `daemon.log` and then fails with `error: daemon failed to start` (exit 2). `daemon stop` waits up to 10 s after `shutdown`, then sends `SIGTERM` and waits up to 2 s more; `daemon run` in a second process fails with `error: another daemon is already running`. IPC results: `ping` → `{"pong":true,"pid":N,"version":"0.1.0"}`; `shutdown` → `{"stopping":true,"pid":N}`; `reload` → `{"roots":N}`; `flush` → `{"root_id":…,"generation":…,"applied":N,"duration_ms":N}` (`root_id`/`generation` null for flush-all); `status` → `StatusPayload` (field order as in §8). `daemon::snapshot` returns `Some` only when `state.json` has a live pid and a heartbeat younger than 15 s; otherwise search summaries emit `"daemon":null`. Idle timeout default 1800 s (`SEEK_DAEMON_IDLE_SECS`, `0` = never). Non-Unix builds return `SeekError::DaemonUnsupported` (`error: daemon is not supported on this platform`, exit 2).

11. **Search JSON details.** `query.target` is one of `content`, `file`, `dir`, `fuzzy`, `fuzzy_file`, `fuzzy_dir` (`Target::as_str`). `stats` is present in the summary only with `--stats`, and its fields are emitted in the order listed in `docs/cli.md` §5.4. Record field order is fixed by the structs in `src/output/{json,text,snippet,writer}.rs`; `ranges` are offsets into the escaped, trimmed, windowed `text`.

12. **Index `meta` in `index status --json`.** The JSON object embeds the complete `GenerationMeta` (including `policy`) as `roots[].meta`, and `data_dir`; `index list --json` is a compact `{"roots":[…]}` document with `null` for fields unavailable on non-`ok` roots.

13. **Documentation housekeeping.** `docs/cli.md` is the authoritative CLI reference (it extends §2 with the implemented JSON schemas, daemon IPC result payloads, TUI details and `--help` capture). `docs/index-format.md` is the authoritative byte-level reference and adds the daemon's incremental-update behaviour from §8. The module-level doc comment in `src/lib.rs` still describes the initial WP1 stub layout; it is stale prose only and has no behavioural effect.

14. **`unsafe` is confined to three `libc::kill` wrappers (§10 said "no `unsafe` expected").** `grep -rn unsafe src/` finds three blocks, all in `src/daemon/client.rs`, each with a `// SAFETY:` comment and no pointer or memory access: `pid_alive` (`kill(pid, 0)` existence/permission probe; `EPERM` counts as alive), `terminate_process` (`SIGTERM`, only after `daemon stop`'s 10 s graceful wait) and `kill_process` (`SIGKILL`, used by test guards). `pid` is validated to `1..=i32::MAX` before each call; non-Unix builds compile no-op stubs. `docs/security.md` §10 and the README document this precisely.

15. **Security hardening details verified against the source.** `SEEK_DATA_DIR` must be absolute; a relative value fails with `error: SEEK_DATA_DIR must be an absolute path: '<value>'` (exit 2). Explicit `--threads N` is clamped to `1..=256` (`config::MAX_THREADS`) for searches, `index add`/`index rebuild` and the rayon pool; auto remains `available_parallelism()` clamped to `1..=32`; `--stats` reports `opts.effective_threads()` (the clamped value). `index add` and `index rebuild` print the `--include-sensitive` warning once to stderr before building. Corrupt index data never panics: posting lists are decoded lazily and every doc id is bounds-checked against `files.bin`'s doc count, out-of-range ids are reported as corrupt (`auto` falls back to scan with a warning, strict `--mode indexed` exits 2 with a rebuild hint), and `files.bin` accessors are panic-free for bad ids. Reverse `--follow`: a query without `--follow` against an index built with `--follow` is allowed but rejects candidates reached through symlinked ancestor directories (and symlink final components) so it matches a direct scan. Management command output (`index add/list/status/remove/clear`, `daemon start/status`), daemon log tails and fatal `error:` messages are escaped with `escape_text`/`escape_display`. JSON fuzzy `positions` are remapped into the emitted escaped `path` by `escape_display_remap_positions`. The watcher → indexer channel is bounded (4096 messages; overflow escalates to a root rescan) and the debouncer collapses a pending set of 100,000 distinct paths into `RescanRoot`. Daemon IPC connections remain served serially by the control loop (documented in `docs/security.md` §8).

16. **Module refactor (folder modules + facade re-exports).** The 15 largest modules were split into folder modules; each folder keeps a small `mod.rs` that re-exports the former public paths (e.g. `search::Engine`, `search::SearchOptions`, `scanner::walk_builder`, `output::Writer`, `storage::files::FilesTable`, `indexer::build_index`, `indexer::reconcile`, `daemon::run_command`, `daemon::snapshot`, `cli::SearchArgs`, `policy::IndexPolicy`, `tui::app::{App, AppEvent, Command}`). Function and type names are unchanged. §1 lists the current tree; the largest file is `src/scanner/scan.rs` (581 lines). §12's per-package file lists are the historical engineering record and still name the original single-file modules; the layout in §1 supersedes them. The prose in §2–§10 was re-pointed to the new submodules where it names a file a reader would open.

17. **Review fixes verified against the source (all folded into §2–§9 above).** (a) *Explicit PATH is the filtering root*: reconcile walks from `scope.root_rel()`, `ScopeFilter` roots `PathFilter` at the scope directory (or skips it for a single-file scope, applying depth-0 basename/symlink/ext/size rules only), and `scope_ancestors_are_real_dirs` checks only components below the scope root; `auto`/`indexed` therefore match `scan` for `PATH`s inside hidden/ignored/default-skip directories. (b) *Regex non-empty language*: `RegexMatcher::new` transforms the parsed HIR (`search/regex.rs::non_empty_hir`, via `regex-syntax 0.8`) so zero-length alternatives (`^|TODO`, `x*|word`, `\b|error`) cannot swallow a following match; zero-length matches are still discarded after matching as a backstop. (c) *`limit_reached`*: `scanner::LimitState` sets `reached` only when `try_reserve()` fails (a result is actually suppressed); `Stats::limit_reached` and `RunSummary::limit_reached` mirror it, and fuzzy computes it as `opts.limit > 0 && total_matches > selected`. (d) *Multi-root strict snapshot*: `Freshness::Snapshot(Option<SnapshotInfo>)`; differing per-root generations yield `Snapshot(None)` (JSON `"freshness":"snapshot"`, `"snapshot":null`, no `| snapshot: …` text segment); equal generations share the first root's record. (e) *Corrupt-index recovery*: `generation::next_generation` treats an unparseable/missing `current` as 0 and takes the max over `gen-*` dirs so `index rebuild`/daemon rebuild always publish `max+1`; readers still report `Corrupt`/`Missing`; `files.bin` and `trigrams.bin` headers are parsed with overflow-checked arithmetic and length/bounds validation before allocation. (f) *Daemon startup*: `daemon start` serializes on `daemon/daemon.start.lock` (polled ≤ 15 s) across liveness check, stale cleanup, spawn and readiness; a startup reconcile publish that hits `IndexBusy` transitions `Building → Watching` and retries via `publish_retry_at`. (g) *`index remove`/`clear`*: entries whose root lock or directory removal fails stay enrolled and the registry is persisted for successful removals only (exit 2). (h) *Indexed verification streaming*: `search/indexed/verify.rs` streams events through a bounded channel, checks limit/cancel per match, and drops context once the budget is full (identical results to scan). (i) *TUI*: preview results are `seq`-guarded (`App::preview_seq`) and `TerminalGuard::reactivate` restores on partial failure (the TUI aborts rather than drawing into a non-raw terminal).

18. **Container packaging (GHCR).** `Dockerfile` is a two-stage build: `builder` on `rust:1.91-slim-bookworm` (installs `gcc`/`libc6-dev` for `blake3`'s C/assembly via the `cc` crate; copies `Cargo.toml`, `Cargo.lock`, `README.md`, `src/`, `benches/`, `examples/`; runs `cargo build --release --locked --bin seek` with BuildKit cache mounts) and `runtime` on `debian:bookworm-slim` (`ca-certificates`; non-root user `seek`, uid/gid 10001, `HOME=/home/seek`, workdir `/work`, `ENTRYPOINT ["seek"]`, no `CMD`). The `Package (GHCR)` workflow (`.github/workflows/packages.yml`) builds `linux/amd64` and `linux/arm64` with Buildx/QEMU, tags `<version>`, `<major>.<minor>` and `latest`, pushes to `ghcr.io/xk3rn3lp4n1c/seek`, and runs on `v*` tag pushes or `workflow_dispatch` (`version`, `push_latest`). Index/daemon data lives at `/home/seek/.local/share/seek` (`SEEK_DATA_DIR` overrides); the daemon is a Unix-socket background process, so it needs a long-lived container plus a persisted volume. Details and verification steps: `docs/releasing.md` §6.
