# The image Takt runs this repository's Linux jobs in (tests, clippy, the
# browser extension's tests), on amd64 and arm64. Tools only: the checkout is
# mounted when a job runs. It mirrors CI's Linux jobs (.github/workflows/ci.yml
# and .github/actions/speech-build); change them together.
#
# Rust and Node come from their official images on Docker Hub, multi-arch,
# rather than from install scripts or tarballs fetched over curl.
ARG NODE_VERSION=26.13.1
FROM rust:1-slim-bookworm AS rust
FROM node:${NODE_VERSION}-bookworm-slim AS node

FROM ubuntu:24.04

ARG DEBIAN_FRONTEND=noninteractive

# The desktop build's libraries (speech-build: Tauri's WebKitGTK 4.1, GTK 3,
# the tray's AppIndicator, fastframe-audio's ALSA and PipeWire bindings made
# with clang, whisper.cpp's CMake), then what the tests use: CUPS for the
# private cupsd of tests/printing_cups.rs, libsane1 (loaded at run time, with
# SANE's `test` backend) and Tesseract with English and German.
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl git python3 \
      pkg-config cmake clang libclang-dev \
      libasound2-dev libpipewire-0.3-dev \
      libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
      librsvg2-dev libsoup-3.0-dev libdbus-1-dev \
      cups cups-client libsane1 \
      tesseract-ocr tesseract-ocr-eng tesseract-ocr-deu \
      bubblewrap \
    && rm -rf /var/lib/apt/lists/*

# SANE's test device only: a fake feeder, never a real scanner.
RUN mkdir -p /etc/cww-sane.d && echo test > /etc/cww-sane.d/dll.conf

# Rust stable, as CI's dtolnay/rust-toolchain@stable, with rustfmt and
# clippy (rustup checks them against the channel's signed manifest). Jobs
# run as a normal user, so cargo's and rustup's homes are writable by
# everyone.
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
RUN rustup component add rustfmt clippy \
    && chmod -R a+w "$RUSTUP_HOME" "$CARGO_HOME"

# Node, the version CI's browser job sets up.
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && node --version && npm --version

# Chromium's system libraries for the extension's Playwright tests. The
# browser itself is downloaded by `npx playwright install chromium` in the
# job, into the project's cache, at the version browser/package-lock.json
# pins.
ARG PLAYWRIGHT_VERSION=1.65.1
RUN apt-get update \
    && npx -y "playwright@${PLAYWRIGHT_VERSION}" install-deps chromium \
    && rm -rf /var/lib/apt/lists/* /root/.npm
