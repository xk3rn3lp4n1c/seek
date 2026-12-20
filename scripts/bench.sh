#!/usr/bin/env bash
# Reproducible benchmark harness for seek (architecture §13.2).
#
#   ./scripts/bench.sh
#
# Builds the release binary, generates deterministic synthetic corpora with
# `examples/gen_corpus.rs`, and measures scan / indexed / auto queries against
# ripgrep (and fd when available). Uses an isolated SEEK_DATA_DIR under the
# cargo target directory; the user's real index is never touched.
#
# Environment overrides:
#   BENCH_RUNS      timed iterations per command (default 7)
#   BENCH_WARMUP    warmup iterations per command (default 2)
#   BENCH_PRESETS   presets to benchmark (default "laravel workspace")
#   BENCH_SEED      corpus seed (default 1592574174 = 0x5EECC0DE)
#   BENCH_DIR       output/corpus root (default $CARGO_TARGET_DIR/bench)
#   CARGO_TARGET_DIR respected for binaries, corpus and results
#   RG / FD / PYTHON optional explicit tool paths
#
# No network access and no tool installation is performed. `rg` is optional,
# `fd` is optional (rows are marked N/A when absent), and `hyperfine` is
# optional: timing always uses an embedded Python 3 `time.perf_counter` loop
# that records per-run samples, median and p95, and writes raw JSONL.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BENCH_RUNS="${BENCH_RUNS:-7}"
BENCH_WARMUP="${BENCH_WARMUP:-2}"
BENCH_PRESETS="${BENCH_PRESETS:-laravel workspace}"
BENCH_SEED="${BENCH_SEED:-1592574174}"

case "$BENCH_RUNS" in
  ''|*[!0-9]*)
    echo "error: BENCH_RUNS must be a positive integer (got '$BENCH_RUNS')" >&2
    exit 2
    ;;
esac
case "$BENCH_WARMUP" in
  ''|*[!0-9]*)
    echo "error: BENCH_WARMUP must be a non-negative integer (got '$BENCH_WARMUP')" >&2
    exit 2
    ;;
esac
if [ "$BENCH_RUNS" -lt 1 ]; then
  echo "error: BENCH_RUNS must be >= 1" >&2
  exit 2
fi

# --- resolve cargo target directory -----------------------------------------
TARGET_RAW="${CARGO_TARGET_DIR:-target}"
case "$TARGET_RAW" in
  /*) TARGET_DIR="$TARGET_RAW" ;;
  *) TARGET_DIR="$ROOT/$TARGET_RAW" ;;
esac
mkdir -p "$TARGET_DIR"
SEEK_BIN="$TARGET_DIR/release/seek"
GEN_BIN="$TARGET_DIR/release/examples/gen_corpus"

BENCH_DIR="${BENCH_DIR:-$TARGET_DIR/bench}"
RESULT_DIR="$BENCH_DIR/results"
mkdir -p "$BENCH_DIR"

# --- locate tools (no installs, no network) ---------------------------------
PY_BIN="${PYTHON:-}"
if [ -z "$PY_BIN" ]; then
  PY_BIN="$(command -v python3 || true)"
fi
if [ -z "$PY_BIN" ]; then
  echo "error: python3 is required for timing and reporting" >&2
  exit 2
fi

RG_BIN="${RG:-}"
if [ -z "$RG_BIN" ]; then
  RG_BIN="$(command -v rg || true)"
fi
if [ -z "$RG_BIN" ] && [ -x /opt/homebrew/bin/rg ]; then
  RG_BIN=/opt/homebrew/bin/rg
fi
if [ -n "$RG_BIN" ] && [ ! -x "$RG_BIN" ]; then
  echo "warning: RG='$RG_BIN' is not executable; skipping ripgrep comparison" >&2
  RG_BIN=""
fi

FD_BIN="${FD:-}"
if [ -z "$FD_BIN" ]; then
  FD_BIN="$(command -v fd || true)"
fi
if [ -z "$FD_BIN" ]; then
  FD_BIN="$(command -v fdfind || true)"
fi
if [ -n "$FD_BIN" ] && [ ! -x "$FD_BIN" ]; then
  echo "warning: FD='$FD_BIN' is not executable; skipping fd comparison" >&2
  FD_BIN=""
fi

HYPERFINE_BIN="$(command -v hyperfine || true)"

# --- build ------------------------------------------------------------------
echo "==> Building release binary and corpus generator"
echo "    cargo build --release --bin seek --example gen_corpus (CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target})"
cargo build --release --bin seek --example gen_corpus

if [ ! -x "$SEEK_BIN" ]; then
  echo "error: seek binary not found at $SEEK_BIN" >&2
  exit 2
fi
if [ ! -x "$GEN_BIN" ]; then
  echo "error: gen_corpus example not found at $GEN_BIN" >&2
  exit 2
fi

# --- environment report -----------------------------------------------------
echo
echo "==> Environment"
printf '  date:      %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
printf '  host:      %s %s (%s)\n' "$(uname -s)" "$(uname -r)" "$(uname -m)"
if command -v sw_vers >/dev/null 2>&1; then
  printf '  macos:     %s %s (%s)\n' "$(sw_vers -productName)" "$(sw_vers -productVersion)" "$(sw_vers -buildVersion)"
fi
if command -v sysctl >/dev/null 2>&1 && sysctl -n machdep.cpu.brand_string >/dev/null 2>&1; then
  printf '  cpu:       %s (%s logical cores)\n' "$(sysctl -n machdep.cpu.brand_string)" "$(sysctl -n hw.ncpu)"
else
  printf '  cpus:      %s\n' "$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo unknown)"
fi
printf '  rustc:     %s\n' "$(rustc --version)"
printf '  cargo:     %s\n' "$(cargo --version)"
printf '  seek:      %s (commit %s)\n' "$("$SEEK_BIN" --version)" "$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
if [ -n "$RG_BIN" ]; then
  printf '  rg:        %s (%s)\n' "$("$RG_BIN" --version | head -n 1)" "$RG_BIN"
else
  printf '  rg:        not found (ripgrep comparison skipped)\n'
fi
if [ -n "$FD_BIN" ]; then
  printf '  fd:        %s (%s)\n' "$("$FD_BIN" --version | head -n 1)" "$FD_BIN"
else
  printf '  fd:        not found (filename comparison N/A; seek --file rows still measured)\n'
fi
if [ -n "$HYPERFINE_BIN" ]; then
  printf '  hyperfine: %s (built-in python3 timer is used for uniform p50/p95 and raw samples)\n' "$("$HYPERFINE_BIN" --version | head -n 1)"
else
  printf '  hyperfine: not installed (using built-in python3 perf_counter timing loop)\n'
fi
printf '  python:    %s (%s)\n' "$("$PY_BIN" --version 2>&1)" "$PY_BIN"
printf '  timer:     warmup=%s runs=%s\n' "$BENCH_WARMUP" "$BENCH_RUNS"
printf '  bench dir: %s\n' "$BENCH_DIR"
printf '  data dir:  %s/<preset>/data (SEEK_DATA_DIR, isolated per preset)\n' "$BENCH_DIR"

rm -rf "$RESULT_DIR"
mkdir -p "$RESULT_DIR"
RAW_FILE="$RESULT_DIR/raw.jsonl"
: > "$RAW_FILE"

# --- per-preset benchmark loop ----------------------------------------------
for PRESET in $BENCH_PRESETS; do
  case "$PRESET" in
    laravel|workspace) ;;
    *)
      echo "error: unknown preset '$PRESET' (expected laravel or workspace)" >&2
      exit 2
      ;;
  esac

  PRESET_DIR="$BENCH_DIR/$PRESET"
  CORPUS_DIR="$PRESET_DIR/corpus"
  DATA_DIR="$PRESET_DIR/data"
  rm -rf "$PRESET_DIR"
  mkdir -p "$PRESET_DIR"

  echo
  echo "==> [${PRESET}] Generating corpus ($BENCH_DIR/$PRESET/corpus)"
  "$GEN_BIN" "$CORPUS_DIR" "$PRESET" "$BENCH_SEED" | tee "$PRESET_DIR/corpus.txt"

  # Age file mtimes so the index build is not "racy" (architecture §6.3) and
  # auto mode sees an unchanged tree instead of rescanning every file.
  find "$CORPUS_DIR" -exec touch -t 202401010000 {} +

  "$PY_BIN" - \
    "$PRESET" "$CORPUS_DIR" "$DATA_DIR" "$SEEK_BIN" "$RG_BIN" "$FD_BIN" \
    "$BENCH_RUNS" "$BENCH_WARMUP" "$RESULT_DIR" "$BENCH_SEED" "$PRESET_DIR/corpus.txt" <<'PY'
import json
import math
import os
import re
import select
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

(
    preset,
    corpus_arg,
    data_arg,
    seek_bin,
    rg_bin,
    fd_bin,
    runs_arg,
    warmup_arg,
    result_dir_arg,
    seed,
    corpus_stats_file,
) = sys.argv[1:12]

corpus = os.path.abspath(corpus_arg)
data_dir = os.path.abspath(data_arg)
runs = max(1, int(runs_arg))
warmup = max(0, int(warmup_arg))
result_dir = os.path.abspath(result_dir_arg)
raw_path = os.path.join(result_dir, "raw.jsonl")
summary_path = os.path.join(result_dir, preset + "_summary.json")
seed_int = int(seed) if re.fullmatch(r"\d+", seed) else int(seed, 0)
corpus_stats_text = Path(corpus_stats_file).read_text(encoding="utf-8")

env = os.environ.copy()
env["SEEK_DATA_DIR"] = data_dir
env.pop("NO_COLOR", None)
DEVNULL = subprocess.DEVNULL

CONTENT_QUERIES = [
    ("authenticate", "rare"),
    ("TODO", "common"),
    ("zzzz_no_such_identifier", "no-match"),
    ("naïve_controller", "multi-byte/medium"),
]
FILE_QUERY = "Controller"
FIRST_RESULT_QUERIES = ["authenticate", "TODO"]
RSS_QUERIES = ["authenticate", "TODO"]

rss_limit_mib = lambda b: None if b is None else round(b / (1024.0 * 1024.0), 2)


def raw(record):
    entry = {
        "preset": preset,
        "seed": seed_int,
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    entry.update(record)
    with open(raw_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, ensure_ascii=False) + "\n")


def run_capture(cmd, timeout=300):
    return subprocess.run(
        cmd,
        cwd=corpus,
        env=env,
        stdin=DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def percentile(sorted_xs, p):
    if not sorted_xs:
        return None
    k = max(0, math.ceil(p / 100.0 * len(sorted_xs)) - 1)
    return sorted_xs[min(k, len(sorted_xs) - 1)]


def summarize(samples):
    xs = sorted(samples)
    return {
        "n": len(xs),
        "median_ms": round(statistics.median(xs), 3),
        "p95_ms": round(percentile(xs, 95), 3),
        "min_ms": round(xs[0], 3),
        "max_ms": round(xs[-1], 3),
        "mean_ms": round(sum(xs) / len(xs), 3),
    }


def time_runs(cmd, query, tool, mode, metric="elapsed_ms", allowed=(0, 1), timeout=180):
    for _ in range(warmup):
        p = subprocess.run(
            cmd, cwd=corpus, env=env, stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL, timeout=timeout
        )
        if p.returncode not in allowed:
            raise RuntimeError(
                "warmup failed with exit %d: %s" % (p.returncode, " ".join(cmd))
            )
    samples = []
    last_exit = None
    for i in range(runs):
        t0 = time.perf_counter()
        p = subprocess.run(
            cmd, cwd=corpus, env=env, stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL, timeout=timeout
        )
        dt = (time.perf_counter() - t0) * 1000.0
        if p.returncode not in allowed:
            raise RuntimeError("run failed with exit %d: %s" % (p.returncode, " ".join(cmd)))
        last_exit = p.returncode
        samples.append(dt)
        raw(
            {
                "kind": "sample",
                "metric": metric,
                "query": query,
                "tool": tool,
                "mode": mode,
                "run": i,
                "value_ms": round(dt, 4),
                "exit": p.returncode,
            }
        )
    return summarize(samples), last_exit


def normalize_rel(path):
    p = path.replace("\\", "/")
    c = corpus.replace("\\", "/").rstrip("/")
    if p.startswith(c + "/"):
        p = p[len(c) + 1 :]
    while p.startswith("./"):
        p = p[2:]
    return p.lstrip("/")


def seek_json_records(query, mode, target_flag=None):
    cmd = [seek_bin]
    if target_flag:
        cmd.append(target_flag)
    cmd += [query, "--mode", mode, "--no-color", "--limit", "0", "--json", "."]
    p = run_capture(cmd)
    if p.returncode not in (0, 1):
        raise RuntimeError(
            "seek --json failed with exit %d: %s\n%s" % (p.returncode, " ".join(cmd), p.stderr)
        )
    wanted = "file" if target_flag == "--file" else "match"
    records = []
    summary = None
    for line in p.stdout.splitlines():
        if not line.strip():
            continue
        obj = json.loads(line)
        kind = obj.get("type")
        if kind == wanted:
            if wanted == "match":
                records.append((normalize_rel(obj["path"]), int(obj["line"])))
            else:
                records.append(normalize_rel(obj["path"]))
        elif kind == "summary":
            summary = obj
    return records, summary, p.returncode


def rg_json_records(query):
    cmd = [rg_bin, "-F", "--json", "--color", "never", query, "."]
    p = run_capture(cmd)
    if p.returncode not in (0, 1):
        raise RuntimeError("rg --json failed with exit %d: %s" % (p.returncode, p.stderr[:300]))
    records = []
    for line in p.stdout.splitlines():
        if not line.strip():
            continue
        obj = json.loads(line)
        if obj.get("type") == "match":
            data = obj["data"]
            path = data["path"]["text"]
            records.append((normalize_rel(path), int(data["line_number"])))
    return records


def describe_diff(a_set, b_set):
    only_a = sorted(a_set - b_set)
    only_b = sorted(b_set - a_set)
    return {
        "only_a": [list(x) if isinstance(x, tuple) else x for x in only_a[:5]],
        "only_b": [list(x) if isinstance(x, tuple) else x for x in only_b[:5]],
        "only_a_count": len(only_a),
        "only_b_count": len(only_b),
    }


# --- index build / rebuild / size -------------------------------------------
if os.path.exists(data_dir):
    shutil.rmtree(data_dir)

index_add_cmd = [seek_bin, "index", "add", "."]
t0 = time.perf_counter()
add_proc = run_capture(index_add_cmd, timeout=600)
add_ms = (time.perf_counter() - t0) * 1000.0
if add_proc.returncode != 0:
    raise RuntimeError(
        "seek index add failed with exit %d:\n%s\n%s"
        % (add_proc.returncode, add_proc.stdout, add_proc.stderr)
    )
add_stdout = add_proc.stdout.strip()
du_after_add_kib = int(subprocess.check_output(["du", "-sk", data_dir], text=True).split()[0])
raw(
    {
        "kind": "index",
        "metric": "index_add_ms",
        "query": None,
        "tool": "seek",
        "mode": "index",
        "run": 0,
        "value_ms": round(add_ms, 4),
        "exit": 0,
        "stdout": add_stdout,
        "du_data_dir_kib": du_after_add_kib,
    }
)

rebuild_cmd = [seek_bin, "index", "rebuild", "."]
rebuild_warmup = 1
rebuild_runs = max(1, min(runs, 3))
rebuild_samples = []
for i in range(rebuild_warmup + rebuild_runs):
    t0 = time.perf_counter()
    rb = run_capture(rebuild_cmd, timeout=600)
    dt = (time.perf_counter() - t0) * 1000.0
    if rb.returncode != 0:
        raise RuntimeError(
            "seek index rebuild failed with exit %d:\n%s\n%s"
            % (rb.returncode, rb.stdout, rb.stderr)
        )
    if i >= rebuild_warmup:
        rebuild_samples.append(dt)
        raw(
            {
                "kind": "sample",
                "metric": "index_rebuild_ms",
                "query": None,
                "tool": "seek",
                "mode": "rebuild",
                "run": i - rebuild_warmup,
                "value_ms": round(dt, 4),
                "exit": 0,
            }
        )
rebuild_agg = summarize(rebuild_samples)

status_proc = run_capture([seek_bin, "index", "status", ".", "--json"])
if status_proc.returncode != 0:
    raise RuntimeError("seek index status failed:\n" + status_proc.stderr)
status_json = json.loads(status_proc.stdout)
root_entry = status_json["roots"][0]
meta = root_entry["meta"]
du_kib = int(subprocess.check_output(["du", "-sk", data_dir], text=True).split()[0])
roots_dir = os.path.join(data_dir, "roots")
du_roots_kib = (
    int(subprocess.check_output(["du", "-sk", roots_dir], text=True).split()[0])
    if os.path.isdir(roots_dir)
    else None
)
index_info = {
    "add_ms": round(add_ms, 3),
    "add_stdout": add_stdout,
    "rebuild_runs": rebuild_runs,
    "rebuild": rebuild_agg,
    "du_after_add_kib": du_after_add_kib,
    "du_after_add_mib": round(du_after_add_kib / 1024.0, 2),
    "du_data_dir_kib": du_kib,
    "du_roots_kib": du_roots_kib,
    "du_data_dir_mib": round(du_kib / 1024.0, 2),
    "index_bytes": root_entry.get("index_bytes"),
    "generation": root_entry.get("generation"),
    "state": root_entry.get("state"),
    "drift": root_entry.get("drift"),
    "doc_count": meta.get("doc_count"),
    "dir_count": meta.get("dir_count"),
    "total_bytes": meta.get("total_bytes"),
    "trigram_count": meta.get("trigram_count"),
    "posting_count": meta.get("posting_count"),
    "files_bytes": meta.get("files_bytes"),
    "trigrams_bytes": meta.get("trigrams_bytes"),
    "build_duration_ms": meta.get("build_duration_ms"),
    "policy": meta.get("policy"),
}
raw(
    {
        "kind": "index_info",
        "metric": "index_info",
        "query": None,
        "tool": "seek",
        "mode": "index",
        "index": index_info,
    }
)

# --- equivalence checks -----------------------------------------------------
equivalence = []
internal_mismatch = False
rg_policy_mismatch = False

for query, label in CONTENT_QUERIES:
    scan_recs, scan_sum, scan_exit = seek_json_records(query, "scan")
    idx_recs, idx_sum, idx_exit = seek_json_records(query, "indexed")
    auto_recs, auto_sum, auto_exit = seek_json_records(query, "auto")
    rg_recs = rg_json_records(query) if rg_bin else None

    scan_set = set(scan_recs)
    idx_set = set(idx_recs)
    auto_set = set(auto_recs)
    rg_set = set(rg_recs) if rg_recs is not None else None

    scan_eq_idx = scan_set == idx_set
    scan_eq_auto = scan_set == auto_set
    rg_eq_scan = (rg_set == scan_set) if rg_set is not None else None
    if not scan_eq_idx or not scan_eq_auto:
        internal_mismatch = True
    if rg_eq_scan is False:
        rg_policy_mismatch = True

    row = {
        "query": query,
        "label": label,
        "rg_lines": len(rg_recs) if rg_recs is not None else None,
        "rg_files": len({p for p, _ in rg_recs}) if rg_recs is not None else None,
        "seek_scan_lines": len(scan_recs),
        "seek_scan_files": len({p for p, _ in scan_recs}),
        "seek_indexed_lines": len(idx_recs),
        "seek_auto_lines": len(auto_recs),
        "rg_equals_scan": rg_eq_scan,
        "scan_equals_indexed": scan_eq_idx,
        "scan_equals_auto": scan_eq_auto,
        "scan_summary_mode": scan_sum.get("mode") if scan_sum else None,
        "indexed_summary_mode": idx_sum.get("mode") if idx_sum else None,
        "auto_summary_mode": auto_sum.get("mode") if auto_sum else None,
        "scan_summary_freshness": scan_sum.get("freshness") if scan_sum else None,
        "indexed_summary_freshness": idx_sum.get("freshness") if idx_sum else None,
        "auto_summary_freshness": auto_sum.get("freshness") if auto_sum else None,
        "exits": {"scan": scan_exit, "indexed": idx_exit, "auto": auto_exit},
        "rg_diff": describe_diff(rg_set, scan_set) if rg_set is not None and rg_set != scan_set else None,
        "indexed_diff": None if scan_eq_idx else describe_diff(scan_set, idx_set),
        "auto_diff": None if scan_eq_auto else describe_diff(scan_set, auto_set),
    }
    equivalence.append(row)
    raw(
        {
            "kind": "equivalence",
            "metric": "result_set",
            "query": query,
            "tool": "rg+seek",
            "mode": "scan/indexed/auto",
            "row": row,
        }
    )

# filename equivalence (seek scan vs indexed/auto; fd has different matching semantics)
f_scan, f_scan_sum, _ = seek_json_records(FILE_QUERY, "scan", "--file")
f_idx, f_idx_sum, _ = seek_json_records(FILE_QUERY, "indexed", "--file")
f_auto, f_auto_sum, _ = seek_json_records(FILE_QUERY, "auto", "--file")
f_scan_set = set(f_scan)
f_idx_set = set(f_idx)
f_auto_set = set(f_auto)
filename_equivalence = {
    "query": FILE_QUERY,
    "target": "file",
    "seek_scan_files": len(f_scan),
    "seek_indexed_files": len(f_idx),
    "seek_auto_files": len(f_auto),
    "scan_equals_indexed": f_scan_set == f_idx_set,
    "scan_equals_auto": f_scan_set == f_auto_set,
    "scan_summary_mode": f_scan_sum.get("mode") if f_scan_sum else None,
    "indexed_summary_mode": f_idx_sum.get("mode") if f_idx_sum else None,
    "auto_summary_mode": f_auto_sum.get("mode") if f_auto_sum else None,
    "indexed_diff": None
    if f_scan_set == f_idx_set
    else describe_diff(f_scan_set, f_idx_set),
    "auto_diff": None if f_scan_set == f_auto_set else describe_diff(f_scan_set, f_auto_set),
    "fd_available": bool(fd_bin),
}
if not (f_scan_set == f_idx_set and f_scan_set == f_auto_set):
    internal_mismatch = True
raw(
    {
        "kind": "equivalence",
        "metric": "file_result_set",
        "query": FILE_QUERY,
        "tool": "seek",
        "mode": "scan/indexed/auto",
        "row": filename_equivalence,
    }
)

# --- content query timings --------------------------------------------------
content_timings = []
results_by_query = {row["query"]: row for row in equivalence}

for query, label in CONTENT_QUERIES:
    commands = []
    if rg_bin:
        commands.append(("rg", "scan", [rg_bin, "-F", "--color", "never", query, "."]))
    commands.append(
        ("seek", "scan", [seek_bin, query, "--mode", "scan", "--no-color", "--limit", "0", "."])
    )
    commands.append(
        (
            "seek",
            "indexed",
            [seek_bin, query, "--mode", "indexed", "--no-color", "--limit", "0", "."],
        )
    )
    commands.append(
        ("seek", "auto", [seek_bin, query, "--mode", "auto", "--no-color", "."])
    )
    for tool, mode, cmd in commands:
        agg, exit_code = time_runs(cmd, query, tool, mode)
        content_timings.append(
            {
                "query": query,
                "label": label,
                "tool": tool,
                "mode": mode,
                "agg": agg,
                "exit": exit_code,
            }
        )

# --- filename query timings -------------------------------------------------
filename_timings = []
file_commands = []
if fd_bin:
    file_commands.append(("fd", "scan", [fd_bin, FILE_QUERY, "."]))
file_commands.append(
    (
        "seek",
        "scan-file",
        [seek_bin, "--file", FILE_QUERY, "--mode", "scan", "--no-color", "--limit", "0", "."],
    )
)
file_commands.append(
    (
        "seek",
        "indexed-file",
        [seek_bin, "--file", FILE_QUERY, "--mode", "indexed", "--no-color", "--limit", "0", "."],
    )
)
file_commands.append(
    (
        "seek",
        "auto-file",
        [seek_bin, "--file", FILE_QUERY, "--mode", "auto", "--no-color", "--limit", "0", "."],
    )
)
for tool, mode, cmd in file_commands:
    agg, exit_code = time_runs(cmd, FILE_QUERY, tool, mode)
    filename_timings.append(
        {
            "query": FILE_QUERY,
            "label": "filename",
            "tool": tool,
            "mode": mode,
            "agg": agg,
            "exit": exit_code,
        }
    )

# --- time to first result ---------------------------------------------------
def measure_first_line(cmd, meta, n, timeout=30.0):
    samples = []
    for i in range(n):
        t0 = time.perf_counter()
        proc = subprocess.Popen(
            cmd,
            cwd=corpus,
            env=env,
            stdin=DEVNULL,
            stdout=subprocess.PIPE,
            stderr=DEVNULL,
        )
        try:
            ready, _, _ = select.select([proc.stdout], [], [], timeout)
            if not ready:
                raise RuntimeError("timed out waiting for first line: " + " ".join(cmd))
            line = proc.stdout.readline()
            dt = (time.perf_counter() - t0) * 1000.0
        finally:
            try:
                proc.terminate()
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            try:
                proc.stdout.close()
            except Exception:
                pass
        if not line:
            raise RuntimeError("no output line produced by: " + " ".join(cmd))
        samples.append(dt)
        raw(
            {
                "kind": "sample",
                "metric": "first_line_ms",
                "query": meta["query"],
                "tool": meta["tool"],
                "mode": meta["mode"],
                "run": i,
                "value_ms": round(dt, 4),
            }
        )
    return summarize(samples)


first_result_rows = []
for query in FIRST_RESULT_QUERIES:
    tools = []
    if rg_bin:
        tools.append(
            {
                "tool": "rg",
                "mode": "scan",
                "full": [rg_bin, "-F", "--color", "never", query, "."],
                "first": [rg_bin, "-F", "-q", "--color", "never", query, "."],
                "first_label": "rg -q",
            }
        )
    for mode in ["scan", "indexed", "auto"]:
        full_cmd = [seek_bin, query, "--mode", mode, "--no-color", "--limit", "0", "."]
        first_cmd = [seek_bin, query, "--mode", mode, "--no-color", "--limit", "1", "."]
        tools.append(
            {
                "tool": "seek",
                "mode": mode,
                "full": full_cmd,
                "first": first_cmd,
                "first_label": "seek --limit 1",
            }
        )
    for entry in tools:
        line_agg = measure_first_line(
            entry["full"],
            {"query": query, "tool": entry["tool"], "mode": entry["mode"]},
            runs,
        )
        first_agg, _ = time_runs(
            entry["first"],
            query,
            entry["tool"],
            entry["mode"] + "-limit1",
            metric="first_match_ms",
        )
        first_result_rows.append(
            {
                "query": query,
                "tool": entry["tool"],
                "mode": entry["mode"],
                "first_line": line_agg,
                "first_match": first_agg,
                "first_match_label": entry["first_label"],
            }
        )

# --- peak RSS ---------------------------------------------------------------
def measure_rss(cmd, query, tool, mode):
    time_bin = "/usr/bin/time"
    if not os.path.exists(time_bin):
        return None
    sysname = os.uname().sysname
    flag = "-l" if sysname == "Darwin" else "-v"
    p = subprocess.run(
        [time_bin, flag] + cmd,
        cwd=corpus,
        env=env,
        stdin=DEVNULL,
        stdout=DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=300,
    )
    if p.returncode not in (0, 1):
        raise RuntimeError("time wrapper failed with exit %d: %s" % (p.returncode, " ".join(cmd)))
    if sysname == "Darwin":
        m = re.search(r"(\d+)\s+maximum resident set size", p.stderr)
        rss_bytes = int(m.group(1)) if m else None
    else:
        m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", p.stderr)
        rss_bytes = int(m.group(1)) * 1024 if m else None
    if rss_bytes is not None:
        raw(
            {
                "kind": "rss",
                "metric": "max_rss_bytes",
                "query": query,
                "tool": tool,
                "mode": mode,
                "value": rss_bytes,
                "mib": rss_limit_mib(rss_bytes),
            }
        )
    return rss_bytes


rss_rows = []
for query in RSS_QUERIES:
    commands = []
    if rg_bin:
        commands.append(("rg", "scan", [rg_bin, "-F", "--color", "never", query, "."]))
    commands.append(
        ("seek", "scan", [seek_bin, query, "--mode", "scan", "--no-color", "--limit", "0", "."])
    )
    commands.append(
        (
            "seek",
            "indexed",
            [seek_bin, query, "--mode", "indexed", "--no-color", "--limit", "0", "."],
        )
    )
    commands.append(
        ("seek", "auto", [seek_bin, query, "--mode", "auto", "--no-color", "."])
    )
    for tool, mode, cmd in commands:
        rss_bytes = measure_rss(cmd, query, tool, mode)
        rss_rows.append(
            {
                "query": query,
                "tool": tool,
                "mode": mode,
                "max_rss_bytes": rss_bytes,
                "max_rss_mib": rss_limit_mib(rss_bytes),
            }
        )

# --- markdown tables (stdout) ----------------------------------------------
def tool_label(tool, mode):
    if tool == "seek":
        if mode == "scan":
            return "seek scan"
        if mode == "indexed":
            return "seek indexed"
        if mode == "auto":
            return "seek auto"
        if mode == "scan-file":
            return "seek --file scan"
        if mode == "indexed-file":
            return "seek --file indexed"
        if mode == "auto-file":
            return "seek --file auto"
        return "seek " + mode
    if tool == "rg":
        return "rg -F"
    if tool == "fd":
        return "fd"
    return tool + " " + mode


def fmt_ms(v):
    return "—" if v is None else "%.2f" % v


print()
print("### Preset `%s`" % preset)
print()
print("- Corpus: %s" % "; ".join(
    ln.strip() for ln in corpus_stats_text.splitlines()
    if ln.strip().startswith(("files:", "dirs:", "bytes:", "time:"))
))
print(
    "- Index: %s files, %s dirs, %.1f MiB text, %s trigrams, %s postings; meta index %.2f MiB "
    "(`du -sk` data dir: %d KiB = %.2f MiB after `index add`, %d KiB = %.2f MiB after rebuilds "
    "— current + previous generation are retained; roots %s KiB)"
    % (
        index_info["doc_count"],
        index_info["dir_count"],
        (index_info["total_bytes"] or 0) / (1024.0 * 1024.0),
        index_info["trigram_count"],
        index_info["posting_count"],
        (index_info["index_bytes"] or 0) / (1024.0 * 1024.0),
        index_info["du_after_add_kib"],
        index_info["du_after_add_mib"],
        index_info["du_data_dir_kib"],
        index_info["du_data_dir_mib"],
        index_info["du_roots_kib"],
    )
)
print(
    "- Index build: `seek index add` %.1f ms (reported: %s); `seek index rebuild` median %.1f ms, "
    "p95 %.1f ms (n=%d, 1 warmup). Drift after rebuild: changed=%s new=%s removed=%s."
    % (
        index_info["add_ms"],
        index_info["add_stdout"],
        index_info["rebuild"]["median_ms"],
        index_info["rebuild"]["p95_ms"],
        index_info["rebuild"]["n"],
        (index_info["drift"] or {}).get("changed"),
        (index_info["drift"] or {}).get("added"),
        (index_info["drift"] or {}).get("removed"),
    )
)
print()
print("#### Content search (median / p95 / min, ms; stdout → /dev/null)")
print()
print("| Query | Tool / mode | Results | Median (ms) | p95 (ms) | Min (ms) | Rel. to baseline |")
print("|---|---|---:|---:|---:|---:|---:|")

for query, label in CONTENT_QUERIES:
    row = results_by_query[query]
    timing_by_tool = {
        (t["tool"], t["mode"]): t for t in content_timings if t["query"] == query
    }
    baseline = None
    if ("rg", "scan") in timing_by_tool:
        baseline = timing_by_tool[("rg", "scan")]["agg"]["median_ms"]
    elif ("seek", "scan") in timing_by_tool:
        baseline = timing_by_tool[("seek", "scan")]["agg"]["median_ms"]
    counts = {
        ("rg", "scan"): row["rg_lines"],
        ("seek", "scan"): row["seek_scan_lines"],
        ("seek", "indexed"): row["seek_indexed_lines"],
        ("seek", "auto"): row["seek_auto_lines"],
    }
    for t in content_timings:
        if t["query"] != query:
            continue
        key = (t["tool"], t["mode"])
        med = t["agg"]["median_ms"]
        rel = "—" if baseline in (None, 0) else "%.2f×" % (med / baseline)
        print(
            "| `%s` (%s) | %s | %s | %s | %s | %s | %s |"
            % (
                query,
                label,
                tool_label(t["tool"], t["mode"]),
                counts.get(key, "—"),
                fmt_ms(med),
                fmt_ms(t["agg"]["p95_ms"]),
                fmt_ms(t["agg"]["min_ms"]),
                rel,
            )
        )

print()
print("#### Filename search (`--file %s`)" % FILE_QUERY)
print()
if not fd_bin:
    print("`fd` / `fdfind` is not installed: the fd comparison is **N/A**; only `seek --file` rows were measured.")
    print()
print("| Tool / mode | Results | Median (ms) | p95 (ms) | Min (ms) | Rel. to baseline |")
print("|---|---:|---:|---:|---:|---:|")
file_timing_by_tool = {(t["tool"], t["mode"]): t for t in filename_timings}
if ("fd", "scan") in file_timing_by_tool:
    file_baseline = file_timing_by_tool[("fd", "scan")]["agg"]["median_ms"]
elif ("seek", "scan-file") in file_timing_by_tool:
    file_baseline = file_timing_by_tool[("seek", "scan-file")]["agg"]["median_ms"]
else:
    file_baseline = None
if not fd_bin:
    print("| fd | N/A (not installed) | N/A | N/A | N/A | N/A |")
file_counts = {
    ("seek", "scan-file"): filename_equivalence["seek_scan_files"],
    ("seek", "indexed-file"): filename_equivalence["seek_indexed_files"],
    ("seek", "auto-file"): filename_equivalence["seek_auto_files"],
}
for t in filename_timings:
    key = (t["tool"], t["mode"])
    med = t["agg"]["median_ms"]
    rel = "—" if file_baseline in (None, 0) else "%.2f×" % (med / file_baseline)
    print(
        "| %s | %s | %s | %s | %s | %s |"
        % (
            tool_label(t["tool"], t["mode"]),
            file_counts.get(key, "—"),
            fmt_ms(med),
            fmt_ms(t["agg"]["p95_ms"]),
            fmt_ms(t["agg"]["min_ms"]),
            rel,
        )
    )

print()
print("#### Time to first result")
print()
print("`First line` = time until a pipe consumer can read the first stdout line of the default command "
      "(non-TTY buffering applies). `First match` = full completion of `rg -q` vs `seek --limit 1`.")
print()
print("| Query | Tool / mode | First line med (ms) | First line p95 (ms) | First match med (ms) | First match p95 (ms) |")
print("|---|---|---:|---:|---:|---:|")
for row in first_result_rows:
    print(
        "| `%s` | %s | %s | %s | %s | %s |"
        % (
            row["query"],
            tool_label(row["tool"], row["mode"]),
            fmt_ms(row["first_line"]["median_ms"]),
            fmt_ms(row["first_line"]["p95_ms"]),
            fmt_ms(row["first_match"]["median_ms"]),
            fmt_ms(row["first_match"]["p95_ms"]),
        )
    )

print()
print("#### Peak RSS (`/usr/bin/time -l`, MiB)")
print()
print("| Query | Tool / mode | Peak RSS (MiB) |")
print("|---|---|---:|")
for row in rss_rows:
    print("| `%s` | %s | %s |" % (
        row["query"],
        tool_label(row["tool"], row["mode"]),
        "—" if row["max_rss_mib"] is None else "%.2f" % row["max_rss_mib"],
    ))

print()
print("#### Result-set equivalence (case-sensitive literal, line-oriented)")
print()
print("| Query | rg -F lines | seek scan lines | seek indexed lines | seek auto lines | rg == scan | scan == indexed | scan == auto |")
print("|---|---:|---:|---:|---:|---|---|---|")

def yesno(v):
    if v is None:
        return "n/a"
    return "yes" if v else "**NO**"

for row in equivalence:
    print(
        "| `%s` | %s | %s | %s | %s | %s | %s | %s |"
        % (
            row["query"],
            "n/a" if row["rg_lines"] is None else row["rg_lines"],
            row["seek_scan_lines"],
            row["seek_indexed_lines"],
            row["seek_auto_lines"],
            yesno(row["rg_equals_scan"]),
            yesno(row["scan_equals_indexed"]),
            yesno(row["scan_equals_auto"]),
        )
    )
print(
    "| `--file %s` | n/a | %d files | %d files | %d files | n/a | %s | %s |"
    % (
        FILE_QUERY,
        filename_equivalence["seek_scan_files"],
        filename_equivalence["seek_indexed_files"],
        filename_equivalence["seek_auto_files"],
        yesno(filename_equivalence["scan_equals_indexed"]),
        yesno(filename_equivalence["scan_equals_auto"]),
    )
)
print()
print("Summary strategies: " + "; ".join(
    "%s: scan=%s, indexed=%s, auto=%s"
    % (
        row["query"],
        row["scan_summary_mode"],
        row["indexed_summary_mode"],
        row["auto_summary_mode"],
    )
    for row in equivalence
) + ".")
if rg_policy_mismatch:
    print()
    print("**WARNING:** ripgrep result set differs from seek scan for at least one query; see raw JSON for diffs.")
if internal_mismatch:
    print()
    print("**WARNING:** seek scan / indexed / auto result sets differ; see raw JSON for diffs.")

summary = {
    "preset": preset,
    "seed": seed_int,
    "corpus": corpus,
    "data_dir": data_dir,
    "runs": runs,
    "warmup": warmup,
    "corpus_stats_text": corpus_stats_text,
    "index": index_info,
    "content_queries": [{"query": q, "label": l} for q, l in CONTENT_QUERIES],
    "content_timings": content_timings,
    "filename_query": FILE_QUERY,
    "fd_available": bool(fd_bin),
    "rg_available": bool(rg_bin),
    "filename_timings": filename_timings,
    "first_result": first_result_rows,
    "rss": rss_rows,
    "equivalence": equivalence,
    "filename_equivalence": filename_equivalence,
    "internal_mismatch": internal_mismatch,
    "rg_policy_mismatch": rg_policy_mismatch,
}
Path(summary_path).write_text(
    json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
)
if internal_mismatch:
    sys.exit(3)
PY
done

echo
echo "==> Done"
echo "  Raw samples:    $RAW_FILE"
for PRESET in $BENCH_PRESETS; do
  echo "  Preset summary: $RESULT_DIR/${PRESET}_summary.json"
done
