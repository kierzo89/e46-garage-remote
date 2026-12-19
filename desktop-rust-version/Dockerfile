# syntax=docker/dockerfile:1
#
# Builds, tests and packages everything inside Ubuntu 22.04, for the build
# platform (use --platform linux/arm64 for arm64; native on an arm64 host):
#
#   ds2           static (musl) command-line tool
#   e46-desktop   desktop app, linked against glibc 2.35, so it runs on
#                 Ubuntu 22.04+, Debian 12 and Raspberry Pi OS Bookworm
#   .deb          both binaries, a desktop launcher and an icon
#
#   docker buildx build --platform linux/arm64 --target export -o dist .   # binaries + .deb
#   docker buildx build --platform linux/arm64 --target test .             # all tests
#   docker buildx build --platform linux/arm64 -t ms4x-ds2 --load .        # CLI runtime image
#
# Everything fetched is pinned: the base image by digest, rustup-init by
# sha256, the toolchain by version (rust-toolchain.toml; rustup checks its
# hashes) and crates by Cargo.lock checksums (--locked).

ARG UBUNTU=ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f

FROM ${UBUNTU} AS toolchain
ARG TARGETARCH
ARG RUSTUP_VERSION=1.29.4
ARG RUSTUP_SHA256_ARM64=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125
ARG RUSTUP_SHA256_AMD64=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13
ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev \
 && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    case "$TARGETARCH" in \
      arm64) host=aarch64-unknown-linux-gnu; sha=$RUSTUP_SHA256_ARM64; musl=aarch64-unknown-linux-musl ;; \
      amd64) host=x86_64-unknown-linux-gnu;  sha=$RUSTUP_SHA256_AMD64; musl=x86_64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl --proto '=https' --tlsv1.2 -fsSL -o /tmp/rustup-init \
      "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${host}/rustup-init"; \
    echo "${sha}  /tmp/rustup-init" | sha256sum -c -; \
    chmod +x /tmp/rustup-init; \
    /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain none; \
    rm /tmp/rustup-init; \
    echo "$musl" > /etc/rust-target
WORKDIR /src
COPY rust-toolchain.toml ./
RUN rustup toolchain install && rustc --version

FROM toolchain AS deps
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo fetch --locked

FROM deps AS build
COPY crates ./crates
RUN cargo build --release --locked -p ds2-cli --target "$(cat /etc/rust-target)" \
 && cargo build --release --locked -p e46-desktop \
 && mkdir -p /out \
 && cp "target/$(cat /etc/rust-target)/release/ds2" /out/ds2 \
 && cp target/release/e46-desktop /out/e46-desktop

FROM build AS test
RUN apt-get update \
 && apt-get install -y --no-install-recommends xvfb xdotool python3-xlib \
      libgl1-mesa-dri libegl1 libgl1 libxkbcommon-x11-0 libxcursor1 libxrandr2 libxi6 \
 && rm -rf /var/lib/apt/lists/*
COPY scripts ./scripts
RUN cargo fmt --check \
 && cargo clippy --locked -p ms4x-ds2 -p ds2-cli --all-targets --target "$(cat /etc/rust-target)" -- -D warnings \
 && cargo clippy --locked -p e46-desktop -- -D warnings \
 && cargo test --locked -p ms4x-ds2 -p ds2-cli --target "$(cat /etc/rust-target)" \
 && sh scripts/smoke.sh /out/ds2 \
 && sh scripts/gui-smoke.sh /out/e46-desktop

FROM build AS deb
COPY packaging ./packaging
COPY README.md LICENSE ./
RUN set -eu; \
    arch=$(dpkg --print-architecture); \
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1); \
    p=/pkg/e46-desktop_${version}_${arch}; \
    mkdir -p "$p/DEBIAN" "$p/usr/bin" "$p/usr/share/applications" \
             "$p/usr/share/icons/hicolor/scalable/apps" "$p/usr/share/doc/e46-desktop"; \
    install -m 0755 /out/e46-desktop /out/ds2 "$p/usr/bin/"; \
    install -m 0644 packaging/e46-desktop.desktop "$p/usr/share/applications/"; \
    install -m 0644 packaging/e46-desktop.svg "$p/usr/share/icons/hicolor/scalable/apps/"; \
    install -m 0644 README.md LICENSE packaging/99-k-line-cable.rules.example "$p/usr/share/doc/e46-desktop/"; \
    printf '%s\n' \
      "Package: e46-desktop" \
      "Version: ${version}" \
      "Architecture: ${arch}" \
      "Maintainer: e46-garage-remote" \
      "Section: utils" \
      "Priority: optional" \
      "Depends: libc6 (>= 2.35), libgl1, libegl1, libx11-6, libxcursor1, libxrandr2, libxi6, libxkbcommon0, libxkbcommon-x11-0" \
      "Recommends: libgl1-mesa-dri, libwayland-client0, libwayland-cursor0, libwayland-egl1, systemd" \
      "Description: BMW E46 DS2 desktop app and command-line tool" \
      " Read and write the MS43 and GS20 calibration over a K-line cable, keep" \
      " a library of timestamped dumps, and work the body controls (locks," \
      " windows, sunroof, wipers, lights). Includes the ds2 command-line tool." \
      > "$p/DEBIAN/control"; \
    dpkg-deb --root-owner-group --build "$p" /out/ >/dev/null; \
    dpkg-deb --info /out/*.deb | head -12

# The binaries and the .deb, for `--output`.
FROM scratch AS export
COPY --from=deb /out/ /

# CLI runtime image: pass the cable in with --device.
FROM ${UBUNTU} AS runtime
COPY --from=build /out/ds2 /usr/local/bin/ds2
WORKDIR /data
ENTRYPOINT ["ds2"]
CMD ["--help"]
