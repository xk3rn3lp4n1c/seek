# syntax=docker/dockerfile:1

# --- build stage -----------------------------------------------------------
# Cargo.toml declares rust-version = "1.89", but the locked dependency graph
# requires newer: notify 9.0.1 / notify-types 2.3.1 declare rustc >= 1.91, so
# a 1.89 builder fails `cargo build --locked`. 1.91 is the effective MSRV and
# was verified with `cargo +1.91 check --locked --target x86_64-unknown-linux-gnu`.
FROM rust:1.91-slim-bookworm AS builder

WORKDIR /src

# blake3 (default features) compiles C/assembly via the `cc` crate; the slim
# Rust image ships without a C toolchain, so install gcc + libc headers.
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

# Copy manifests plus every directory referenced by Cargo.toml targets
# (src/, benches/ for the explicit [[bench]] entries, examples/). Doc files
# and tests/ are intentionally not copied so doc-only commits don't bust cache.
COPY Cargo.toml Cargo.lock README.md ./
COPY src ./src
COPY benches ./benches
COPY examples ./examples

# Cache mounts keep the crates.io registry and compiled artifacts out of the
# final image layer; the binary is copied to /out so it survives the RUN.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin seek \
    && install -Dm755 target/release/seek /out/seek

# --- runtime stage ---------------------------------------------------------
FROM debian:bookworm-slim AS runtime

ARG VERSION=0.1.0
ARG REVISION=

LABEL org.opencontainers.image.source="https://github.com/xk3rn3lp4n1c/seek" \
      org.opencontainers.image.title="seek" \
      org.opencontainers.image.description="Local developer search tool: fresh direct scans, a persistent index, background daemon and interactive TUI" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 seek \
    && useradd --uid 10001 --gid 10001 --create-home --home-dir /home/seek --shell /usr/sbin/nologin seek \
    && install -d -o 10001 -g 10001 -m 0755 /work

COPY --from=builder /out/seek /usr/local/bin/seek

# Docker does not reliably populate HOME for non-root USERs; set it so the
# platform data dir ($HOME/.local/share/seek) and daemon socket resolve.
ENV HOME=/home/seek

USER seek
WORKDIR /work

# No CMD: `docker run <image> <query> <path>` passes args directly to seek;
# use `--entrypoint sh` for an interactive shell.
ENTRYPOINT ["seek"]
