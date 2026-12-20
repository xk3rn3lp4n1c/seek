# Seek CLI reference (0.1.0)

Complete reference for the `seek` command-line interface: syntax, every flag, search modes, output formats (text and NDJSON), exit codes, index and daemon commands, the interactive TUI, and environment variables.

Everything here was verified against the 0.1.0 source and binary. For the design rationale see [architecture.md](architecture.md); for the on-disk index see [index-format.md](index-format.md); for the privacy model see [security.md](security.md).

---

## 1. Synopsis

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
seek daemon run                                 # hidden; foreground internal entry
```

Rules:

- If the first token is `index` or `daemon`, it is parsed as a subcommand. To search for those literal words, escape the query: `seek -- index .` or `seek -- daemon .`.
- `--` ends option parsing; the query may then start with `-` (for example `seek -- -needle .`). A query must not be empty and must not contain a newline (exit 2 otherwise).
- `-h` / `--help` prints help and exits 0; `-V` / `--version` prints `seek 0.1.0` and exits 0. Usage errors reported by the argument parser exit 2.
- With no arguments at all, help is printed.
- Standard output carries results; standard error carries warnings, diagnostics, the stats block, progress and confirmation prompts.

---

## 2. Search options

`[QUERY]` is required unless `--interactive` is given. `[PATH]...` defaults to `.`; paths are canonicalized and duplicates (after canonicalization) are searched once. A `PATH` may be a file or a directory.

| Flag | Short | Value | Default | Notes |
| --- | --- | --- | --- | --- |
| `QUERY` | | positional | — | Required for a search; must be non-empty and contain no `\n`. |
| `PATH...` | | positional | `.` | Conflicts with `--global`. |
| `--regex` | | flag | off | Treat `QUERY` as a regular expression. Conflicts with `--fuzzy`. |
| `--file` | | flag | off | Match file names instead of contents. Conflicts with `--dir`, `--context`. |
| `--dir` | | flag | off | Match directory names instead of contents. Conflicts with `--file`, `--context`, `--ext`. |
| `--fuzzy` | | flag | off | Fuzzy-match paths. Combine with `--file` (basenames) or `--dir` (directory names). Conflicts with `--regex`, `--context`. |
| `--ignore-case` | `-i` | flag | off | Content literal: ASCII-only folding. Names: Unicode lowercase. Fuzzy: always case-insensitive. |
| `--ext <LIST>` | | comma-separated, repeatable | none | e.g. `php,ts` or `--ext php --ext ts`. Leading `.` stripped, lowercased, deduplicated. Files only; names and contents. |
| `--limit <N>` | `-m` | integer | content/file/dir: `0` (unlimited); fuzzy targets: `100` | `--limit 0` is unlimited even for fuzzy targets. |
| `--context <N>` | `-C` | integer | `0` | Lines of context around content matches only. |
| `--hidden` | `-H` | flag | off | Include hidden (dot) files and directories. The sensitive-path denylist still applies. |
| `--no-ignore` | | flag | off | Disable `.gitignore`, `.git/info/exclude`, global gitignore, `.ignore`, `.seekignore` and the default-skip directory list. The sensitive-path denylist still applies. |
| `--include-sensitive` | | flag | off | Disable the sensitive-path denylist. Prints a warning to stderr. |
| `--follow` | | flag | off | Follow symbolic links. |
| `--max-file-size <SIZE>` | | size | `4M` | Skip files larger than `SIZE` (`1024`, `4K`, `4M`, `1G`; binary multiples, case-insensitive suffix; `0` = unlimited). |
| `--threads <N>` | `-j` | integer | `0` = auto | Explicit `N` is clamped to `1..=256`. Auto = `available_parallelism()` clamped to `1..=32`. |
| `--mode <MODE>` | | `scan` \| `indexed` \| `auto` | `auto` | Conflicts with `--interactive`. See [§4](#4-search-modes). |
| `--global` | | flag | off | Search all enrolled roots instead of `PATH...`. Conflicts with `PATH` arguments. |
| `--json` | | flag | off | Emit newline-delimited JSON on stdout. Conflicts with `--interactive`. |
| `--stats` | | flag | off | Text mode: stats block on stderr. JSON mode: a `stats` object in the summary record. |
| `--color <WHEN>` | | `auto` \| `always` \| `never` | `auto` | Conflicts with `--no-color`. See [§5.1](#51-text-output). |
| `--no-color` | | flag | off | Alias for `--color never`. |
| `--interactive` | | flag | off | Open the TUI. Conflicts with `--json` and `--mode`. |

Conflicts are enforced by the argument parser: `--file` with `--dir` or `--context`; `--dir` with `--ext`; `--fuzzy` with `--regex` or `--context`; `--global` with positional `PATH`; `--color` with `--no-color`; `--json` or `--mode` with `--interactive`.

### 2.1 Size values

`--max-file-size` accepts an integer with an optional `K`, `M`, or `G` suffix (case-insensitive). Multipliers are binary (1K = 1024). Leading/trailing whitespace is ignored. `0` means unlimited. Invalid values are rejected by the argument parser (exit 2).

### 2.2 Search targets

The target is selected by flags; the first matching row wins.

| Target | Flags | What is matched | Text result | JSON `type` | Summary noun |
| --- | --- | --- | --- | --- | --- |
| Content | *(default)* | File contents, line by line | `path:line:col:snippet` (+ context lines) | `match` / `context` | `match` / `matches` |
| File name | `--file` | File basenames | `display_path` | `file` | `files` |
| Directory name | `--dir` | Directory basenames | `display_path/` | `dir` | `dirs` |
| Fuzzy path | `--fuzzy` | Full root-relative path (files and directories) | ranked `display_path` (dirs end in `/`) | `fuzzy` | `paths` |
| Fuzzy file | `--fuzzy --file` | File basenames | ranked `display_path` | `fuzzy` (`is_dir:false`) | `paths` |
| Fuzzy dir | `--fuzzy --dir` | Directory basenames | ranked `display_path/` | `fuzzy` (`is_dir:true`) | `paths` |

`--ext` filters files (never directories) for content, file-name and fuzzy targets; it cannot be combined with `--dir`.

### 2.3 Matching semantics

- Content matching is **line-oriented**: files are split on `\n`, a trailing `\r` is stripped, and each line is matched independently. A query containing `\n` is rejected (exit 2). Literal needles containing `\r` are allowed.
- Matches are non-overlapping, leftmost-first. A line is **one result record**; `col` is the 1-based byte offset of the first match on the line, and the match list (`ranges` in JSON) includes every match on that line.
- Literal, case-sensitive: raw byte substring search. `--ignore-case` literal: ASCII-only case folding (`é` and `É` are distinct).
- `--regex`: `regex` crate, bytes mode, Unicode on, `multi_line(false)`, `dot_matches_new_line(false)`, `crlf(false)`. Matching is evaluated per line, so `^` and `$` anchor to the line, `.` never matches a newline, and `\n` in a pattern never matches. Zero-length matches are discarded, and a pattern matches exactly the non-empty strings it can match: a zero-length alternative can never hide a later match. `^|TODO` finds `TODO` in `TODO here` (column 1), `^TODO` stays anchored, `(^|TODO)here` matches `here` at the start of a line and `TODOhere` anywhere, `x*|word` finds `word`, and a pattern that can only match the empty string matches nothing. `--regex --ignore-case` is a case-insensitive regex (Unicode-aware).
- **An explicit directory `PATH` is the filtering root.** Hidden/ignore/default-skip/sensitive checks apply to entries *below* each `PATH` directory; the directory you name and its ancestors are not classified (so `seek needle node_modules/pkg` searches `pkg` even though `node_modules` is normally skipped — the same rule in `scan`, `indexed` and `auto`). A single-file `PATH` is classified as a depth-0 entry: its own basename must pass the sensitive-file rule, extension and size limits apply to it, and it must be a regular (or, with `--follow`, followed) file, but its ancestors and hidden/ignore/default-skip rules never exclude it.
- File-name and directory-name matching is on the basename: literal case-sensitive (bytes), literal `--ignore-case` (Unicode lowercase), or `--regex` (evaluated on the basename).
- Fuzzy matching uses `nucleo-matcher` (fuzzy atoms, case-insensitive, smart normalization; whitespace splits atoms; no `^ $ ' !` syntax). Non-UTF-8 names are matched as lossy strings. Results are ranked by score, then shorter path, then path bytes; ties broken by candidate order. `positions` are Unicode-scalar (character) indices; in JSON they index into the emitted (escaped) `path` field (see [§5.2](#52-json-output-ndjson), [§5.3](#53-escaping)).
- Invalid UTF-8 content is searched as bytes and rendered lossily (`U+FFFD`).

---

## 3. Display paths

- For each `PATH` argument, the display prefix is the cleaned argument: leading `./` removed, trailing `/` removed, `.` becomes empty, and on Windows `\` becomes `/`. A result displays `join(prefix, rel_path)`, so `seek needle .` shows `routes/api.php` and `seek needle src` shows `src/main.rs`. A single-file `PATH` displays the cleaned argument itself.
- `--global`: the display path is `{root_prefix}/{rel_path}`. The `root_prefix` is the enrolled root's basename when that basename is unique among the queried roots; otherwise it is the shortest trailing sequence of path components that is unique among them (for example `b/app`); if none is unique, the full root path is used.
- Display paths in results are relative to the search root, not the enrolled root. `abs_path` is the absolute path on disk and `root` is the absolute search root.

---

## 4. Search modes

Eligibility for the persistent index:

- **Content queries** are index-eligible only when they are literal (no `--regex`), case-sensitive (no `--ignore-case`) and at least 3 bytes long (`--fuzzy` targets never use the content index).
- **Name queries** (`--file`, `--dir`) are always index-eligible, with literal or regex matching.
- **Fuzzy targets** use the index's path table whenever a valid generation exists.

| `--mode` | Root state | What runs | Strategy reported | Freshness |
| --- | --- | --- | --- | --- |
| `scan` | any | Direct parallel walk and byte search. No index is read or written. | `scan` | `live` |
| `indexed` | enrolled, valid generation, compatible policy, eligible query | Trigram / name lookup against the published generation. Every candidate is opened and verified against **current bytes**; no reconciliation, so files added or changed after the build may be missing from results. | `indexed` | `snapshot` |
| `auto` *(default)* | enrolled, valid generation, eligible query | Reconcile (metadata walk with the query's filters): verify unchanged index candidates, live-scan added and changed files, never report a removed or stale doc. | `indexed+scan` | `live` |
| `auto` | not enrolled, ineligible query, or index missing | Direct scan (no warning). | `scan` | `live` |
| `auto` | index corrupt or built by an incompatible schema version | Direct scan with one stderr warning (`seek: warning: index for <root> is corrupt (…); falling back to direct scan` or `… has incompatible schema version N (expected 1); falling back to direct scan`). | `scan` | `live` |

Details:

- **Verified means current:** every index-derived match is produced by reopening the file and searching its current bytes with the same routine as `scan`. The index can never produce a stale or false-positive match. In strict `indexed` mode it can miss files that were added or changed after the generation was built.
- **Same filters as `scan`, rooted at `PATH`:** `indexed` and `auto` re-apply the query's filters relative to the explicit `PATH` directory (the *scope root*) instead of the enrolled root. Paths inside a hidden/ignored/default-skip directory work when that directory is passed as `PATH` (ancestors above the scope root are never classified), and a single-file `PATH` gets depth-0 classification (sensitive basename, symlink, regular file, extension, size) with no ancestor checks. Candidate verification streams events and enforces `--limit`/cancel per match, with the same result set as `scan`.
- **`limit_reached` is exact:** `true` only when at least one result was actually suppressed by `--limit`. With `--limit N`, exactly N matching results leaves `limit_reached:false`; an (N+1)th result that could not be emitted makes it `true`. The text summary line itself does not change; the stats line `limit reached: yes/no` and JSON `limit_reached` / `stats.limit_reached` report it.
- **Fuzzy in `auto` mode** uses the path table without reconciliation (fuzzy is a ranking heuristic). Any use of the path table is reported as strategy `indexed` with freshness `snapshot`. `scan` is reported only when no path table was used.
- **`--mode indexed` requires an index.** The following are fatal errors (exit 2):
  - Not enrolled: `error: --mode indexed requires an indexed root: '<path>' is not inside an enrolled root (run 'seek index add <path>')`
  - Ineligible content query: `error: --mode indexed requires a case-sensitive literal query of at least 3 bytes without --regex/--ignore-case/--fuzzy; use --mode auto`
  - Missing generation: `error: index for <root> is missing a published generation; run 'seek index rebuild <root>'`
  - Corrupt index: `error: index for <root> is corrupt (<detail>); run 'seek index rebuild <root>'`
  - Schema mismatch: `error: index for <root> has incompatible schema version <found> (expected 1); run 'seek index rebuild <root>'`
  - Policy incompatibility (the query is looser than the index policy): `error: index for <root> was built <detail>; use --mode auto (reconciles live) or run 'seek index rebuild <root> <flag>'`, where `<detail>` / `<flag>` is one of:

    | Query is looser because… | `<detail>` | `<flag>` |
    | --- | --- | --- |
    | `--hidden` but index was built without hidden files | `without hidden files` | `--hidden` |
    | `--no-ignore` but index respected ignore rules | `with ignore rules enabled` | `--no-ignore` |
    | `--include-sensitive` but index excluded sensitive paths | `without sensitive paths` | `--include-sensitive` |
    | `--follow` but index did not follow symlinks | `without following symlinks` | `--follow` |
    | `--max-file-size 0` but index has a limit | `with a maximum file size of <size>` | `--max-file-size 0` |
    | `--max-file-size` larger than the index limit | `with a smaller maximum file size (<size>)` | `--max-file-size <query size>` |

    A query that is *stricter* than the index policy is always allowed: candidates are re-filtered by the query's filters. `--ext` is always allowed.
- **`--global`**: `--mode indexed --global` requires every enrolled root to be valid and compatible; otherwise exit 2 with the offending errors joined by `; `. `--mode auto --global` decides per root (`indexed+scan` where usable, `scan` otherwise). In a mixed run the overall strategy is `indexed+scan`, else `indexed` if any root was indexed, else `scan`; freshness is `live` unless every root was a strict-indexed snapshot.
- **Index enrollment is always explicit.** No search mode creates an index or enrolls a root; only `seek index add` does.
- **Strict indexed and the daemon:** the daemon keeps a root's generation fresh in the background, so `indexed` results are as recent as the last flush. The summary's JSON `daemon` object reports whether the daemon is running and how many changes are pending.

### 4.1 Freshness in output

- Summary strategy is one of `scan`, `indexed`, `indexed+scan` (JSON `mode`); freshness is `live` or `snapshot` (JSON `freshness`).
- Freshness `snapshot` appends a fourth segment to the text summary: ` | snapshot: generation {g}, age {secs}s`.
- JSON summary carries `"snapshot":{"generation":…,"built_at_unix_ms":…,"age_ms":…}` when freshness is `snapshot` **and** all indexed roots share one generation, otherwise `"snapshot":null`.
- **Multi-root strict `indexed` on different generations:** `freshness` is still `"snapshot"` but there is no single global snapshot record, so JSON `snapshot` is `null`, the text summary omits the ` | snapshot: …` segment, and per-root `generation`/`generation_age_ms` remain in `roots[]`. Roots that share a generation report that generation's record (built-at/age from the first root).

---

## 5. Output formats

### 5.1 Text output

| Record | Format |
| --- | --- |
| Content match | `{path}:{line}:{col}:{snippet}` |
| Context line | `{path}-{line}-{snippet}` |
| Group separator | `--` (only with `--context N`, before each new group after the first result line) |
| File hit | `{path}` |
| Directory hit | `{path}/` |
| Fuzzy hit | `{path}` (ranked; directories end in `/`) |
| Summary (stdout, last, only when there is at least one result) | blank line, then `{N} {noun} \| {strategy} \| elapsed: {ms:.1} ms[ \| snapshot: generation {g}, age {s}s]` |

Example (literal content search of a small PHP project):

```text
$ seek "TicketController"
routes/api.php:2:31:Route::apiResource('tickets', TicketController::class);
app/Http/Controllers/TicketController.php:2:7:class TicketController extends Controller
app/Http/Controllers/TicketController.php:4:38:public function index() { return TicketController::class; }

3 matches | scan | elapsed: 9.7 ms
```

With `--context 1` groups are separated by `--` and context lines use the `-` separator:

```text
routes/api.php-1-<?php
routes/api.php:2:31:Route::apiResource('tickets', TicketController::class);
--
app/Http/Controllers/TicketController.php-1-<?php
app/Http/Controllers/TicketController.php:2:7:class TicketController extends Controller
app/Http/Controllers/TicketController.php-3-{
app/Http/Controllers/TicketController.php:4:38:public function index() { return TicketController::class; }
app/Http/Controllers/TicketController.php-5-}
```

Indexed run showing the snapshot segment:

```text
routes/api.php:2:31:Route::apiResource('tickets', TicketController::class);
app/Http/Controllers/TicketController.php:2:7:class TicketController extends Controller
app/Http/Controllers/TicketController.php:4:38:public function index() { return TicketController::class; }

3 matches | indexed | elapsed: 4.1 ms | snapshot: generation 1, age 8s
```

**No results:** text mode prints nothing at all on stdout (no summary line) and exits 1. JSON mode always prints the summary record.

**Summary nouns:** `match` (exactly 1) / `matches` for content; `files` for file-name; `dirs` for directory-name; `paths` for every fuzzy target.

#### Line and column numbers

- `line` is the 1-based line number in the file.
- `col` is the **1-based byte offset** of the first match within the original line (`\r` of a CRLF line ending is not part of the line). `col` always refers to the full original line, even when the snippet is trimmed or windowed.
- Snippets are trimmed, decoded lossily, escaped, and windowed; directories that are very long lines are not truncated in a way that hides the match:
  1. Leading and trailing ASCII whitespace is trimmed.
  2. If the trimmed line exceeds 400 bytes, a window starts 120 bytes before the first match (at most 400 bytes long), snapped to UTF-8 character boundaries, with `…` prefixed and/or suffixed when content was cut.
  3. The window is decoded lossily and escaped per [§5.3](#53-escaping). Tabs are kept as tabs in CLI output.
- Context lines are trimmed, truncated at 400 bytes with a trailing `…`, and escaped.

#### Colors

- `--color auto` (default): colors only when stdout is a terminal, `NO_COLOR` is unset, and `TERM` is not `dumb`.
- `--color always` / `--color never` force the choice. `--json` never colors. `--no-color` is `--color never`.
- Styles: path **bold cyan** (`ESC[1;36m`), line and column numbers green (`ESC[32m`), matched ranges **bold red** (`ESC[1;31m`), context lines, `--` and the summary dim (`ESC[2m`), reset `ESC[0m`. Separators (`:` and `-`) are unstyled.

```text
routes/api.php:2:31:Route::apiResource('tickets', TicketController::class);      # visually:
  bold cyan path, green line/col, bold red "TicketController"
```

#### Streaming and pipes

- Output is streamed as results are found. On a terminal stdout is flushed per event; when piped, at 32 KiB boundaries and at the end.
- A closed pipe (for example `seek needle | head -1`) stops the search silently. The exit code is still 0 if at least one result was emitted before the pipe closed, otherwise 1.
- Warnings always go to stderr as `seek: warning: <message>`. At most 10 warning lines are printed; further warnings are summarized on one line: `seek: warning: … and N more`. Non-fatal per-file problems (for example an unreadable file or a root missing on disk) never change the exit code.

### 5.2 JSON output (NDJSON)

`--json` writes one compact JSON object per line to stdout, with no ANSI escapes and no human summary or stats block. The final line is always the `summary` record, even when there are no results. Warnings still go to stderr as text.

Every result record carries `type`, `path` (display path), `abs_path`, `root` (absolute search root) and `root_id` (16-hex id of the enrolled root, or `null` when the search root is not inside an enrolled root). Field order is part of the output contract and is shown in the tables below.

#### `match`

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"match"` |
| `path` | string | Display path of the file |
| `line` | integer | 1-based line number |
| `col` | integer | 1-based byte offset of the first match within the original line |
| `text` | string | Snippet: trimmed, windowed, lossily decoded, escaped |
| `ranges` | array of `[start,end]` | Byte offsets **into `text`** (after trim/window/escape) of every match on the line |
| `abs_path` | string | Absolute path on disk |
| `root_id` | string \| null | Enrolled root id |
| `root` | string | Absolute search root |
| `source` | string | `"scan"` (live scan) or `"index"` (index candidate verified against current bytes) |

#### `context`

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"context"` |
| `path` | string | Display path |
| `line` | integer | 1-based line number |
| `text` | string | Context line: trimmed, truncated at 400 bytes, escaped |
| `abs_path` | string | Absolute path |
| `root_id` | string \| null | Enrolled root id |
| `root` | string | Absolute search root |

#### `file` (`--file`)

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"file"` |
| `path` | string | Display path |
| `abs_path` | string | Absolute path |
| `root_id` | string \| null | Enrolled root id |
| `root` | string | Absolute search root |
| `name` | string | File basename |
| `ext` | string \| null | Lowercase extension without the dot, or `null` |
| `size` | integer | File size in bytes |
| `mtime_ms` | integer | Modification time, milliseconds since the Unix epoch |

#### `dir` (`--dir`)

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"dir"` |
| `path` | string | Display path (**no** trailing slash; the record type marks it as a directory) |
| `abs_path` | string | Absolute path |
| `root_id` | string \| null | Enrolled root id |
| `root` | string | Absolute search root |
| `name` | string | Directory basename |

#### `fuzzy`

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"fuzzy"` |
| `path` | string | Display path (no trailing slash) |
| `abs_path` | string | Absolute path |
| `root_id` | string \| null | Enrolled root id |
| `root` | string | Absolute search root |
| `score` | integer | Match score (higher is better) |
| `positions` | array of integer | Ascending Unicode-scalar indices into the emitted (escaped) `path` of matched characters; remapped when escaping expands a character (for example ESC → `\x1B`) |
| `is_dir` | boolean | Whether the hit is a directory |

#### `summary`

| Field | Type | Meaning |
| --- | --- | --- |
| `type` | string | `"summary"` |
| `results` | integer | Number of result records emitted |
| `mode` | string | Executed strategy: `"scan"`, `"indexed"`, `"indexed+scan"` |
| `freshness` | string | `"live"` or `"snapshot"` |
| `limit_reached` | boolean | `true` only when a result was actually suppressed by `--limit` (exactly N results with `--limit N` → `false`; an (N+1)th result that could not be emitted → `true`) |
| `elapsed_ms` | number | Total elapsed time, rounded to 0.01 ms |
| `query` | object | `{ "text", "target", "regex", "ignore_case", "mode", "global" }` — `target` is `content`, `file`, `dir`, `fuzzy`, `fuzzy_file` or `fuzzy_dir`; `mode` is the requested `--mode` |
| `roots` | array | Per-root outcome, see below |
| `snapshot` | object \| null | `{ "generation", "built_at_unix_ms", "age_ms" }` when freshness is `snapshot` and all indexed roots share one generation; `null` for `live` runs and for multi-root strict `indexed` runs whose roots are on different generations (per-root `generation` remains in `roots[]`) |
| `daemon` | object \| null | `{ "running", "pending_changes", "generation" }` read from the daemon state file; `null` when no daemon state is known |
| `stats` | object | Present **only** with `--stats`; see [§5.4](#54-stats) |

Each `roots` entry: `root_id` (string \| null), `path` (absolute search root), `strategy` (`scan` \| `indexed` \| `indexed+scan`), `generation` (integer \| null), `generation_age_ms` (integer \| null), `reconcile` (`{ "changed", "added", "removed", "unchanged" }` for reconciled roots, else `null`).

Full example — the earlier content search with `--json --stats` (indented for readability; the real output is one object per line):

```json
{"type":"match","path":"routes/api.php","line":2,"col":31,"text":"Route::apiResource('tickets', TicketController::class);","ranges":[[30,46]],"abs_path":"/Users/x/proj/routes/api.php","root_id":null,"root":"/Users/x/proj","source":"scan"}
{"type":"match","path":"app/Http/Controllers/TicketController.php","line":2,"col":7,"text":"class TicketController extends Controller","ranges":[[6,22]],"abs_path":"/Users/x/proj/app/Http/Controllers/TicketController.php","root_id":null,"root":"/Users/x/proj","source":"scan"}
{"type":"match","path":"app/Http/Controllers/TicketController.php","line":4,"col":38,"text":"public function index() { return TicketController::class; }","ranges":[[33,49]],"abs_path":"/Users/x/proj/app/Http/Controllers/TicketController.php","root_id":null,"root":"/Users/x/proj","source":"scan"}
{"type":"summary","results":3,"mode":"scan","freshness":"live","limit_reached":false,"elapsed_ms":5.0,"query":{"text":"TicketController","target":"content","regex":false,"ignore_case":false,"mode":"auto","global":false},"roots":[{"root_id":null,"path":"/Users/x/proj","strategy":"scan","generation":null,"generation_age_ms":null,"reconcile":null}],"snapshot":null,"daemon":null,"stats":{"files_visited":2,"dirs_visited":4,"files_searched":2,"bytes_searched":178,"skipped":{"ext":0,"too_large":0,"binary":0,"unreadable":0},"pruned":{"sensitive":0,"default_dir":0,"symlink":0},"sorted_candidates":0,"verified":0,"reconcile":null,"matches":3,"elapsed_ms":5.0,"elapsed_walk_ms":4.88,"elapsed_scan_ms":0.07,"elapsed_verify_ms":0.0,"elapsed_index_ms":0.0,"threads":12,"limit_reached":false,"warnings":0}}
```

The same search in `--mode indexed` (enrolled root, generation 1):

```json
{"type":"match","path":"app/Http/Controllers/TicketController.php","line":2,"col":7,"text":"class TicketController extends Controller","ranges":[[6,22]],"abs_path":"/Users/x/proj/app/Http/Controllers/TicketController.php","root_id":"d0f8e83095fb87d4","root":"/Users/x/proj","source":"index"}
{"type":"summary","results":3,"mode":"indexed","freshness":"snapshot","limit_reached":false,"elapsed_ms":3.42,"query":{"text":"TicketController","target":"content","regex":false,"ignore_case":false,"mode":"indexed","global":false},"roots":[{"root_id":"d0f8e83095fb87d4","path":"/Users/x/proj","strategy":"indexed","generation":1,"generation_age_ms":8244,"reconcile":null}],"snapshot":{"generation":1,"built_at_unix_ms":1797780933101,"age_ms":8244},"daemon":null}
```

Other record types (abbreviated example with one of each):

```json
{"type":"context","path":"routes/api.php","line":1,"text":"<?php","abs_path":"/Users/x/proj/routes/api.php","root_id":"d0f8e83095fb87d4","root":"/Users/x/proj"}
{"type":"file","path":"app/Http/Controllers/TicketController.php","abs_path":"/Users/x/proj/app/Http/Controllers/TicketController.php","root_id":null,"root":"/Users/x/proj","name":"TicketController.php","ext":"php","size":116,"mtime_ms":1797780932942}
{"type":"dir","path":"app/Http/Controllers","abs_path":"/Users/x/proj/app/Http/Controllers","root_id":null,"root":"/Users/x/proj","name":"Controllers"}
{"type":"fuzzy","path":"app/Http/Controllers/TicketController.php","abs_path":"/Users/x/proj/app/Http/Controllers/TicketController.php","root_id":"d0f8e83095fb87d4","root":"/Users/x/proj","score":235,"positions":[21,22,23,24,27,28,29,30,31,33,36],"is_dir":false}
```

Reconciled (`--mode auto`) summary for an enrolled root, showing the `reconcile` object:

```json
{"type":"summary","results":3,"mode":"indexed+scan","freshness":"live","limit_reached":false,"elapsed_ms":7.34,"query":{"text":"TicketController","target":"content","regex":false,"ignore_case":false,"mode":"auto","global":false},"roots":[{"root_id":"d0f8e83095fb87d4","path":"/Users/x/proj","strategy":"indexed+scan","generation":2,"generation_age_ms":41,"reconcile":{"changed":0,"added":0,"removed":0,"unchanged":2}}],"snapshot":null,"daemon":null}
```

A search with no matches still prints its summary:

```json
{"type":"summary","results":0,"mode":"scan","freshness":"live","limit_reached":false,"elapsed_ms":6.4,"query":{"text":"zzz_nope","target":"content","regex":false,"ignore_case":false,"mode":"auto","global":false},"roots":[{"root_id":null,"path":"/Users/x/proj","strategy":"scan","generation":null,"generation_age_ms":null,"reconcile":null}],"snapshot":null,"daemon":null}
```

### 5.3 Escaping

All displayed text — paths, snippets, context lines, warnings, JSON strings and TUI text — is passed through one escaping routine:

- Invalid UTF-8 bytes become `U+FFFD` (lossy decoding). Files are still searched as raw bytes.
- Every control character becomes `\xNN` (code point ≤ U+007F, uppercase hex, e.g. `\x1B`, `\x7F`) or `\u{NNNN}` (higher code points, e.g. `\u{0085}`).
- Bidi and zero-width spoofing characters `U+202A..=U+202E`, `U+2066..=U+2069`, `U+200E`, `U+200F` become `\u{NNNN}` (for example `\u{202E}`).
- Tabs are kept as tab characters in CLI output (and expanded to 4 spaces in the TUI preview).
- Consequences: an ESC byte in a file can never inject terminal escapes, in text or JSON output, and JSON printed to a terminal is inert too. Match `ranges` in JSON are remapped to offsets in the escaped `text`.

### 5.4 Stats

`--stats` in text mode prints this block to **stderr** after the run (numbers below are from a real run on a two-file test tree; elapsed times are illustrative):

```text
seek stats:
  mode: scan | freshness: live | limit reached: no | threads: 12
  visited: 2 files, 4 dirs | searched: 2 files, 178 B
  skipped: ext=0 too_large=0 binary=0 unreadable=0
  pruned: sensitive=0 default_dir=0 symlink=0
  index: 0 candidates, 0 verified, new=0 changed=0 removed=0
  elapsed: 4.8 ms (walk 4.7, scan 0.1, verify 0.0, index 0.0)
```

| Line | Meaning |
| --- | --- |
| `mode … threads` | Strategy, freshness, whether any result was actually suppressed by `--limit` (exactly N results with `--limit N` reports `no`; an (N+1)th suppressed result reports `yes`), effective worker threads (an explicit `--threads N` is clamped to `1..=256`; auto is clamped to `1..=32`) |
| `visited … searched` | Regular files/dirs that passed the walk filters; files opened and searched, and total bytes read |
| `skipped` | Files skipped because of `--ext`, size limit, binary content (NUL byte in the first 8192 bytes), or an unreadable/IO error |
| `pruned` | Entries excluded before opening: sensitive paths, default-skip directories, symlinks |
| `index` | Candidate docs from the index, candidates verified, and reconcile counts `new` (added), `changed`, `removed` |
| `elapsed` | Total, plus walk, scan, verify (index verification/fuzzy rank) and index lookup portions |

The same numbers appear as the `stats` object in the JSON summary when `--stats` is combined with `--json`:

`files_visited`, `dirs_visited`, `files_searched`, `bytes_searched`, `skipped{ext,too_large,binary,unreadable}`, `pruned{sensitive,default_dir,symlink}`, `sorted_candidates`, `verified`, `reconcile` (object or `null`), `matches`, `elapsed_ms`, `elapsed_walk_ms`, `elapsed_scan_ms`, `elapsed_verify_ms`, `elapsed_index_ms`, `threads`, `limit_reached`, `warnings`.

---

## 6. Exit codes

| Code | Meaning |
| --- | --- |
| `0` | At least one result; or a successful management command |
| `1` | No results and no fatal error; `index status` found a selected root not `ok`; a confirmation prompt was declined |
| `2` | Fatal error: bad arguments (also argument-parser usage errors), invalid regex, empty query or query containing a newline, missing path, ineligible or unavailable index in `--mode indexed`, policy incompatibility, lock timeout (`index busy for …`), corrupt index in strict mode, missing `--yes` on a non-TTY, `--interactive` without a usable terminal, I/O error writing output, daemon unsupported on this platform |

- Non-fatal per-file problems (unreadable files, a root missing on disk during scan, walker errors) produce warnings on stderr and never change the exit code.
- `--help`, `-h`, `--version`, `-V` exit 0.
- Fatal errors are printed to stderr as `error: <message>`.

Per-command exit codes:

| Command | 0 | 1 | 2 |
| --- | --- | --- | --- |
| search | ≥ 1 result | 0 results | fatal error |
| `index add` | all paths added | — | any path failed (other paths are still processed) |
| `index list` | always (empty table when no roots) | — | error reading the registry |
| `index status` | all selected roots `ok` | any selected root missing/corrupt/incompatible | error (unknown selector, bad registry) |
| `index rebuild` | all selected roots rebuilt | — | any root failed |
| `index remove` | all removed | a prompt was declined | any error, or `--yes` missing on a non-TTY |
| `index clear` | cleared, or nothing to clear | prompt declined | `--yes` missing on a non-TTY, or any root failed |
| `daemon start` | started or already running | — | failed to start |
| `daemon status` | running | not running | error |
| `daemon stop` | stopped, or was not running | — | error |
| `--interactive` | quit normally | — | terminal requirements not met, or a fatal error |

---

## 7. `seek index` commands

Indexes live in the per-user data directory (see [index-format.md](index-format.md#1-data-directory-layout)); nothing is written inside the indexed trees. The index is per enrolled root: `index add` enrolls the root and builds generation 1. Enrolling a root marks it as the only root that may be watched (by the daemon) or used by `--mode indexed`/`auto`.

**Root selectors** (used by `status`, `remove`, `rebuild`): a 16-hex root id; a path equal to an enrolled root; any path inside an enrolled root (resolves to that root); the stored path string even if the directory no longer exists; or a unique root name. An ambiguous name is an error (`root selector '…' is ambiguous; use the root id or full path`); an unmatched selector is `error: root is not enrolled: <selector>`.

### 7.1 `seek index add <PATH>... [INDEX POLICY OPTIONS]`

Enrolls and builds indexes for directories. Currently only directories can be enrolled; `index add` for a file or a nonexistent path prints `error: …` and marks the run failed. A path that is equal to, inside, or containing an already-enrolled root is refused (`error: root '…' conflicts with enrolled root '…' (roots must not be equal, nested, or containing)`). The registry entry is written only after the first generation has been published successfully, so a failed first build leaves nothing enrolled.

Index policy options (also accepted by `index rebuild`; stored in `meta.json` and checked for compatibility by `--mode indexed`):

| Flag | Default | Meaning |
| --- | --- | --- |
| `--hidden` | off | Index hidden files and directories. |
| `--no-ignore` | off | Ignore ignore files and the default-skip directory list while indexing. |
| `--include-sensitive` | off | Also index paths the sensitive-path denylist excludes. Prints the `--include-sensitive` warning once to stderr. |
| `--follow` | off | Follow symbolic links while indexing. |
| `--max-file-size <SIZE>` | `4M` | Skip files larger than `SIZE` (`0` = unlimited). |
| `--threads <N>` | `0` = auto | Worker threads for the build (not stored in the policy); explicit `N` is clamped to `1..=256`. |

Output, one line per successfully added path on stdout:

```text
Indexed /Users/x/Projects/sora (id 3f9c2a1b7d4e5f60) — 4210 files, 187332 trigrams, 18.2 MiB, 1.83 s
```

- `id` is the full 16-hex root id; the size is `files.bin + trigrams.bin`; the last field is the build duration in seconds.
- Errors for an individual path are printed as `error: …` on stderr and processing continues with the remaining paths; the exit code is 2 if any path failed.
- While building, a progress line (`seek: indexing <path>: <phase> <visited>/<total>`) is written to stderr at most 4 times per second **only when stderr is a terminal**, and erased before exit.
- With `--include-sensitive`, the warning `seek: warning: --include-sensitive: …` is printed once to stderr before the build starts (the same warning is printed by `index rebuild`).
- Multiple paths are processed in argument order under the registry lock.
- Writer locks: `index add`/`rebuild` wait up to 5 seconds for the root's writer lock (for example while the daemon is flushing that root) and then fail with `error: index busy for <root>: another seek process is updating this index (run 'seek daemon stop' if the daemon is updating it)`.

### 7.2 `seek index list [--json]`

Lists enrolled roots sorted by path. Never fails for per-root problems: a root with a missing, corrupt or incompatible generation is listed with that status.

```text
ID                NAME  PATH                                              FILES  SIZE     GENERATION  UPDATED              STATUS
d0f8e83095fb87d4  proj  /Users/x/proj                                     2      3.6 KiB  1           2026-12-20 15:35:33  ok
```

| Column | Meaning |
| --- | --- |
| `ID` | Root id (16 lowercase hex characters) |
| `NAME` | Root basename |
| `PATH` | Enrolled absolute path |
| `FILES` | `doc_count` of the current generation, or `-` |
| `SIZE` | `files.bin + trigrams.bin`, or `-` |
| `GENERATION` | Current generation number, or `-` |
| `UPDATED` | Build time, `YYYY-MM-DD HH:MM:SS` in UTC, or `-` |
| `STATUS` | `ok`, `missing` (no published generation), `corrupt`, `incompatible` |

`--json` prints a single line:

```json
{"roots":[{"id":"d0f8e83095fb87d4","name":"proj","path":"/Users/x/proj","doc_count":2,"index_bytes":3737,"generation":1,"built_at_unix_ms":1797780933101,"status":"ok"}]}
```

Fields are `null` when the generation is not valid (`doc_count`, `index_bytes`, `generation`, `built_at_unix_ms`). Exit code 0.

### 7.3 `seek index status [PATH] [--json]`

Shows details for one root (selected with a root selector) or every root (default, sorted by path). For each `ok` root it validates the generation, runs a metadata-only drift check against the live tree using the **index policy** (same rules as auto-mode reconcile, including the 1-second racy window), and reports the daemon state read from the daemon state file.

```text
root:       /Users/x/Projects/sora (id 3f9c2a1b7d4e5f60, name sora)
state:      ok
generation: 7 (built 2026-12-20 21:40:03, 42s ago, by cli, 1.83s)
documents:  4210 files, 512 dirs, 43.1 MiB text
trigrams:   187332 distinct, 8912345 posting entries
index:      18.2 MiB (files.bin 412 KiB, trigrams.bin 17.8 MiB)
policy:     hidden=false no_ignore=false include_sensitive=false follow_links=false max_file_size=4M
drift:      changed=3 new=1 removed=0 (metadata check 38 ms) — run 'seek index rebuild' or start the daemon
daemon:     running (pid 1234, pending 0)
data dir:   /Users/x/Library/Application Support/seek
```

- `state:` is `ok`, `missing`, `corrupt (<detail>)`, or `incompatible (schema version <found>, expected 1)`. For non-`ok` roots the `generation` … `drift` lines are omitted. The `daemon:` line is `daemon: running (pid <pid>, pending <n>)` when running (pid omitted if the pid file is unavailable) or `daemon: not running`.
- `built` and `UPDATED` timestamps are UTC. `age` is formatted as `42s`, `3m 05s`, `2h 10m`, or `1d 4h`.
- `drift` is the metadata comparison of the generation with the tree as it is now. `changed=0 new=0 removed=0` means the index matches the tree. The drift check never reads file contents; it does not prove contents are unchanged when size and mtime are unchanged.
- Exit code: 0 if every selected root is `ok`, 1 if any is not, 2 on error (for example an unknown selector).

`--json` prints a single line:

```json
{"roots":[{"root_id":"d0f8e83095fb87d4","name":"proj","path":"/Users/x/proj","state":"ok","generation":1,"meta":{"schema_version":1,"root_id":"d0f8e83095fb87d4","root_path":"/Users/x/proj","generation":1,"built_at_unix_ms":1797780933101,"built_at_unix_ns":1797780933101416000,"build_duration_ms":15,"built_by":"cli","doc_count":2,"dir_count":4,"total_bytes":178,"trigram_count":104,"posting_count":129,"files_bytes":232,"trigrams_bytes":3505,"policy":{"hidden":false,"no_ignore":false,"include_sensitive":false,"follow_links":false,"max_file_size":4194304}},"index_bytes":3737,"drift":{"changed":0,"added":0,"removed":2,"unchanged":0},"daemon":null}],"data_dir":"/Users/x/Library/Application Support/seek"}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `roots[]` | array | One entry per selected root |
| `roots[].root_id` | string | Root id |
| `roots[].name` | string | Root basename |
| `roots[].path` | string | Enrolled absolute path |
| `roots[].state` | string | `ok` \| `missing` \| `corrupt` \| `incompatible` |
| `roots[].generation` | integer \| null | Current generation number |
| `roots[].meta` | object \| null | Full `meta.json` of the generation (fields: `schema_version`, `root_id`, `root_path`, `generation`, `built_at_unix_ms`, `built_at_unix_ns`, `build_duration_ms`, `built_by`, `doc_count`, `dir_count`, `total_bytes`, `trigram_count`, `posting_count`, `files_bytes`, `trigrams_bytes`, `policy`), or `null` |
| `roots[].index_bytes` | integer \| null | `files_bytes + trigrams_bytes` |
| `roots[].drift` | object \| null | `{ "changed", "added", "removed", "unchanged" }` from the metadata drift check, or `null` when the drift check could not run |
| `roots[].daemon` | object \| null | `{ "running", "pending_changes", "generation" }` from the daemon state file, or `null` when unknown |
| `data_dir` | string | Data directory in use |

### 7.4 `seek index rebuild [PATH] [INDEX POLICY OPTIONS]`

Rebuilds from current filesystem contents without prompting (non-destructive). With no `PATH`, rebuilds every enrolled root in path order; `PATH` must be an enrolled root, inside one, a root id, or a unique name.

- The rebuild uses the policy passed on the command line. **`index rebuild` does not preserve the stored policy**: with no policy flags it rebuilds with the defaults (`hidden=false no_ignore=false include_sensitive=false follow_links=false max_file_size=4M`). Pass the flags again (for example `seek index rebuild ~/proj --hidden`) to keep a non-default policy.
- Takes the root writer lock (waits up to 5 s, then `IndexBusy`). On success notifies the daemon (best-effort) so it can reload its state.
- Output is the same one-line `Indexed …` format as `index add`. Exit 0 if all selected roots rebuilt, 2 if any failed.
- Rebuild is also the recovery path for a corrupt or incompatible index, including an unparseable or missing `current` pointer: the next generation is `max(existing gen-* directories, current if parseable) + 1` (an unparseable/missing `current` counts as 0), so rebuild publishes a fresh valid generation and the broken one is garbage-collected. Read-only commands (`list`, `status`, searches) still report `corrupt`/`missing` until a rebuild or daemon rebuild runs.

### 7.5 `seek index remove <PATH>... [--yes]`

Removes one or more enrolled roots: deletes their registry entries and the whole `roots/<id>/` directory (all generations). Prints `Removed /Users/x/proj (id d0f8e83095fb87d4)` per removed root on stdout, and tells a running daemon to reload.

- Destructive, so confirmation is required: with `--yes` no prompt is shown. Without `--yes`, each root prompts on stderr `Remove index for /Users/x/proj (id …)? [y/N]` and reads the answer from stdin (only `y` or `yes`, case-insensitive, confirms). If stdin is not a terminal and `--yes` is absent, the command fails immediately with `error: --yes is required when stdin is not a terminal` (exit 2).
- Exit codes: 0 all removed; 1 a prompt was declined (declined roots stay); 2 any error (unknown selector, lock busy, I/O). Other selectors continue after an error.
- **Partial failure keeps state consistent:** a root whose writer lock cannot be taken or whose `roots/<id>/` directory cannot be removed stays enrolled in `roots.json` and is reported with `error: …`; the registry is saved with only the successful removals. So a failed removal is never a dangling registry entry without an index directory.
- Lock files in `locks/` are not deleted; they are tiny and harmless.
- Removing a root never touches the indexed files themselves.

### 7.6 `seek index clear [--yes]`

Same as `remove` for every enrolled root. With an empty registry it prints nothing and exits 0. Otherwise: prompts `Remove all N enrolled roots and their indexes? [y/N]` unless `--yes`; a declined prompt exits 1 without changing anything. On completion it prints `Cleared N enrolled roots` (N = the number actually removed), removes those `roots/<id>/` directories and rewrites `roots.json` (empty when all removals succeeded). Roots whose lock could not be taken or whose directory could not be removed are kept enrolled and reported as errors (exit 2). The `locks/` and `daemon/` directories are left in place (the daemon is told to reload).

---

## 8. `seek daemon` commands

> The daemon is an **index-maintenance process only**. It watches enrolled roots, applies debounced incremental updates and publishes new generations. It never executes queries: every search (CLI and TUI) runs locally against the published generation, so a stopped or dead daemon reduces freshness at most, never breaks search. The daemon is **Unix-only in 0.1.0** (macOS, Linux). On other platforms `daemon start|status|stop|run` print `error: daemon is not supported on this platform` and exit 2.

The daemon follows the contract in [architecture.md §8](architecture.md#8-watcher--daemon). Summary:

| Command | Behaviour | Output | Exit codes |
| --- | --- | --- | --- |
| `daemon start` | Idempotent. Starts a background process `seek daemon run` detached from the terminal, with its log in `daemon/daemon.log`. Concurrent `daemon start` invocations are serialized with `daemon/daemon.start.lock` (the lock is held across the liveness check, stale-file cleanup, spawn and readiness wait; waiting times out after 15 s with `error: timed out waiting for another 'seek daemon start' to finish`). Cleans stale socket/pid/state files left by a dead process. Waits for readiness by sending IPC `ping` every 25 ms for up to 5 s. | `daemon started (pid 1234, socket /Users/x/Library/Application Support/seek/daemon/seek.sock)` or `daemon already running (pid 1234)`. On failure the last 10 lines of `daemon.log` are printed to stderr, followed by `error: daemon failed to start`. | 0 on success or already running; 2 on failure |
| `daemon status [--json]` | Queries live state over IPC (connect timeout 500 ms). | Text (below) or the `StatusPayload` JSON (below). When the daemon is not running it prints `daemon: not running` (also with `--json`). | 0 running; 1 not running; 2 error |
| `daemon stop` | Sends IPC `shutdown` and waits up to 10 s for the process to exit; if it is still alive afterwards it sends `SIGTERM` and waits up to 2 more seconds. When not running prints `daemon not running`. | `daemon stopped` / `daemon not running` | 0 (including not running); 2 if the daemon refuses to stop (`daemon (pid N) did not stop`) or another error |
| `daemon run` | Hidden internal entry: runs the daemon in the foreground. Fails with `error: another daemon is already running` if the daemon lock is held. | log lines (redirected to `daemon.log` by `start`) | 0 on clean shutdown; 2 if already running or another error |

`daemon status` text:

```text
daemon: running (pid 1234, uptime 12m 04s)
socket: /Users/x/Library/Application Support/seek/daemon/seek.sock
idle timeout: 1800s
roots:
  /Users/x/Projects/sora (3f9c2a1b7d4e5f60) watching generation=7 pending=0 last_flush=2026-12-20 21:41:00
  /Users/x/Projects/api (5a1b2c3d4e5f6071) error generation=3 pending=2 last_flush=2026-12-20 21:39:12 error=cannot watch root
```

- `uptime` is `{h}h {mm}m {ss}s` when at least one hour, else `{m}m {ss}s`.
- One line per watched root: path, root id in parentheses, state (`watching`, `building`, `error`, `missing`), generation (`-` when unknown), pending change count, and last flush time (UTC, or `never`). When the root has a last error, ` error=<message>` is appended. With no enrolled roots the last line is `roots: none`.

`daemon status --json` is the `StatusPayload`:

```json
{"pid":1234,"version":"0.1.0","started_at_unix_ms":1797777000000,"uptime_ms":240000,"socket":"/Users/x/Library/Application Support/seek/daemon/seek.sock","idle_timeout_secs":1800,
 "roots":[{"root_id":"3f9c2a1b7d4e5f60","path":"/Users/x/Projects/sora","name":"sora","state":"watching","generation":7,"pending":0,"last_event_unix_ms":1797777901000,"last_flush_unix_ms":1797777901500,"last_error":null}],
 "pending_total":0}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `pid` | integer | Daemon process id |
| `version` | string | Daemon version (`0.1.0`) |
| `started_at_unix_ms` | integer | Daemon start time (Unix ms) |
| `uptime_ms` | integer | Uptime in milliseconds |
| `socket` | string | IPC socket path |
| `idle_timeout_secs` | integer | Idle shutdown timeout in seconds (`0` = never) |
| `roots` | array | One entry per watched root, sorted by path |
| `roots[].root_id` | string | Root id (16 hex) |
| `roots[].path` | string | Enrolled absolute path |
| `roots[].name` | string | Root basename |
| `roots[].state` | string | `watching` \| `building` \| `error` \| `missing` |
| `roots[].generation` | integer \| null | Current generation known to the daemon |
| `roots[].pending` | integer | Pending debounced changes for this root |
| `roots[].last_event_unix_ms` | integer \| null | Time of the last watch event |
| `roots[].last_flush_unix_ms` | integer \| null | Time of the last published flush |
| `roots[].last_error` | string \| null | Last error message, if any |
| `pending_total` | integer | Sum of `pending` over all roots |

### 8.1 What the daemon does

- **Startup:** reloads the registry. For each root: opens the current generation; if missing/corrupt/incompatible it does a full build; if valid it loads the path table and trigram postings into memory and runs a full reconcile against the live tree, applying the difference as one batch (or a full rebuild when `changed + added + removed > max(2000, doc_count / 4)`). Then it starts watching the root. If the startup publish cannot take the root writer lock (for example a CLI `index rebuild` holds it), the root keeps its pending changes and a publish retry deadline and moves to `watching` instead of remaining in `building`; the retry runs from the timer loop.
- **Watching:** one recursive `notify` watcher per root (FSEvents on macOS, inotify on Linux). Access events are ignored. Changes are debounced per root: a quiet window of 400 ms and a maximum latency of 2000 ms. Changes to `.gitignore`, `.ignore`, `.seekignore`, or `.git/info/exclude` trigger a full reconcile of that root; watcher overflow (`need_rescan`) does the same. Watcher errors move the root to `state: error` and fall back to a reconcile every 60 seconds.
- **Incremental updates:** each flush applies the batched changes to the in-memory state, assigns dense document ids sorted by path, and writes a complete new generation (`gen-N+1`) with the same publish path as `index rebuild` (temporary directory, fsync, atomic rename, atomic `current` replacement, GC). If an external rebuild has advanced `current` past the daemon's baseline, the daemon discards its memory state and reloads from disk.
- **Cooperation with the CLI:** writer locks serialize flushes against `index rebuild`/`index add`. After `index add`, `rebuild`, `remove` or `clear`, the CLI sends a best-effort `reload`; the daemon also re-reads `roots.json` when its modification time changes. A root removed from the registry stops being watched.
- **Idle shutdown:** the daemon exits when there have been no watch events, IPC requests, pending changes or builds for `SEEK_DAEMON_IDLE_SECS` seconds (default 1800 s = 30 minutes; `0` = never). Any activity resets the timer. A search never starts the daemon implicitly.
- **State file:** `daemon/state.json` is rewritten on every flush and every 5 seconds (atomic replace, mode 0600). Search summaries read it (never blocking on IPC) to fill the JSON `daemon` object and never wait for the daemon.

### 8.2 IPC protocol

Local Unix-domain socket only (`<data_dir>/daemon/seek.sock`, mode 0600 inside a 0700 directory). No TCP or other network listener exists. The protocol is one JSON request line and one JSON response line per connection. The server uses a 2-second read timeout and rejects request lines longer than 64 KiB (error response, then close). Search results never travel over IPC.

Requests:

```json
{"cmd":"ping"}
{"cmd":"status"}
{"cmd":"shutdown"}
{"cmd":"flush","root":null}
{"cmd":"flush","root":"3f9c2a1b7d4e5f60"}
{"cmd":"reload"}
```

Responses:

```json
{"ok":true,"result":{...}}
{"ok":false,"error":{"code":"busy","message":"..."}}
```

`error.code` is one of `bad_request`, `busy`, `internal`. Result payloads:

| Request | Result |
| --- | --- |
| `{"cmd":"ping"}` | `{"pong":true,"pid":1234,"version":"0.1.0"}` (used as the readiness probe by `daemon start`) |
| `{"cmd":"status"}` | the `StatusPayload` shown above |
| `{"cmd":"shutdown"}` | `{"stopping":true,"pid":1234}`; the daemon acknowledges and then exits |
| `{"cmd":"flush","root":null\|"<root_id>"}` | `{"root_id":…,"generation":7,"applied":3,"duration_ms":42}` — waits synchronously for the indexer to apply pending changes; `root_id` and `generation` are `null` for a flush-all; `applied` is the number of changes applied |
| `{"cmd":"reload"}` | `{"roots":2}` — re-reads `roots.json` and returns the number of enrolled roots |

A request line may omit `root` for `flush` (defaults to all roots). Unknown commands, malformed JSON, non-UTF-8 lines, empty lines and lines longer than 64 KiB get a `bad_request` error response and the connection is closed.

---

## 9. Interactive TUI (`--interactive`)

```bash
seek --interactive
seek --interactive --ext php,ts --ignore-case "auth"
seek --interactive --file Controller ~/Projects/sora
```

Requirements: stdin and stdout must be terminals and `TERM` must be set to something other than empty or `dumb`. Otherwise: `error: --interactive requires an interactive terminal (stdin and stdout must be TTYs)` or `error: --interactive requires TERM to be set to a supported terminal (not empty or 'dumb')`, exit 2. `--mode` and `--json` cannot be combined with `--interactive`.

The CLI seeds the initial TUI state: the query, the paths, and the flags `--file`, `--dir`, `--fuzzy`, `--regex`, `--ignore-case`, `--ext`, `--hidden`, `--no-ignore`, `--include-sensitive`, `--follow`, `--global`, `--max-file-size`, `--context` (used for content searches), `--threads` and `--limit`. Inside the TUI the search always uses `--mode auto`; results are capped at 5000 rows. The effective limit is `min(--limit, 5000)` when `--limit` is given; when `--limit` is unset or `0`, it is 5000 for content/file/dir targets and 100 for fuzzy targets (the CLI fuzzy default, also applied when cycling into fuzzy with `Ctrl+F`). JSON is never used inside the TUI. Colors are used unless `NO_COLOR` is present in the environment, in which case all colors are disabled and styling falls back to text attributes (bold, reverse, underline) and the `▸` selection marker. The TUI exits 0 on quit and always restores the terminal (including on panic and after an editor session).

### 9.1 Layout

- **Header:** the query input (`> query█`) or an active prompt (`ext> php,ts█`). Long input is windowed horizontally around the cursor with a leading `…` when the head is scrolled out (display-width aware, so wide CJK characters count as two columns). The ext prompt shows the hint `⏎ apply · Esc cancel` on the right when the terminal is wide enough; in narrow terminals the hint is hidden.
- **Body:** result list on the left (45 %) and preview pane on the right (55 %). The preview pane is drawn only when the terminal is at least 80 columns wide and the preview is enabled; below 80 columns it is hidden, and `Tab` does not toggle it (see §9.2). Narrower than 6 columns results fall back to single truncated lines.
- **Error banner:** when the status is an error but results are still present (for example an editor failed to launch), the error message is rendered as an escaped, wrapped banner of up to 3 lines above the body. When there are no results, the error is rendered in the body empty-state instead. An error never blanks the previous run's strategy/elapsed in the status bar.
- **Results:** each row starts with a 2-column selection marker (`▸ ` when selected, two spaces otherwise); the selected row also gets reverse video padded to the full pane width. Content rows show `{path}:{line}:{col}:{snippet}`:
  - Long paths are left-elided at a `/` boundary, keeping `…/` + tail or `…basename`.
  - When path, `:line:col:` and snippet do not fit on one line, the row uses two lines: `{elided_path}:{line}:{col}:` and an indented snippet windowed around the match (with `…` where text was cut).
  - Matched text is bold + underlined (red when colors are enabled). Fuzzy matched characters are bold + underlined (yellow when colors are enabled); directory rows end with `/`.
- **Status bar:** left-to-right order is `{count} | [N warnings (F2)] | [error: …] | [!include-sensitive] | [notice] | {strategy | [searching…] | ready} | [elapsed] | target | [in: <dir> (Ctrl+B back)] | [ctx/limit/threads/max-size] | flags | F1 help`.
  - `{count}` is `{N} result(s)`, with ` (limit reached)` appended when the last summary's `limit_reached` is true (a result was actually suppressed by `--limit`).
  - `[N warnings (F2)]` appears when warnings were collected; `[error: …]` shows the first line of a transient error; `[!include-sensitive]` appears when the CLI seeded `--include-sensitive`; `[notice]` is a transient one-key message (for example the preview width hint).
  - Strategy is `ready` when idle, `[searching…]` while debouncing/searching, or the last summary's strategy plus elapsed time. `in: <dir> (Ctrl+B back)` is shown only when the local scope differs from the default `.`.
  - `[ctx/limit/threads/max-size]` shows only non-default CLI-seeded values (for example `ctx=3 limit=250 threads=4 max-size=8M`).
  - `flags` lists `ci`, `regex`, `ext=…`, `hidden`, `no-ignore`, `follow`, `global` (or `flags: none`); `ext=` is omitted when the target is `dir` because `--dir` ignores extensions.
  - Fitting: on narrow terminals the flags list is middle-ellipsized first, then lower-priority parts are dropped (flags, elapsed, seeded options, target, scope, strategy, help hint, sensitive marker, count, warnings, error, notice), and remaining text is ellipsized from the tail.
- **Overlays:** the help (`F1`) and warnings (`F2`) overlays are centered bordered popups (up to 84×28 cells, cleared behind them) with a footer showing position and key hints; both scroll (see §9.2). The help overlay renders on top of the warnings overlay if both are open.
- **Colors:** when `NO_COLOR` is present in the environment (any value, including empty), no foreground/background colors are emitted anywhere in the TUI; bold/reverse/underline attributes, the `▸` marker and the selected-row reverse padding remain. Otherwise paths are cyan bold, positions green bold, matches red bold underline, fuzzy matches yellow bold underline, errors light red bold, warnings yellow bold, and secondary text gray.

### 9.2 Keybindings

| Key | Action |
| --- | --- |
| Printable characters, Backspace, Delete, Left, Right, Home, End | Edit the query (search restarts after a 120 ms debounce; clearing the query clears results) |
| Paste (bracketed paste) | Insert pasted text into the query or active prompt: newlines/CR become a single space, other control characters are dropped; ignored while an overlay is open |
| Esc | Close an open overlay; cancel an active prompt; otherwise clear the query if non-empty (inert when the query is empty) |
| Enter | In the ext prompt: apply the comma/whitespace-separated extension list (leading `.` stripped, lowercased, deduplicated; empty input clears the list). On a content, file or fuzzy-file row: open the file in the editor at the matched line/column. On a directory (or fuzzy directory) row: scope the search to that directory (leaving global mode; the previous local scope is saved for `Ctrl+B`) |
| Tab | Toggle the preview pane. Below 80 columns it does not toggle and flashes the notice `preview needs ≥80 cols (widen the terminal)` until the next key |
| ↑ / Ctrl+P, ↓ / Ctrl+N | Move selection (preview loads after an 80 ms debounce) |
| PgUp / Ctrl+U, PgDn / Ctrl+D | Move 15 rows |
| Ctrl+F | Cycle target: content → file → dir → fuzzy → content (turning regex off when fuzzy is selected). Cycling into fuzzy uses the default fuzzy limit of 100 unless `--limit` was given (an explicit limit is kept, capped at 5000) |
| Ctrl+R | Toggle regex; when the target is fuzzy it switches to content with regex on |
| Ctrl+T | Toggle ignore-case |
| Ctrl+G | Toggle global scope (all enrolled roots); the local scope is restored when turned off |
| Ctrl+B | Go back to the previous local scope from the scope history, or to the CLI base scope when the history is empty; also leaves global mode. Other filters are untouched |
| Ctrl+E | Edit the extension filter (`ext> php,ts`, pre-filled with the current list), Enter applies, Esc cancels |
| Ctrl+K | Toggle hidden files |
| Ctrl+O | Refresh: re-run the search and pick up new index generations |
| Ctrl+W | Reset all filters and the search scope (paths) to the initial values from the command line; the query text is kept and the search re-runs |
| F1 | Toggle the help overlay |
| F2 | Toggle the warnings overlay (collected per-file warnings for the current search) |
| Ctrl+C | Quit (cancels the running search and restores the terminal) |

Overlay keys:

- **Help overlay (F1):** `↑`/`↓` scroll one entry, `PgUp`/`PgDn` scroll 5 entries, `Esc` and `F1` close it, `Ctrl+C` quits. All other keys (including `F2` and paste) are swallowed while it is open.
- **Warnings overlay (F2):** `↑`/`↓` scroll one warning, `PgUp`/`PgDn` scroll 5 warnings, `Esc` and `F2` close it, `F1` toggles help on top, `Ctrl+C` quits. All other keys (including paste) are swallowed while it is open.

### 9.3 Preview pane

- **Files:** the file is read up to 256 KiB and 10,000 lines; the matching line is highlighted with reverse video and its match ranges are emphasized; when the highlighted line is wider than the pane it is windowed around the first match with `…` at the cut ends. Tabs are expanded to 4 spaces; all text is escaped before rendering. The preview title left-elides long paths while keeping the basename and the `(N lines[, truncated])` suffix; when the file was cut, a `… (truncated)` line is shown at the bottom of the pane.
- **Directories:** up to 200 entry names, sorted. The title shows `(N entries[, truncated])`; when the list hits the 200-entry cap the pane shows a `… (truncated)` marker line at the bottom.
- **Binary files:** `Binary file (<size> bytes) — preview unavailable`.
- Preview rendering also respects `NO_COLOR`: highlighted lines and matches keep reverse/bold/underline attributes but emit no colors.

### 9.4 Editor integration

`Enter` on a file row suspends the TUI and launches an editor, then restores the TUI and reloads the preview. Resolution:

1. Program: the first whitespace-separated token of `$VISUAL`, else of `$EDITOR` (extra tokens are kept as leading arguments, e.g. `EDITOR="code --wait"`). A value that is empty/whitespace is skipped.
2. Line/column syntax by program basename (case-insensitive, `.exe` stripped):

| Editor basename | Arguments |
| --- | --- |
| `vim`, `vi`, `nvim`, `nano`, `micro` | `[extra args] +{line} {file}` (line omitted if unknown) |
| `emacs` | `[extra args] +{line}:{col} {file}` (or `+{line} {file}` without a column) |
| `hx`, `helix`, `subl`, `zed`, `zeditor` | `[extra args] {file}:{line}:{col}` (shorter suffixes when line/column unknown) |
| `code`, `cursor`, `codium` | `[extra args] --goto {file}:{line}:{col}` when a line is known, else `{file}` |
| anything else | `[extra args] {file}` |

3. With neither `$VISUAL` nor `$EDITOR`: macOS `open -t {file}`, Linux `xdg-open {file}`, Windows `cmd /C start "" {file}`.

Line/column are only known for content matches; file-name and fuzzy hits open at the file only.

---

## 10. Environment variables

| Variable | Used by | Effect |
| --- | --- | --- |
| `SEEK_DATA_DIR` | all commands, daemon | Overrides the data directory (registry, indexes, locks, daemon files). Must be an **absolute** path; a relative value is rejected with `error: SEEK_DATA_DIR must be an absolute path: '<value>'` and exit 2. When unset or empty, the platform data directory is used: macOS `~/Library/Application Support/seek`, Linux `$XDG_DATA_HOME/seek` or `~/.local/share/seek`, Windows `%LOCALAPPDATA%\seek`. The daemon inherits the environment, so `SEEK_DATA_DIR` applies to it too. |
| `NO_COLOR` | search output, TUI | When set (to any value, including an empty value), automatic color is disabled. In the TUI, no colors are emitted but attribute highlighting (bold/reverse/underline) and the `▸` selection marker remain. Explicit `--color always` still colors CLI output. `--json` never colors. |
| `TERM` | search output, TUI | `TERM=dumb` (or unset) disables automatic color; the TUI refuses to start when `TERM` is unset, empty or `dumb`. |
| `SEEK_DAEMON_IDLE_SECS` | daemon | Idle-shutdown timeout in seconds. Default `1800`; `0` disables idle shutdown. |
| `VISUAL`, `EDITOR` | TUI | Editor used to open a result (`VISUAL` wins). |

---

## 11. `seek --help`

Verbatim output of `seek --help` for 0.1.0 (trailing whitespace on blank lines trimmed):

```text
Fast local developer search: fresh scans, persistent indexes, daemon and TUI

Usage: seek [OPTIONS] [QUERY] [PATH]...
       seek <COMMAND>

Commands:
  index   Build and manage persistent indexes for enrolled roots
  daemon  Control the background index daemon
  help    Print this message or the help of the given subcommand(s)

Arguments:
  [QUERY]
          Text or regex pattern to search for

  [PATH]...
          Files or directories to search (default: current directory)

Options:
      --regex
          Treat QUERY as a regular expression

      --file
          Match file names instead of file contents

      --dir
          Match directory names instead of file contents

      --fuzzy
          Fuzzy-match paths (combine with --file for basenames or --dir for directory names)

  -i, --ignore-case
          Case-insensitive matching (ASCII-only folding for literal content)

      --ext <LIST>
          Only search files with these extensions (comma-separated, repeatable; e.g. php,ts)

  -m, --limit <N>
          Stop after N results (0 = unlimited; fuzzy defaults to 100)

  -C, --context <N>
          Show N lines of context around content matches

          [default: 0]

  -H, --hidden
          Include hidden files and directories

      --no-ignore
          Do not respect ignore files (.gitignore, .ignore, .seekignore) or default-skip directories

      --include-sensitive
          Disable the sensitive-path denylist (searches .env*, *.pem, id_rsa*, .ssh/, ...; prints a
          warning)

      --follow
          Follow symbolic links

      --max-file-size <SIZE>
          Skip files larger than SIZE (e.g. 1024, 4K, 4M, 1G; 0 = unlimited)

          [default: 4M]

  -j, --threads <N>
          Number of worker threads (0 = auto)

          [default: 0]

      --mode <MODE>
          Execution strategy: scan, indexed, or auto

          Possible values:
          - scan:    Direct filesystem scan
          - indexed: Strict snapshot from a valid index
          - auto:    Index when valid, reconciled with a live scan

          [default: auto]

      --global
          Search across all enrolled roots (global scope)

      --json
          Emit newline-delimited JSON records on stdout

      --stats
          Print search statistics (stderr in text mode; a "stats" object in JSON mode)

      --color <WHEN>
          Colorize output: auto, always, or never

          Possible values:
          - auto:   Color when stdout is a terminal (and NO_COLOR is unset, TERM != dumb)
          - always: Always color (never in JSON mode)
          - never:  Never color

          [default: auto]

      --no-color
          Disable colored output (alias for --color never)

      --interactive
          Open the interactive terminal UI

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version

Use 'seek -- <QUERY> [PATH]...' to search for the literal words 'index' or 'daemon'.
Examples:
  seek needle .
  seek --file Controller --ext php,ts
  seek -- index .
  seek index add .
  seek --mode indexed needle .
```

Subcommand help (`seek <command> --help`):

```text
$ seek index --help
Build and manage persistent indexes for enrolled roots

Usage: seek index <COMMAND>

Commands:
  add      Enroll and index one or more directories
  list     List enrolled roots and their index status
  status   Show detailed index status and metadata drift for one or all roots
  rebuild  Rebuild indexes from current filesystem contents
  remove   Remove one or more enrolled roots and delete their index data
  clear    Remove every enrolled root
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help

$ seek index add --help
Enroll and index one or more directories

Usage: seek index add [OPTIONS] <PATH>...

Arguments:
  <PATH>...  Directories to enroll and index

Options:
      --hidden                Include hidden files and directories in the index
      --no-ignore             Do not respect ignore files or default-skip directories while indexing
      --include-sensitive     Index paths normally excluded as sensitive (.env*, *.pem, id_rsa*,
                              .ssh/, ...)
      --follow                Follow symbolic links while indexing
      --max-file-size <SIZE>  Skip files larger than SIZE when indexing (e.g. 1024, 4K, 4M, 1G; 0 =
                              unlimited) [default: 4M]
      --threads <N>           Number of worker threads (0 = auto) [default: 0]
  -h, --help                  Print help

$ seek index list --help
List enrolled roots and their index status

Usage: seek index list [OPTIONS]

Options:
      --json  Emit JSON
  -h, --help  Print help

$ seek index status --help
Show detailed index status and metadata drift for one or all roots

Usage: seek index status [OPTIONS] [PATH]

Arguments:
  [PATH]  Path, root id, or unique root name (default: all roots)

Options:
      --json  Emit JSON
  -h, --help  Print help

$ seek index rebuild --help
Rebuild indexes from current filesystem contents

Usage: seek index rebuild [OPTIONS] [PATH]

Arguments:
  [PATH]  Path inside an enrolled root (default: all roots)

Options:
      --hidden                Include hidden files and directories in the index
      --no-ignore             Do not respect ignore files or default-skip directories while indexing
      --include-sensitive     Index paths normally excluded as sensitive (.env*, *.pem, id_rsa*,
                              .ssh/, ...)
      --follow                Follow symbolic links while indexing
      --max-file-size <SIZE>  Skip files larger than SIZE when indexing (e.g. 1024, 4K, 4M, 1G; 0 =
                              unlimited) [default: 4M]
      --threads <N>           Number of worker threads (0 = auto) [default: 0]
  -h, --help                  Print help

$ seek index remove --help
Remove one or more enrolled roots and delete their index data

Usage: seek index remove [OPTIONS] <PATH>...

Arguments:
  <PATH>...  Root path, root id, or unique root name

Options:
      --yes   Skip the confirmation prompt (required when stdin is not a terminal)
  -h, --help  Print help

$ seek index clear --help
Remove every enrolled root

Usage: seek index clear [OPTIONS]

Options:
      --yes   Skip the confirmation prompt (required when stdin is not a terminal)
  -h, --help  Print help

$ seek daemon --help
Control the background index daemon

Usage: seek daemon <COMMAND>

Commands:
  start   Start the background index daemon (idempotent)
  status  Show daemon status and per-root state
  stop    Stop the background daemon
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help

$ seek daemon status --help
Show daemon status and per-root state

Usage: seek daemon status [OPTIONS]

Options:
      --json  Emit JSON (`StatusPayload`)
  -h, --help  Print help

$ seek daemon start --help
Start the background index daemon (idempotent)

Usage: seek daemon start

Options:
  -h, --help  Print help

$ seek daemon stop --help
Stop the background daemon

Usage: seek daemon stop

Options:
  -h, --help  Print help
```

`seek daemon run` is a hidden internal entry (not listed in `seek daemon --help`; `seek daemon run --help` prints `Run the daemon in the foreground (internal; hidden)`). It is the foreground process started by `daemon start`.

---

## 12. Examples

```bash
# Literal content search from the current directory
seek "TicketController"

# Search another directory, or several
seek "authenticate" ~/Projects/sora
seek "authenticate" src tests

# Names, extensions, case, regex
seek --file controller
seek --dir Controllers
seek "middleware" --ext php,ts
seek "TODO" --ignore-case
seek --regex "TODO|FIXME"
seek --regex --ignore-case "^route::(get|post)\(" --ext php

# Fuzzy paths (default limit 100; ranked)
seek --fuzzy usrcontrlr
seek --fuzzy usrcontrlr --file
seek --fuzzy usrcontrlr --dir

# Output and integration
seek "UserController" --json
seek "UserController" --limit 20
seek "UserController" --context 3
seek "UserController" --stats
seek "UserController" --color never | head -5

# Modes
seek "authenticate" --mode scan
seek "authenticate" --mode indexed ~/Projects/sora
seek "authenticate" --mode auto ~/Projects/sora     # default

# Escape dashes
seek -- "-needle" .
seek -- index .                                      # search for the word "index"

# Index lifecycle
seek index add ~/Projects/sora
seek index add ~/Projects/sora --hidden --max-file-size 8M
seek index list
seek index status ~/Projects/sora
seek index rebuild ~/Projects/sora --hidden          # policy flags are required to keep a non-default policy
seek index remove ~/Projects/sora                    # asks for confirmation; --yes in scripts
seek index clear --yes

# Global scope over every enrolled root
seek --global "authenticate"
seek --global --file Controller
seek --global "authenticate" --mode indexed

# Daemon (Unix only in 0.1.0)
seek daemon start
seek daemon status
seek daemon status --json
seek daemon stop

# Interactive
seek --interactive
seek --interactive --file Controller --ext php,ts
```
