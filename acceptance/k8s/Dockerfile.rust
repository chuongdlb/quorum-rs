# syntax=docker/dockerfile:1
# Rust node image (quorum-rs `geth`), built and pushed by the owner for his registry and AKS; also
# the image of the acceptance test network (acceptance/k8s/Dockerfile.rust is a byte-identical
# copy, build-images.sh checks it).
#
# Build, from the root of a clean checkout of the commit to ship (README, "Node image"):
#   docker build --platform linux/amd64 --build-arg COMMIT=$(git rev-parse --short=7 HEAD) \
#     -t <registry>/quorum-rs:$(git rev-parse --short=7 HEAD) .
# Context: this directory; .dockerignore leaves out .git, acceptance/ and every target dir. The
# acceptance harness builds from a `git archive <commit>` of the same tree instead.
# Builds the workspace's release profile with `--locked`: `geth`, and `bootnode` when the
# workspace has bin/bootnode.
# Runtime stage: debian slim, CA certificates, busybox ash as /bin/sh (as in the Go image), the
# stripped binaries (debug info removed, symbols kept for backtraces), root by default like the
# Go image the owner runs (see the runtime stage). There is no source, build cache, test data or
# key in it; keys, genesis and config are mounted at run time, and nothing is fetched at run time.
# Platform: the stages build for the target platform (`docker build --platform linux/arm64`
# builds natively on an arm64 builder, or under emulation, which is slow). For a platform other
# than linux/amd64, the base images below must be multi-arch index digests; check them with
# `docker buildx imagetools inspect`, or pass RUST_IMAGE / RUNTIME_IMAGE.
ARG RUST_IMAGE=rust:1.100.1-bookworm@sha256:49b7b30d7c9511319995d1d5f6ad7a1859588064d6d8cb67dac487c548d71d86
ARG RUNTIME_IMAGE=debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

FROM ${RUST_IMAGE} AS builder
# pcsc-sys (smartcard wallets) needs the pcsclite headers to build
RUN apt-get update && apt-get install -y --no-install-recommends libpcsclite-dev pkg-config clang \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . /src
ARG CARGO_BUILD_JOBS=6
# --locked by default; LOCKED="" only for a commit whose Cargo.lock is stale (recorded in the build log)
ARG LOCKED=--locked
ENV CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} CARGO_TARGET_DIR=/target
RUN set -eux; pkgs="-p quorum-geth"; bins="geth"; \
    if grep -q '"bin/bootnode"' Cargo.toml; then pkgs="$pkgs -p $(sed -n 's/^name = "\(.*\)"/\1/p' bin/bootnode/Cargo.toml | head -1)"; bins="$bins bootnode"; fi; \
    echo "cargo build flags: --release ${LOCKED} $pkgs"; cargo build --release ${LOCKED} $pkgs; \
    mkdir -p /out; for b in $bins; do cp /target/release/$b /out/; done; \
    sha256sum /out/*; strip --strip-debug /out/*; echo "stripped:"; sha256sum /out/*; ls -l /out

FROM ${RUNTIME_IMAGE}
# Runtime user, default root: the same user as the quorumengineering/quorum image that the
# owner's production validators run (his node container sets no runAsUser, so the image's USER
# runs). Production data shares are inline CSI Azure Files mounts with file_mode=0777
# dir_mode=0777 actimeo=30 mfsymlinks nosharesock (no uid/gid, no nobrl; read by the Lead from
# the CSI driver log), so root-owned with modes 0777. RUNTIME_USER=<uid> builds a non-root
# variant; the acceptance test network sets its own user (10001) explicitly. debian slim keeps
# /bin/sh, cp, mkdir, rm, cat: his start script runs in the image's shell.
# /bin/sh is busybox ash, as in the quorumengineering/quorum image: the chart runs
# `/bin/sh -c "...; geth ..."`, and ash execs the last command, so geth is PID 1 and gets the
# pod's SIGTERM (clean stop, state written). dash (debian's /bin/sh) keeps sh as PID 1, which
# ignores SIGTERM: every stop became a SIGKILL after the grace period (F-4, AUDIT-5).
ARG RUNTIME_USER=root
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libpcsclite1 busybox \
    && rm -rf /var/lib/apt/lists/* /var/cache/apt/* /var/log/* \
    && if [ "${RUNTIME_USER}" != root ]; then \
         groupadd --gid ${RUNTIME_USER} quorum && useradd --uid ${RUNTIME_USER} --gid ${RUNTIME_USER} --create-home --home-dir /home/quorum --shell /bin/sh quorum; fi \
    && mkdir -p /data/quorum /work && chown 10001:10001 /work \
    && ln -sf /bin/busybox /bin/sh
COPY --from=builder /out/ /usr/local/bin/
USER ${RUNTIME_USER}
WORKDIR /
EXPOSE 8545 8546 30303 30303/udp 50400
ENTRYPOINT ["geth"]
ARG COMMIT=""
LABEL org.opencontainers.image.title="quorum-rs geth" \
      org.opencontainers.image.description="Rust port of GoQuorum geth (candidate)" \
      org.opencontainers.image.revision="$COMMIT" \
      org.opencontainers.image.version="$COMMIT"
