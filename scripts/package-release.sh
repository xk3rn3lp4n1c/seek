#!/usr/bin/env bash
# Package release artifacts for seek.
#
#   ./scripts/package-release.sh [--skip-build]
#
# Builds the release binary (unless --skip-build), stages the binary, docs and
# license files, and writes into dist/ (override with DIST_DIR):
#
#   dist/seek-v<version>-<target-triple>.tar.gz
#   dist/seek-v<version>-<target-triple>.tar.gz.sha256   (shasum -a 256 format)
#   dist/seek-<version>.crate                            (cargo package archive)
#
# Environment:
#   DIST_DIR          output directory (default: dist/, relative to repo root)
#   CARGO_TARGET_DIR  respected; binary is read from $CARGO_TARGET_DIR/release/seek
#
# No network access is performed by this script itself; `cargo build --locked`
# and `cargo package --locked` use the committed Cargo.lock and locally cached
# crates unless Cargo needs to fetch a dependency for a first-time build.
#
# Works with bash 3.2 (macOS default shell). Re-running overwrites artifacts.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DIST_DIR="${DIST_DIR:-dist}"
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/package-release.sh [--skip-build]

  --skip-build   Use an existing release binary instead of running cargo build
  -h, --help     Show this help and exit

Environment:
  DIST_DIR          Output directory (default: dist/)
  CARGO_TARGET_DIR Cargo target directory (default: target/)
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

# --- Version from Cargo.toml [package] --------------------------------------
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
if [ -z "$VERSION" ]; then
  echo "error: could not read package version from Cargo.toml" >&2
  exit 1
fi

# --- Host target triple ------------------------------------------------------
TARGET_TRIPLE="${SEEK_TARGET_TRIPLE:-}"
if [ -z "$TARGET_TRIPLE" ]; then
  TARGET_TRIPLE="$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' | head -n 1 || true)"
fi
if [ -z "$TARGET_TRIPLE" ]; then
  OS_NAME="$(uname -s)"
  ARCH_NAME="$(uname -m)"
  case "$OS_NAME:$ARCH_NAME" in
    Darwin:arm64)   TARGET_TRIPLE="aarch64-apple-darwin" ;;
    Darwin:x86_64)  TARGET_TRIPLE="x86_64-apple-darwin" ;;
    Linux:x86_64)   TARGET_TRIPLE="x86_64-unknown-linux-gnu" ;;
    Linux:aarch64)  TARGET_TRIPLE="aarch64-unknown-linux-gnu" ;;
    *)              TARGET_TRIPLE="$(printf '%s-%s' "$ARCH_NAME" "$OS_NAME" | tr '[:upper:]' '[:lower:]')" ;;
  esac
fi

# --- Paths -------------------------------------------------------------------
case "$DIST_DIR" in
  /*) ;;
  *) DIST_DIR="$ROOT/$DIST_DIR" ;;
esac

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac
BINARY="$TARGET_DIR/release/seek"

NAME="seek-v${VERSION}-${TARGET_TRIPLE}"
TARBALL="${NAME}.tar.gz"
CRATE_NAME="seek-${VERSION}.crate"
CRATE_SRC="$TARGET_DIR/package/$CRATE_NAME"

# --- Helpers -----------------------------------------------------------------
sha256_of() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    echo "error: neither shasum nor sha256sum is available" >&2
    exit 1
  fi
}

file_size_bytes() {
  wc -c < "$1" | tr -d ' '
}

human_size() {
  awk -v b="$1" 'BEGIN {
    if (b >= 1048576) { printf "%.1f MiB", b / 1048576 }
    else if (b >= 1024) { printf "%.1f KiB", b / 1024 }
    else { printf "%d B", b }
  }'
}

# --- Build -------------------------------------------------------------------
if [ "$SKIP_BUILD" -eq 0 ]; then
  echo "==> Building seek ${VERSION} (release, locked)"
  cargo build --release --locked
else
  echo "==> Skipping build (--skip-build)"
fi

if [ ! -f "$BINARY" ] || [ ! -x "$BINARY" ]; then
  echo "error: release binary not found or not executable: $BINARY" >&2
  echo "       build it first with: cargo build --release --locked" >&2
  exit 1
fi

BIN_VERSION="$("$BINARY" --version 2>/dev/null || true)"
if [ "$BIN_VERSION" != "seek ${VERSION}" ]; then
  echo "error: binary reports '${BIN_VERSION:-<no output>}', expected 'seek ${VERSION}'" >&2
  echo "       rebuild with: cargo build --release --locked" >&2
  exit 1
fi

# --- Stage -------------------------------------------------------------------
STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/seek-package.XXXXXX")"
cleanup() {
  rm -rf "$STAGE_ROOT"
}
trap cleanup EXIT

STAGE="$STAGE_ROOT/$NAME"
mkdir -p "$STAGE/docs"

install -m 755 "$BINARY" "$STAGE/seek"

for f in README.md CHANGELOG.md LICENSE LICENSE-MIT LICENSE-APACHE RELEASE_NOTES.md; do
  if [ ! -f "$f" ]; then
    echo "error: required staged file is missing: $f" >&2
    exit 1
  fi
  install -m 644 "$f" "$STAGE/$f"
done

for doc in cli.md security.md index-format.md architecture.md benchmarks.md releasing.md; do
  if [ ! -f "docs/$doc" ]; then
    echo "error: required staged doc is missing: docs/$doc" >&2
    exit 1
  fi
  install -m 644 "docs/$doc" "$STAGE/docs/$doc"
done

chmod 755 "$STAGE" "$STAGE/docs"

# --- Archive + checksum ------------------------------------------------------
mkdir -p "$DIST_DIR"
rm -f "$DIST_DIR/$TARBALL" "$DIST_DIR/$TARBALL.sha256" "$DIST_DIR/$CRATE_NAME"

echo "==> Creating $TARBALL"
# COPYFILE_DISABLE=1 keeps macOS bsdtar from adding AppleDouble ._ entries.
COPYFILE_DISABLE=1 tar -czf "$DIST_DIR/$TARBALL" -C "$STAGE_ROOT" "$NAME"

TARBALL_HASH="$(sha256_of "$DIST_DIR/$TARBALL")"
printf '%s  %s\n' "$TARBALL_HASH" "$TARBALL" > "$DIST_DIR/$TARBALL.sha256"

# --- Cargo package (.crate) --------------------------------------------------
echo "==> Creating $CRATE_NAME (cargo package --locked --allow-dirty)"
CRATE_STATUS="ok"
if cargo package --locked --allow-dirty; then
  if [ -f "$CRATE_SRC" ]; then
    cp "$CRATE_SRC" "$DIST_DIR/$CRATE_NAME"
  else
    echo "warning: cargo package succeeded but $CRATE_SRC was not found; skipping $CRATE_NAME" >&2
    CRATE_STATUS="missing"
  fi
else
  echo "warning: cargo package failed; continuing without $CRATE_NAME" >&2
  CRATE_STATUS="failed"
fi

# --- Summary -----------------------------------------------------------------
echo
echo "Artifacts in $DIST_DIR:"
for f in "$DIST_DIR/$TARBALL" "$DIST_DIR/$TARBALL.sha256" "$DIST_DIR/$CRATE_NAME"; do
  [ -f "$f" ] || continue
  bytes="$(file_size_bytes "$f")"
  human="$(human_size "$bytes")"
  sum="$(sha256_of "$f")"
  printf '  %-48s %10s (%s bytes)\n' "$(basename "$f")" "$human" "$bytes"
  printf '    sha256 %s\n' "$sum"
done

echo
echo "Verify checksum:"
echo "  (cd \"$DIST_DIR\" && shasum -a 256 -c \"$TARBALL.sha256\")"
if [ "$CRATE_STATUS" != "ok" ]; then
  echo "note: $CRATE_NAME was not produced (cargo package: $CRATE_STATUS)" >&2
fi
