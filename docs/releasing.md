# Releasing Seek

This is the checklist for cutting a Seek release. It covers pre-flight checks,
where the version lives, packaging, tagging, cross-platform expectations, and
rollback. Commands are written for `zsh` on macOS (the primary platform); the
same commands work on Linux.

> **Status (2026-12-21):** `v0.1.0` is tagged: the annotated tag is pushed to
> `origin` at `8656752` (`Add RELEASE_NOTES.md and reproducible release packaging
> script for 0.1.0`), and `main` is at `3a947dc` (`Add GHCR container package…`).
> The tag predates the container packaging commit, so the `Package (GHCR)`
> workflow takes `Dockerfile`/`.dockerignore` from the workflow commit when the
> tagged tree lacks them. Publishing to crates.io requires explicit coordinator
> approval (see [Approvals and gating](#approvals-and-gating)); the container
> image is built by the `Package (GHCR)` workflow (see [§6](#6-container-image-ghcr)).

## 1. Versioning policy

- **Semantic Versioning** (`MAJOR.MINOR.PATCH`). While on `0.x`, minor bumps may
  include breaking changes to CLI flags, output formats or the on-disk index
  format; patch releases are fixes only. On-disk index formats are versioned
  (`meta.json` / format versions) and incompatible indexes are reported, never
  misread — see [index-format.md](index-format.md).
- **Tags:** annotated `vX.Y.Z` (for example `v0.1.0`) on the release commit.
- **Changelog:** [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format
  in `CHANGELOG.md`. `[Unreleased]` stays at the top; at release time move its
  entries into a dated `[X.Y.Z] - YYYY-MM-DD` section and leave `[Unreleased]`
  empty.
- **MSRV:** Rust `1.91`, edition `2024` (`rust-version = "1.91"` in
  `Cargo.toml`). The locked dependency graph requires it: `notify` 9.0.1 and
  `notify-types` 2.3.1 declare `rustc >= 1.91`, so a 1.89 toolchain fails
  `cargo check --locked`. (The writer locks' `std::fs::File::try_lock` is
  stable since 1.89; that is no longer the binding constraint.) The `Dockerfile`
  builder image `rust:1.91-slim-bookworm` tracks this. Raising the MSRV is a
  `Changed` entry in the changelog. Developed and verified with Rust 1.96.1.
- **License:** dual `MIT OR Apache-2.0` (`LICENSE`, `LICENSE-MIT`,
  `LICENSE-APACHE`).

## 2. Version bump locations

| Location | What to update |
| --- | --- |
| `Cargo.toml` | `[package] version` and `rust-version` (keep it equal to the Dockerfile's `rust:<version>-slim-bookworm` builder). Keep `license`, `edition`, `description`, `repository` accurate. |
| `Dockerfile` | `ARG VERSION` / `ARG REVISION` are fallback label values only (the workflow overrides them from the tag and built revision); keep `FROM rust:<msrv>-slim-bookworm` aligned with `rust-version`. |
| `Cargo.lock` | The root `seek` package entry updates on the next `cargo build` / `cargo metadata`; never hand-edit. Verify with `cargo metadata --locked --no-deps`. |
| `CHANGELOG.md` | Move `[Unreleased]` entries into `## [X.Y.Z] - YYYY-MM-DD`; set the release date; keep `[Unreleased]` at the top (empty). Add compare links once tags exist. |
| `tests/cli_search.rs` | `assert_eq!(stdout(&out), "seek 0.1.0\n")` (the `--version` assertion) hardcodes the version. |
| `tests/watcher_daemon.rs` | Daemon `state.json`/status fixtures assert `"version": "0.1.0"`; update the launch version there. |
| `src/daemon/protocol.rs` | Unit-test fixtures use `"0.1.0"`; the real daemon version comes from `env!("CARGO_PKG_VERSION")` in `src/daemon/server/` and needs no edit. |
| `README.md` | Version mentions: "Features in 0.1.0", "Daemon (Unix only in 0.1.0)", "Limitations and non-goals (0.1.0)", status/roadmap, `seek --version # seek 0.1.0`, and the "Developed and released with Rust …" toolchain line. |
| `docs/cli.md`, `docs/architecture.md`, `docs/benchmarks.md` | Version mentions in titles/examples (for example `# Seek CLI reference (0.1.0)`, benchmark run row) and the benchmark run date/commit if re-measured. |

Quick way to find stragglers:

```bash
grep -rn --exclude-dir=target --exclude-dir=.git -E '0\.1\.0' \
  README.md CHANGELOG.md Cargo.toml docs src tests scripts .github
```

## 3. Pre-flight checks

Run from the repository root. Use a dedicated target directory so release
verification does not disturb other builds:

```bash
cd /Users/reverydigital/WORKS/seek
export CARGO_TARGET_DIR=target/release-check

cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --release --locked
cargo build --release --locked
cargo bench --locked -- --test          # criterion in test mode (smoke)
cargo doc --no-deps --locked
cargo package --allow-dirty --list      # inspect contents; do not publish
```

Optional, not required for every release:

- `./scripts/bench.sh` — full reproducible benchmark run (needs `hyperfine`,
  a generated corpus; updates `docs/benchmarks.md` numbers if you choose to
  refresh them — benchmark results are machine-specific).
- `cargo package --allow-dirty` — builds and verifies the `.crate` tarball
  locally (not a publish).
- `docker build --tag seek:local .` and
  `docker run --rm seek:local --version` — optional local check of the same
  multi-stage build the `Package (GHCR)` workflow runs (§6); requires Docker
  with BuildKit.

CI (`.github/workflows/ci.yml`) runs `cargo fmt --all -- --check`, `cargo clippy
--all-targets --locked -- -D warnings`, and on `macos-latest`, `ubuntu-latest`
and `windows-latest`: `cargo build --all-targets --locked`, `cargo test
--locked`, `cargo build --release --locked`, plus `cargo bench --locked -- --
test` on Ubuntu. All CI jobs must be green on the release commit.

## 4. Recorded verification — 0.1.0 (2026-12-21)

Environment: macOS 27.2.1 (Darwin arm64, Apple Silicon), `rustc 1.96.1
(31fca3adb 2026-06-26)`, `cargo 1.96.1`, commit `a711fb8` plus the release
documentation/metadata edits (no source or test changes).

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `CARGO_TARGET_DIR=target/release-check cargo fmt --check` | pass (exit 0) |
| Lints | `cargo clippy --all-targets --locked -- -D warnings` | pass, no warnings |
| Debug tests | `cargo test --locked` | **303 passed**, 0 failed, 0 ignored (121 unit + 182 integration across 11 integration test binaries, plus 0 doc tests) |
| Release tests | `cargo test --release --locked` | **303 passed**, 0 failed, 0 ignored |
| Release build | `cargo build --release --locked` | pass; binary at `target/release-check/release/seek` |
| Bench smoke | `cargo bench --locked -- --test` | pass; `literal`, `trigram`, `verify`, `fuzzy` criterion targets ran in test mode (`Benches` all `Success`; no gnuplot, plotters backend) |
| Docs | `cargo doc --no-deps --locked` | pass, no warnings; `target/release-check/doc/seek/index.html` |
| Package list | `cargo package --allow-dirty --locked --list` | pass; 149 files (see [§5](#5-packaging-check)) |
| Package verify | `cargo package --allow-dirty --locked` | pass; packaged crate compiled from `target/release-check/package/seek-0.1.0` (not published) |
| Version | `target/release-check/release/seek --version` | `seek 0.1.0` |
| Help | `target/release-check/release/seek --help` | exit 0, usage rendered |
| Smoke test | isolated `SEEK_DATA_DIR` temp dir (below) | pass, temp data dir removed |

Smoke test performed with a temporary `SEEK_DATA_DIR` and a two-file project
(one containing `needle`):

- `seek needle <proj>` → 1 match, exit 0, strategy `scan`.
- `seek needle --json <proj>` → `match` + `summary` NDJSON, `freshness: "live"`.
- `seek index add <proj>` → built generation 1 (2 files, 44 trigrams, 2.8 KiB).
- `seek index status <proj>` → `state: ok`, generation 1 details, exit 0.
- `seek needle --mode indexed <proj>` → 1 match, `indexed`, `snapshot:
  generation 1`, exit 0.
- `seek index remove <proj> --yes` → removed, exit 0; `seek index list` empty.
- Data directory created `0700`, `roots.json` mode `0600`.

Note: `index status` immediately after `index add` can report freshly written
files as `changed` because of the documented 1-second racy window
(`mtime + 1 s >= built_at` counts as racy). After two seconds the same check
reported `changed=0 new=0 removed=0`.

No failures or warnings were observed in any check.

## 5. Packaging check

`cargo package --allow-dirty --list` is a dry inspection; nothing is uploaded.
It respects git tracking plus `Cargo.toml` include/exclude rules and
`.gitignore` (so `/target` and `.DS_Store` are never packaged).

Included (149 files on 2026-12-21, including this document):

- `Cargo.toml`, `Cargo.toml.orig`, `Cargo.lock`, `.cargo_vcs_info.json`
- `src/`, `tests/`, `benches/`, `examples/`, `docs/`, `scripts/bench.sh`
- `README.md`, `CHANGELOG.md`, `LICENSE`, `LICENSE-MIT`, `LICENSE-APACHE`
- `assets/logo.png` (referenced by `README.md`)
- `.github/workflows/ci.yml`, `.gitignore`

Excluded: `target/` (gitignored), `.DS_Store` (gitignored), the `.git`
directory, and any untracked/ignored scratch files.

Runtime notes:

- The compiled binary embeds no runtime assets; `assets/logo.png`, `docs/` and
  `scripts/` are documentation/tooling only, so excluding or including them
  does not affect the binary. Cargo packages them because they are tracked and
  not excluded — that is intentional (docs ship with the crate and README
  images resolve on docs.rs/crates.io).
- If the package size becomes a concern later, add an `exclude = [...]` list in
  `Cargo.toml` (for example `exclude = [".github/", "scripts/"]`) — never exclude
  `LICENSE*`, `README.md` or `CHANGELOG.md`.
- Before publishing, run `cargo package --allow-dirty` once to confirm the
  extracted tarball builds; then inspect `target/release-check/package/`. This
  passed for 0.1.0 (no warnings after adding `repository`, `readme`, `keywords`
  and `categories` to `Cargo.toml`).

## 6. Container image (GHCR)

The `Package (GHCR)` workflow (`.github/workflows/packages.yml`) builds the
multi-stage `Dockerfile` and publishes `ghcr.io/xk3rn3lp4n1c/seek` to GitHub
Container Registry (`https://github.com/xk3rn3lp4n1c/seek/packages`) for
`linux/amd64` and `linux/arm64` (Buildx with QEMU emulation for `arm64`,
`provenance: true`, `sbom: true`).

- **Triggers:**
  - a `v*` tag push — the tag name must be `vMAJOR.MINOR.PATCH` with an
    optional `-prerelease`/`+build` suffix; any other `v*` tag fails the
    version-resolution step;
  - manual `workflow_dispatch` with `version` (an existing git tag, e.g.
    `v0.1.0`; a leading `v` is added if missing) and `push_latest` (default
    `true`).
- **Tags pushed:** `<version>` (e.g. `0.1.0`), `<major>.<minor>` (`0.1`), and
  `latest` on tag pushes or when `push_latest` is true.
- **Source:** the workflow checks out the tagged commit; if the tag predates
  `Dockerfile`/`.dockerignore`, it takes those two files from the workflow
  commit, so packaging fixes on `main` apply without moving the tag (this is
  how `v0.1.0` is packaged).
- **Permissions:** `contents: read`, `packages: write` using the workflow's
  `GITHUB_TOKEN`; no extra secrets are needed.
- **Image:** builder `rust:1.91-slim-bookworm`, runtime
  `debian:bookworm-slim` with `ca-certificates`; runs as non-root user `seek`
  (uid/gid 10001, `HOME=/home/seek`, workdir `/work`, entrypoint `seek`).
  No `CMD`; arguments after the image name go to `seek`, `--entrypoint sh`
  gives a shell.

Trigger manually (the tag must already exist on `origin`):

```bash
gh workflow run packages.yml -f version=v0.1.0 -f push_latest=true
gh run watch
```

Verify the publish:

1. The run summary prints the image digest, platforms (`linux/amd64`,
   `linux/arm64`), the tags and `docker pull ghcr.io/xk3rn3lp4n1c/seek:<version>`.
2. The package page
   <https://github.com/xk3rn3lp4n1c/seek/packages> lists `seek` with the
   expected tags/versions.
3. Pull and smoke-test:

```bash
docker pull ghcr.io/xk3rn3lp4n1c/seek:0.1.0
docker run --rm ghcr.io/xk3rn3lp4n1c/seek:0.1.0 --version   # seek 0.1.0
docker run --rm -v "$PWD:/work:ro" ghcr.io/xk3rn3lp4n1c/seek:0.1.0 "needle" .
```

Notes:

- **Visibility and repository link:** the image and workflow set
  `org.opencontainers.image.source=https://github.com/xk3rn3lp4n1c/seek`, which
  links the GHCR package to the repository. If anonymous `docker pull` is
  rejected, check the package's settings on GitHub (Package settings → Change
  visibility → Public) or authenticate first with
  `echo "$GH_TOKEN" | docker login ghcr.io -u <github-user> --password-stdin`
  using a token with `read:packages`.
- **Index/daemon data:** indexes, registry and the daemon socket live in
  `/home/seek/.local/share/seek` (`HOME=/home/seek`; override with
  `SEEK_DATA_DIR`). Mount a volume there to persist them; the daemon needs a
  long-lived container plus a persisted volume, not `docker run --rm`.
- **Local build check (optional):** `docker build --tag seek:local .` then
  `docker run --rm seek:local --version` runs the same build the workflow
  does.

## 7. Tagging (do not run without approval)

Tagging and pushing are release-manager/coordinator decisions. For 0.1.0 the
annotated tag `v0.1.0` exists locally and on `origin` (see the status note at
the top); the commands below are the record of how it was cut and the pattern
for later releases. On the release commit (after the release edits are
committed, with a clean working tree and green pre-flight):

```bash
# 1. Confirm you are on the intended release commit and tree is clean
git status --short            # must be empty
git log -1 --oneline

# 2. Create an annotated tag (do not tag a dirty tree)
git tag -a v0.1.0 -m "seek 0.1.0"

# 3. Verify the tag locally
git tag -n9 v0.1.0
git show --stat v0.1.0

# 4. Push commit and tag only when approved
git push origin main
git push origin v0.1.0
```

- Tag name format: `vX.Y.Z` matching `Cargo.toml` `version`.
- Pushing the tag also triggers the `Package (GHCR)` workflow (§6), which
  publishes `ghcr.io/xk3rn3lp4n1c/seek` for `linux/amd64` and `linux/arm64`.
- If the tag is wrong and not yet pushed: `git tag -d v0.1.0`.
- If pushed by mistake: `git push origin :refs/tags/v0.1.0` and delete locally.
- Publishing to crates.io (if desired) is a separate, explicit approval step:
  `cargo publish --dry-run` first, then `cargo publish` from the tagged commit.
  No crates.io token is configured or used by this checklist.

## 8. Cross-platform notes

- **macOS Apple Silicon** is the primary development and release platform;
  pre-flight verification above ran there. Release binaries are not built or
  distributed by this repository yet (native packaging is out of scope for
  0.1.0); users build with `cargo build --release` or `cargo install --path .`.
- **Container image:** `ghcr.io/xk3rn3lp4n1c/seek` is built and published for
  `linux/amd64` and `linux/arm64` by the `Package (GHCR)` workflow (§6). It is a
  Debian bookworm (glibc) image running as non-root uid 10001, so mount the
  project directory at `/work`; a read-only mount is enough for one-off
  searches.
- **Linux** and **Windows** are built and tested in CI via
  `.github/workflows/ci.yml` on `ubuntu-latest` and `windows-latest` for the
  committed source. There are no other platform-specific release artifacts in
  0.1.0.
- **Daemon is `cfg(unix)` only.** On Windows `daemon start|status|stop|run`
  return `error: daemon is not supported on this platform` (exit 2); scanning,
  indexing, global search and the TUI work. `src/daemon/transport_unsupported.rs`
  is the non-Unix implementation; only `libc` is Unix-gated in `Cargo.toml`.
- Platform data directory: macOS `~/Library/Application Support/seek`, Linux
  `$XDG_DATA_HOME/seek` or `~/.local/share/seek`, Windows
  `%LOCALAPPDATA%\seek`; overridable with `SEEK_DATA_DIR` (absolute path only).
- The binary name `seek` collides with util-linux `seek(1)` on some Linux
  systems; README documents using an explicit path.

## 9. Post-release checks

After tagging/pushing (and after publishing, if that is approved):

1. `git ls-remote --tags origin | grep v0.1.0` shows the pushed annotated tag;
   `git describe --tags --exact-match` on the release commit prints `v0.1.0`.
2. Download/checkout the tag in a clean directory and run
   `cargo build --release --locked`; confirm
   `target/release/seek --version` prints `seek 0.1.0`.
3. Repeat the isolated smoke test with `SEEK_DATA_DIR` (search, `index add`,
   `index status`, `--mode indexed`, `index remove --yes`).
4. If published: `cargo install seek --version 0.1.0 --locked` in a clean
   environment, or verify the crates.io page and docs.rs build.
5. Container: the `Package (GHCR)` run for the tag is green and
   <https://github.com/xk3rn3lp4n1c/seek/packages> shows `0.1.0`, `0.1` and
   `latest`; `docker pull ghcr.io/xk3rn3lp4n1c/seek:0.1.0` and
   `docker run --rm ghcr.io/xk3rn3lp4n1c/seek:0.1.0 --version` print
   `seek 0.1.0`.
6. CI is green on the pushed `main` commit and the tag points at exactly the
   verified commit.
7. Announce the release with the `CHANGELOG.md` 0.1.0 section as release notes;
   note the 0.x stability caveat and Unix-only daemon.

## 10. Rollback plan

- **Tag created locally but not pushed:** `git tag -d v0.1.0`; fix and re-tag.
- **Tag pushed, release not yet published:** delete the remote tag
  (`git push origin :refs/tags/v0.1.0`), revert or fix the offending commit on
  `main`, re-run pre-flight, and tag a new commit (or a patch release).
- **Published to crates.io with a defect:** crates.io versions are immutable;
  yank (`cargo yank --version 0.1.0`) to stop new dependents resolving it, fix
  forward in `0.1.1`, and document the issue in `CHANGELOG.md` under
  `[0.1.1]`. Yanking is reversible (`cargo yank --undo --version 0.1.0`).
- **Broken index format / data compatibility:** on-disk formats are versioned;
  readers report incompatible or corrupt indexes rather than misreading them
  (`--mode auto` falls back to a scan, strict `--mode indexed` exits 2 with a
  rebuild hint). Users recover with `seek index rebuild <root>` or
  `seek index clear --yes`; nothing in the data directory is required for
  scanning, so deleting the `seek` data directory is always safe (indexes are
  rebuilt by `seek index add`).
- **Post-release regression in a binary built from source:** users can pin a
  previous tag/commit and rebuild; `Cargo.lock` is committed for reproducible
  builds.

## 11. Approvals and gating

Release gating criteria — all must hold before tagging/pushing/publishing:

- [ ] Working tree contains only the intended release changes and is committed.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D
      warnings`, `cargo test --locked`, `cargo test --release --locked`, `cargo
      build --release --locked`, `cargo bench --locked -- --test`,
      `cargo doc --no-deps --locked` all pass locally.
- [ ] CI is green on macOS, Linux and Windows for the release commit.
- [ ] `Cargo.toml` version, `Cargo.lock` root entry and `CHANGELOG.md` release
      heading agree; `README.md` and docs version references are current.
- [ ] `cargo package --allow-dirty --list` reviewed; no build artifacts,
      secrets, or `.DS_Store` included.
- [ ] Smoke test of the release binary passed with an isolated `SEEK_DATA_DIR`.
- [ ] Explicit approval from the project owner/coordinator to create and push
      the `v0.1.0` tag (and separately to publish to crates.io). Pushing the tag
      also publishes the GHCR container image (§6); the workflow needs
      `packages: write` and the tag must match `Cargo.toml` `version`.

Deployment handoff: there is no server deployment for a CLI release. The
"deployment" is the tag push (and optional crates.io publish) above; hand those
commands to the coordinator/DevOps once gating passes.
