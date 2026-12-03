# The image Takt runs this repository's Linux jobs in (tests, clippy, the
# browser extension's tests), on amd64 and arm64. Tools only: the checkout is
# mounted when a job runs. It mirrors CI's Linux jobs (.github/workflows/ci.yml
# and .github/actions/speech-build); change them together.
FROM ubuntu:24.04

ARG DEBIAN_FRONTEND=noninteractive

# The desktop build's libraries (speech-build: Tauri's WebKitGTK 4.1, GTK 3,
# the tray's AppIndicator, fastframe-audio's ALSA and PipeWire bindings made
# with clang, whisper.cpp's CMake), then what the tests use: CUPS for the
# private cupsd of tests/printing_cups.rs, libsane1 (loaded at run time, with
# SANE's `test` backend) and Tesseract with English and German.
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl git python3 xz-utils \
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

# Rust stable, as CI's dtolnay/rust-toolchain@stable. Jobs run as a normal
# user, so cargo's and rustup's homes are writable by everyone.
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --no-modify-path --profile minimal \
          --default-toolchain stable --component rustfmt,clippy \
    && chmod -R a+w "$RUSTUP_HOME" "$CARGO_HOME"

# Node, the version CI's browser job sets up, from nodejs.org's build for
# this architecture.
ARG NODE_VERSION=26.13.1
RUN case "$(dpkg --print-architecture)" in \
      amd64) arch=x64 ;; arm64) arch=arm64 ;; \
      *) echo "no Node build for $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac \
    && curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${arch}.tar.xz" \
      | tar -xJ -C /usr/local --strip-components=1 --exclude='*.md' --exclude=LICENSE

# Chromium's system libraries for the extension's Playwright tests. The
# browser itself is downloaded by `npx playwright install chromium` in the
# job, into the project's cache, at the version browser/package-lock.json
# pins.
ARG PLAYWRIGHT_VERSION=1.65.1
RUN apt-get update \
    && npx -y "playwright@${PLAYWRIGHT_VERSION}" install-deps chromium \
    && rm -rf /var/lib/apt/lists/* /root/.npm
