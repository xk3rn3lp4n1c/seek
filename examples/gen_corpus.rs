//! Deterministic, dependency-free synthetic corpus generator for `seek` benchmarks.
//!
//! ```text
//! cargo run --release --example gen_corpus -- <out_dir> [preset] [seed]
//! cargo run --release --example gen_corpus -- <out_dir> <seed>
//! ```
//!
//! Presets:
//!   `laravel`   — small Laravel-like PHP/TypeScript/Blade application (~470 files, ~2 MiB)
//!   `workspace` — multi-repo mixed-language workspace (~4.2k files, ~28 MiB on disk,
//!                 ~24 MiB of searchable text) with ignored `node_modules`/`vendor`/
//!                 `target`/`dist`/`tmp` noise, nested `.gitignore` files, sensitive
//!                 files (`.env`, `*.pem`, `id_rsa`) and binary blobs.
//!
//! Everything is generated from a SplitMix64 PRNG seeded by `seed` (default
//! `0x5EECC0DE`), so a given `(preset, seed)` produces byte-for-byte identical
//! trees on every platform. Only `std` is used.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const DEFAULT_SEED: u64 = 0x5EEC_C0DE;
const DEFAULT_PRESET: &str = "workspace";

const USAGE: &str = "\
Usage: gen_corpus <out_dir> [preset] [seed]
       gen_corpus <out_dir> <seed>

Generates a deterministic synthetic corpus for the seek benchmark suite.

Presets:
  laravel    small Laravel-like PHP/TS/Blade application (~470 files, ~2 MiB)
  workspace  multi-repo mixed-language workspace with noise and ignore rules
             (~4.2k files, ~28 MiB on disk; default)

Arguments:
  out_dir    destination directory; must not exist or be empty
  preset     laravel | workspace (default: workspace)
  seed       decimal or 0x-prefixed u64 (default: 0x5EECC0DE)

Examples:
  gen_corpus /tmp/corpus laravel
  gen_corpus /tmp/corpus workspace 42
  gen_corpus /tmp/corpus 0x5EECC0DE
";

// ---------------------------------------------------------------------------
// PRNG
// ---------------------------------------------------------------------------

/// SplitMix64: tiny, fast, deterministic across platforms (pure wrapping u64 math).
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    fn range(&mut self, lo: usize, hi_inclusive: usize) -> usize {
        if hi_inclusive <= lo {
            lo
        } else {
            lo + self.below(hi_inclusive - lo + 1)
        }
    }

    fn chance(&mut self, num: u32, den: u32) -> bool {
        self.below(den.max(1) as usize) < num as usize
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        let idx = self.below(items.len());
        items[idx]
    }

    fn ident(&mut self) -> String {
        if self.chance(1, 3) {
            format!(
                "{}_{}_{}",
                self.pick(ADJECTIVES),
                self.pick(NOUNS),
                self.pick(VERBS)
            )
        } else {
            format!("{}_{}", self.pick(VERBS), self.pick(NOUNS))
        }
    }
}

const ADJECTIVES: &[&str] = &[
    "active", "archived", "pending", "primary", "shared", "legacy", "compact", "extended",
    "remote", "local", "nested", "staged", "verified", "draft", "signed", "cached",
];

const VERBS: &[&str] = &[
    "create",
    "update",
    "delete",
    "fetch",
    "list",
    "approve",
    "publish",
    "cancel",
    "sync",
    "render",
    "resolve",
    "expand",
    "merge",
    "parse",
    "format",
    "collect",
    "dispatch",
    "validate",
    "schedule",
    "reconcile",
    "compute",
    "load",
    "store",
    "flush",
    "inspect",
    "enqueue",
    "transform",
    "compare",
];

const NOUNS: &[&str] = &[
    "ticket", "user", "project", "comment", "invoice", "session", "record", "payload", "request",
    "response", "handler", "service", "client", "worker", "cursor", "buffer", "batch", "summary",
    "report", "config", "route", "filter", "scope", "window", "attempt", "retry", "snapshot",
    "segment", "channel", "entry", "token", "queue", "panel", "schema", "table", "column", "field",
    "asset", "bundle", "metric", "event", "audit", "label", "branch", "commit", "release",
];

const NUMS: &[&str] = &[
    "0", "1", "2", "3", "4", "5", "8", "10", "12", "16", "20", "24", "32", "42", "64", "100",
    "128", "250", "256", "500", "512", "1000",
];

const TODO_NOTES: &[&str] = &[
    "validate the payload before persisting",
    "replace the stub with a real repository query",
    "add pagination once the API contract is final",
    "handle the empty-result case before shipping",
    "double-check retry behaviour on timeout",
    "move this branch behind a feature flag",
    "document the expected response shape",
    "deduplicate records before rendering",
    "clean up the temporary compatibility shim",
    "measure this path before tuning the batch size",
    "wire up structured logging for failures",
    "confirm timezone handling in the date formatter",
    "avoid loading every row into memory",
    "add a regression test for the edge case",
    "revisit the cache invalidation window",
    "split this helper into smaller pieces",
    "guard against missing optional fields",
    "prefer the shared client instead of a new instance",
    "bound the queue length under backpressure",
    "verify permissions before mutating state",
];

// ---------------------------------------------------------------------------
// Line templates (synthetic but realistic-looking source lines)
// ---------------------------------------------------------------------------

const PHP_TEMPLATES: &[&str] = &[
    "        ${a} = {b}::query()->where('status', '{c}')->orderBy('created_at', 'desc')->paginate({n});",
    "        $validated = $request->validated();",
    "        Log::info('{a} updated', ['id' => ${b}->id]);",
    "        if (! ${a}) {",
    "        }",
    "        return response()->json(['data' => ${a}, 'message' => '{b}']);",
    "        $result = DB::transaction(function () use ($request) {",
    "            return ${a}->save();",
    "        });",
    "        $this->authorize('{a}', ${b});",
    "        event(new {a}Event(${b}));",
    "        dispatch(new {a}Job(${b}));",
    "        $collection = ${a}::with(['{b}', '{c}'])->get();",
    "        if (! $request->user()->can('{a}', ${b})) { abort(403); }",
    "        $total = ${a}->sum('{b}');",
    "        cache()->remember('{a}:{n}', {n}, fn () => ${b}->count());",
    "        Validator::make($request->all(), ['{a}' => 'required|string|max:{n}'])->validate();",
    "        return redirect()->route('{a}.index')->with('status', '{b}');",
    "        $now = now()->toIso8601String();",
    "        foreach (${a} as $item) {",
    "            ${b}->items()->attach($item->id);",
    "        }",
];

const TS_TEMPLATES: &[&str] = &[
    "  const {a} = await api.get<{b}[]>('/api/{c}?page=' + page);",
    "  if (!response.ok) {",
    "    throw new Error('Failed to load {a}');",
    "  }",
    "  return {a}.map((item) => ({ ...item, selected: false }));",
    "export function {a}({b}: {c}): string {",
    "  return `${b.firstName} ${b.lastName}`.trim();",
    "  const [state, setState] = useState<{a} | null>(null);",
    "  useEffect(() => {",
    "    void load{a}();",
    "  }, [id]);",
    "  const total = items.reduce((sum, item) => sum + item.amount, 0);",
    "  logger.debug('{a} rendered', { id, count: items.length });",
    "  if (!token) {\n    return null;\n  }",
    "  export interface {a} { id: number; name: string; status: '{b}'; }",
    "  const params = new URLSearchParams({ q: '{a}', page: String({n}) });",
    "  setLoading(true);",
    "  try {",
    "  } catch (error) {",
    "    console.error('{a} failed', error);",
    "  } finally {",
    "    setLoading(false);",
    "  }",
];

const BLADE_TEMPLATES: &[&str] = &[
    "    <div class=\"{a}-panel card\">",
    "        <h2 class=\"card-title\">{{ $item->name }}</h2>",
    "        @foreach (${a} as $item)",
    "            <x-{b}-row :item=\"$item\" />",
    "        @endforeach",
    "        @if (${a}->isEmpty())",
    "            <p class=\"text-muted\">No {a} found.</p>",
    "        @endif",
    "    </div>",
    "    <button type=\"button\" class=\"btn btn-primary\" wire:click=\"{a}\">",
    "        {{ __('{a}.actions.{b}') }}",
    "    </button>",
    "    <input type=\"text\" name=\"{a}\" value=\"{{ old('{a}') }}\" class=\"form-control\" />",
    "    @csrf",
    "    <span class=\"badge badge-{b}\">{{ $item->status }}</span>",
];

const RUST_TEMPLATES: &[&str] = &[
    "    let {a} = {b}.iter().filter(|item| item.is_active()).count();",
    "    if {a}.is_empty() {",
    "        return Err(Error::new(\"{a} is empty\"));",
    "    }",
    "    let mut {a} = Vec::with_capacity({n});",
    "    for item in items {",
    "        {a}.push(item.{b}());",
    "    }",
    "    tracing::debug!(count = {a}.len(), \"{b} loaded\");",
    "    match {a}.status() {",
    "        Status::Open => self.handle_open({a}),",
    "        _ => Ok(()),",
    "    }",
    "    let {a} = serde_json::to_string(&payload)?;",
    "    pub fn {a}(&self, id: u64) -> Result<Option<{b}>> {",
    "        self.{c}_repo.find_by_id(id)",
    "    }",
    "    #[derive(Debug, Clone, Serialize, Deserialize)]",
    "    pub struct {a} {",
    "        pub id: u64,",
    "        pub name: String,",
    "    }",
    "    let elapsed = started.elapsed();",
    "    assert_eq!({a}.len(), {n});",
    "    let {a} = self.{b}(&request).await?;",
];

const GO_TEMPLATES: &[&str] = &[
    "    {a} := s.{b}Repo.FindByID(ctx, id)",
    "    if err != nil {",
    "        return fmt.Errorf(\"{a}: %w\", err)",
    "    }",
    "    log.Printf(\"{a} processed %d items\", len({b}))",
    "    for _, item := range items {",
    "        if item.Status == \"{b}\" {",
    "            continue",
    "        }",
    "        result = append(result, item)",
    "    }",
    "    req := &pb.{a}Request{Id: id, Page: {n}}",
    "    if {a}.IsEmpty() {",
    "        return nil, status.Error(codes.NotFound, \"{b}\")",
    "    }",
    "    w.WriteHeader(http.StatusOK)",
    "    _, _ = w.Write([]byte(\"{a}\"))",
    "    ticker := time.NewTicker({n} * time.Second)",
    "    defer ticker.Stop()",
    "    defer rows.Close()",
    "    if err := json.NewDecoder(r.Body).Decode(&req); err != nil {",
    "    return nil",
    "    }",
];

const PY_TEMPLATES: &[&str] = &[
    "    {a} = self.{b}_client.fetch({c}, limit={n})",
    "    if not {a}:",
    "        raise ValueError(\"{a} is required\")",
    "    return [item for item in {a} if item.is_active]",
    "    for item in items:",
    "        total += item.amount",
    "    logger.debug(\"{a} loaded %d rows\", len({b}))",
    "    with self._lock:",
    "        self._cache[\"{a}\"] = {b}",
    "    try:",
    "    except KeyError as exc:",
    "        raise LookupError(f\"{a} not found\") from exc",
    "    return {\"{a}\": {b}.dict(), \"count\": {n}}",
    "    class {a}(BaseModel):",
    "        name: str",
    "        status: str = \"{b}\"",
    "    @property",
    "    def {a}(self) -> str:",
    "        return self.{b}.strip().lower()",
    "    payload = {\"id\": {n}, \"name\": \"{a}\"}",
    "    async def {a}(self, session: AsyncSession) -> None:",
];

const MARKDOWN_TEMPLATES: &[&str] = &[
    "## {a}",
    "The {a} module handles {b} scheduling and {c} bookkeeping for the service.",
    "- **{a}**: track {b} state and retry failed jobs up to {n} times.",
    "- [ ] Add integration coverage for {a}.",
    "```bash",
    "cargo test -p {c} {a}",
    "```",
    "See the {a} runbook for rollout and rollback steps.",
    "| Field | Type | Notes |",
    "| --- | --- | --- |",
    "| `{a}` | string | logical name of the {b} |",
    "1. Deploy the {a} change behind a feature flag.",
    "2. Verify {b} metrics in the dashboard for {n} minutes.",
    "> Note: {a} depends on the shared {b} crate.",
];

const YAML_TEMPLATES: &[&str] = &[
    "  {a}:",
    "    enabled: true",
    "    retries: {n}",
    "    endpoint: \"https://{a}.internal.example/{b}\"",
    "    timeout_seconds: {n}",
    "  - name: {a}",
    "    image: ghcr.io/example/{b}:latest",
    "    resources:",
    "      limits:",
    "        memory: \"{n}Mi\"",
    "    env:",
    "      - name: {a}",
    "  replicas: {n}",
];

const SQL_TEMPLATES: &[&str] = &[
    "CREATE TABLE {a} (",
    "    id BIGSERIAL PRIMARY KEY,",
    "    name VARCHAR({n}) NOT NULL,",
    "    status VARCHAR({n}) DEFAULT '{b}',",
    "    created_at TIMESTAMPTZ NOT NULL DEFAULT now()",
    ");",
    "INSERT INTO {a} (name, status) VALUES ('{b}', 'active');",
    "SELECT count(*) FROM {a} WHERE status = '{b}';",
    "CREATE INDEX idx_{a}_{b} ON {a} ({b});",
    "ALTER TABLE {a} ADD COLUMN {b} TEXT;",
    "UPDATE {a} SET status = '{b}' WHERE id = {n};",
];

const SHELL_TEMPLATES: &[&str] = &[
    "  {a}=\"$({b} --format json {c})\"",
    "  if [ -z \"${API_URL:-}\" ]; then",
    "    echo \"{a} is not set\" >&2",
    "    exit 1",
    "  fi",
    "  for item in \"$@\"; do",
    "    echo \"processing {a}: $item\"",
    "  done",
    "  curl -fsS \"$API_URL/{a}\" | jq -r '.status'",
    "  {b} --output \"build/{a}.json\" --limit {n}",
];

const TF_TEMPLATES: &[&str] = &[
    "resource \"aws_{b}\" \"{a}\" {",
    "  name = \"{a}-{b}\"",
    "  count = var.enabled ? {n} : 0",
    "  tags = merge(local.common_tags, { Environment = var.environment })",
    "}",
    "variable \"{a}\" {",
    "  type = string",
    "  default = \"{b}\"",
    "}",
    "output \"{a}\" {",
    "  value = aws_{b}.{a}.id",
    "}",
];

const CSS_TEMPLATES: &[&str] = &[
    "  .{a}-panel {",
    "    display: flex;",
    "    gap: 12px;",
    "    padding: {n}px;",
    "  }",
    "  .{a}-{b}:hover {",
    "    background-color: var(--color-{b});",
    "  }",
    "  .{a}__header {",
    "    font-weight: 600;",
    "    color: var(--color-text);",
    "  }",
];

#[derive(Clone, Copy)]
enum Lang {
    Php,
    Ts,
    Blade,
    Rust,
    Go,
    Python,
    Markdown,
    Yaml,
    Sql,
    Shell,
    Tf,
    Css,
}

impl Lang {
    fn templates(self) -> &'static [&'static str] {
        match self {
            Lang::Php => PHP_TEMPLATES,
            Lang::Ts => TS_TEMPLATES,
            Lang::Blade => BLADE_TEMPLATES,
            Lang::Rust => RUST_TEMPLATES,
            Lang::Go => GO_TEMPLATES,
            Lang::Python => PY_TEMPLATES,
            Lang::Markdown => MARKDOWN_TEMPLATES,
            Lang::Yaml => YAML_TEMPLATES,
            Lang::Sql => SQL_TEMPLATES,
            Lang::Shell => SHELL_TEMPLATES,
            Lang::Tf => TF_TEMPLATES,
            Lang::Css => CSS_TEMPLATES,
        }
    }
}

/// Expands `{a}`, `{b}`, `{c}` and `{n}` tokens in `tpl` directly into `out`.
fn render_into(out: &mut String, tpl: &str, a: &str, b: &str, c: &str, n: &str) {
    let bytes = tpl.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' && i + 2 < bytes.len() && bytes[i + 2] == b'}' {
            let replacement = match bytes[i + 1] {
                b'a' => Some(a),
                b'b' => Some(b),
                b'c' => Some(c),
                b'n' => Some(n),
                _ => None,
            };
            if let Some(rep) = replacement {
                out.push_str(rep);
                i += 3;
                continue;
            }
        }
        match tpl[i..].chars().next() {
            Some(ch) => {
                out.push(ch);
                i += ch.len_utf8();
            }
            None => break,
        }
    }
}

fn push_filler(rng: &mut Rng, lang: Lang, lines: usize, todo_den: u32, out: &mut String) {
    let ids: [String; 12] = std::array::from_fn(|_| rng.ident());
    let templates = lang.templates();
    for _ in 0..lines {
        if todo_den > 0 && rng.chance(1, todo_den) {
            let tag = if rng.chance(1, 4) { "FIXME" } else { "TODO" };
            let note: &str = rng.pick(TODO_NOTES);
            match lang {
                Lang::Markdown => {
                    let _ = writeln!(out, "> {tag}: {note}");
                }
                Lang::Python | Lang::Shell | Lang::Yaml | Lang::Tf => {
                    let _ = writeln!(out, "# {tag}: {note}");
                }
                Lang::Sql => {
                    let _ = writeln!(out, "-- {tag}: {note}");
                }
                Lang::Blade => {
                    let _ = writeln!(out, "{{{{-- {tag}: {note} --}}}}");
                }
                _ => {
                    let _ = writeln!(out, "// {tag}: {note}");
                }
            }
            continue;
        }
        let a = &ids[rng.below(ids.len())];
        let b = &ids[rng.below(ids.len())];
        let c = &ids[rng.below(ids.len())];
        let n: &str = rng.pick(NUMS);
        let tpl = templates[rng.below(templates.len())];
        render_into(out, tpl, a, b, c, n);
        out.push('\n');
    }
}

#[derive(Clone, Copy)]
enum Profile {
    Small,
    Laravel,
    Workspace,
}

fn pick_lines(rng: &mut Rng, profile: Profile) -> usize {
    let tier = rng.below(100);
    match profile {
        Profile::Small => rng.range(8, 45),
        Profile::Laravel => {
            if tier < 55 {
                rng.range(16, 58)
            } else if tier < 88 {
                rng.range(58, 145)
            } else {
                rng.range(145, 300)
            }
        }
        Profile::Workspace => {
            if tier < 50 {
                rng.range(25, 95)
            } else if tier < 87 {
                rng.range(95, 260)
            } else {
                rng.range(260, 640)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// File builders
// ---------------------------------------------------------------------------

fn php_file(
    rng: &mut Rng,
    namespace: &str,
    class: &str,
    extends: &str,
    lines: usize,
    todo_den: u32,
    prologue: &[&str],
) -> String {
    let mut s = String::with_capacity(lines * 56 + 768);
    let _ = writeln!(
        s,
        "<?php\n\ndeclare(strict_types=1);\n\nnamespace {namespace};\n"
    );
    let _ = writeln!(
        s,
        "use Illuminate\\Http\\Request;\nuse Illuminate\\Support\\Facades\\DB;\nuse Illuminate\\Support\\Facades\\Log;\n"
    );
    let _ = writeln!(
        s,
        "/**\n * {class}\n */\nclass {class} extends {extends}\n{{"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Php, lines, todo_den, &mut s);
    s.push_str("}\n");
    s
}

fn ts_file(rng: &mut Rng, title: &str, lines: usize, todo_den: u32, prologue: &[&str]) -> String {
    let mut s = String::with_capacity(lines * 48 + 512);
    let _ = writeln!(
        s,
        "// {title}\n// Synthetic source for the seek benchmark corpus.\n"
    );
    let _ = writeln!(
        s,
        "import type {{ ApiResponse }} from '@/types';\nimport {{ api }} from '@/api/client';\n"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Ts, lines, todo_den, &mut s);
    s
}

fn rust_file(
    rng: &mut Rng,
    module: &str,
    lines: usize,
    todo_den: u32,
    prologue: &[&str],
) -> String {
    let mut s = String::with_capacity(lines * 52 + 512);
    let _ = writeln!(
        s,
        "//! {module} (synthetic benchmark corpus).\n#![allow(dead_code)]\n"
    );
    let _ = writeln!(
        s,
        "use serde::{{Deserialize, Serialize}};\nuse crate::error::Error;\n"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Rust, lines, todo_den, &mut s);
    s
}

fn go_file(
    rng: &mut Rng,
    package: &str,
    title: &str,
    lines: usize,
    todo_den: u32,
    prologue: &[&str],
) -> String {
    let mut s = String::with_capacity(lines * 50 + 640);
    let _ = writeln!(
        s,
        "// {title} (synthetic benchmark corpus).\npackage {package}\n"
    );
    let _ = writeln!(
        s,
        "import (\n    \"context\"\n    \"encoding/json\"\n    \"fmt\"\n    \"log\"\n    \"net/http\"\n    \"time\"\n)\n"
    );
    let _ = writeln!(
        s,
        "var (\n    _ = context.Background\n    _ = json.Marshal\n    _ = fmt.Errorf\n    _ = log.Printf\n    _ = http.StatusOK\n    _ = time.Second\n)\n"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Go, lines, todo_den, &mut s);
    s
}

fn py_file(rng: &mut Rng, module: &str, lines: usize, todo_den: u32, prologue: &[&str]) -> String {
    let mut s = String::with_capacity(lines * 48 + 512);
    let _ = writeln!(
        s,
        "\"\"\"{module} (synthetic benchmark corpus).\"\"\"\n\nfrom __future__ import annotations\n\nimport logging\nfrom dataclasses import dataclass\n\nlogger = logging.getLogger(__name__)\n"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Python, lines, todo_den, &mut s);
    s
}

fn blade_file(
    rng: &mut Rng,
    title: &str,
    lines: usize,
    todo_den: u32,
    prologue: &[&str],
) -> String {
    let mut s = String::with_capacity(lines * 48 + 512);
    let _ = writeln!(
        s,
        "@extends('layouts.app')\n\n@section('title', '{title}')\n\n@section('content')\n<div class=\"container\">"
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Blade, lines, todo_den, &mut s);
    s.push_str("</div>\n@endsection\n");
    s
}

fn plain_file(
    rng: &mut Rng,
    lang: Lang,
    header: &str,
    lines: usize,
    todo_den: u32,
    prologue: &[&str],
) -> String {
    let mut s = String::with_capacity(lines * 48 + header.len() + 256);
    s.push_str(header);
    if !header.is_empty() && !header.ends_with('\n') {
        s.push('\n');
    }
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, lang, lines, todo_den, &mut s);
    s
}

fn md_file(rng: &mut Rng, title: &str, lines: usize, todo_den: u32, prologue: &[&str]) -> String {
    let header = format!("# {title}\n");
    plain_file(rng, Lang::Markdown, &header, lines, todo_den, prologue)
}

fn php_config_file(rng: &mut Rng, entries: usize, prologue: &[&str]) -> String {
    const VALUES: &[&str] = &[
        "'local'",
        "'production'",
        "'database'",
        "'file'",
        "'redis'",
        "'sync'",
        "true",
        "false",
        "null",
        "3600",
        "'stack'",
        "'single'",
    ];
    let mut s = String::from("<?php\n\nreturn [\n");
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    for _ in 0..entries {
        let key = format!("{}_{}", rng.pick(VERBS), rng.pick(NOUNS));
        let val = rng.pick(VALUES);
        let _ = writeln!(s, "    '{key}' => {val},");
    }
    s.push_str("];\n");
    s
}

fn routes_file(rng: &mut Rng, lines: usize, todo_den: u32, prologue: &[&str]) -> String {
    let mut s = String::from(
        "<?php\n\nuse Illuminate\\Support\\Facades\\Route;\nuse App\\Http\\Controllers\\DashboardController;\nuse App\\Http\\Controllers\\TicketController;\nuse App\\Http\\Controllers\\UserController;\nuse App\\Http\\Controllers\\Auth\\AuthenticatedSessionController;\n\n",
    );
    for line in prologue {
        let _ = writeln!(s, "{line}");
    }
    push_filler(rng, Lang::Php, lines, todo_den, &mut s);
    s
}

fn migration_file(rng: &mut Rng, table: &str, lines: usize, todo_den: u32) -> String {
    let mut s = String::with_capacity(lines * 48 + 768);
    let _ = writeln!(
        s,
        "<?php\n\nuse Illuminate\\Database\\Migrations\\Migration;\nuse Illuminate\\Database\\Schema\\Blueprint;\nuse Illuminate\\Support\\Facades\\Schema;\n\nreturn new class extends Migration\n{{\n    public function up(): void\n    {{\n        Schema::create('{table}', function (Blueprint $table) {{\n            $table->id();"
    );
    for _ in 0..rng.range(3, 9) {
        let col = rng.ident();
        let ty = rng.pick(&["string", "text", "integer", "boolean", "timestamp", "json"]);
        let _ = writeln!(s, "            $table->{ty}('{col}')->nullable();");
    }
    let _ = writeln!(
        s,
        "            $table->timestamps();\n        }});\n    }}\n\n    public function down(): void\n    {{\n        Schema::dropIfExists('{table}');\n    }}\n}};"
    );
    push_filler(rng, Lang::Php, lines / 3, todo_den, &mut s);
    s
}

fn binary_blob(rng: &mut Rng, len: usize, magic: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(magic);
    while v.len() < len {
        v.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    v.truncate(len);
    if len > 32 {
        v[16] = 0;
        v[24] = 0;
    }
    v
}

fn join_rel(root: &str, tail: &str) -> String {
    if root.is_empty() {
        tail.to_string()
    } else {
        format!("{root}/{tail}")
    }
}

// ---------------------------------------------------------------------------
// Corpus writer
// ---------------------------------------------------------------------------

struct Gen {
    rng: Rng,
    out: PathBuf,
    dirs: BTreeSet<PathBuf>,
    written: BTreeMap<PathBuf, (u64, bool)>,
}

impl Gen {
    fn new(out: PathBuf, seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            out,
            dirs: BTreeSet::new(),
            written: BTreeMap::new(),
        }
    }

    fn ensure_dirs(&mut self, rel: &Path) -> io::Result<()> {
        let mut acc = PathBuf::new();
        for comp in rel.components() {
            acc.push(comp.as_os_str());
            if !self.dirs.contains(&acc) {
                fs::create_dir_all(self.out.join(&acc))?;
                self.dirs.insert(acc.clone());
            }
        }
        Ok(())
    }

    fn ensure_dir_path(&mut self, rel: &str) -> io::Result<()> {
        self.ensure_dirs(Path::new(rel))
    }

    fn write_bytes(&mut self, rel: &str, bytes: &[u8], excluded: bool) -> io::Result<()> {
        let rel_path = Path::new(rel);
        if let Some(parent) = rel_path.parent() {
            self.ensure_dirs(parent)?;
        }
        let abs = self.out.join(rel_path);
        fs::write(&abs, bytes)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", abs.display())))?;
        self.written
            .insert(rel_path.to_path_buf(), (bytes.len() as u64, excluded));
        Ok(())
    }

    fn write_str(&mut self, rel: &str, content: &str, excluded: bool) -> io::Result<()> {
        self.write_bytes(rel, content.as_bytes(), excluded)
    }

    fn write_in(&mut self, root: &str, rel: &str, content: &str, excluded: bool) -> io::Result<()> {
        let full = join_rel(root, rel);
        self.write_str(&full, content, excluded)
    }
}

// ---------------------------------------------------------------------------
// Laravel-like application preset
// ---------------------------------------------------------------------------

const LARAVEL_MODULES: &[&str] = &[
    "Ticket",
    "User",
    "Project",
    "Comment",
    "Attachment",
    "Team",
    "Billing",
    "Invoice",
    "Subscription",
    "Notification",
    "Report",
    "Audit",
    "Search",
    "Tag",
    "Role",
    "Permission",
    "Webhook",
    "Import",
    "Export",
    "Dashboard",
    "Category",
    "Priority",
    "Sla",
    "KnowledgeBase",
    "Automation",
    "Integration",
    "Workspace",
    "Activity",
    "Label",
    "Milestone",
];

const CONTROLLERS_MAIN: &[(&str, &str)] = &[
    ("TicketController", "Ticket"),
    ("UserController", "User"),
    ("ProjectController", "Project"),
    ("CommentController", "Comment"),
    ("TeamController", "Team"),
    ("ReportController", "Report"),
    ("SearchController", "Search"),
    ("NotificationController", "Notification"),
    ("DashboardController", "Dashboard"),
    ("SettingsController", "Setting"),
];

const CONTROLLERS_API: &[(&str, &str)] = &[
    ("TicketApiController", "Ticket"),
    ("UserApiController", "User"),
    ("ProjectApiController", "Project"),
    ("CommentApiController", "Comment"),
];

const CONTROLLERS_AUTH: &[(&str, &str)] = &[
    ("AuthenticatedSessionController", "Session"),
    ("RegisteredUserController", "User"),
    ("PasswordResetLinkController", "Reset"),
    ("NewPasswordController", "Password"),
    ("ConfirmablePasswordController", "Password"),
    ("EmailVerificationNotificationController", "Verification"),
    ("VerifyEmailController", "Email"),
];

const MIDDLEWARE: &[(&str, bool)] = &[
    ("Authenticate", true),
    ("AuthenticateSession", true),
    ("EncryptCookies", false),
    ("VerifyCsrfToken", false),
    ("RedirectIfAuthenticated", true),
    ("EnsureEmailIsVerified", false),
    ("TrimStrings", false),
    ("TrustProxies", false),
    ("ThrottleRequests", false),
    ("CheckPermission", false),
    ("SetLocale", false),
    ("LogRequests", false),
];

const MODELS: &[&str] = &[
    "User",
    "Ticket",
    "Comment",
    "Attachment",
    "Team",
    "Project",
    "Role",
    "Permission",
    "Tag",
    "AuditLog",
    "Notification",
    "Setting",
];

const MIGRATION_TABLES: &[&str] = &[
    "users",
    "password_reset_tokens",
    "sessions",
    "tickets",
    "comments",
    "attachments",
    "teams",
    "team_user",
    "projects",
    "project_user",
    "roles",
    "permissions",
    "role_user",
    "permission_role",
    "tags",
    "taggables",
    "audit_logs",
    "notifications",
    "settings",
    "webhooks",
    "subscriptions",
    "invoices",
    "jobs",
    "failed_jobs",
];

#[derive(Clone, Copy)]
struct ControllerStyle {
    authenticate: bool,
    naive: bool,
}

impl ControllerStyle {
    const PLAIN: Self = Self {
        authenticate: false,
        naive: false,
    };
    const AUTH: Self = Self {
        authenticate: true,
        naive: false,
    };
    const NAIVE: Self = Self {
        authenticate: false,
        naive: true,
    };
}

fn controller_file(
    rng: &mut Rng,
    namespace: &str,
    class: &str,
    resource: &str,
    lines: usize,
    todo_den: u32,
    style: ControllerStyle,
) -> String {
    let res = resource.to_ascii_lowercase();
    let plural = format!("{res}s");
    let mut prologue = vec![
        "    public function __construct()\n    {\n        $this->middleware('auth');\n    }"
            .to_string(),
        format!(
            "    public function index(Request $request): mixed\n    {{\n        ${res} = {resource}::query()->latest()->paginate(20);\n        return view('{plural}.index', ['{plural}' => ${res}]);\n    }}"
        ),
        format!(
            "    public function store(Request $request): mixed\n    {{\n        $validated = $request->validated();\n        ${res} = {resource}::create($validated);\n        dispatch(new RebuildSearchIndexJob(${res}));\n        return redirect()->route('{plural}.show', ${res});\n    }}"
        ),
    ];
    if style.authenticate {
        prologue.push(
            "    /**\n     * authenticate the current request against the configured guard.\n     */\n    protected function authenticateRequest(Request $request): bool\n    {\n        // authenticate the session guard before returning the user.\n        return $request->user() !== null;\n    }"
                .to_string(),
        );
    }
    if style.naive {
        prologue.push(
            "    // Legacy note: naïve_controller redirects used to live here.\n    protected string $legacyRedirect = 'dashboard';"
                .to_string(),
        );
    }
    let refs: Vec<&str> = prologue.iter().map(String::as_str).collect();
    php_file(rng, namespace, class, "Controller", lines, todo_den, &refs)
}

fn middleware_file(rng: &mut Rng, class: &str, lines: usize, todo_den: u32, auth: bool) -> String {
    let mut prologue: Vec<String> = Vec::new();
    if auth {
        prologue.push(
            "    /**\n     * authenticate the incoming request before it reaches the controller.\n     */\n    public function handle(Request $request, \\Closure $next): mixed\n    {\n        // authenticate the session guard and redirect guests to the login page.\n        if (! $request->user()) {\n            return redirect()->route('login');\n        }\n\n        return $next($request);\n    }"
                .to_string(),
        );
    }
    if class == "Authenticate" {
        prologue.push(
            "    // Legacy note: naïve_controller redirects used to live here before the middleware split."
                .to_string(),
        );
    }
    let refs: Vec<&str> = prologue.iter().map(String::as_str).collect();
    php_file(
        rng,
        "App\\Http\\Middleware",
        class,
        "Middleware",
        lines,
        todo_den,
        &refs,
    )
}

fn auth_service_prologue() -> String {
    "    /**\n     * authenticate the given credentials and return a token when valid.\n     */\n    public function authenticate(array $credentials): ?string\n    {\n        // authenticate against the configured guard and rotate the session id.\n        if (! Auth::attempt($credentials)) {\n            return null;\n        }\n\n        return Auth::user()?->createToken('api')->plainTextToken;\n    }"
        .to_string()
}

fn gen_laravel_like(
    g: &mut Gen,
    root: &str,
    modules: &[&str],
    todo_den: u32,
    profile: Profile,
    create_git: bool,
    variant: &str,
) -> io::Result<()> {
    // --- root files -------------------------------------------------------
    g.write_in(
        root,
        ".gitignore",
        "/node_modules\n/vendor\n/public/build\n/public/hot\n/storage/logs/*.log\n*.log\n.DS_Store\n",
        true,
    )?;
    if create_git {
        g.ensure_dir_path(".git")?;
    }
    g.write_in(
        root,
        ".env.example",
        "APP_NAME=SeekApp\nAPP_ENV=local\nAPP_KEY=\nAPP_DEBUG=true\nAPP_URL=http://localhost\n\nDB_CONNECTION=sqlite\nDB_DATABASE=database/database.sqlite\n\nCACHE_STORE=database\nSESSION_DRIVER=database\nQUEUE_CONNECTION=sync\nMAIL_MAILER=log\nVITE_APP_NAME=\"${APP_NAME}\"\n",
        true,
    )?;
    g.write_in(
        root,
        "composer.json",
        "{\n  \"name\": \"seek/synthetic-app\",\n  \"type\": \"project\",\n  \"description\": \"Synthetic Laravel-style benchmark corpus\",\n  \"require\": {\n    \"php\": \"^8.3\",\n    \"laravel/framework\": \"^11.0\"\n  },\n  \"require-dev\": {\n    \"phpunit/phpunit\": \"^11.0\",\n    \"laravel/pint\": \"^1.0\"\n  },\n  \"autoload\": {\n    \"psr-4\": {\n      \"App\\\\\": \"app/\",\n      \"Database\\\\Seeders\\\\\": \"database/seeders/\",\n      \"Database\\\\Factories\\\\\": \"database/factories/\",\n      \"Tests\\\\\": \"tests/\"\n    }\n  },\n  \"scripts\": {\n    \"test\": \"php artisan test\"\n  }\n}\n",
        false,
    )?;
    g.write_in(
        root,
        "package.json",
        "{\n  \"name\": \"seek-synthetic-app\",\n  \"private\": true,\n  \"type\": \"module\",\n  \"scripts\": {\n    \"dev\": \"vite\",\n    \"build\": \"tsc && vite build\",\n    \"test\": \"vitest run\"\n  },\n  \"dependencies\": {\n    \"axios\": \"^1.7.0\",\n    \"pinia\": \"^2.2.0\"\n  },\n  \"devDependencies\": {\n    \"typescript\": \"^5.6.0\",\n    \"vite\": \"^5.4.0\",\n    \"vitest\": \"^2.1.0\"\n  }\n}\n",
        false,
    )?;
    g.write_in(
        root,
        "phpunit.xml",
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<phpunit bootstrap=\"vendor/autoload.php\" colors=\"true\">\n  <testsuites>\n    <testsuite name=\"Feature\">\n      <directory>tests/Feature</directory>\n    </testsuite>\n    <testsuite name=\"Unit\">\n      <directory>tests/Unit</directory>\n    </testsuite>\n  </testsuites>\n</phpunit>\n",
        false,
    )?;
    g.write_in(
        root,
        "tsconfig.json",
        "{\n  \"compilerOptions\": {\n    \"target\": \"ES2022\",\n    \"module\": \"ESNext\",\n    \"moduleResolution\": \"bundler\",\n    \"strict\": true,\n    \"baseUrl\": \".\",\n    \"paths\": { \"@/*\": [\"resources/js/*\"] }\n  },\n  \"include\": [\"resources/js/**/*.ts\", \"resources/js/**/*.vue\"]\n}\n",
        false,
    )?;
    g.write_in(
        root,
        "artisan",
        "#!/usr/bin/env php\n<?php\n\nuse Symfony\\Component\\Console\\Input\\ArgvInput;\n\nrequire __DIR__.'/vendor/autoload.php';\n\n$app = require_once __DIR__.'/bootstrap/app.php';\n$status = $app->handleCommand(new ArgvInput);\n\nexit($status);\n",
        false,
    )?;
    let vite_config = ts_file(
        &mut g.rng,
        "vite.config.ts",
        12,
        0,
        &[
            "import { defineConfig } from 'vite';",
            "export default defineConfig({",
            "  build: { outDir: 'public/build', manifest: true },",
            "});",
        ],
    );
    g.write_in(root, "vite.config.ts", &vite_config, false)?;

    let readme_lines = [
        format!(
            "This is the synthetic `{variant}` Laravel-style application used by the `seek` benchmark suite."
        ),
        String::new(),
        "It exposes ticket and user management screens, an API surface, and middleware that will".to_string(),
        "`authenticate` each request before it reaches a controller.".to_string(),
        "The legacy `naïve_controller` redirect helper is kept for backwards compatibility.".to_string(),
        String::new(),
        "## Layout".to_string(),
        String::new(),
        "- `app/Http/Controllers` — HTTP controllers such as `TicketController` and `UserController`".to_string(),
        "- `app/Http/Middleware` — request middleware, including `Authenticate`".to_string(),
        "- `routes/` — web and API route definitions".to_string(),
        "- `resources/` — Blade views and TypeScript frontend sources".to_string(),
        "- `tests/` — feature and unit tests".to_string(),
    ];
    let readme_refs: Vec<&str> = readme_lines.iter().map(String::as_str).collect();
    let __picked_0 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        &format!("{variant} sample application"),
        __picked_0,
        todo_den,
        &readme_refs,
    );
    g.write_in(root, "README.md", &readme, false)?;

    let arch_lines = [
        "Requests enter through `public/index.php` and pass through the middleware stack.",
        "The `Authenticate` middleware will `authenticate` the session before a controller runs.",
        "The `naïve_controller` helper is preserved for old redirect URLs.",
    ];
    let __picked_1 = pick_lines(&mut g.rng, profile);
    let arch_doc = md_file(
        &mut g.rng,
        "Architecture",
        __picked_1,
        todo_den,
        &arch_lines,
    );
    g.write_in(root, "docs/architecture.md", &arch_doc, false)?;
    let __picked_2 = pick_lines(&mut g.rng, profile);
    let dev_doc = md_file(
        &mut g.rng,
        "Development guide",
        __picked_2,
        todo_den,
        &[
            "Run the test suite with `php artisan test` and the frontend build with `npm run build`.",
        ],
    );
    g.write_in(root, "docs/development.md", &dev_doc, false)?;

    // --- config -----------------------------------------------------------
    for name in [
        "app",
        "auth",
        "cache",
        "database",
        "filesystems",
        "logging",
        "mail",
        "queue",
        "services",
        "session",
    ] {
        let entries = 12 + g.rng.below(18);
        let auth_line =
            ["    // Guards authenticate incoming requests for each configured provider."];
        let prologue: &[&str] = if name == "auth" { &auth_line } else { &[] };
        let content = php_config_file(&mut g.rng, entries, prologue);
        g.write_in(root, &format!("config/{name}.php"), &content, false)?;
    }

    // --- routes -----------------------------------------------------------
    let __picked_3 = pick_lines(&mut g.rng, profile);
    let web_routes = routes_file(
        &mut g.rng,
        __picked_3,
        todo_den,
        &[
            "Route::middleware(['auth', 'verified'])->group(function () {",
            "    Route::get('/dashboard', [DashboardController::class, 'index'])->name('dashboard');",
            "    Route::resource('tickets', TicketController::class);",
            "    Route::resource('users', UserController::class);",
            "});",
        ],
    );
    g.write_in(root, "routes/web.php", &web_routes, false)?;
    let __picked_4 = pick_lines(&mut g.rng, profile);
    let api_routes = routes_file(
        &mut g.rng,
        __picked_4,
        todo_den,
        &[
            "// Sanctum tokens authenticate every API request before routing.",
            "Route::middleware('auth:sanctum')->group(function () {",
            "    Route::apiResource('tickets', TicketController::class);",
            "    Route::apiResource('users', UserController::class);",
            "});",
        ],
    );
    g.write_in(root, "routes/api.php", &api_routes, false)?;
    let __picked_5 = pick_lines(&mut g.rng, profile);
    let auth_routes = routes_file(
        &mut g.rng,
        __picked_5,
        todo_den,
        &[
            "Route::post('/login', [AuthenticatedSessionController::class, 'store']);",
            "Route::post('/logout', [AuthenticatedSessionController::class, 'destroy']);",
            "// Guest sessions authenticate through the AuthenticatedSessionController.",
        ],
    );
    g.write_in(root, "routes/auth.php", &auth_routes, false)?;
    let __picked_6 = pick_lines(&mut g.rng, profile);
    let console_routes = routes_file(
        &mut g.rng,
        __picked_6,
        todo_den,
        &["// Console routes are registered by the application kernel."],
    );
    g.write_in(root, "routes/console.php", &console_routes, false)?;
    let __picked_7 = pick_lines(&mut g.rng, profile);
    let channel_routes = routes_file(
        &mut g.rng,
        __picked_7,
        todo_den,
        &["Broadcast::channel('tickets.{id}', fn ($user, $id) => true);"],
    );
    g.write_in(root, "routes/channels.php", &channel_routes, false)?;

    // --- controllers ------------------------------------------------------
    for &(class, resource) in CONTROLLERS_MAIN {
        let lines = pick_lines(&mut g.rng, profile);
        let content = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers",
            class,
            resource,
            lines,
            todo_den,
            if class == "TicketController" {
                ControllerStyle::NAIVE
            } else {
                ControllerStyle::PLAIN
            },
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/{class}.php"),
            &content,
            false,
        )?;
    }
    for &(class, resource) in CONTROLLERS_API {
        let lines = pick_lines(&mut g.rng, profile);
        let content = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers\\Api",
            class,
            resource,
            lines,
            todo_den,
            ControllerStyle::PLAIN,
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/Api/{class}.php"),
            &content,
            false,
        )?;
    }
    for &(class, resource) in CONTROLLERS_AUTH {
        let lines = pick_lines(&mut g.rng, profile);
        let content = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers\\Auth",
            class,
            resource,
            lines,
            todo_den,
            ControllerStyle::AUTH,
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/Auth/{class}.php"),
            &content,
            false,
        )?;
    }

    // --- middleware -------------------------------------------------------
    for &(class, auth) in MIDDLEWARE {
        let lines = pick_lines(&mut g.rng, profile);
        let content = middleware_file(&mut g.rng, class, lines, todo_den, auth);
        g.write_in(
            root,
            &format!("app/Http/Middleware/{class}.php"),
            &content,
            false,
        )?;
    }

    // --- models -----------------------------------------------------------
    for &model in MODELS {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Models",
            model,
            "Model",
            lines,
            todo_den,
            &[
                "    protected $fillable = ['name', 'status', 'owner_id'];",
                "",
                "    public function owner(): mixed",
                "    {",
                "        return $this->belongsTo(User::class, 'owner_id');",
                "    }",
            ],
        );
        g.write_in(root, &format!("app/Models/{model}.php"), &content, false)?;
    }

    // --- services / repositories / policies / providers -------------------
    for service in [
        "TicketService",
        "AuthService",
        "UserService",
        "ProjectService",
        "ReportService",
        "NotificationService",
        "SearchService",
        "BillingService",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let auth_prologue = auth_service_prologue();
        let refs: Vec<&str> = if service == "AuthService" {
            vec![auth_prologue.as_str()]
        } else {
            vec!["    public function health(): bool\n    {\n        return true;\n    }"]
        };
        let content = php_file(
            &mut g.rng,
            "App\\Services",
            service,
            "Service",
            lines,
            todo_den,
            &refs,
        );
        g.write_in(
            root,
            &format!("app/Services/{service}.php"),
            &content,
            false,
        )?;
    }
    for repo in [
        "TicketRepository",
        "UserRepository",
        "ProjectRepository",
        "CommentRepository",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Repositories",
            repo,
            "Repository",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Repositories/{repo}.php"),
            &content,
            false,
        )?;
    }
    for policy in [
        "TicketPolicy",
        "UserPolicy",
        "ProjectPolicy",
        "CommentPolicy",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Policies",
            policy,
            "Policy",
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("app/Policies/{policy}.php"), &content, false)?;
    }
    for provider in [
        "AppServiceProvider",
        "AuthServiceProvider",
        "RouteServiceProvider",
        "EventServiceProvider",
        "BroadcastServiceProvider",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Providers",
            provider,
            "ServiceProvider",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Providers/{provider}.php"),
            &content,
            false,
        )?;
    }

    // --- jobs / events / listeners ---------------------------------------
    for job in [
        "SendTicketNotification",
        "RebuildSearchIndex",
        "SyncProjectStats",
        "SendWelcomeEmail",
        "GenerateReport",
        "CleanupAttachments",
        "NotifyMentionedUsers",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(&mut g.rng, "App\\Jobs", job, "Job", lines, todo_den, &[]);
        g.write_in(root, &format!("app/Jobs/{job}.php"), &content, false)?;
    }
    for event in [
        "TicketCreated",
        "TicketUpdated",
        "UserRegistered",
        "CommentPosted",
        "ProjectArchived",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Events",
            event,
            "Event",
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("app/Events/{event}.php"), &content, false)?;
    }
    for listener in [
        "SendTicketCreatedNotification",
        "LogUserRegistration",
        "UpdateProjectStats",
        "NotifyMentionedUsers",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Listeners",
            listener,
            "Listener",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Listeners/{listener}.php"),
            &content,
            false,
        )?;
    }

    // --- requests / resources --------------------------------------------
    for req in [
        "StoreTicketRequest",
        "UpdateTicketRequest",
        "StoreUserRequest",
        "UpdateUserRequest",
        "LoginRequest",
        "StoreProjectRequest",
        "StoreCommentRequest",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Http\\Requests",
            req,
            "FormRequest",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Http/Requests/{req}.php"),
            &content,
            false,
        )?;
    }
    for res in [
        "TicketResource",
        "UserResource",
        "ProjectResource",
        "CommentResource",
        "TeamResource",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Http\\Resources",
            res,
            "JsonResource",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Http/Resources/{res}.php"),
            &content,
            false,
        )?;
    }

    // --- console / exceptions --------------------------------------------
    for cmd in [
        "ReindexSearchCommand",
        "PruneOldTicketsCommand",
        "SyncPermissionsCommand",
        "GenerateReportCommand",
        "SendDailyDigestCommand",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Console\\Commands",
            cmd,
            "Command",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Console/Commands/{cmd}.php"),
            &content,
            false,
        )?;
    }
    let kernel_lines = pick_lines(&mut g.rng, profile);
    let kernel = php_file(
        &mut g.rng,
        "App\\Console",
        "Kernel",
        "ConsoleKernel",
        kernel_lines,
        todo_den,
        &[],
    );
    g.write_in(root, "app/Console/Kernel.php", &kernel, false)?;
    let handler_lines = pick_lines(&mut g.rng, profile);
    let handler = php_file(
        &mut g.rng,
        "App\\Exceptions",
        "Handler",
        "ExceptionHandler",
        handler_lines,
        todo_den,
        &[],
    );
    g.write_in(root, "app/Exceptions/Handler.php", &handler, false)?;

    // --- migrations / seeders / factories ---------------------------------
    for (idx, &table) in MIGRATION_TABLES.iter().enumerate() {
        let lines = pick_lines(&mut g.rng, profile);
        let content = migration_file(&mut g.rng, table, lines, todo_den);
        let file = format!(
            "database/migrations/2024_01_01_{:06}_create_{table}_table.php",
            idx + 1
        );
        g.write_in(root, &file, &content, false)?;
    }
    for seeder in [
        "DatabaseSeeder",
        "UserSeeder",
        "TicketSeeder",
        "RoleSeeder",
        "PermissionSeeder",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "Database\\Seeders",
            seeder,
            "Seeder",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("database/seeders/{seeder}.php"),
            &content,
            false,
        )?;
    }
    for factory in [
        "UserFactory",
        "TicketFactory",
        "ProjectFactory",
        "CommentFactory",
        "TeamFactory",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "Database\\Factories",
            factory,
            "Factory",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("database/factories/{factory}.php"),
            &content,
            false,
        )?;
    }

    // --- Blade views ------------------------------------------------------
    g.write_in(
        root,
        "resources/views/layouts/app.blade.php",
        "<!DOCTYPE html>\n<html lang=\"{{ str_replace('_', '-', app()->getLocale()) }}\">\n<head>\n    <meta charset=\"utf-8\">\n    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n    <title>@yield('title', 'Seek App')</title>\n    @vite(['resources/css/app.css', 'resources/js/app.ts'])\n</head>\n<body>\n    @include('layouts.navigation')\n    <main class=\"container\">\n        @yield('content')\n    </main>\n</body>\n</html>\n",
        false,
    )?;
    let guest_layout = blade_file(&mut g.rng, "Guest layout", 10, 0, &[]);
    g.write_in(
        root,
        "resources/views/layouts/guest.blade.php",
        &guest_layout,
        false,
    )?;
    g.write_in(
        root,
        "resources/views/layouts/navigation.blade.php",
        "<nav class=\"navbar\">\n    <a href=\"{{ route('dashboard') }}\" class=\"brand\">Seek App</a>\n    @auth\n        <span class=\"user-name\">{{ auth()->user()->name }}</span>\n    @else\n        <a href=\"{{ route('login') }}\">{{ __('Log in') }}</a>\n    @endauth\n</nav>\n",
        false,
    )?;
    for (name, title, prologue) in [
        (
            "auth/login",
            "Log in",
            vec![
                "    <form method=\"POST\" action=\"{{ route('login') }}\">",
                "        @csrf",
                "        <input type=\"email\" name=\"email\" value=\"{{ old('email') }}\" required />",
                "        <input type=\"password\" name=\"password\" required />",
                "        <button type=\"submit\">{{ __('Log in') }}</button>",
                "    </form>",
            ],
        ),
        (
            "auth/register",
            "Register",
            vec![
                "    <form method=\"POST\" action=\"{{ route('register') }}\">",
                "        @csrf",
                "        <input type=\"text\" name=\"name\" required />",
                "        <input type=\"email\" name=\"email\" required />",
                "        <input type=\"password\" name=\"password\" required />",
                "    </form>",
            ],
        ),
        (
            "auth/forgot-password",
            "Forgot password",
            vec![
                "    <form method=\"POST\" action=\"{{ route('password.email') }}\">",
                "        @csrf",
                "        <input type=\"email\" name=\"email\" required />",
                "    </form>",
            ],
        ),
        (
            "auth/reset-password",
            "Reset password",
            vec![
                "    <form method=\"POST\" action=\"{{ route('password.store') }}\">",
                "        @csrf",
                "        <input type=\"hidden\" name=\"token\" value=\"{{ $request->route('token') }}\">",
                "    </form>",
            ],
        ),
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = blade_file(&mut g.rng, title, lines, todo_den, &prologue);
        g.write_in(
            root,
            &format!("resources/views/{name}.blade.php"),
            &content,
            false,
        )?;
    }
    for (dir, file, title, prologue) in [
        (
            "tickets",
            "index",
            "Tickets",
            vec![
                "    <h1>{{ __('Tickets') }}</h1>",
                "    <a href=\"{{ route('tickets.create') }}\" class=\"btn\">{{ __('New ticket') }}</a>",
            ],
        ),
        (
            "tickets",
            "show",
            "Ticket",
            vec![
                "    <h1>{{ $ticket->title }}</h1>",
                "    <p class=\"meta\">{{ $ticket->status }}</p>",
            ],
        ),
        (
            "tickets",
            "create",
            "New ticket",
            vec![
                "    <form method=\"POST\" action=\"{{ route('tickets.store') }}\">",
                "        @csrf",
            ],
        ),
        (
            "tickets",
            "edit",
            "Edit ticket",
            vec![
                "    <form method=\"POST\" action=\"{{ route('tickets.update', $ticket) }}\">",
                "        @csrf",
                "        @method('PUT')",
            ],
        ),
        (
            "tickets/partials",
            "ticket-row",
            "Ticket row",
            vec![
                "    <tr>",
                "        <td>{{ $ticket->title }}</td>",
                "        <td>{{ $ticket->status }}</td>",
                "    </tr>",
            ],
        ),
        (
            "users",
            "index",
            "Users",
            vec!["    <h1>{{ __('Users') }}</h1>"],
        ),
        (
            "users",
            "show",
            "User",
            vec!["    <h1>{{ $user->name }}</h1>"],
        ),
        (
            "users",
            "edit",
            "Edit user",
            vec![
                "    <form method=\"POST\" action=\"{{ route('users.update', $user) }}\">",
                "        @csrf",
                "        @method('PUT')",
            ],
        ),
        (
            "",
            "dashboard",
            "Dashboard",
            vec!["    <h1>{{ __('Dashboard') }}</h1>"],
        ),
        ("", "home", "Home", vec!["    <h1>{{ __('Welcome') }}</h1>"]),
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = blade_file(&mut g.rng, title, lines, todo_den, &prologue);
        let rel = if dir.is_empty() {
            format!("resources/views/{file}.blade.php")
        } else {
            format!("resources/views/{dir}/{file}.blade.php")
        };
        g.write_in(root, &rel, &content, false)?;
    }

    // --- TypeScript frontend ---------------------------------------------
    for (rel, title, lines) in [
        (
            "resources/js/app.ts",
            "Application bootstrap",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/bootstrap.ts",
            "HTTP bootstrap",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/echo.ts",
            "Broadcast client",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/types.ts",
            "Shared types",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/api/client.ts",
            "API client",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/api/tickets.ts",
            "Tickets API",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/api/users.ts",
            "Users API",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/stores/ticketStore.ts",
            "Ticket store",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/stores/userStore.ts",
            "User store",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/components/TicketList.ts",
            "Ticket list",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/components/TicketCard.ts",
            "Ticket card",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/components/UserMenu.ts",
            "User menu",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/components/Modal.ts",
            "Modal",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/components/SearchBar.ts",
            "Search bar",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/pages/Tickets.ts",
            "Tickets page",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/pages/Users.ts",
            "Users page",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/pages/Dashboard.ts",
            "Dashboard page",
            pick_lines(&mut g.rng, profile),
        ),
        (
            "resources/js/utils/format.ts",
            "Formatting helpers",
            pick_lines(&mut g.rng, profile),
        ),
    ] {
        let content = ts_file(&mut g.rng, title, lines, todo_den, &[]);
        g.write_in(root, rel, &content, false)?;
    }
    let __picked_8 = pick_lines(&mut g.rng, profile);
    let auth_ts = ts_file(
        &mut g.rng,
        "resources/js/utils/auth.ts",
        __picked_8,
        todo_den,
        &[
            "// naïve_controller is the legacy redirect target for signed-in users.",
            "export async function authenticate(email: string, password: string): Promise<User> {",
            "  const response = await api.post<ApiResponse<User>>('/auth/login', { email, password });",
            "  return response.data;",
            "}",
        ],
    );
    g.write_in(root, "resources/js/utils/auth.ts", &auth_ts, false)?;

    let css_lines = 40 + g.rng.below(40);
    let css = plain_file(
        &mut g.rng,
        Lang::Css,
        "/* Application styles (synthetic benchmark corpus). */",
        css_lines,
        0,
        &[],
    );
    g.write_in(root, "resources/css/app.css", &css, false)?;

    // --- tests ------------------------------------------------------------
    let feature_tests: &[(&str, &str)] = &[
        ("TicketTest", ""),
        (
            "AuthTest",
            "    public function test_users_can_authenticate_with_valid_credentials(): void\n    {\n        // authenticate a seeded user and assert the session is refreshed.\n        $response = $this->post('/login', ['email' => 'user@example.com', 'password' => 'password']);\n        $response->assertRedirect('/dashboard');\n    }",
        ),
        ("UserTest", ""),
        ("ProjectTest", ""),
        ("CommentTest", ""),
        (
            "SearchTest",
            "    public function test_search_index_handles_naïve_controller_redirect(): void\n    {\n        $this->get('/search?q=ticket')->assertOk();\n    }",
        ),
        ("DashboardTest", ""),
        ("ReportTest", ""),
        (
            "MiddlewareTest",
            "    public function test_guests_are_redirected_by_authenticate_middleware(): void\n    {\n        // The authenticate middleware should reject unauthenticated guests.\n        $this->get('/tickets')->assertRedirect('/login');\n    }",
        ),
        ("ApiTest", ""),
    ];
    for &(class, prologue) in feature_tests {
        let lines = pick_lines(&mut g.rng, profile);
        let refs: Vec<&str> = if prologue.is_empty() {
            vec![
                "    public function test_basic_flow(): void\n    {\n        $this->assertTrue(true);\n    }",
            ]
        } else {
            vec![prologue]
        };
        let content = php_file(
            &mut g.rng,
            "Tests\\Feature",
            class,
            "TestCase",
            lines,
            todo_den,
            &refs,
        );
        g.write_in(root, &format!("tests/Feature/{class}.php"), &content, false)?;
    }
    for (class, prologue) in [
        ("TicketServiceTest", ""),
        (
            "AuthServiceTest",
            "    public function test_service_can_authenticate_credentials(): void\n    {\n        // authenticate should return a token for valid credentials.\n        $this->assertTrue(true);\n    }",
        ),
        ("UserServiceTest", ""),
        ("ProjectServiceTest", ""),
        ("ReportServiceTest", ""),
        ("SearchServiceTest", ""),
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let refs: Vec<&str> = if prologue.is_empty() {
            vec![
                "    public function test_service_returns_expected_result(): void\n    {\n        $this->assertTrue(true);\n    }",
            ]
        } else {
            vec![prologue]
        };
        let content = php_file(
            &mut g.rng,
            "Tests\\Unit",
            class,
            "TestCase",
            lines,
            todo_den,
            &refs,
        );
        g.write_in(root, &format!("tests/Unit/{class}.php"), &content, false)?;
    }

    // --- generated domain modules -----------------------------------------
    for (idx, &module) in modules.iter().enumerate() {
        let lower = module.to_ascii_lowercase();
        let plural = format!("{lower}s");
        for verb in ["Create", "Update", "Delete", "List"] {
            let class = format!("{verb}{module}Action");
            let lines = pick_lines(&mut g.rng, profile);
            let content = php_file(
                &mut g.rng,
                &format!("App\\Actions\\{module}"),
                &class,
                "Action",
                lines,
                todo_den,
                &[],
            );
            g.write_in(
                root,
                &format!("app/Actions/{module}/{class}.php"),
                &content,
                false,
            )?;
        }
        let lines = pick_lines(&mut g.rng, profile);
        let api_controller = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers\\Api",
            &format!("{module}ApiController"),
            module,
            lines,
            todo_den,
            ControllerStyle::PLAIN,
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/Api/{module}ApiController.php"),
            &api_controller,
            false,
        )?;
        let lines = pick_lines(&mut g.rng, profile);
        let model = php_file(
            &mut g.rng,
            "App\\Models",
            module,
            "Model",
            lines,
            todo_den,
            &["    protected $fillable = ['name', 'status', 'owner_id'];"],
        );
        g.write_in(root, &format!("app/Models/{module}.php"), &model, false)?;
        let lines = pick_lines(&mut g.rng, profile);
        let service = php_file(
            &mut g.rng,
            "App\\Services",
            &format!("{module}Service"),
            "Service",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Services/{module}Service.php"),
            &service,
            false,
        )?;
        for view in ["index", "show"] {
            let lines = pick_lines(&mut g.rng, profile);
            let content = blade_file(
                &mut g.rng,
                &format!("{module} {view}"),
                lines,
                todo_den,
                &[&format!("    <h1>{module} {view}</h1>")],
            );
            g.write_in(
                root,
                &format!("resources/views/{plural}/{view}.blade.php"),
                &content,
                false,
            )?;
        }
        for suffix in ["Panel", "Table"] {
            let lines = pick_lines(&mut g.rng, profile);
            let content = ts_file(
                &mut g.rng,
                &format!("{module}{suffix}"),
                lines,
                todo_den,
                &[],
            );
            g.write_in(
                root,
                &format!("resources/js/components/{module}{suffix}.ts"),
                &content,
                false,
            )?;
        }
        let lines = pick_lines(&mut g.rng, profile);
        let test = php_file(
            &mut g.rng,
            "Tests\\Feature",
            &format!("{module}Test"),
            "TestCase",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("tests/Feature/{module}Test.php"),
            &test,
            false,
        )?;
        let lines = pick_lines(&mut g.rng, profile);
        let migration = migration_file(&mut g.rng, &plural, lines, todo_den);
        g.write_in(
            root,
            &format!(
                "database/migrations/2025_01_01_{:04}_create_{plural}_table.php",
                idx + 1
            ),
            &migration,
            false,
        )?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: shared lists
// ---------------------------------------------------------------------------

const WORKSPACE_GITIGNORE: &str = "/node_modules\n/vendor\n/target\n/dist\n/build\n/coverage\n/tmp\n*.log\n*.tmp\n.DS_Store\n*.pyc\n__pycache__/\n.venv/\n";

const API_MODULES: &[&str] = &[
    "Order",
    "Product",
    "Inventory",
    "Warehouse",
    "Shipment",
    "Supplier",
    "Purchase",
    "Catalog",
    "Customer",
    "Address",
    "Cart",
    "Checkout",
    "Payment",
    "Refund",
    "Invoice",
    "Credit",
    "Coupon",
    "Campaign",
    "Price",
    "Currency",
    "Tax",
    "Zone",
    "Region",
    "Store",
    "Channel",
    "Merchant",
    "Vendor",
    "Contract",
    "Subscription",
    "Plan",
    "Usage",
    "Quota",
    "Feature",
    "Entitlement",
    "Session",
    "Token",
    "Device",
    "Notification",
    "Template",
    "Message",
    "Ticket",
    "Case",
    "Sla",
    "Escalation",
    "Knowledge",
    "Article",
    "Attachment",
    "Asset",
    "Folder",
    "Share",
    "Permission",
    "Role",
    "Team",
    "Member",
    "Invite",
    "Audit",
    "Report",
    "Metric",
    "Alert",
    "Dashboard",
    "Widget",
    "Export",
    "Import",
    "Job",
];

const BILLING_MODULES: &[&str] = &[
    "invoice",
    "subscription",
    "payment",
    "customer",
    "ledger",
    "tax",
    "dunning",
    "pricing",
    "plan",
    "coupon",
    "webhook",
    "report",
    "credit",
    "refund",
    "usage",
    "quota",
    "currency",
    "payout",
    "reconciliation",
    "billing_portal",
    "audit",
    "entitlement",
    "trial",
    "proration",
    "settlement",
    "dispute",
];

const COMMON_MODULES: &[&str] = &[
    "config",
    "error",
    "logging",
    "metrics",
    "tracing",
    "retry",
    "cache",
    "queue",
    "time",
    "ids",
    "pagination",
    "validation",
    "http",
    "json",
    "crypto",
    "fs",
    "process",
    "shutdown",
];

const WORKER_PACKAGES: &[&str] = &[
    "orders",
    "invoices",
    "payments",
    "refunds",
    "shipments",
    "inventory",
    "catalog",
    "pricing",
    "customers",
    "notifications",
    "emails",
    "webhooks",
    "imports",
    "exports",
    "reports",
    "reports_daily",
    "reports_weekly",
    "search_index",
    "audit_log",
    "cleanup",
    "retention",
    "scheduler",
    "dispatcher",
    "dead_letter",
    "rate_limit",
    "metrics",
    "health",
    "tracing",
    "sessions",
    "tokens",
    "files",
    "media",
];

const CLI_PACKAGES: &[&str] = &[
    "cmd_root",
    "cmd_search",
    "cmd_index",
    "cmd_config",
    "cmd_auth",
    "cmd_deploy",
    "cmd_logs",
    "cmd_status",
    "cmd_doctor",
    "cmd_init",
    "cmd_export",
    "cmd_import",
    "pkg_http",
    "pkg_output",
    "pkg_config",
    "pkg_prompt",
    "pkg_cache",
    "pkg_template",
    "pkg_version",
];

const FRONTEND_FEATURES: &[&str] = &[
    "Ticket",
    "User",
    "Project",
    "Billing",
    "Invoice",
    "Subscription",
    "Payment",
    "Customer",
    "Report",
    "Notification",
    "Setting",
    "Auth",
    "Search",
    "Dashboard",
    "Team",
    "Comment",
    "File",
    "Webhook",
    "Audit",
    "Import",
    "Export",
    "Tag",
    "Role",
    "Permission",
    "Analytics",
    "Onboarding",
    "Profile",
    "Calendar",
    "Message",
    "Integration",
    "Admin",
    "Workspace",
    "Activity",
    "Label",
    "Milestone",
    "Knowledge",
    "Automation",
    "Sla",
    "Category",
    "Priority",
    "Attachment",
    "Session",
    "Token",
    "Plan",
    "Coupon",
    "Tax",
    "Ledger",
    "Dunning",
    "Pricing",
    "Catalog",
    "Order",
    "Shipment",
    "Inventory",
    "Warehouse",
    "Supplier",
    "Purchase",
    "Quote",
    "Contract",
    "Document",
    "Template",
];

const ADMIN_FEATURES: &[&str] = &[
    "Dashboard",
    "Tenant",
    "Organization",
    "Workspace",
    "Billing",
    "Plan",
    "Invoice",
    "Seat",
    "Usage",
    "Quota",
    "Role",
    "Permission",
    "User",
    "Team",
    "Invite",
    "Audit",
    "Report",
    "Setting",
    "Integration",
    "Webhook",
    "ApiKey",
    "Job",
    "Queue",
    "Flag",
    "Announcement",
    "Support",
];

const PY_PACKAGES: &[&str] = &[
    "auth",
    "users",
    "billing",
    "invoices",
    "payments",
    "orders",
    "catalog",
    "inventory",
    "shipping",
    "customers",
    "notifications",
    "webhooks",
    "search",
    "reports",
    "analytics",
    "audit",
    "config",
    "logging",
    "metrics",
    "retry",
    "cache",
    "storage",
    "http",
    "cli",
    "templates",
    "validation",
    "scheduling",
    "tenancy",
];

// ---------------------------------------------------------------------------
// Workspace preset: PHP API service
// ---------------------------------------------------------------------------

fn gen_php_service(g: &mut Gen, root: &str, modules: &[&str], todo_den: u32) -> io::Result<()> {
    let profile = Profile::Workspace;
    g.write_in(
        root,
        ".gitignore",
        "/vendor\n/node_modules\n/public/build\n/storage/logs/*.log\n*.log\n.DS_Store\n",
        true,
    )?;
    g.write_in(
        root,
        ".env.example",
        "APP_NAME=OrdersApi\nAPP_ENV=production\nAPP_KEY=\nAPP_DEBUG=false\nDB_CONNECTION=pgsql\nQUEUE_CONNECTION=redis\n",
        true,
    )?;
    g.write_in(
        root,
        "composer.json",
        "{\n  \"name\": \"seek/orders-api\",\n  \"type\": \"project\",\n  \"require\": {\n    \"php\": \"^8.3\",\n    \"laravel/framework\": \"^11.0\"\n  },\n  \"autoload\": {\n    \"psr-4\": {\n      \"App\\\\\": \"app/\",\n      \"Tests\\\\\": \"tests/\"\n    }\n  }\n}\n",
        false,
    )?;
    g.write_in(
        root,
        "artisan",
        "#!/usr/bin/env php\n<?php\n\nrequire __DIR__.'/vendor/autoload.php';\n",
        false,
    )?;
    g.write_in(
        root,
        "bootstrap/app.php",
        "<?php\n\nuse Illuminate\\Foundation\\Application;\nuse Illuminate\\Foundation\\Configuration\\Exceptions;\nuse Illuminate\\Foundation\\Configuration\\Middleware;\n\nreturn Application::configure(basePath: dirname(__DIR__))\n    ->withRouting(web: __DIR__.'/../routes/web.php', api: __DIR__.'/../routes/api.php')\n    ->create();\n",
        false,
    )?;
    g.write_in(
        root,
        "public/index.php",
        "<?php\n\nuse Illuminate\\Http\\Request;\n\ndefine('LARAVEL_START', microtime(true));\n\nrequire __DIR__.'/../vendor/autoload.php';\n\n$app = require_once __DIR__.'/../bootstrap/app.php';\n$app->handleRequest(Request::capture());\n",
        false,
    )?;
    let readme_prologue = [
        "The Orders API is a PHP service in the synthetic multi-repo workspace.",
        "Every route runs through middleware that will `authenticate` the bearer token.",
    ];
    let __picked_9 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        "Orders API",
        __picked_9,
        todo_den,
        &readme_prologue,
    );
    g.write_in(root, "README.md", &readme, false)?;
    let __picked_10 = pick_lines(&mut g.rng, profile);
    let docs = md_file(
        &mut g.rng,
        "Orders API notes",
        __picked_10,
        todo_den,
        &["The `naïve_controller` import helper is kept for legacy CSV uploads."],
    );
    g.write_in(root, "docs/notes.md", &docs, false)?;

    for name in [
        "app", "auth", "cache", "database", "logging", "queue", "services", "session",
    ] {
        let entries = 10 + g.rng.below(16);
        let auth_line = ["    // Guards authenticate API requests for each provider."];
        let prologue: &[&str] = if name == "auth" { &auth_line } else { &[] };
        let content = php_config_file(&mut g.rng, entries, prologue);
        g.write_in(root, &format!("config/{name}.php"), &content, false)?;
    }
    let __picked_11 = pick_lines(&mut g.rng, profile);
    let web_routes = routes_file(
        &mut g.rng,
        __picked_11,
        todo_den,
        &[
            "Route::middleware('auth')->group(function () {",
            "    Route::apiResource('orders', OrderController::class);",
            "    Route::apiResource('tickets', TicketController::class);",
            "});",
        ],
    );
    g.write_in(root, "routes/web.php", &web_routes, false)?;
    let __picked_12 = pick_lines(&mut g.rng, profile);
    let api_routes = routes_file(
        &mut g.rng,
        __picked_12,
        todo_den,
        &[
            "// Middleware will authenticate the bearer token on every request.",
            "Route::middleware('auth:sanctum')->group(function () {",
            "    Route::apiResource('orders', OrderController::class);",
            "});",
        ],
    );
    g.write_in(root, "routes/api.php", &api_routes, false)?;
    for &(class, auth) in MIDDLEWARE {
        let lines = pick_lines(&mut g.rng, profile);
        let content = middleware_file(&mut g.rng, class, lines, todo_den, auth);
        g.write_in(
            root,
            &format!("app/Http/Middleware/{class}.php"),
            &content,
            false,
        )?;
    }
    for provider in [
        "AppServiceProvider",
        "AuthServiceProvider",
        "RouteServiceProvider",
        "EventServiceProvider",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Providers",
            provider,
            "ServiceProvider",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Providers/{provider}.php"),
            &content,
            false,
        )?;
    }
    for cmd in [
        "ReindexCommand",
        "PruneOrdersCommand",
        "SyncInventoryCommand",
        "GenerateInvoicesCommand",
        "DispatchWebhooksCommand",
        "CleanupExportsCommand",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Console\\Commands",
            cmd,
            "Command",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Console/Commands/{cmd}.php"),
            &content,
            false,
        )?;
    }
    let extra_tables = ["orders", "order_items", "payments"];
    for (idx, table) in MIGRATION_TABLES
        .iter()
        .chain(extra_tables.iter())
        .enumerate()
    {
        let lines = pick_lines(&mut g.rng, profile);
        let content = migration_file(&mut g.rng, table, lines, todo_den);
        g.write_in(
            root,
            &format!(
                "database/migrations/2024_02_01_{:06}_create_{table}_table.php",
                idx + 1
            ),
            &content,
            false,
        )?;
    }
    for class in [
        "OrderTest",
        "TicketTest",
        "PaymentTest",
        "AuthMiddlewareTest",
        "ApiSmokeTest",
    ] {
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "Tests\\Feature",
            class,
            "TestCase",
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("tests/Feature/{class}.php"), &content, false)?;
    }

    for (idx, &module) in modules.iter().enumerate() {
        let lower = module.to_ascii_lowercase();
        let plural = format!("{lower}s");

        // Each write is sequenced explicitly so the generator PRNG borrow ends
        // before `Gen::write_in`.
        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Models",
            module,
            "Model",
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("app/Models/{module}.php"), &content, false)?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Services",
            &format!("{module}Service"),
            "Service",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Services/{module}Service.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers",
            &format!("{module}Controller"),
            module,
            lines,
            todo_den,
            ControllerStyle::PLAIN,
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/{module}Controller.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = controller_file(
            &mut g.rng,
            "App\\Http\\Controllers\\Api",
            &format!("{module}ApiController"),
            module,
            lines,
            todo_den,
            ControllerStyle::PLAIN,
        );
        g.write_in(
            root,
            &format!("app/Http/Controllers/Api/{module}ApiController.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Http\\Requests",
            &format!("Store{module}Request"),
            "FormRequest",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Http/Requests/Store{module}Request.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Http\\Requests",
            &format!("Update{module}Request"),
            "FormRequest",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Http/Requests/Update{module}Request.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Http\\Resources",
            &format!("{module}Resource"),
            "JsonResource",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Http/Resources/{module}Resource.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Repositories",
            &format!("{module}Repository"),
            "Repository",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Repositories/{module}Repository.php"),
            &content,
            false,
        )?;

        for verb in ["Create", "Update"] {
            let lines = pick_lines(&mut g.rng, profile);
            let content = php_file(
                &mut g.rng,
                &format!("App\\Actions\\{module}"),
                &format!("{verb}{module}Action"),
                "Action",
                lines,
                todo_den,
                &[],
            );
            g.write_in(
                root,
                &format!("app/Actions/{module}/{verb}{module}Action.php"),
                &content,
                false,
            )?;
        }

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "App\\Policies",
            &format!("{module}Policy"),
            "Policy",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("app/Policies/{module}Policy.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = php_file(
            &mut g.rng,
            "Tests\\Feature",
            &format!("{module}Test"),
            "TestCase",
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("tests/Feature/{module}Test.php"),
            &content,
            false,
        )?;

        let lines = pick_lines(&mut g.rng, profile);
        let content = migration_file(&mut g.rng, &plural, lines, todo_den);
        g.write_in(
            root,
            &format!(
                "database/migrations/2025_02_01_{:04}_create_{plural}_table.php",
                idx + 1
            ),
            &content,
            false,
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: Rust repo
// ---------------------------------------------------------------------------

fn gen_rust_repo(
    g: &mut Gen,
    root: &str,
    modules: &[&str],
    todo_den: u32,
    profile: Profile,
    crate_name: &str,
) -> io::Result<()> {
    g.write_in(
        root,
        "Cargo.toml",
        &format!(
            "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nserde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\ntracing = \"0.1\"\ntokio = {{ version = \"1\", features = [\"full\"] }}\n",
        ),
        false,
    )?;
    g.write_in(root, ".gitignore", "/target\nCargo.lock\n*.log\n", true)?;
    let readme_line =
        format!("`{crate_name}` is a service crate in the synthetic seek benchmark workspace.");
    let __picked_13 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        crate_name,
        __picked_13,
        todo_den,
        &[readme_line.as_str()],
    );
    g.write_in(root, "README.md", &readme, false)?;
    g.write_in(
        root,
        "Dockerfile",
        "FROM rust:1.96-slim AS builder\nWORKDIR /app\nCOPY . .\nRUN cargo build --release\n\nFROM debian:bookworm-slim\nCOPY --from=builder /app/target/release/service /usr/local/bin/service\nENTRYPOINT [\"/usr/local/bin/service\"]\n",
        false,
    )?;

    let base_files: &[(&str, &str)] = &[
        (
            "src/main.rs",
            "fn main() -> Result<(), Box<dyn std::error::Error>> {\n    tracing::info!(\"starting service\");\n    Ok(())\n}\n",
        ),
        (
            "src/lib.rs",
            "pub mod api;\npub mod auth;\npub mod config;\npub mod db;\npub mod domain;\npub mod error;\n",
        ),
        (
            "src/config.rs",
            "pub struct Config {\n    pub database_url: String,\n    pub listen_addr: String,\n}\n",
        ),
        (
            "src/error.rs",
            "#[derive(Debug)]\npub struct Error(pub String);\n\nimpl Error {\n    pub fn new(message: &str) -> Self {\n        Self(message.to_string())\n    }\n}\n",
        ),
        (
            "src/api/mod.rs",
            "pub mod middleware;\npub mod routes;\npub mod v1;\n",
        ),
        (
            "src/api/routes.rs",
            "pub fn routes() -> Vec<&'static str> {\n    vec![\"/health\", \"/api/v1/session\", \"/api/v1/invoices\"]\n}\n",
        ),
        (
            "src/api/middleware.rs",
            "use crate::error::Error;\n\npub fn authenticate_request(token: &str) -> Result<(), Error> {\n    // authenticate the bearer token before the handler runs.\n    if token.is_empty() {\n        return Err(Error::new(\"missing bearer token\"));\n    }\n    Ok(())\n}\n",
        ),
        (
            "src/auth/mod.rs",
            "pub mod service;\n\npub struct Session {\n    pub token: String,\n}\n\nimpl Session {\n    pub fn new(token: &str) -> Self {\n        Self { token: token.to_string() }\n    }\n}\n",
        ),
        (
            "src/db/mod.rs",
            "pub mod migrations;\n\npub fn connect(url: &str) -> Result<String, crate::error::Error> {\n    Ok(url.to_string())\n}\n",
        ),
        (
            "src/db/migrations.rs",
            "pub const MIGRATIONS: &[&str] = &[\"0001_init\", \"0002_invoices\"];\n",
        ),
        (
            "src/domain/mod.rs",
            "// Domain modules are generated by the benchmark corpus builder.\n",
        ),
        (
            "tests/integration.rs",
            "#[test]\nfn health_route_exists() {\n    assert!(!service::api::routes::routes().is_empty());\n}\n",
        ),
        (
            "tests/auth_flow.rs",
            "// Integration tests authenticate a token before calling protected routes.\n#[test]\nfn token_is_required() {\n    assert!(service::api::middleware::authenticate_request(\"\").is_err());\n}\n",
        ),
    ];
    for &(rel, content) in base_files {
        g.write_in(root, rel, content, false)?;
    }
    g.write_in(
        root,
        "src/domain/mod.rs",
        "// Domain modules are generated by the benchmark corpus builder.\n",
        false,
    )?;

    let auth_prologue = "pub fn authenticate_session(token: &str) -> Result<crate::Session, Error> {\n    // authenticate the session token used by the HTTP layer.\n    if token.is_empty() {\n        return Err(Error::new(\"empty token\"));\n    }\n    Ok(crate::Session::new(token))\n}";
    let __picked_14 = pick_lines(&mut g.rng, profile);
    let auth_auth_service = rust_file(
        &mut g.rng,
        "src/auth/service.rs",
        __picked_14,
        todo_den,
        &[auth_prologue],
    );
    g.write_in(root, "src/auth/service.rs", &auth_auth_service, false)?;

    for (idx, &m) in modules.iter().enumerate() {
        let mod_rs = "pub mod commands;\npub mod events;\npub mod handlers;\npub mod model;\npub mod queries;\npub mod repository;\npub mod service;\npub mod validation;\n\n#[cfg(test)]\nmod tests;\n";
        g.write_in(root, &format!("src/domain/{m}/mod.rs"), mod_rs, false)?;
        for file in [
            "model.rs",
            "service.rs",
            "repository.rs",
            "handlers.rs",
            "validation.rs",
            "events.rs",
            "queries.rs",
            "commands.rs",
            "tests.rs",
        ] {
            let lines = pick_lines(&mut g.rng, profile);
            let content = rust_file(
                &mut g.rng,
                &format!("src/domain/{m}/{file}"),
                lines,
                todo_den,
                &[],
            );
            g.write_in(root, &format!("src/domain/{m}/{file}"), &content, false)?;
        }
        let lines = pick_lines(&mut g.rng, profile);
        let api_mod = rust_file(
            &mut g.rng,
            &format!("src/api/v1/{m}.rs"),
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("src/api/v1/{m}.rs"), &api_mod, false)?;
        if idx == 0 {
            g.write_in(root, "src/api/v1/mod.rs", &format!("pub mod {m};\n"), false)?;
        }
    }

    let migrations = 16 + g.rng.below(8);
    for i in 0..migrations {
        let lines = pick_lines(&mut g.rng, profile);
        let content = plain_file(
            &mut g.rng,
            Lang::Sql,
            &format!("-- migration {:04} (synthetic benchmark corpus)", i + 1),
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("migrations/{:04}_schema.sql", i + 1),
            &content,
            false,
        )?;
    }
    let bench_file = rust_file(&mut g.rng, "benches/throughput.rs", 80, 0, &[]);
    g.write_in(root, "benches/throughput.rs", &bench_file, false)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: Go repo
// ---------------------------------------------------------------------------

fn gen_go_repo(
    g: &mut Gen,
    root: &str,
    packages: &[&str],
    todo_den: u32,
    module_path: &str,
) -> io::Result<()> {
    g.write_in(
        root,
        "go.mod",
        &format!("module {module_path}\n\ngo 1.23\n"),
        false,
    )?;
    let readme_line =
        format!("`{module_path}` is a Go service in the synthetic seek benchmark workspace.");
    let __picked_15 = pick_lines(&mut g.rng, Profile::Small);
    let readme = md_file(
        &mut g.rng,
        module_path,
        __picked_15,
        todo_den,
        &[readme_line.as_str()],
    );
    g.write_in(root, "README.md", &readme, false)?;
    g.write_in(
        root,
        "Makefile",
        "build:\n\tgo build ./...\n\ntest:\n\tgo test ./...\n",
        false,
    )?;
    g.write_in(
        root,
        "Dockerfile",
        "FROM golang:1.23 AS build\nWORKDIR /src\nCOPY . .\nRUN go build -o /out/service ./cmd/service\n\nFROM gcr.io/distroless/base\nCOPY --from=build /out/service /service\nENTRYPOINT [\"/service\"]\n",
        false,
    )?;
    let main_go = go_file(
        &mut g.rng,
        "main",
        "cmd/service/main.go",
        40,
        0,
        &[
            "func main() {\n    ctx := context.Background()\n    _ = ctx\n    log.Printf(\"service starting\")\n}",
        ],
    );
    g.write_in(root, "cmd/service/main.go", &main_go, false)?;
    let migrate_go = go_file(
        &mut g.rng,
        "main",
        "cmd/migrate/main.go",
        30,
        0,
        &["func main() {\n    log.Printf(\"applying migrations\")\n}"],
    );
    g.write_in(root, "cmd/migrate/main.go", &migrate_go, false)?;
    let middleware_go = go_file(
        &mut g.rng,
        "httpx",
        "pkg/httpx/middleware.go",
        40,
        0,
        &[
            "func authenticateRequest(next http.Handler) http.Handler {\n    return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {\n        // authenticate the bearer token before calling the next handler.\n        if r.Header.Get(\"Authorization\") == \"\" {\n            http.Error(w, \"unauthorized\", http.StatusUnauthorized)\n            return\n        }\n        next.ServeHTTP(w, r)\n    })\n}",
        ],
    );
    g.write_in(root, "pkg/httpx/middleware.go", &middleware_go, false)?;
    for (rel, pkg, title, lines) in [
        ("pkg/httpx/client.go", "httpx", "HTTP client", 90),
        ("pkg/logging/logger.go", "logging", "Structured logger", 70),
        ("pkg/queue/queue.go", "queue", "Queue abstraction", 100),
        ("pkg/config/config.go", "config", "Configuration loader", 80),
        (
            "pkg/metrics/metrics.go",
            "metrics",
            "Metrics collectors",
            90,
        ),
        ("pkg/tracing/tracing.go", "tracing", "Tracing helpers", 70),
    ] {
        let lines = lines + g.rng.below(80);
        let content = go_file(&mut g.rng, pkg, title, lines, todo_den, &[]);
        g.write_in(root, rel, &content, false)?;
    }
    for i in 0..(12 + g.rng.below(8)) {
        let lines = pick_lines(&mut g.rng, Profile::Small);
        let content = plain_file(
            &mut g.rng,
            Lang::Sql,
            &format!("-- migration {:04} (synthetic benchmark corpus)", i + 1),
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("migrations/{:04}_schema.sql", i + 1),
            &content,
            false,
        )?;
    }
    for &pkg in packages {
        for (file, lines_base) in [
            ("handler.go", 110),
            ("service.go", 120),
            ("repository.go", 100),
            ("model.go", 70),
            ("worker.go", 110),
            ("config.go", 60),
            ("handler_test.go", 70),
            ("service_test.go", 70),
        ] {
            let lines = lines_base + g.rng.below(120);
            let content = go_file(
                &mut g.rng,
                pkg,
                &format!("internal/{pkg}/{file}"),
                lines,
                todo_den,
                &[],
            );
            g.write_in(root, &format!("internal/{pkg}/{file}"), &content, false)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: Python repo
// ---------------------------------------------------------------------------

fn gen_py_repo(g: &mut Gen, root: &str, packages: &[&str], todo_den: u32) -> io::Result<()> {
    let profile = Profile::Workspace;
    g.write_in(
        root,
        "pyproject.toml",
        "[project]\nname = \"shared-py\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\n\n[tool.pytest.ini_options]\ntestpaths = [\"shared\"]\n",
        false,
    )?;
    g.write_in(
        root,
        ".gitignore",
        "/__pycache__\n*.pyc\n.venv\n.pytest_cache\n/tmp\n",
        true,
    )?;
    let __picked_16 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        "Shared Python library",
        __picked_16,
        todo_den,
        &["Shared Python utilities used by the workspace services and scripts."],
    );
    g.write_in(root, "README.md", &readme, false)?;
    g.write_in(
        root,
        "Makefile",
        "test:\n\tpython3 -m pytest\n\nlint:\n\tpython3 -m ruff check .\n",
        false,
    )?;
    g.write_in(
        root,
        "shared/__init__.py",
        "\"\"\"Shared library package.\"\"\"\n\n__version__ = \"0.1.0\"\n",
        false,
    )?;
    let core = [
        "config", "errors", "logging", "cache", "retry", "metrics", "tracing",
    ];
    for name in core {
        let lines = 60 + g.rng.below(140);
        let content = py_file(
            &mut g.rng,
            &format!("shared/core/{name}.py"),
            lines,
            todo_den,
            &[],
        );
        g.write_in(root, &format!("shared/core/{name}.py"), &content, false)?;
    }
    let cli_main = py_file(
        &mut g.rng,
        "shared/cli/main.py",
        100,
        todo_den,
        &["def main() -> int:\n    logger.info(\"shared cli\") \n    return 0"],
    );
    g.write_in(root, "shared/cli/main.py", &cli_main, false)?;
    g.write_in(
        root,
        "tests/conftest.py",
        "import pytest\n\n@pytest.fixture\ndef sample_id() -> int:\n    return 42\n",
        false,
    )?;

    for (idx, &pkg) in packages.iter().enumerate() {
        let init = format!(
            "\"\"\"{pkg} package.\"\"\"\n\nfrom .service import Service\n\n__all__ = [\"Service\"]\n"
        );
        g.write_in(root, &format!("shared/{pkg}/__init__.py"), &init, false)?;
        for file in [
            "models.py",
            "service.py",
            "repository.py",
            "client.py",
            "schemas.py",
            "validators.py",
            "utils.py",
        ] {
            let lines = 70 + g.rng.below(150);
            let content = py_file(
                &mut g.rng,
                &format!("shared/{pkg}/{file}"),
                lines,
                todo_den,
                &[],
            );
            g.write_in(root, &format!("shared/{pkg}/{file}"), &content, false)?;
        }
        let lines = 50 + g.rng.below(90);
        let prologue = if idx == 0 {
            vec!["NAIVE_REDIRECT = \"naïve_controller\""]
        } else {
            vec![]
        };
        let content = py_file(
            &mut g.rng,
            &format!("tests/test_{pkg}.py"),
            lines,
            todo_den,
            &prologue,
        );
        g.write_in(
            root,
            &format!("shared/{pkg}/tests/test_{pkg}.py"),
            &content,
            false,
        )?;
        let lines = 50 + g.rng.below(90);
        let content = py_file(
            &mut g.rng,
            &format!("tests/test_{pkg}_service.py"),
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("shared/{pkg}/tests/test_{pkg}_service.py"),
            &content,
            false,
        )?;
    }

    let giant = plain_file(
        &mut g.rng,
        Lang::Python,
        "# Generated protobuf bindings (synthetic benchmark corpus).\n# Do not edit by hand.\n",
        15_000,
        0,
        &[],
    );
    g.write_in(root, "shared/generated/schema_pb2.py", &giant, false)?;

    for i in 0..(12 + g.rng.below(8)) {
        let lines = pick_lines(&mut g.rng, profile);
        let content = plain_file(
            &mut g.rng,
            Lang::Sql,
            &format!("-- migration {:04} (synthetic benchmark corpus)", i + 1),
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("migrations/{:04}_schema.sql", i + 1),
            &content,
            false,
        )?;
    }
    for i in 0..12 {
        let lines = 30 + g.rng.below(60);
        let content = plain_file(
            &mut g.rng,
            Lang::Python,
            &format!("# fixture builder {:02}", i + 1),
            lines,
            todo_den,
            &[],
        );
        g.write_in(
            root,
            &format!("fixtures/builders/fixture_{i:02}.py"),
            &content,
            false,
        )?;
    }
    let fixture = plain_file(
        &mut g.rng,
        Lang::Tf,
        "",
        20,
        0,
        &["{ \"name\": \"sample\", \"items\": [1, 2, 3], \"enabled\": true }"],
    );
    g.write_in(root, "fixtures/samples/orders.json", &fixture, false)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: TypeScript app
// ---------------------------------------------------------------------------

fn gen_ts_app(
    g: &mut Gen,
    root: &str,
    features: &[&str],
    todo_den: u32,
    giant_title: &str,
    giant_lines: usize,
) -> io::Result<()> {
    let profile = Profile::Workspace;
    g.write_in(
        root,
        ".gitignore",
        "/node_modules\n/dist\n/coverage\n*.local.ts\n.env.local\n",
        true,
    )?;
    g.write_in(
        root,
        "package.json",
        "{\n  \"name\": \"synthetic-web-app\",\n  \"private\": true,\n  \"type\": \"module\",\n  \"scripts\": {\n    \"dev\": \"vite\",\n    \"build\": \"tsc && vite build\",\n    \"test\": \"vitest run\"\n  },\n  \"dependencies\": {\n    \"react\": \"^19.0.0\",\n    \"react-router\": \"^7.0.0\",\n    \"zustand\": \"^5.0.0\"\n  },\n  \"devDependencies\": {\n    \"typescript\": \"^5.6.0\",\n    \"vite\": \"^6.0.0\",\n    \"vitest\": \"^2.1.0\"\n  }\n}\n",
        false,
    )?;
    g.write_in(
        root,
        "tsconfig.json",
        "{\n  \"compilerOptions\": {\n    \"target\": \"ES2022\",\n    \"module\": \"ESNext\",\n    \"moduleResolution\": \"bundler\",\n    \"jsx\": \"react-jsx\",\n    \"strict\": true,\n    \"baseUrl\": \".\",\n    \"paths\": { \"@/*\": [\"src/*\"] }\n  },\n  \"include\": [\"src\"]\n}\n",
        false,
    )?;
    let vite_config = ts_file(
        &mut g.rng,
        "vite.config.ts",
        16,
        0,
        &[
            "import { defineConfig } from 'vite';",
            "export default defineConfig({",
            "  server: { port: 5173, proxy: { '/api': 'http://localhost:8000' } },",
            "});",
        ],
    );
    g.write_in(root, "vite.config.ts", &vite_config, false)?;
    g.write_in(
        root,
        "index.html",
        "<!doctype html>\n<html lang=\"en\">\n  <head>\n    <meta charset=\"UTF-8\" />\n    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\" />\n    <title>Synthetic App</title>\n  </head>\n  <body>\n    <div id=\"root\"></div>\n    <script type=\"module\" src=\"/src/main.tsx\"></script>\n  </body>\n</html>\n",
        false,
    )?;
    let __picked_17 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        "Web application",
        __picked_17,
        todo_den,
        &[
            "The auth module exposes `authenticate(email, password)` and refreshes the session token.",
            "The legacy `naïve_controller` redirect target is kept for deep links.",
        ],
    );
    g.write_in(root, "README.md", &readme, false)?;
    g.write_in(
        root,
        "Dockerfile",
        "FROM node:22-alpine AS build\nWORKDIR /app\nCOPY package*.json ./\nRUN npm ci\nCOPY . .\nRUN npm run build\n\nFROM nginx:1.27-alpine\nCOPY --from=build /app/dist /usr/share/nginx/html\n",
        false,
    )?;
    g.write_in(
        root,
        "eslint.config.js",
        "export default [\n  { files: ['**/*.{ts,tsx}'], rules: { 'no-console': 'warn' } },\n];\n",
        false,
    )?;

    let base_ts: &[(&str, &str, usize)] = &[
        ("src/main.tsx", "Application entry", 60),
        ("src/App.tsx", "Root component", 90),
        ("src/router.tsx", "Route table", 100),
        ("src/api/client.ts", "HTTP client", 110),
        ("src/api/auth.ts", "Auth API", 70),
        ("src/auth/session.ts", "Session store", 100),
        ("src/auth/guards.tsx", "Route guards", 90),
        ("src/store/index.ts", "Global store", 70),
        ("src/hooks/useDebounce.ts", "Debounce hook", 50),
        ("src/hooks/usePagination.ts", "Pagination hook", 70),
        ("src/utils/format.ts", "Formatting helpers", 80),
        ("src/utils/date.ts", "Date helpers", 70),
        ("src/utils/storage.ts", "Storage helpers", 60),
        ("src/utils/validation.ts", "Validation helpers", 80),
        ("src/types/index.ts", "Shared types", 100),
        ("src/config/config.ts", "Runtime config", 50),
        ("src/components/Button.tsx", "Button component", 60),
        ("src/components/Modal.tsx", "Modal component", 90),
        ("src/components/Table.tsx", "Table component", 110),
        ("src/components/Input.tsx", "Input component", 70),
        ("src/components/Select.tsx", "Select component", 70),
        ("src/components/Badge.tsx", "Badge component", 50),
        ("src/components/Spinner.tsx", "Spinner component", 40),
        ("src/components/ErrorBoundary.tsx", "Error boundary", 80),
        ("tests/setup.ts", "Test setup", 30),
        ("tests/smoke.test.ts", "Smoke test", 50),
    ];
    for &(rel, title, base) in base_ts {
        let lines = base + g.rng.below(90);
        let prologue: &[&str] = match rel {
            "src/auth/session.ts" => &[
                "// authenticate the current session and hydrate the user store.",
                "export async function authenticate(email: string, password: string): Promise<User> {",
                "  const response = await api.post<ApiResponse<User>>('/auth/login', { email, password });",
                "  return response.data;",
                "}",
            ],
            "src/auth/guards.tsx" => &[
                "// RequireSession will authenticate the visitor before rendering protected routes.",
                "export function RequireSession({ children }: { children: React.ReactNode }) {",
                "  return <>{children}</>;",
                "}",
            ],
            _ => &[],
        };
        let content = ts_file(&mut g.rng, title, lines, todo_den, prologue);
        g.write_in(root, rel, &content, false)?;
    }
    let css = plain_file(
        &mut g.rng,
        Lang::Css,
        "/* Global styles (synthetic benchmark corpus). */",
        90,
        0,
        &[],
    );
    g.write_in(root, "src/styles/global.css", &css, false)?;

    let giant = plain_file(
        &mut g.rng,
        Lang::Ts,
        &format!("// Generated API types: {giant_title}\n// Do not edit by hand.\n"),
        giant_lines,
        0,
        &[],
    );
    g.write_in(root, "src/api/generated/openapi.ts", &giant, false)?;

    for &feature in features {
        let lower = feature.to_ascii_lowercase();
        let base = format!("src/features/{lower}");
        let files: &[(String, String, usize)] = &[
            (
                format!("{base}/pages/{feature}Page.tsx"),
                format!("{feature} page"),
                100,
            ),
            (
                format!("{base}/components/{feature}Table.tsx"),
                format!("{feature} table"),
                110,
            ),
            (
                format!("{base}/components/{feature}Form.tsx"),
                format!("{feature} form"),
                100,
            ),
            (
                format!("{base}/components/{feature}Card.tsx"),
                format!("{feature} card"),
                70,
            ),
            (
                format!("{base}/hooks/use{feature}.ts"),
                format!("use{feature} hook"),
                70,
            ),
            (
                format!("{base}/api/{lower}Api.ts"),
                format!("{feature} API"),
                80,
            ),
            (format!("{base}/types.ts"), format!("{feature} types"), 70),
            (format!("{base}/store.ts"), format!("{feature} store"), 80),
            (format!("{base}/utils.ts"), format!("{feature} utils"), 60),
            (
                format!("{base}/__tests__/{feature}.test.tsx"),
                format!("{feature} tests"),
                60,
            ),
            (format!("{base}/index.ts"), format!("{feature} barrel"), 20),
        ];
        for (rel, title, lines_base) in files {
            let lines = *lines_base + g.rng.below(70);
            let content = ts_file(&mut g.rng, title, lines, todo_den, &[]);
            g.write_in(root, rel, &content, false)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace preset: infra / docs / scripts / noise
// ---------------------------------------------------------------------------

fn gen_infra(g: &mut Gen) -> io::Result<()> {
    let infra_profile = Profile::Small;
    let services = [
        "orders",
        "billing",
        "worker",
        "frontend",
        "admin",
        "search",
        "notifications",
        "auth",
        "gateway",
        "reports",
        "webhooks",
        "catalog",
        "inventory",
        "shipping",
        "analytics",
        "scheduler",
        "media",
        "audit",
    ];
    for service in services {
        let base = format!("infra/k8s/{service}");
        let files = [
            (
                "deployment.yaml",
                format!(
                    "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {service}\nspec:\n  replicas: 3\n  template:\n    spec:\n      containers:\n        - name: {service}\n          image: ghcr.io/example/{service}:latest\n"
                ),
            ),
            (
                "service.yaml",
                format!(
                    "apiVersion: v1\nkind: Service\nmetadata:\n  name: {service}\nspec:\n  ports:\n    - port: 80\n      targetPort: 8080\n  selector:\n    app: {service}\n"
                ),
            ),
            (
                "configmap.yaml",
                format!(
                    "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {service}-config\ndata:\n  LOG_LEVEL: info\n  SERVICE_NAME: {service}\n"
                ),
            ),
            (
                "ingress.yaml",
                format!(
                    "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata:\n  name: {service}\nspec:\n  rules:\n    - host: {service}.internal.example\n"
                ),
            ),
        ];
        for (file, header) in files {
            let lines = pick_lines(&mut g.rng, infra_profile);
            let content = plain_file(&mut g.rng, Lang::Yaml, &header, lines, 400, &[]);
            g.write_str(&format!("{base}/{file}"), &content, false)?;
        }
    }
    for module in [
        "network",
        "database",
        "cache",
        "queue",
        "storage",
        "iam",
        "dns",
        "cdn",
        "monitoring",
        "logging",
        "secrets",
        "compute",
        "loadbalancer",
        "backup",
        "pipeline",
        "registry",
    ] {
        let base = format!("infra/terraform/modules/{module}");
        for file in ["main.tf", "variables.tf", "outputs.tf"] {
            let lines = pick_lines(&mut g.rng, infra_profile);
            let header = format!("# Terraform module: {module}/{file}");
            let content = plain_file(&mut g.rng, Lang::Tf, &header, lines, 400, &[]);
            g.write_str(&format!("{base}/{file}"), &content, false)?;
        }
    }
    for i in 0..30 {
        let lines = pick_lines(&mut g.rng, infra_profile);
        let content = plain_file(
            &mut g.rng,
            Lang::Sql,
            &format!("-- infra migration {:04}", i + 1),
            lines,
            400,
            &[],
        );
        g.write_str(
            &format!("infra/sql/migrations/{:04}_schema.sql", i + 1),
            &content,
            false,
        )?;
    }
    let giant_sql = plain_file(
        &mut g.rng,
        Lang::Sql,
        "-- Generated schema snapshot (synthetic benchmark corpus).\n",
        12_000,
        0,
        &[],
    );
    g.write_str("infra/sql/schema/generated_schema.sql", &giant_sql, false)?;
    for service in &services[..12] {
        let content = format!(
            "FROM alpine:3.20\nRUN apk add --no-cache ca-certificates\nCOPY {service} /usr/local/bin/{service}\nENTRYPOINT [\"/usr/local/bin/{service}\"]\n"
        );
        g.write_str(
            &format!("infra/docker/{service}.Dockerfile"),
            &content,
            false,
        )?;
    }
    for i in 0..10 {
        let lines = pick_lines(&mut g.rng, infra_profile);
        let header = format!("# CI pipeline {:02}", i + 1);
        let content = plain_file(&mut g.rng, Lang::Yaml, &header, lines, 400, &[]);
        g.write_str(&format!("infra/ci/pipeline_{i:02}.yml"), &content, false)?;
    }
    for i in 0..15 {
        let lines = pick_lines(&mut g.rng, infra_profile);
        let header = format!("#!/usr/bin/env bash\n# infra helper {:02}", i + 1);
        let content = plain_file(&mut g.rng, Lang::Shell, &header, lines, 400, &[]);
        g.write_str(&format!("infra/scripts/helper_{i:02}.sh"), &content, false)?;
    }
    let __picked_18 = pick_lines(&mut g.rng, infra_profile);
    let readme = md_file(
        &mut g.rng,
        "Infrastructure",
        __picked_18,
        400,
        &["Terraform modules, Kubernetes manifests and SQL migrations for the workspace."],
    );
    g.write_str("infra/README.md", &readme, false)?;
    Ok(())
}

fn gen_docs(g: &mut Gen) -> io::Result<()> {
    let docs_profile = Profile::Small;
    let root_files = [
        (
            "README.md",
            "Seek workspace",
            "Multi-repository workspace used by the synthetic benchmark corpus. Services authenticate requests through shared middleware, and the legacy naïve_controller redirect helper is documented in docs/guides/auth.md.",
        ),
        (
            "CONTRIBUTING.md",
            "Contributing",
            "Run the service test suites before opening a pull request. Ask the platform team for credentials.",
        ),
        (
            "CHANGELOG.md",
            "Changelog",
            "Recent changes across the workspace repositories.",
        ),
    ];
    for (rel, title, ledger) in root_files {
        let __picked_19 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(&mut g.rng, title, __picked_19, 300, &[ledger]);
        g.write_str(rel, &content, false)?;
    }
    let doc_entries: &[(&str, &str, &[&str])] = &[
        (
            "docs/README.md",
            "Documentation index",
            &["Start with the architecture overview and the authentication guide."],
        ),
        (
            "docs/guides/auth.md",
            "Authentication guide",
            &[
                "Services call `authenticate` middleware before dispatch. The legacy `naïve_controller` redirect target lives in the portal.",
            ],
        ),
        (
            "docs/architecture/overview.md",
            "Architecture overview",
            &[
                "The portal will authenticate sessions at the edge and forward ticket requests to the API.",
            ],
        ),
        (
            "docs/architecture/data-flow.md",
            "Data flow",
            &["Workers consume queue events and update the shared index."],
        ),
        (
            "docs/architecture/frontend.md",
            "Frontend architecture",
            &["Feature modules call `authenticate` when restoring a session."],
        ),
        (
            "docs/runbooks/auth.md",
            "Auth runbook",
            &[
                "If login fails, verify the middleware ordering and confirm the `authenticate` guard configuration.",
            ],
        ),
        (
            "docs/runbooks/oncall.md",
            "On-call runbook",
            &["Escalate payment pipeline failures to the billing team."],
        ),
        (
            "docs/api/overview.md",
            "API overview",
            &["All API routes require a bearer token validated by middleware."],
        ),
    ];
    for (rel, title, prologue) in doc_entries {
        let __picked_20 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(&mut g.rng, title, __picked_20, 300, prologue);
        g.write_str(rel, &content, false)?;
    }
    for i in 0..28 {
        let title = format!("ADR {:04}", i + 1);
        let __picked_21 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(
            &mut g.rng,
            &title,
            __picked_21,
            300,
            &["Status: accepted. Context and consequences are summarized below."],
        );
        g.write_str(
            &format!("docs/adr/{:04}-decision.md", i + 1),
            &content,
            false,
        )?;
    }
    for i in 0..36 {
        let title = format!("Service guide {:02}", i + 1);
        let __picked_22 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(&mut g.rng, &title, __picked_22, 300, &[]);
        g.write_str(&format!("docs/guides/guide_{i:02}.md"), &content, false)?;
    }
    for i in 0..30 {
        let title = format!("Endpoint reference {:02}", i + 1);
        let __picked_23 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(&mut g.rng, &title, __picked_23, 300, &[]);
        g.write_str(&format!("docs/api/endpoint_{i:02}.md"), &content, false)?;
    }
    for i in 0..18 {
        let title = format!("Runbook {:02}", i + 1);
        let __picked_24 = pick_lines(&mut g.rng, docs_profile);
        let content = md_file(&mut g.rng, &title, __picked_24, 300, &[]);
        g.write_str(&format!("docs/runbooks/runbook_{i:02}.md"), &content, false)?;
    }
    Ok(())
}

fn gen_scripts(g: &mut Gen) -> io::Result<()> {
    let profile = Profile::Small;
    for i in 0..30 {
        let lines = pick_lines(&mut g.rng, profile);
        let header = format!(
            "#!/usr/bin/env bash\n# Workspace maintenance script {:02}\nset -euo pipefail\n",
            i + 1
        );
        let content = plain_file(&mut g.rng, Lang::Shell, &header, lines, 300, &[]);
        g.write_str(
            &format!("scripts/tools/{:02}_maintenance.sh", i + 1),
            &content,
            false,
        )?;
    }
    for i in 0..16 {
        let lines = pick_lines(&mut g.rng, profile);
        let content = py_file(
            &mut g.rng,
            &format!("scripts/py/task_{:02}.py", i + 1),
            lines,
            300,
            &[],
        );
        g.write_str(&format!("scripts/py/task_{:02}.py", i + 1), &content, false)?;
    }
    for i in 0..10 {
        let lines = pick_lines(&mut g.rng, profile);
        let header = format!("-- analytics query {:02}", i + 1);
        let content = plain_file(&mut g.rng, Lang::Sql, &header, lines, 300, &[]);
        g.write_str(
            &format!("scripts/sql/query_{:02}.sql", i + 1),
            &content,
            false,
        )?;
    }
    let __picked_25 = pick_lines(&mut g.rng, profile);
    let readme = md_file(
        &mut g.rng,
        "Scripts",
        __picked_25,
        300,
        &["Operational scripts for releases, cache warmups and data exports."],
    );
    g.write_str("scripts/README.md", &readme, false)?;
    Ok(())
}

fn gen_noise(g: &mut Gen) -> io::Result<()> {
    // --- web/frontend/node_modules (gitignored, default-skip) -----------
    let npm_packages = [
        "react",
        "react-dom",
        "lodash",
        "axios",
        "vite",
        "typescript",
        "eslint",
        "prettier",
        "zustand",
        "react-router",
        "@types/node",
        "@types/react",
        "@vitejs/plugin-react",
        "vitest",
        "jsdom",
        "dayjs",
        "zod",
        "clsx",
        "immer",
        "testing-library",
    ];
    for pkg in npm_packages {
        let dir = format!("web/frontend/node_modules/{pkg}");
        let pkg_name = pkg.rsplit('/').next().unwrap_or(pkg);
        let pkg_json = format!(
            "{{\n  \"name\": \"{pkg}\",\n  \"version\": \"1.{}.0\",\n  \"main\": \"index.js\",\n  \"license\": \"MIT\"\n}}\n",
            g.rng.below(9)
        );
        g.write_str(&format!("{dir}/package.json"), &pkg_json, true)?;
        for (file, lang, base) in [
            ("index.js", Lang::Ts, 90),
            ("dist/index.cjs.js", Lang::Ts, 180),
            ("dist/index.esm.js", Lang::Ts, 180),
            ("lib/utils.js", Lang::Ts, 120),
            ("lib/internal.js", Lang::Ts, 100),
        ] {
            let lines = base + g.rng.below(140);
            let content = plain_file(
                &mut g.rng,
                lang,
                &format!("// {pkg_name}: {file} (vendored package, synthetic corpus)"),
                lines,
                0,
                &[],
            );
            g.write_str(&format!("{dir}/{file}"), &content, true)?;
        }
        let readme =
            format!("# {pkg}\n\nVendored package stub for the synthetic benchmark corpus.\n");
        g.write_str(&format!("{dir}/README.md"), &readme, true)?;
    }
    let minified = plain_file(
        &mut g.rng,
        Lang::Ts,
        "// node_modules cache bundle (synthetic benchmark corpus)",
        22_000,
        0,
        &[],
    );
    g.write_str(
        "web/frontend/node_modules/.cache/bundle.min.js",
        &minified,
        true,
    )?;

    // --- services/api/vendor (gitignored, default-skip) -----------------
    for i in 0..16 {
        let pkg = format!("vendor/example/pkg{i:02}");
        let base = format!("services/api/{pkg}");
        let lines = 40 + g.rng.below(100);
        let composer = format!(
            "{{\n  \"name\": \"example/pkg{i:02}\",\n  \"autoload\": {{ \"psr-4\": {{ \"Example-Pkg{i:02}\": \"src/\" }} }}\n}}\n"
        );
        g.write_str(&format!("{base}/composer.json"), &composer, true)?;
        for file in [
            "src/ServiceProvider.php",
            "src/Client.php",
            "src/Repository.php",
            "src/Support/Helpers.php",
            "src/Http/Middleware.php",
        ] {
            let class = file
                .rsplit('/')
                .next()
                .unwrap_or(file)
                .trim_end_matches(".php");
            let lines = lines + g.rng.below(80);
            let content = php_file(
                &mut g.rng,
                &format!("Example\\Pkg{i:02}"),
                class,
                "VendorBase",
                lines,
                0,
                &[],
            );
            g.write_str(&format!("{base}/{file}"), &content, true)?;
        }
        g.write_str(
            &format!("{base}/README.md"),
            &format!("# example/pkg{i:02}\n\nVendored PHP dependency for the synthetic benchmark corpus.\n"),
            true,
        )?;
    }

    // --- services/billing/target (gitignored, default-skip) -------------
    for i in 0..50 {
        let pkg = format!("crate_{:02}", i % 14);
        let lines = 30 + g.rng.below(90);
        let content = plain_file(
            &mut g.rng,
            Lang::Ts,
            &format!("// build artifact: {pkg} (synthetic benchmark corpus)"),
            lines,
            0,
            &[],
        );
        let file = match i % 4 {
            0 => format!("services/billing/target/debug/deps/lib{pkg}.d"),
            1 => format!("services/billing/target/debug/.fingerprint/{pkg}/lib-{pkg}.json"),
            2 => format!("services/billing/target/debug/incremental/{pkg}/query-cache.bin"),
            _ => format!("services/billing/target/debug/build/{pkg}/output"),
        };
        g.write_str(&file, &content, true)?;
    }

    // --- web/frontend/dist (gitignored, default-skip) -------------------
    for i in 0..10 {
        let lines = 600 + g.rng.below(900);
        let content = plain_file(
            &mut g.rng,
            Lang::Ts,
            &format!(
                "// dist bundle chunk {:02} (synthetic benchmark corpus)",
                i + 1
            ),
            lines,
            0,
            &[],
        );
        g.write_str(
            &format!("web/frontend/dist/assets/chunk-{i:02}.js"),
            &content,
            true,
        )?;
    }
    let bundle = plain_file(
        &mut g.rng,
        Lang::Ts,
        "// dist main bundle (synthetic benchmark corpus)",
        18_000,
        0,
        &[],
    );
    g.write_str("web/frontend/dist/assets/main.js", &bundle, true)?;

    // --- coverage / tmp / logs (gitignored) -----------------------------
    for i in 0..20 {
        let lines = 20 + g.rng.below(60);
        let content = plain_file(
            &mut g.rng,
            Lang::Ts,
            &format!("// cache shard {:02} (synthetic benchmark corpus)", i + 1),
            lines,
            0,
            &[],
        );
        g.write_str(
            &format!("tmp/cache/shards/shard_{i:02}.cache"),
            &content,
            true,
        )?;
    }
    for i in 0..10 {
        let lines = 30 + g.rng.below(60);
        let content = plain_file(
            &mut g.rng,
            Lang::Ts,
            &format!(
                "<!-- coverage report {:02} (synthetic benchmark corpus) -->",
                i + 1
            ),
            lines,
            0,
            &[],
        );
        g.write_str(
            &format!("coverage/lcov-report/file_{i:02}.html"),
            &content,
            true,
        )?;
    }
    for i in 0..4 {
        let lines = 300 + g.rng.below(500);
        let content = plain_file(&mut g.rng, Lang::Markdown, "", lines, 0, &[]);
        g.write_str(
            &format!("services/api/storage/logs/laravel-2026-12-{:02}.log", i + 1),
            &content,
            true,
        )?;
    }
    // nested .gitignore noise: config.local.ts and public/build artifacts
    let local_cfg = ts_file(
        &mut g.rng,
        "src/config/config.local.ts",
        120,
        0,
        &["export const API_URL = 'http://localhost:8000';"],
    );
    g.write_str("web/frontend/src/config/config.local.ts", &local_cfg, true)?;
    for file in ["app.js", "app.css", "manifest.json"] {
        let lines = 100 + g.rng.below(200);
        let content = plain_file(
            &mut g.rng,
            Lang::Ts,
            &format!("// public/build/{file} (ignored by services/api/.gitignore)"),
            lines,
            0,
            &[],
        );
        g.write_str(&format!("services/api/public/build/{file}"), &content, true)?;
    }
    // hidden directories skipped by both tools
    for file in ["main.ts", "preview.ts"] {
        let lines = 60 + g.rng.below(60);
        let content = ts_file(&mut g.rng, &format!(".storybook/{file}"), lines, 0, &[]);
        g.write_str(&format!("web/frontend/.storybook/{file}"), &content, true)?;
    }
    let idea = "<project version=\"4\">\n  <component name=\"Workspace\">\n    <option name=\"generated\" value=\"true\" />\n  </component>\n</project>\n";
    g.write_str("services/api/.idea/workspace.xml", idea, true)?;
    let cache_file = plain_file(
        &mut g.rng,
        Lang::Ts,
        "// repository cache (hidden directory)",
        200,
        0,
        &[],
    );
    g.write_str(".cache/repo-cache/index.js", &cache_file, true)?;

    // nested .gitignore files that ignore some of the noise above
    g.write_str(
        "services/api/.gitignore",
        "/vendor\n/node_modules\n/public/build\n/storage/logs/*.log\n*.log\n.DS_Store\n",
        true,
    )?;
    g.write_str(
        "web/frontend/.gitignore",
        "/node_modules\n/dist\n/coverage\n*.local.ts\n.env.local\n",
        true,
    )?;
    g.write_str(
        "services/billing/.gitignore",
        "/target\nCargo.lock\n*.log\n",
        true,
    )?;
    g.write_str("tmp/.gitignore", "*\n!.gitignore\n", true)?;
    Ok(())
}

fn gen_sensitive_and_binary(g: &mut Gen) -> io::Result<()> {
    // Hidden .env files: skipped by both tools (hidden), excluded as sensitive by seek.
    g.write_str(
        ".env",
        "APP_ENV=local\nAPP_DEBUG=true\nAPP_KEY=base64:c3ludGhldGljLWtleS1ub3QtcmVhbA==\nDB_PASSWORD=placeholder\n",
        true,
    )?;
    g.write_str(
        "services/api/.env",
        "APP_ENV=production\nAPP_KEY=\nDB_PASSWORD=placeholder\n",
        true,
    )?;
    g.write_str(
        "services/portal/.env.example",
        "APP_NAME=Portal\nAPP_ENV=local\nAPP_KEY=\n",
        true,
    )?;
    // Non-hidden sensitive files: seek skips them, rg searches them; no query terms inside.
    g.write_str(
        "certs/server.pem",
        "-----BEGIN CERTIFICATE-----\nMIIBszCCAVugAwIBAgIUc3ludGhldGljLWNlcnRpZmljYXRlLTAxMAoGCCqGSM49\nBAMCMBExDzANBgNVBAMMBnNlZWtiZW5jaDAeFw0yNjAxMDEwMDAwMDBaFw0yNzAxMDEw\n-----END CERTIFICATE-----\n",
        true,
    )?;
    g.write_str(
        "certs/client.key",
        "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgc3ludGhldGljLXBy\naXZhdGUta2V5LTAxMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAw\n-----END PRIVATE KEY-----\n",
        true,
    )?;
    g.write_str(
        "deploy/id_rsa",
        "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAA\n-----END OPENSSH PRIVATE KEY-----\n",
        true,
    )?;
    g.write_str(
        "deploy/id_rsa.pub",
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIArtificialBenchmarkKeyOnlyNotReal bench@example\n",
        false,
    )?;
    // Binary blobs with NUL bytes in the first 8 KiB (skipped by both tools).
    let logo = binary_blob(&mut g.rng, 40_000, b"\x89PNG\r\n\x1a\n");
    g.write_bytes("assets/logo.png", &logo, true)?;
    let favicon = binary_blob(&mut g.rng, 8_192, b"\x00\x00\x01\x00");
    g.write_bytes("web/frontend/public/favicon.ico", &favicon, true)?;
    let sample = binary_blob(&mut g.rng, 65_536, b"BIN\x00");
    g.write_bytes("libs/shared-py/fixtures/sample.bin", &sample, true)?;
    Ok(())
}

fn gen_workspace(g: &mut Gen) -> io::Result<()> {
    g.write_str(".gitignore", WORKSPACE_GITIGNORE, true)?;
    g.ensure_dir_path(".git")?;
    g.write_str(
        "Makefile",
        ".PHONY: test build\n\ntest:\n\tcargo test --workspace\n\tgo test ./...\n\tpython3 -m pytest\n\nbuild:\n\tcargo build --release\n\tnpm --prefix web/frontend run build\n",
        false,
    )?;
    g.write_str(
        "package.json",
        "{\n  \"name\": \"seek-workspace\",\n  \"private\": true,\n  \"workspaces\": [\"web/frontend\", \"web/admin\"]\n}\n",
        false,
    )?;
    g.write_str(
        "rust-toolchain.toml",
        "[toolchain]\nchannel = \"1.96.1\"\ncomponents = [\"clippy\", \"rustfmt\"]\n",
        false,
    )?;
    g.write_str(
        "docker-compose.yml",
        "services:\n  api:\n    build: ./services/api\n    ports:\n      - \"8000:8000\"\n  billing:\n    build: ./services/billing\n  worker:\n    build: ./services/worker\n",
        false,
    )?;
    g.write_str(
        "Makefile.workspace",
        "# Workspace helper targets (synthetic benchmark corpus).\n",
        false,
    )?;

    gen_laravel_like(
        g,
        "services/portal",
        &LARAVEL_MODULES[..14],
        150,
        Profile::Laravel,
        false,
        "Portal",
    )?;
    gen_php_service(g, "services/api", &API_MODULES[..60], 600)?;
    gen_rust_repo(
        g,
        "services/billing",
        BILLING_MODULES,
        600,
        Profile::Workspace,
        "billing",
    )?;
    gen_go_repo(
        g,
        "services/worker",
        WORKER_PACKAGES,
        600,
        "example.com/worker",
    )?;
    gen_ts_app(
        g,
        "web/frontend",
        &FRONTEND_FEATURES[..54],
        600,
        "frontend openapi",
        24_000,
    )?;
    gen_ts_app(g, "web/admin", ADMIN_FEATURES, 600, "admin schema", 13_000)?;
    gen_py_repo(g, "libs/shared-py", PY_PACKAGES, 600)?;
    gen_rust_repo(
        g,
        "libs/common-rs",
        COMMON_MODULES,
        600,
        Profile::Workspace,
        "common",
    )?;
    gen_go_repo(g, "tools/cli", CLI_PACKAGES, 600, "example.com/cli")?;
    gen_infra(g)?;
    gen_docs(g)?;
    gen_scripts(g)?;
    gen_noise(g)?;
    gen_sensitive_and_binary(g)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

struct Args {
    out: PathBuf,
    preset: String,
    seed: u64,
}

fn parse_seed(raw: &str) -> Result<u64, String> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| format!("invalid hex seed: {raw}"))
    } else {
        raw.parse::<u64>()
            .map_err(|_| format!("invalid seed: {raw}"))
    }
}

fn parse_args() -> Result<Option<Args>, String> {
    let raw: Vec<String> = env::args().skip(1).collect();
    if raw.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Ok(None);
    }
    let mut positional: Vec<&str> = Vec::new();
    for arg in &raw {
        if arg.starts_with('-') && arg != "-" {
            return Err(format!("unknown option: {arg}\n\n{USAGE}"));
        }
        positional.push(arg);
    }
    if positional.is_empty() {
        return Err(format!("missing <out_dir>\n\n{USAGE}"));
    }
    if positional.len() > 3 {
        return Err(format!("too many arguments\n\n{USAGE}"));
    }
    let out = PathBuf::from(positional[0]);
    let (preset, seed) = match positional.get(1).copied() {
        None => (DEFAULT_PRESET.to_string(), DEFAULT_SEED),
        Some(second) => {
            if let Ok(seed) = parse_seed(second) {
                if positional.len() > 2 {
                    return Err(format!(
                        "when a numeric seed is given as the second argument, no extra arguments are allowed\n\n{USAGE}"
                    ));
                }
                (DEFAULT_PRESET.to_string(), seed)
            } else {
                let preset = second.to_string();
                if !matches!(preset.as_str(), "laravel" | "workspace") {
                    return Err(format!(
                        "unknown preset '{preset}' (expected 'laravel' or 'workspace')\n\n{USAGE}"
                    ));
                }
                let seed = match positional.get(2).copied() {
                    Some(raw_seed) => {
                        parse_seed(raw_seed).map_err(|e| format!("{e}\n\n{USAGE}"))?
                    }
                    None => DEFAULT_SEED,
                };
                (preset, seed)
            }
        }
    };
    Ok(Some(Args { out, preset, seed }))
}

fn run() -> Result<(), String> {
    let Some(args) = parse_args()? else {
        return Ok(());
    };
    if args.out.exists() {
        let meta = fs::metadata(&args.out)
            .map_err(|e| format!("cannot inspect '{}': {e}", args.out.display()))?;
        if !meta.is_dir() {
            return Err(format!(
                "output path '{}' exists and is not a directory",
                args.out.display()
            ));
        }
        let mut entries = fs::read_dir(&args.out)
            .map_err(|e| format!("cannot read '{}': {e}", args.out.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "output directory '{}' is not empty; remove it first",
                args.out.display()
            ));
        }
    } else {
        fs::create_dir_all(&args.out)
            .map_err(|e| format!("cannot create '{}': {e}", args.out.display()))?;
    }

    let started = Instant::now();
    let mut g = Gen::new(args.out.clone(), args.seed);
    let result = match args.preset.as_str() {
        "laravel" => gen_laravel_like(
            &mut g,
            "",
            &LARAVEL_MODULES[..22],
            90,
            Profile::Laravel,
            true,
            "Laravel",
        ),
        "workspace" => gen_workspace(&mut g),
        other => return Err(format!("unknown preset: {other}")),
    };
    result.map_err(|e| format!("failed writing corpus: {e}"))?;
    let elapsed = started.elapsed();

    let files = g.written.len() as u64;
    let bytes: u64 = g.written.values().map(|(len, _)| *len).sum();
    let excluded_files = g.written.values().filter(|(_, ex)| *ex).count() as u64;
    let excluded_bytes: u64 = g
        .written
        .values()
        .filter(|(_, ex)| *ex)
        .map(|(len, _)| *len)
        .sum();
    let tracked_files = files - excluded_files;
    let tracked_bytes = bytes - excluded_bytes;
    let mib = 1024.0 * 1024.0;
    println!(
        "Generated '{}' corpus in {}",
        args.preset,
        args.out.display()
    );
    println!("  seed:  {:#x} ({})", args.seed, args.seed);
    println!(
        "  files: {} ({} searchable-by-default, {} excluded: ignored/hidden/sensitive/binary)",
        files, tracked_files, excluded_files
    );
    println!("  dirs:  {}", g.dirs.len());
    println!(
        "  bytes: {} ({:.1} MiB; searchable-by-default {:.1} MiB)",
        bytes,
        bytes as f64 / mib,
        tracked_bytes as f64 / mib
    );
    println!("  time:  {:.2} s", elapsed.as_secs_f64());
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("gen_corpus: {message}");
            ExitCode::from(2)
        }
    }
}
