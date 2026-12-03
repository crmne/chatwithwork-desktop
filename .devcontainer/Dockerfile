# The image Takt runs this repository's Linux jobs in (tests, clippy, the
# browser extension's tests), on amd64 and arm64. Tools only: the checkout is
# mounted when a job runs. It mirrors CI's Linux jobs (.github/workflows/ci.yml
# and .github/actions/speech-build); change them together.
#
# Rust and Node come from their own projects' downloads, pinned and checked
# against the SHA-256 written here for each architecture.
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

# Rust, the stable release CI's dtolnay/rust-toolchain@stable had when this
# was written, with rustfmt and clippy; bump RUST_VERSION as stable moves.
# rustup-init comes from rustup's archive and is checked here; rustup checks
# the toolchain against the channel's manifest. Jobs run as a normal user,
# so cargo's and rustup's homes are writable by everyone.
ARG RUSTUP_VERSION=1.29.3
ARG RUSTUP_SHA256_AMD64=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
ARG RUSTUP_SHA256_ARM64=9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282
ARG RUST_VERSION=1.100.1
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN case "$(dpkg --print-architecture)" in \
      amd64) triple=x86_64-unknown-linux-gnu sha="$RUSTUP_SHA256_AMD64" ;; \
      arm64) triple=aarch64-unknown-linux-gnu sha="$RUSTUP_SHA256_ARM64" ;; \
      *) echo "no rustup-init for $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac \
    && curl -fsSLo /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${triple}/rustup-init" \
    && echo "${sha}  /tmp/rustup-init" | sha256sum -c - \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --no-modify-path --profile minimal \
         --default-toolchain "$RUST_VERSION" --component rustfmt,clippy \
    && rm /tmp/rustup-init \
    && chmod -R a+w "$RUSTUP_HOME" "$CARGO_HOME"

# Node, the version CI's browser job sets up, from nodejs.org, checked
# against its SHASUMS256.txt.
ARG NODE_VERSION=26.13.1
ARG NODE_SHA256_AMD64=5c063e46bab0fbc1c17cc445d7ff129cbdcd0471be6ed83b6ab864f8143bc864
ARG NODE_SHA256_ARM64=89e1853138db51e8b82d3e98ba9c0d3f2956a28e5e55ea1b7e12d25aae92d5dd
RUN case "$(dpkg --print-architecture)" in \
      amd64) arch=x64 sha="$NODE_SHA256_AMD64" ;; \
      arm64) arch=arm64 sha="$NODE_SHA256_ARM64" ;; \
      *) echo "no Node build for $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac \
    && curl -fsSLo /tmp/node.tar.xz "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${arch}.tar.xz" \
    && echo "${sha}  /tmp/node.tar.xz" | sha256sum -c - \
    && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 \
         --exclude='*.md' --exclude=LICENSE \
    && rm /tmp/node.tar.xz \
    && node --version && npm --version

# Chromium's system libraries for the extension's Playwright tests. The
# browser itself is downloaded by `npx playwright install chromium` in the
# job, into the project's cache, at the version browser/package-lock.json
# pins.
ARG PLAYWRIGHT_VERSION=1.65.1
RUN apt-get update \
    && npx -y "playwright@${PLAYWRIGHT_VERSION}" install-deps chromium \
    && rm -rf /var/lib/apt/lists/* /root/.npm
