# Index format & algorithms

Technical reference for Seek's persistent index: where it lives, the byte layout of every file, the trigram algorithm, how generations are published and recovered, how policy compatibility is decided, and how the index stays fresh (`--mode auto`, `index status` drift, and the daemon's incremental updates).

It is derived from [architecture.md](architecture.md) §5–§6 and §8 and verified against `src/storage/` (`files/`, `trigrams/`, `generation/`, `lock.rs`, `registry.rs`), `src/indexer/` (`build.rs`, `reconcile.rs`, `scope.rs`, `commands/`), `src/search/` (`trigram.rs`, `plan.rs`, `indexed/`) and `src/policy/` for 0.1.0. All multi-byte integers are **little-endian**. Sizes and offsets are in bytes. "rel path" always means root-relative, `/`-separated bytes with no leading `./` (raw OS bytes on Unix, UTF-8 with `/` on Windows).

---

## 1. Data directory layout

```text
<data_dir>/
├── roots.json                           registry (0600, tmp+fsync+rename)
├── roots/
│   └── <root_id>/                       one directory per enrolled root
│       ├── current                      "7\n" — active generation (tmp+fsync+rename)
│       ├── gen-0000000007/              published generation, immutable
│       │   ├── meta.json                GenerationMeta
│       │   ├── files.bin                FilesTable
│       │   └── trigrams.bin             TrigramIndex
│       ├── gen-0000000008.tmp/          in-progress build (removed on recovery)
│       └── gen-0000000006/              previous generation, kept for concurrent readers
├── locks/
│   ├── roots.lock                       registry writer lock
│   └── root-<root_id>.lock              per-root writer lock
└── daemon/                              Unix only, 0700
    ├── daemon.lock                      singleton lock (held while running)
    ├── daemon.start.lock                serializes concurrent `daemon start` invocations
    ├── daemon.pid                       "{pid}\n"
    ├── daemon.log                       tracing output of the daemon
    ├── state.json                       heartbeat read by search summaries
    └── seek.sock                        NDJSON IPC socket (0600)
```

- `root_id` is 16 lowercase hex characters (see [§2](#2-rootid)).
- Directories are 0700 and all files are 0600 on Unix (see [security.md](security.md#2-what-the-index-stores-and-where)).
- `current` is the **only** source of truth for the active generation. Nothing else in the directory is trusted until it is referenced from `current` and validated.
- The data directory is `SEEK_DATA_DIR` if set, otherwise the platform data directory + `/seek` (macOS `~/Library/Application Support/seek`, Linux `$XDG_DATA_HOME/seek` or `~/.local/share/seek`, Windows `%LOCALAPPDATA%\seek`). `SEEK_DATA_DIR` must be an **absolute** path; a relative value is rejected with `error: SEEK_DATA_DIR must be an absolute path: '<value>'` (exit 2).
- Nothing is stored outside the data directory.

### 1.1 Names and prefixes

| Name | Format | Example |
| --- | --- | --- |
| Published generation directory | `gen-` + 10 zero-padded decimal digits | `gen-0000000007` |
| Temporary generation directory | `gen-` + 10 digits + `.tmp` | `gen-0000000008.tmp` |
| Atomic-write sibling | `<file>.tmp` | `current.tmp`, `roots.json.tmp` |

A `gen-*` entry whose name is not exactly `gen-` + 10 digits is ignored by generation discovery and left alone by GC (except `gen-*.tmp` entries, which GC removes).

---

## 2. `RootId`

`RootId` is the first 8 bytes of `blake3(canonical_path_bytes)` (`src/storage/mod.rs::RootId::from_path`), where the input bytes are the OS-encoded bytes of the **canonical** root path.

- Hex form: 16 lowercase hex characters, e.g. `3f9c2a1b7d4e5f60`.
- Deterministic for a given path: re-enrolling the same canonical directory yields the same id.
- Paths are canonicalized (`std::fs::canonicalize`) before the id is computed, so symlinked spellings of the same directory collapse to one root.
- It is an identifier, not a security hash: no secret, no collision resistance requirement beyond 64 bits for a per-user registry.
- Selectors accept the hex form; `Registry::resolve_selector` tries it first.

---

## 3. `roots.json`

The enrolled-root registry. Missing file = empty registry (no error). Written atomically under the registry lock.

```json
{
  "schema_version": 1,
  "roots": [
    {
      "id": "3f9c2a1b7d4e5f60",
      "path": "/Users/x/Projects/sora",
      "name": "sora",
      "added_at_unix_ms": 1797777777000
    }
  ]
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `schema_version` | u32 | Must equal `SCHEMA_VERSION` (1). Any other value is an error on load. |
| `roots` | array | Enrolled roots; order of enrollment. Consumers that need a stable order sort by `path`. |
| `id` | string | 16-hex `RootId`; must parse. |
| `path` | string | Absolute canonical directory path; must be non-empty. |
| `name` | string | Basename of the path; used for display and for unique-name selectors. |
| `added_at_unix_ms` | u64 | Enrollment time (Unix milliseconds). |

Invariants enforced by `index add`: roots are disjoint — a new root must not equal, be inside, or contain an existing root (`Registry::conflict_with`). A root is registered only after its first generation has been published.

---

## 4. `meta.json` (`GenerationMeta`)

Written last during a build, after `files.bin` and `trigrams.bin` are complete and fsynced.

```json
{
  "schema_version": 1,
  "root_id": "3f9c2a1b7d4e5f60",
  "root_path": "/Users/x/Projects/sora",
  "generation": 7,
  "built_at_unix_ms": 1797777900123,
  "built_at_unix_ns": 1797777900123456789,
  "build_duration_ms": 1830,
  "built_by": "cli",
  "doc_count": 4210,
  "dir_count": 512,
  "total_bytes": 43123456,
  "trigram_count": 187332,
  "posting_count": 8912345,
  "files_bytes": 421888,
  "trigrams_bytes": 18665472,
  "policy": {
    "hidden": false,
    "no_ignore": false,
    "include_sensitive": false,
    "follow_links": false,
    "max_file_size": 4194304
  }
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `schema_version` | u32 | `SCHEMA_VERSION` (1). Mismatch ⇒ `Incompatible`, not `Corrupt`. |
| `root_id` | string | Must equal the requested root id. |
| `root_path` | string | Canonical absolute root path at build time. |
| `generation` | u64 | Must equal the number in the directory name and in `current`. |
| `built_at_unix_ms` / `built_at_unix_ns` | u64 | Build time; the ns value is used for the racy window ([§10](#10-reconcile)). |
| `build_duration_ms` | u64 | Wall time of the build in milliseconds. |
| `built_by` | string | `"cli"` for `index add`/`index rebuild`, `"daemon"` for daemon flushes (tests use other values). |
| `doc_count` / `dir_count` | u64 | Must match `files.bin`. |
| `total_bytes` | u64 | Sum of sizes of indexed documents (from the metadata walk). |
| `trigram_count` | u64 | Distinct trigram keys (entries in `trigrams.bin`). |
| `posting_count` | u64 | Total posting entries (sum of posting-list lengths). |
| `files_bytes` / `trigrams_bytes` | u64 | Exact file lengths; a length mismatch is corruption. |
| `policy` | object | `IndexPolicy`: `hidden`, `no_ignore`, `include_sensitive`, `follow_links` (bool), `max_file_size` (u64, `0` = unlimited). See [§9](#9-policy-compatibility-strict-indexed). |

**No content hashes are stored.** Change detection uses `(size, mtime_ns)` against the stored metadata plus the racy window (§10). Correctness of results never depends on the hash: every index-derived match is verified against current file bytes ([§8](#8-query-path-candidates-intersection-and-verification)).

---

## 5. `files.bin` — the path and metadata table

Implemented in `src/storage/files/` (`table.rs`, `parse.rs`, `write.rs`). Magic `SEEKFIL1`, version 1.

### 5.1 Byte layout

```text
[0..64)  Header
[64..path_index_off)                     path blob
[path_index_off..meta_off)               path index: [u32; doc_count + dir_count + 1]
[meta_off..total_len)                    doc meta:   [DocMeta; doc_count]  (24 bytes each)
```

Header:

| Offset | Size | Type | Field | Value / meaning |
| --- | --- | --- | --- | --- |
| 0 | 8 | `[u8; 8]` | magic | `SEEKFIL1` |
| 8 | 4 | u32 | version | `1` |
| 12 | 4 | u32 | `doc_count` | Number of documents (files). Doc ids are `0..doc_count`. |
| 16 | 4 | u32 | `dir_count` | Number of directories. Dir ids are `0..dir_count` and map to path-index entry `doc_count + dir_id`. |
| 20 | 4 | u32 | flags | `0`. Nonzero is rejected. |
| 24 | 8 | u64 | `path_blob_off` | `64` |
| 32 | 8 | u64 | `path_index_off` | `64 + blob length` |
| 40 | 8 | u64 | `meta_off` | `path_index_off + 4 × (doc_count + dir_count + 1)` |
| 48 | 8 | u64 | `total_len` | Must equal the file length: `meta_off + 24 × doc_count` |
| 56 | 8 | u64 | reserved | `0`. Nonzero is rejected. |

**Path blob.** All paths concatenated without separators: first the documents in ascending `rel_path` byte order, then the directories in ascending `rel_path` byte order. Paths are raw OS bytes on Unix and UTF-8 on Windows; `/` separates components.

**Path index.** `doc_count + dir_count + 1` little-endian `u32` values: cumulative end offsets **relative to `path_blob_off`** (so entry 0 is `0`). Entry `i` covers paths `i-1`; for `doc_id < doc_count`, the path bytes are `blob[off[doc]..off[doc+1]]`, and for `dir_id`, `blob[off[doc_count+dir]..off[doc_count+dir+1]]`.

**Doc meta.** One 24-byte record per document, in doc-id order (`doc_count` records; directories have no metadata record):

| Offset | Size | Type | Field | Meaning |
| --- | --- | --- | --- | --- |
| 0 | 8 | u64 | size | File size in bytes at index time |
| 8 | 8 | i64 | `mtime_ns` | Modification time, nanoseconds since the Unix epoch (0 when unavailable or pre-1970; clamped to ≥ 0 on write) |
| 16 | 4 | u32 | flags | Bit 0 (`0x1`): `has_trigrams` — the document is present in `trigrams.bin`. Bits 1–31 are undefined and rejected on load. |
| 20 | 4 | u32 | reserved | `0` |

### 5.2 Validation on load

`FilesTable::load` / `FilesTable::from_bytes` parses the whole file into memory and rejects (as `IndexCorrupt`) any of:

- file shorter than 64 bytes, bad magic, version ≠ 1;
- header `flags` ≠ 0, or header `reserved` ≠ 0;
- `path_blob_off` ≠ 64, `total_len` ≠ actual file length;
- `path_index_off < path_blob_off`, `meta_off` not exactly after the path index, or `total_len` not matching the layout;
- any header count/offset arithmetic that overflows `u64`/`usize`, or a computed index/meta region that does not fit in the file (counts are checked against the file length **before** any allocation, so a malformed header cannot cause a panic or an oversized allocation);
- path index not starting at 0, last offset ≠ blob length, or offsets not strictly increasing (empty paths are therefore impossible);
- any stored path that is not a valid relative path: empty, absolute (leading `/`), or containing an empty component, `.` or `..`;
- documents not strictly sorted by path bytes, or directories not strictly sorted;
- nonzero reserved field or unknown flag bits in a doc meta record.

At the generation level ([§7](#7-generation-lifecycle-publish-gc-recovery-locking)), `files.bin`'s length, `doc_count` and `dir_count` must also match `meta.json`.

### 5.3 Reading model

- The whole table (paths, offsets, doc metadata) is loaded into memory on open. No memory mapping.
- `doc_path(u32)`, `dir_path(u32)`, `meta(u32)` provide access by id.
- `lookup_doc(&[u8]) -> Option<u32>` (and `lookup_dir`) binary-search the path arrays.
- `doc_range_for_scope_bytes(scope)` returns a doc-id range covering `scope` and everything below `scope/` by two binary searches (`scope` and the prefix successor). The range may include a few lexicographic neighbours — for example a sibling `src-old/x` when the scope is `src` — so callers confirm each candidate with `Scope::contains_path`.
- `dir_range_for_scope_bytes(scope)` returns the exact contiguous dir-id range of directories strictly below `scope/`; for an empty scope it is every directory (the search root itself is never stored, mirroring the walker's depth-0 rule).
- Empty files and 1–2 byte files are documents with `has_trigrams = false`.

---

## 6. `trigrams.bin` — sorted sparse index with delta-varint postings

Implemented in `src/storage/trigrams/` (`builder.rs`, `reader.rs`, `varint.rs`). Magic `SEEKTRG1`, version 1.

### 6.1 Byte layout

```text
[0..64)                                  Header
[64..2120)                               directory: [u64; 257]
[2120..keys_off+4*entry_count)           keys:      [u32; entry_count]   ascending
[..offs_off)                             offsets:   [u64; entry_count + 1]
[..postings_off)                         zero padding to an 8-byte boundary
[postings_off..file_len)                 postings:  concatenated per-key posting lists
```

Header:

| Offset | Size | Type | Field | Value / meaning |
| --- | --- | --- | --- | --- |
| 0 | 8 | `[u8; 8]` | magic | `SEEKTRG1` |
| 8 | 4 | u32 | version | `1` |
| 12 | 4 | u32 | reserved | `0` |
| 16 | 8 | u64 | `entry_count` | Number of distinct trigram keys |
| 24 | 8 | u64 | `posting_count` | Total number of doc ids over all posting lists |
| 32 | 8 | u64 | `dir_off` | `64` |
| 40 | 8 | u64 | `keys_off` | `2120` (= 64 + 257 × 8) |
| 48 | 8 | u64 | `offs_off` | `keys_off + 4 × entry_count` |
| 56 | 8 | u64 | `postings_off` | `align8(offs_off + 8 × (entry_count + 1))` |

**Directory** — `[u64; 257]`, one entry per possible top byte of a trigram key plus a sentinel. `directory[b]` is the index of the first key whose top byte (`key >> 16`) is `≥ b`. Therefore `directory[0] == 0`, `directory[256] == entry_count`, the directory is monotonic non-decreasing, and the keys with top byte `b` are exactly `[directory[b], directory[b+1])`.

**Keys** — `[u32; entry_count]`, strictly ascending, every key `< 2^24` (a key is three content bytes packed big-endian: `(b0 << 16) | (b1 << 8) | b2`).

**Offsets** — `[u64; entry_count + 1]`, absolute file offsets. The posting list for entry `i` occupies `[offsets[i], offsets[i+1])`; `offsets[entry_count]` equals the file length. Offsets are non-decreasing (a key always has at least one posting, so in practice increasing).

**Padding** — zero bytes from the end of the offsets table to `postings_off` (at most 7 bytes).

**Postings** — for each entry in key order: the ascending doc ids that contain the trigram, encoded as ULEB128 deltas: the first value is the doc id itself, each subsequent value is `doc[k] − doc[k−1]`. Example: doc ids `3, 9, 10, 300` → `03 06 01 92 02` (3; 6; 1; 146 + 2×128 = 290).

### 6.2 Validation on open

`TrigramIndexReader::open(path, Some(meta.trigram_count))` reads the header and the directory once and rejects (as `IndexCorrupt`, reported as corrupt generation):

- file shorter than 64 bytes, bad magic, version ≠ 1, reserved ≠ 0;
- `dir_off` ≠ 64; `keys_off` ≠ 2120;
- `offs_off` not exactly `keys_off + 4 × entry_count` (overflow-checked);
- `postings_off` not exactly `align8(offs_off + 8 × (entry_count + 1))` (overflow-checked), or beyond the end of the file;
- `entry_count` different from the expected count in `meta.json`;
- `directory[0]` ≠ 0, `directory[256]` ≠ `entry_count`, the directory not monotonic, or any entry exceeding `entry_count`.

The generation loader additionally checks the file length against `meta.trigrams_bytes` and `posting_count` against `meta.posting_count`. Every header count/size computation is checked for overflow and bounds before any read or allocation, so a malformed header yields `IndexCorrupt`, never a panic or oversized allocation. Posting ranges are bounds-checked when read (`start ≥ postings_off`, `start ≤ end ≤ file_len`), and varints are decoded with overflow checks.

### 6.3 Lookup

1. The directory is read once at open and kept in memory (2 KiB).
2. For a query trigram `t`: `bucket = t >> 16`; binary-search the keys in `[directory[bucket], directory[bucket+1])` using 4-byte positional reads (`pread` via `FileExt::read_exact_at` on Unix, `seek_read` on Windows) — at most ⌈log₂(bucket size)⌉ probes, typically a handful.
3. If the key is absent, the trigram does not occur in any indexed document.
4. Otherwise read the 16-byte pair `(offsets[i], offsets[i+1])` and then the posting bytes as one positional read. No memory mapping; the file handle is shared and positional reads do not move a cursor.

---

## 7. Generation lifecycle: publish, GC, recovery, locking

Implemented in `src/storage/generation/` (`meta.rs`, `open.rs`, `publish.rs`), `src/storage/lock.rs`, `src/storage/mod.rs`.

### 7.1 Opening (`Generation::open_current`)

1. Read `roots/<id>/current`; trim whitespace; parse as `u64`. Missing file ⇒ `OpenOutcome::Missing`; unparsable ⇒ `Corrupt`.
2. `Generation::load(root_dir, generation, root_id)`:
   - the `gen-NNNNNNNNNN` directory must exist;
   - `meta.json` must exist and parse; `schema_version` ≠ 1 ⇒ `Incompatible { found, expected }`;
   - `meta.root_id` and `meta.generation` must match the requested root and generation;
   - `files.bin` length must equal `meta.files_bytes`, must parse (`FilesTable::load`), and `doc_count`/`dir_count` must match `meta`;
   - `trigrams.bin` length must equal `meta.trigrams_bytes`, must open with `expected = meta.trigram_count`, and `posting_count` must match `meta`.
3. If loading yields `Corrupt` and `current` has changed since step 1 (a concurrent publish garbage-collected the generation between reading the pointer and opening its files), re-read `current` once and retry with the new generation. If `current` disappeared, return `Missing`.

Readers never take locks. Any failure is reported as an `OpenOutcome`; the caller decides (`--mode indexed` errors, `--mode auto` falls back to scan, `index status` reports the state, the daemon rebuilds).

### 7.2 Building (`src/indexer/build.rs`)

The caller holds the root writer lock and supplies the target generation number (`next_generation` = `max(current, highest gen-* directory) + 1`; an unparseable or missing `current` counts as 0 for this calculation, so a corrupt pointer never blocks a rebuild).

**Phase A — metadata walk (parallel).** `scanner::walk_builder(root, policy.filter_config(threads))`: the same filter configuration as a scan, except the extension list is always empty for indexing. Collects `(rel_path, size, mtime_ns)` for every regular file and the rel path of every directory (the root itself is not stored). Both lists are sorted by `rel_path` bytes and deduplicated. Files that fail the pre-open filters (hidden, ignored, default-skip, sensitive, symlink, too large, non-regular) are not documents. Skipped counts come from the walk counters plus metadata errors.

**Phase B — content extraction (bounded).** A dedicated rayon pool of `threads` workers reads documents in parallel. Per document: `read_candidate` (stat, size re-check while reading at most `max_file_size + 1` bytes, NUL probe of the first 8192 bytes), then `extract_trigrams`. Results `(doc_id, trigrams, bytes, skip_reason)` are sent through a bounded channel (capacity `max(2 × threads, 2)`). A single aggregator thread holds a reorder map (`BTreeMap<doc_id, _>`) and consumes results in strictly increasing doc-id order, calling `TrigramIndexBuilder::add_doc(doc_id, sorted_unique_trigrams)` — doc ids are therefore added in ascending order, which is what makes delta encoding valid, and memory is bounded to the posting map plus the channel window. A document that cannot be read (binary, too large, unreadable) still gets a `files.bin` record with `has_trigrams = false` and its metadata; its trigrams are empty and it is never a content candidate.

**Phase C — write and publish.** `FilesTable::write` (`files.bin`, fsynced), `TrigramIndexBuilder::finish` (`trigrams.bin`, fsynced), `meta.json` last (fsynced), then the publish sequence below. On any error the temporary directory is removed and the previous `current` is untouched.

**Determinism.** For the same tree and policy the resulting `files.bin` and `trigrams.bin` are byte-identical: docs and dirs are sorted by path bytes, doc ids are dense positions, keys are sorted, posting order is doc-id order, and no timestamps or random values appear inside the binary files (`meta.json` carries the build time).

### 7.3 Publish protocol

Called with the root writer lock held:

1. `begin_tmp`: ensure `roots/<id>/` exists (0700), remove any stale `*.tmp` entries in it (recovery from crashed builds), create `gen-NNNNNNNNNN.tmp/` (0700).
2. Write `files.bin` and `trigrams.bin` (0600, each fsynced by its writer), then `meta.json` (0600, fsynced), then fsync the temporary directory.
3. `rename(gen-N.tmp, gen-N)` (retried up to 20 × 50 ms on Windows sharing violations), then fsync `roots/<id>/`.
4. Atomically replace `current`: write `current.tmp` containing `"{N}\n"` (fsynced), `rename` over `current`, fsync `roots/<id>/`.
5. GC (below).

If the process dies at any point before step 4 completes, `current` still points at the previous generation; the leftover `.tmp` directory (or an unreferenced `gen-N`) is cleaned up by the next writer's `begin_tmp`/GC. A reader that read the new `current` just before GC and then loses the race to open a file retries once from `current` (§7.1).

### 7.4 Garbage collection

`gc(root_dir, current)` keeps exactly:

- the generation named by `current`, and
- the highest generation number below `current` (the previous generation, so readers that opened it a moment ago keep working);

and removes every other `gen-NNNNNNNNNN` directory and every leftover `gen-*.tmp` entry. Errors are ignored; a failed removal is retried on the next publish. Generation numbers are never reused (`next_generation` takes the maximum of `current` and every existing `gen-*` directory).

### 7.5 Recovery

- **Crashed build:** leaves only `gen-N.tmp`; readers ignore it; the next writer removes it.
- **Corrupt `current` or invalid generation:** `open_current` returns `Corrupt(detail)` or `Incompatible` (missing generation directory ⇒ `Corrupt("generation directory … is missing")`). Readers never repair or delete anything. `seek index rebuild` (or a daemon rebuild) calls `next_generation`, which treats an unparseable or missing `current` pointer as generation 0 and takes the maximum over the existing `gen-NNNNNNNNNN` directories, then publishes `max + 1`; the failed generation is garbage-collected afterwards. Read-only commands keep reporting `corrupt`/`missing` until that rebuild happens.
- **`index remove` / `index clear`:** deletes the whole `roots/<id>/` directory; lock files in `locks/` are kept forever (they are empty and never reused for other roots because they are keyed by root id).
- **Missing published generation:** `Missing` (for example a root directory that was never built, or all generations deleted by hand).

### 7.6 Locks

- Implementation: the standard library file-locking API (`File::try_lock` / `File::unlock`), polled every 25 ms up to a timeout (default 5 s).
- `RootLock` — exclusive lock on `locks/root-<root_id>.lock`; held by `index add`, `index rebuild`, `index remove`, `index clear` (per root) and the daemon's flush for that root. Timeout ⇒ `SeekError::IndexBusy { root, message: "another seek process is updating this index" }` (exit 2, with a hint to stop the daemon).
- `RegistryLock` — exclusive lock on `locks/roots.lock`; held around every read-modify-write of `roots.json` (registry mutations and the registry part of `index add`).
- Lock files are created 0600 and never deleted. Locking is advisory: only cooperating Seek processes respect it.
- Readers (searches, `index list/status`, `Generation::open_current`) take **no** locks.
- The daemon holds an exclusive lock on `daemon/daemon.lock` for its lifetime (singleton).
- Registry writes: load → modify → serialize → `write_atomic(roots.json)` (0600 sibling `roots.json.tmp`, fsync, rename, fsync directory) under the registry lock.

---

## 8. Query path: candidates, intersection, and verification

Implemented in `src/search/trigram.rs`, `src/storage/trigrams/` and `src/search/` (`indexed/content.rs`, `indexed/names.rs`, `indexed/verify.rs`, `execute.rs`, `plan.rs`).

### 8.1 Trigram extraction

- Content bytes are taken **raw**: windows `bytes[i..i+3]` for every `i`, encoded `t = (b[i] << 16) | (b[i+1] << 8) | b[i+2]`. No case folding, no UTF-8 validation, no normalization: bytes `0x80..0xFF` are preserved as they are.
- Windows containing a newline byte `0x0A` are **not** indexed. Queries cannot contain a newline (rejected with exit 2), so no match can depend on such a window, and the index stays slightly smaller.
- Per document the trigrams are sorted and deduplicated, so each posting list is a strictly increasing set of doc ids.
- Query trigrams: the distinct trigrams of the query bytes in ascending order (a query of length `L ≥ 3` has at most `L − 2` of them). A query shorter than 3 bytes is not index-eligible for content search and always scans.
- Case-insensitive and regex queries are never answered from the trigram index (lowercasing would change the byte windows; regex is arbitrary) — they scan directly in every mode.

### 8.2 Intersection (`TrigramIndexReader::candidates`)

1. Deduplicate and sort the query trigrams.
2. For each trigram get its posting byte range (`posting_range`). If any trigram is absent from `keys`, return `Candidates::Empty` immediately — no indexed document can contain the query.
3. Sort the ranges by **byte length ascending** and decode the shortest list first into a `Vec<u32>`. If that list has more than `max_candidates` entries (the caller passes `MAX_CANDIDATES = 4_000_000`), stop and return `Candidates::TooMany { smallest }` — the caller treats the index as not usable for this query and falls back to a direct scan.
4. For each remaining list, stream-decode its varints and merge linearly against the current candidate vector (both are ascending), reusing buffers. If the intersection becomes empty, return `Candidates::Empty`.

Result: `Candidates::Docs(Vec<u32>)` in ascending doc-id order. The cost is proportional to the sum of the posting list sizes read, and lookup is `O(k log n)` positional reads for `k` query trigrams.

### 8.3 Scope and filter re-application

- Content: intersect candidate doc ids with `doc_range_for_scope_bytes(scope)` (scope = the `PATH` argument's subpath inside the enrolled root, or all), then confirm `Scope::contains_path`.
- Apply the query's own filters to each candidate from the **scope root** (`scope_root = enrolled_root/scope.root_rel()`, the explicit `PATH` directory, or its parent for a single-file scope): `--ext` (on the path suffix), `--max-file-size` against the stored size, and the filter built at that scope root (`ScopeFilter` in `search/execute.rs`, wrapping `PathFilter` for directory scopes) so hidden/default-skip/sensitive/ignore checks apply to components *below* the scope root. Ancestors above an explicit `PATH` are never classified — `auto` and `indexed` match a direct scan inside `node_modules/pkg`, `.hidden/`, etc. For a single-file scope only the file's own basename/symlink/ext/size rules apply (depth-0 classification). Scope paths are stripped to scope-relative before matching. `PathFilter` is built once per query from the query's `FilterConfig` — ignore files are read from the working tree at query time and then cached for the rest of that query.
- Name queries (`--file`/`--dir`) iterate the docs or dirs in the scope range directly; `--ext` applies to files; matching is on the basename (byte literal, Unicode-lowercased literal, or regex). Regex on names is supported in indexed and auto modes.

### 8.4 Verification

Verification is the only way an index candidate becomes a result. It streams events through a bounded channel to the sink thread and checks the shared limit/cancel state per match. For each candidate, in parallel:

1. `abs = root.join(rel)`; `symlink_metadata(abs)` — if it is now a symlink and `follow_links` is off, skip it (the candidate became a link after indexing).
2. `read_candidate(abs, query.max_file_size)` using the **query's** current size limit: stat, read (bounded), NUL probe. If the file has grown beyond the limit, become binary, or cannot be opened, skip it (counted; a deleted candidate is skipped).
3. `search_content(current_bytes, matcher, context, emit)` — the identical routine used by direct scans — producing `Match`/`Context` events with `source = "index"`.

With `--follow` off, candidates whose path passes through a symlinked directory below the scope root are rejected before opening (`scope_ancestors_are_real_dirs`).

Consequences:

- The index never produces a false positive or a stale match: everything reported is a match in the current bytes of the file on disk.
- In strict `--mode indexed` the only possible error is a **false negative** for files that were added, renamed or changed after the generation was built (or that became subject to a filter).
- `--limit` is shared across all sources through one `LimitState` (`scanner/scan.rs`), and indexed verification reserves a slot per emitted match (`try_reserve`); `limit_reached` becomes true only when a candidate match is actually suppressed (exactly N results with `--limit N` → `false`; an (N+1)th → `true`). Once the budget is full, context lines are dropped and verification continues only far enough to detect one further match and mark `limit_reached` (or stops on cancel/sink break). Mixing verified and live results respects the limit exactly.

### 8.5 Cost model

- Lookup: one 2 KiB directory read at open, then a few positional reads per query trigram plus the posting bytes.
- Verification: proportional to the total bytes of candidate files. Common trigrams (short queries, boilerplate) degenerate towards scanning the matching files; rare trigrams cost a handful of file reads. There is no index-only result path: every reported match comes from reading the file.

---

## 9. Policy compatibility (strict indexed)

An index can only answer a query as a snapshot if every file the query would allow is also in the index. The query's filter configuration must therefore be a **subset** of the index policy's allowed set. When it is not, `--mode indexed` fails with exit 2 and a message naming the flag to use; `--mode auto` never fails on this — it reconciles with the query's own filters.

| Query flag | Incompatible when | Error detail | Suggested fix |
| --- | --- | --- | --- |
| `--hidden` | `policy.hidden == false` | `was built without hidden files` | `--mode auto` or `index rebuild <root> --hidden` |
| `--no-ignore` | `policy.no_ignore == false` | `was built with ignore rules enabled` | `--no-ignore` |
| `--include-sensitive` | `policy.include_sensitive == false` | `was built without sensitive paths` | `--include-sensitive` |
| `--follow` | `policy.follow_links == false` | `was built without following symlinks` | `--follow` |
| `--max-file-size 0` | `policy.max_file_size != 0` | `was built with a maximum file size of <size>` | `--max-file-size 0` |
| `--max-file-size N` | `policy.max_file_size > 0 && N > policy.max_file_size` | `was built with a smaller maximum file size (<size>)` | `--max-file-size N` |

A query that is **stricter** than the policy is always compatible: fewer hidden files, a smaller size limit, an `--ext` list, a narrower ignore policy, or a subdirectory scope are applied by `PathFilter` and the size check during verification. `--ext` is never a compatibility problem.

The error format is:

```text
error: index for /Users/x/Projects/sora was built without hidden files; use --mode auto (reconciles live) or run 'seek index rebuild /Users/x/Projects/sora --hidden'
```

(`src/error.rs::SeekError::PolicyIncompatible`; the `flag` column above is what is appended to the rebuild command.)

---

## 10. Reconcile

Implemented in `src/indexer/reconcile.rs`; used by `--mode auto`, `index status` (drift, with the **index** policy) and the daemon (startup, ignore-file changes, overflow, periodic fallback).

`reconcile(&Generation, root_abs, scope, cfg, threads) -> Result<ReconcileDiff>`:

1. Walk the live filesystem **from the scope root** (`enrolled_root/scope.root_rel()`, i.e. the explicit `PATH` directory; a single-file scope is classified directly by `live_single_file` with depth-0 rules) with `cfg` (the query's `FilterConfig` in auto mode; the index policy as a `FilterConfig` for drift) using the same `walk_builder` as scans. Ancestors above the scope root (hidden, ignored, default-skip or sensitive directories) are never walked or classified, matching `--mode scan` when a `PATH` is passed inside such a directory. **Metadata only**: paths, `size`, `mtime_ns`; file contents are never read.
2. Produce live file entries and live directory paths (sorted by path bytes) and merge-join them against the generation's docs and dirs in the scope range.

Classification per (live, indexed) pair:

| Class | Condition |
| --- | --- |
| **unchanged** | same rel path, live `size == meta.size`, live `mtime_ns == meta.mtime_ns`, **and** `mtime_ns + RACY_MARGIN_NS < meta.built_at_unix_ns` |
| **changed** | present in both, but size differs, mtime differs, or the file is *racy* |
| **added** | live only (passes the filters; not in the index) |
| **removed** | indexed only (gone from disk, or no longer passes the filters) |

`RACY_MARGIN_NS = 1_000_000_000` (1 second). A file whose mtime is within one second of (or later than) the build time is *racy*: many filesystems have coarse timestamp granularity, so a file modified in the same tick as the build could have unchanged metadata despite new content — git uses the same idea. Racy files are always treated as **changed** and therefore rescanned live in auto mode. The drift line in `index status` shows `changed=new=removed=` counts (unchanged is reported only in JSON).

`ReconcileDiff` contains: `changed: Vec<u32>` (doc ids), `added: Vec<LiveEntry>`, `removed: Vec<u32>`, `counts: ReconcileCounts { changed, added, removed, unchanged }`, directory counterparts `added_dirs` / `removed_dirs` (for `--dir` name queries), and walk statistics (`files_visited`, `dirs_visited`, `skipped`, `pruned`).

### 10.1 Auto-mode execution order (`indexed+scan`)

1. **Reconcile** the generation against the live tree for the query's scope and filters.
2. **Verify index candidates** — trigram intersection, scope intersection, `PathFilter`, then drop every doc in `changed ∪ removed`; verify the rest against current bytes, emitting `source: "index"`.
3. **Live-scan `added ∪ changed`** (and any live-only directories) with the same parallel scanner a direct scan uses — these files are stat'ed and read again at scan time, so a concurrent edit behaves exactly like a plain scan.
4. Emit the summary: strategy `indexed+scan`, freshness `live`, per-root `reconcile` counts in JSON, `new=/changed=/removed=` in the stats block.

Index-verified results are emitted first, then live results. The two sets are disjoint by construction, so nothing is reported twice. The overall result set equals `--mode scan` with the same filters, as long as the index is for the same root (differential tests in `tests/index_differential.rs`).

Name queries in auto mode follow the same pattern: index hits within the scope range are dropped if their doc (or dir) is removed or changed, and added/changed entries are tested live against the same basename matcher.

### 10.2 What reconcile does not catch

- Content changes that preserve both size and modification time (and are older than the racy window) are invisible to reconcile. They are also invisible to the daemon. `seek index rebuild` is the remedy.
- Reconcile reads metadata only, so it is fast on warm caches but still costs one `lstat` per entry per query — that walk is the price of `auto` having no false negatives. Strict `--mode indexed` skips it (and reports `snapshot`). The daemon shifts this cost off the query path by keeping the generation fresh.

---

## 11. Incremental daemon updates

The daemon never executes queries; it maintains the same on-disk format described above. Its contract (architecture §8):

- **In-memory state per root:** the path table (docs/dirs with metadata) plus the decoded trigram postings as `HashMap<u32, Vec<u32>>` (trigram key → ascending doc ids). Memory is therefore roughly `4 bytes × posting pairs + ~60 bytes × distinct trigrams` (plus the path table); the architecture estimates 150–300 MB for a 500 MB corpus. State is released when the daemon exits (idle timeout, `SIGTERM`, `daemon stop`).
- **Startup:** reload registry → for each root `open_current` → if missing/corrupt/incompatible, full build; if valid, load the in-memory state from `files.bin` + `trigrams.bin` (doc ids are the table ids; new documents get ids `doc_count + k`), run a full reconcile, apply it as one batch, and publish if anything changed. If `changed + added + removed > FULL_REBUILD_THRESHOLD = max(2000, doc_count / 4)`, do a full rebuild instead. If the startup publish hits the root lock (`IndexBusy`), the root is left `watching` with its pending changes and a publish retry deadline rather than stuck in `building`; the timer tick retries. Then start watching.
- **Debounce:** per root, a quiet window of 400 ms and a maximum latency of 2000 ms (`watcher/debounce.rs::Debouncer`). Raw events are coalesced per path into `Upsert(rel)`, `Remove(rel)`, `RescanDir(rel)`, or `RescanRoot`; a rescan dominates an upsert under the same prefix.
- **Applying a batch:**
  - `Remove(rel)` — drop the doc (and any dirs) under the prefix; a file replacing a directory is handled by the `RescanDir`/`Upsert` rules.
  - `Upsert(rel)` — stat through the index policy's `PathFilter`: missing, now excluded, binary or too large ⇒ remove/ignore; otherwise read, extract trigrams, replace the doc under its **existing** doc id (removing its old trigrams from the posting lists and adding the new ones).
  - `RescanDir(rel)` — walk that subtree with the walker and diff it against the in-memory state under the prefix.
  - New documents get new ids at the end of the id space.
- **Publishing a flush — in-memory state + full generation rewrite:** at publish time the daemon sorts the doc states by rel_path, assigns dense doc ids `0..n`, remaps every posting list through a `Vec<u32>` id map (sorting and deduplicating each list), and feeds `TrigramIndexBuilder` in ascending doc order (required by the delta encoding). It then writes a complete new generation with the same `FilesTable::write` / `TrigramIndexBuilder::finish` / `generation::publish` code as `index rebuild`, with `built_by: "daemon"`. There is no delta log: every generation is self-consistent and readable by the same code as a CLI build.
- **External writer check:** before writing, the daemon takes `RootLock::try_lock`. If the on-disk `current` generation is greater than the daemon's baseline (a CLI rebuild happened), it discards its in-memory state and reloads/reconciles from disk instead of overwriting. If the lock is busy, the flush is retried.
- **Failures:** any error moves the root to `Error { message, retry_at = now + 5 s }` and schedules a full rebuild. Watcher errors or overflow (`need_rescan()`) mark the root `error` and fall back to a full reconcile every 60 seconds.
- **Watcher mapping:** notify's recommended watcher (FSEvents on macOS, inotify on Linux), one recursive watch per root. Access events are ignored. Changes to a file or directory named `.gitignore`, `.ignore`, `.seekignore`, or anything under `.git/info/exclude` trigger `RescanRoot`. Removed paths → `Remove`. Existing directories → `RescanDir` (the root itself → `RescanRoot`). Anything else → `Upsert`.
- **Cooperation with the CLI:** `index rebuild`/`index add` hold the same root lock, so a flush and a rebuild never interleave. After registry changes the CLI sends IPC `reload` (best effort); the daemon also notices a changed `roots.json` mtime on its 500 ms housekeeping tick. A root removed from the registry stops being watched. Concurrent `seek daemon start` invocations are serialized by `daemon/daemon.start.lock` (held across liveness check, stale cleanup, spawn and readiness wait), so two starts cannot both clean stale files and race to spawn.
- **Heartbeat:** `daemon/state.json` is rewritten (atomic, 0600) after every flush and every 5 seconds: `{pid, version, updated_at_unix_ms, roots:[{root_id, path, state, generation, pending, last_flush_unix_ms, last_error}]}`. Search summaries read it (no IPC) and treat it as fresh only if `updated_at` is less than 15 seconds old.

### 11.1 What a flush guarantees

After a flush publishes generation `N`:

- `current` names `N`, and `files.bin`/`trigrams.bin`/`meta.json` describe the tree as observed at the events that were applied;
- the generation is byte-format-identical to a CLI build and passes every validation in §5–§7;
- the previous generation is still on disk until the next publish (GC keeps current + previous);
- searches in `--mode auto` or `--mode indexed` pick it up on their next query (a search opens `current` at planning time and keeps the generation open for the duration of that query, so it never mixes generations).

`daemon status` / `daemon status --json` exposes per-root state (`watching`, `building`, `error`, `missing`), generation, pending count and last flush time, and `flush` over IPC forces a synchronous flush when you need one.

---

## 12. Index size estimates

These are design estimates from the architecture (§5.3, §8), not measured claims; measured numbers for a generated corpus and real projects live in [benchmarks.md](benchmarks.md) (produced by `scripts/bench.sh`).

| Component | Estimate | Notes |
| --- | --- | --- |
| `files.bin` | ~100 bytes per file plus its path bytes | 64-byte header + path bytes + 4 bytes per path + 24 bytes per doc |
| `trigrams.bin` | roughly **30–60 % of the indexed text bytes** for typical source code | 64-byte header + 2,056-byte directory + 4 bytes per distinct trigram (keys) + 8 bytes per distinct trigram (offsets) + postings. For typical source the architecture estimates ~1.5–2.5 bytes per distinct (trigram, document) pair. Minified or generated files with a large, varied vocabulary push the ratio up. |
| Posting encoding | first doc id 2–3 bytes, deltas typically 1–2 bytes (ULEB128) | Smaller doc ids and clustered hits compress best |
| Build memory | ≈ 56 bytes per distinct trigram + posting bytes (≤ ~2.5 bytes per posting pair) + channel window of `max(2 × threads, 2)` extracted documents | Peak per-thread read buffer ≤ `max_file_size`; `--threads` controls both time and peak memory |
| Daemon memory | ≈ 4 bytes × posting pairs + ~60 bytes × distinct trigrams + path table | Released on idle shutdown (default 30 min) |
| Open generation (search) | path table in memory (~60–100 bytes per path) + 2 KiB trigram directory; postings read on demand | No mmap |

Practical levers: `--max-file-size` (default 4 MiB), default-skip directories (avoids `node_modules`/`vendor`/`target`), `.seekignore` for generated or minified files, `index status` to see actual `files.bin`/`trigrams.bin` sizes and trigram/posting counts, and `index remove`/`clear` to reclaim space.

---

## 13. Format versioning and compatibility

| Location | Version marker | On mismatch |
| --- | --- | --- |
| `roots.json` | `schema_version` = 1 | Load error (`incompatible registry … schema version N (expected 1)`), exit 2 |
| `meta.json` | `schema_version` = 1 (`SCHEMA_VERSION`) | `OpenOutcome::Incompatible { found, expected }`: strict `--mode indexed` exits 2 with `incompatible schema version N (expected 1)`; `--mode auto` warns and scans; `index list/status` report `incompatible`; `index rebuild` replaces it |
| `files.bin` | magic `SEEKFIL1`, `version` = 1 in header | `IndexCorrupt` (state `corrupt`) |
| `trigrams.bin` | magic `SEEKTRG1`, `version` = 1 in header | `IndexCorrupt` (state `corrupt`) |

Reserved fields (header reserved words, doc-meta reserved word) must be zero; unknown doc-meta flag bits are rejected. Only bit 0 (`has_trigrams`) is defined, leaving the remaining bits for a future flag without a format bump. The byte layout is fixed: a change to any field, offset, encoding or invariant requires bumping the corresponding version, because a binary must never silently misread a file written to a different layout.

Compatibility of a *query* with an *index* (hidden, ignore, sensitive, symlink and size policy) is a separate, per-query check described in [§9](#9-policy-compatibility-strict-indexed).

---

## 14. Invariants at a glance

- `current` is the sole authority for the active generation; generations are immutable once published.
- Doc ids are dense positions in `files.bin`, sorted by rel_path bytes; posting lists are strictly increasing doc-id sequences.
- Every result derived from the index is verified against current file bytes with the scan matcher; the index can only cause false negatives, and only in strict `indexed` mode.
- Trigram encoding is over raw bytes with newline-containing windows skipped; queries with newlines are rejected before planning, and queries shorter than 3 bytes never reach the index.
- A generation is consistent only if `current`, `meta.json`, `files.bin` and `trigrams.bin` agree on generation number, root id, schema version, file lengths, doc/dir counts, trigram count and posting count; readers check all of these before returning data.
- Any file-length, bounds, sort-order or path-validation failure is treated as corruption, never as data to repair.
- Writers serialize with advisory locks (root lock, registry lock, daemon lock); readers take none and tolerate concurrent publish + GC by retrying once from `current`.
