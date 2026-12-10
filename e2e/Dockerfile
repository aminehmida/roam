# syntax=docker/dockerfile:1.7
#
# roam end-to-end machines: one image, run as several containers ("machines")
# with the same user, home and layout. Build context: the repository root.
#
#   docker build -f e2e/Dockerfile -t roam-e2e-machine .
#
# The builder stage keeps cargo's registry and target dir in BuildKit cache
# mounts, so a rebuild after a source change only recompiles what changed.

ARG RUST_IMAGE=rust:1-bookworm
ARG BASE_IMAGE=debian:bookworm-slim

# ------------------------------------------------------------------ builder
FROM ${RUST_IMAGE} AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,id=roam-e2e-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=roam-e2e-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=roam-e2e-target,target=/src/target \
    cargo build --locked -p roam-cli --bin roam \
 && install -D -m 0755 target/debug/roam /out/roam

# ------------------------------------------------------------------ machine
FROM ${BASE_IMAGE} AS machine
ARG TARGETARCH

# Syncthing: the official release binary, pinned by version and checksum.
ARG SYNCTHING_VERSION=v2.1.7
ARG SYNCTHING_SHA256_arm64=48e456690cd2b97e7d26b02b5ac35f62a3b36172267b144cfeaf02c993ab955c
ARG SYNCTHING_SHA256_amd64=2edc416e7ed136b7c858ed5f3f02a3b8316589605e54c380228ceea7acbf0142

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git jq procps tini less inotify-tools \
 && rm -rf /var/lib/apt/lists/*

RUN set -eu; \
    case "${TARGETARCH}" in \
      arm64) sum="${SYNCTHING_SHA256_arm64}" ;; \
      amd64) sum="${SYNCTHING_SHA256_amd64}" ;; \
      *) echo "unsupported arch ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    name="syncthing-linux-${TARGETARCH}-${SYNCTHING_VERSION}"; \
    curl -fsSL -o /tmp/st.tgz "https://github.com/syncthing/syncthing/releases/download/${SYNCTHING_VERSION}/${name}.tar.gz"; \
    echo "${sum}  /tmp/st.tgz" | sha256sum -c -; \
    tar -xzf /tmp/st.tgz -C /tmp; \
    install -m 0755 "/tmp/${name}/syncthing" /usr/local/bin/syncthing; \
    rm -rf /tmp/st.tgz "/tmp/${name}"; \
    syncthing --version

# Same user, uid, home and layout on every machine (v0.1 needs identical
# absolute paths).
RUN useradd --create-home --uid 1000 --shell /bin/bash dev

COPY e2e/machine/bin/ /usr/local/bin/
RUN chmod 0755 /usr/local/bin/*
COPY --from=builder /out/roam /usr/local/bin/roam

# ROAM_EMOJI=0: the checks grep roam's plain symbols (✓ ⇣ ⚠); the emoji
# form is covered by the unit tests of roam-cli's glyphs module.
ENV LANG=C.UTF-8 \
    ROAM_EMOJI=0 \
    STNOUPGRADE=1 \
    STNODEFAULTFOLDER=1
USER dev
WORKDIR /home/dev
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/machine-init"]
