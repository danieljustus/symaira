# Native Linux (arm64 on Apple Silicon) image for scripts/rust-port/local-gate.sh.
# Mirrors the ubuntu Rust jobs in .github/workflows/ci.yml; keep pins in sync.
# No Go toolchain (RUST-019): the Go tree is retired.
# ponytail: same Ubuntu 24.04 as the ubuntu-24.04 CI jobs, but arm64 instead of
# x86_64;
# the single CI run of the closing push remains the x86_64 evidence.
# Digest of ubuntu:24.04; bump it deliberately when refreshing the base.
FROM ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391

ARG NIGHTLY=nightly-2026-09-03
# Toolchain bootstrap is pinned by release checksum instead of piping a moving
# install script into a shell (Scorecard Pinned-Dependencies).
ARG RUSTUP_VERSION=1.28.2
ARG RUSTUP_SHA256_ARM64=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c
ARG RUSTUP_SHA256_AMD64=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
ARG BINSTALL_VERSION=1.29.0
ARG BINSTALL_SHA256_ARM64=3ddd9a4358e57f29c87ff212f42d045c5b26aa3a36b446ec413490e89e4693ae
ARG BINSTALL_SHA256_AMD64=fdda1db5b611ff427c5ce072334ed07f6c804a6cef6eeb0e674c2bd97c69b18a
# Pinned to the typst the macOS host runs (the press render oracle records it).
ARG TYPST_VERSION=0.15.1
ARG TYPST_SHA256_ARM64=5aa8d74a3d906e60ea12a66ac2f37f8eef1b14cbad7182a745e393a10c23dcee
ARG TYPST_SHA256_AMD64=a6d077d0a95eed5a2eba715b2dae06be954f624ccbf85758a03f389ded33118c

# Git from the git-core PPA: worktrees of this repository use the
# `relativeworktrees` extension, which needs git >= 2.48.
RUN apt-get update \
 && apt-get install -y --no-install-recommends software-properties-common gpg-agent \
 && add-apt-repository -y ppa:git-core/ppa \
 && apt-get install -y --no-install-recommends git perl python3 sudo ca-certificates curl \
      build-essential pkg-config poppler-utils qpdf sqlite3 \
 && rm -rf /var/lib/apt/lists/*

RUN userdel -r ubuntu 2>/dev/null; useradd -m -u 1000 -s /bin/bash dev \
 && echo 'dev ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/dev

USER dev
ENV PATH=/home/dev/.cargo/bin:$PATH \
    CARGO_HOME=/home/dev/.cargo \
    RUSTUP_HOME=/home/dev/.rustup

RUN set -eux; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
      arm64) triple=aarch64-unknown-linux-gnu; rustup_sha="$RUSTUP_SHA256_ARM64"; binstall_sha="$BINSTALL_SHA256_ARM64" ;; \
      amd64) triple=x86_64-unknown-linux-gnu; rustup_sha="$RUSTUP_SHA256_AMD64"; binstall_sha="$BINSTALL_SHA256_AMD64" ;; \
      *) echo "unsupported build architecture: $arch" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${triple}/rustup-init"; \
    echo "${rustup_sha}  /tmp/rustup-init" | sha256sum -c -; \
    chmod +x /tmp/rustup-init; \
    /tmp/rustup-init -y --profile minimal --default-toolchain 1.100.1 \
      --component clippy,rustfmt,llvm-tools-preview; \
    rustup toolchain install "${NIGHTLY}" --profile minimal --component miri,rust-src; \
    curl -fsSL -o /tmp/cargo-binstall.tgz "https://github.com/cargo-bins/cargo-binstall/releases/download/v${BINSTALL_VERSION}/cargo-binstall-${triple}.tgz"; \
    echo "${binstall_sha}  /tmp/cargo-binstall.tgz" | sha256sum -c -; \
    tar -xzf /tmp/cargo-binstall.tgz -C /tmp cargo-binstall; \
    install -m 0755 /tmp/cargo-binstall /home/dev/.cargo/bin/cargo-binstall; \
    rm -f /tmp/rustup-init /tmp/cargo-binstall.tgz /tmp/cargo-binstall; \
    cargo binstall --no-confirm --locked \
      cargo-nextest@0.9.143 cargo-deny@0.20.2 cargo-audit@0.22.2 \
      cargo-hack@0.6.45 cargo-llvm-cov@0.9.3 cargo-fuzz@0.13.2 \
 && git config --global safe.directory '*' \
 && git --version \
 && mkdir -p /home/dev/.cargo/registry /home/dev/target

# Typst for the press render differential (RENDER-002). Last layer, so changing
# the pin does not rebuild the toolchain layers above. It goes to /usr/bin so
# it stays on the reduced PATH of the frozen-contract replays.
RUN sudo apt-get update && sudo apt-get install -y --no-install-recommends xz-utils \
 && sudo rm -rf /var/lib/apt/lists/* \
 && arch="$(dpkg --print-architecture)" \
 && case "$arch" in arm64) target=aarch64; sum="$TYPST_SHA256_ARM64";; amd64) target=x86_64; sum="$TYPST_SHA256_AMD64";; *) echo "unsupported arch $arch" >&2; exit 1;; esac \
 && curl -fsSL -o /tmp/typst.tar.xz "https://github.com/typst/typst/releases/download/v${TYPST_VERSION}/typst-${target}-unknown-linux-musl.tar.xz" \
 && echo "${sum}  /tmp/typst.tar.xz" | sha256sum -c - \
 && sudo tar -C /usr/bin --strip-components=1 -xJf /tmp/typst.tar.xz "typst-${target}-unknown-linux-musl/typst" \
 && rm /tmp/typst.tar.xz \
 && typst --version | grep -q "typst ${TYPST_VERSION}"

# musl C toolchain for `make release-contract`: Linux release binaries are
# static musl builds and ring/libsqlite3-sys compile C for that target
# (release.yml installs the same package). Separate last layer on purpose.
RUN sudo apt-get update && sudo apt-get install -y --no-install-recommends musl-tools \
 && sudo rm -rf /var/lib/apt/lists/* \
 && command -v "$(uname -m)-linux-musl-gcc"
