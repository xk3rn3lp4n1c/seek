# Releasing Seek

This is the checklist for cutting a Seek release. It covers pre-flight checks,
where the version lives, packaging, tagging, cross-platform expectations, and
rollback. Commands are written for `zsh` on macOS (the primary platform); the
same commands work on Linux.

> **Status (2026-12-21):** `0.1.0` is prepared and verified locally, but **not
> tagged, pushed or published**. The repository has a configured remote
> `origin` = `https://github.com/xk3rn3lp4n1c/seek.git` (branch `main` at
> `a711fb8`); no tags exist yet and nothing has been pushed for this release.
> Creating and pushing `v0.1.0` and publishing to crates.io require explicit
> coordinator approval (see [Approvals and gating](#approvals-and-gating)).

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
- **MSRV:** Rust `1.89`, edition `2024` (`rust-version = "1.89"` in
  `Cargo.toml`; `std::fs::File::try_lock` is stable since 1.89). Raising the
  MSRV is a `Changed` entry in the changelog. Developed and verified with Rust
  1.96.1.
- **License:** dual `MIT OR Apache-2.0` (`LICENSE`, `LICENSE-MIT`,
  `LICENSE-APACHE`).

## 2. Version bump locations

| Location | What to update |
| --- | --- |
| `Cargo.toml` | `[package] version`. Keep `rust-version`, `license`, `edition`, `description`, `repository` accurate. |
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

## 6. Tagging (do not run without approval)

Tagging and pushing are release-manager/coordinator decisions and have **not**
been done for 0.1.0. When approved, on the release commit (after the release
edits are committed, with a clean working tree and green pre-flight):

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
- If the tag is wrong and not yet pushed: `git tag -d v0.1.0`.
- If pushed by mistake: `git push origin :refs/tags/v0.1.0` and delete locally.
- Publishing to crates.io (if desired) is a separate, explicit approval step:
  `cargo publish --dry-run` first, then `cargo publish` from the tagged commit.
  No crates.io token is configured or used by this checklist.

## 7. Cross-platform notes

- **macOS Apple Silicon** is the primary development and release platform;
  pre-flight verification above ran there. Release binaries are not built or
  distributed by this repository yet (native packaging is out of scope for
  0.1.0); users build with `cargo build --release` or `cargo install --path .`.
- **Linux** and **Windows** are built and tested in CI via
  `.github/workflows/ci.yml` on `ubuntu-latest` and `windows-latest` for the
  committed source. There are no platform-specific release artifacts in 0.1.0.
- **Daemon is `cfg(unix)` only.** On Windows `daemon start|status|stop|run`
  return `error: daemon is not supported on this platform` (exit 2); scanning,
  indexing, global search and the TUI work. `src/daemon/transport_unsupported.rs`
  is the non-Unix implementation; only `libc` is Unix-gated in `Cargo.toml`.
- Platform data directory: macOS `~/Library/Application Support/seek`, Linux
  `$XDG_DATA_HOME/seek` or `~/.local/share/seek`, Windows
  `%LOCALAPPDATA%\seek`; overridable with `SEEK_DATA_DIR` (absolute path only).
- The binary name `seek` collides with util-linux `seek(1)` on some Linux
  systems; README documents using an explicit path.

## 8. Post-release checks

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
5. CI is green on the pushed `main` commit and the tag points at exactly the
   verified commit.
6. Announce the release with the `CHANGELOG.md` 0.1.0 section as release notes;
   note the 0.x stability caveat and Unix-only daemon.

## 9. Rollback plan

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

## 10. Approvals and gating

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
      the `v0.1.0` tag (and separately to publish to crates.io).

Deployment handoff: there is no server deployment for a CLI release. The
"deployment" is the tag push (and optional crates.io publish) above; hand those
commands to the coordinator/DevOps once gating passes.
