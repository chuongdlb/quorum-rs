#!/bin/bash
# Build the three images of the container footprint bench (CRITERIA §3.5) from clean sources.
#
#   build-images.sh [RUST_COMMIT] [GO_COMMIT]
#
# RUST_COMMIT: quorum-rs commit of the candidate (default: HEAD). GO_COMMIT: GoQuorum commit of
# the reference (default 5ffacc482, the oracle's source). Both are taken with `git archive`, so
# neither checkout is touched and uncommitted files never reach an image.
# Environment: QRS (quorum-rs checkout), GOQ (GoQuorum checkout), WORKDIR (staging, default
# ./k8s-build), REGISTRY (empty: local images only; set: images are tagged REGISTRY/<name>:<tag>
# and pushed), JOBS (cargo jobs in the Rust build, default 6), LOCKED (default --locked),
# DOCKER_BUILD_ARGS (extra docker build options, e.g. "--cpuset-cpus 0-2" on a shared machine).
# Output: quorum-rs:<commit>, goquorum-ref:<commit>, kbench:<acceptance tree hash>, and
# images.env with the three references for compose and kustomize.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
QRS=${QRS:-$(cd "$HERE/../.." && pwd)}
GOQ=${GOQ:?set GOQ to the GoQuorum checkout}
RC=$(git -C "$QRS" rev-parse --short=7 "${1:-HEAD}")
GC=$(git -C "$GOQ" rev-parse --short=9 "${2:-5ffacc482}")
WD=${WORKDIR:-$PWD/k8s-build}
REG=${REGISTRY:-}
rm -rf "$WD" && mkdir -p "$WD/rust" "$WD/go" "$WD/bench/acceptance"
git -C "$QRS" archive "$RC" | tar -x -C "$WD/rust"
git -C "$GOQ" archive "$GC" | tar -x -C "$WD/go"
cp -R "$WD/go" "$WD/bench/go"
# the bench image takes the acceptance files of the working tree of this directory's checkout
mkdir -p "$WD/bench/acceptance/bench/gen" "$WD/bench/acceptance/interop/gen" "$WD/bench/acceptance/k8s"
cp "$HERE/../bench/gen/main.go" "$WD/bench/acceptance/bench/gen/"
cp "$HERE/../interop/gen/main.go" "$WD/bench/acceptance/interop/gen/"
cp -R "$HERE/bench" "$WD/bench/acceptance/k8s/"
BT=$(cat "$WD"/bench/acceptance/bench/gen/main.go "$WD"/bench/acceptance/interop/gen/main.go "$WD"/bench/acceptance/k8s/bench/* | shasum -a 256 | cut -c1-12)
name() { if [ -n "$REG" ]; then echo "$REG/$1"; else echo "$1"; fi; }
RI=$(name quorum-rs):$RC; GI=$(name goquorum-ref):$GC; BI=$(name kbench):$BT
docker build ${DOCKER_BUILD_ARGS:-} --platform linux/amd64 -f "$HERE/Dockerfile.go" --build-arg COMMIT="$GC" -t "$GI" "$WD/go"
docker build ${DOCKER_BUILD_ARGS:-} --platform linux/amd64 -f "$HERE/Dockerfile.rust" --build-arg COMMIT="$RC" --build-arg CARGO_BUILD_JOBS="${JOBS:-6}" \
  --build-arg LOCKED="${LOCKED---locked}" -t "$RI" "$WD/rust"
docker build ${DOCKER_BUILD_ARGS:-} --platform linux/amd64 -f "$HERE/Dockerfile.bench" -t "$BI" "$WD/bench"
printf 'RUST_IMAGE=%s\nGO_IMAGE=%s\nBENCH_IMAGE=%s\n' "$RI" "$GI" "$BI" | tee "$WD/images.env"
if [ -n "$REG" ]; then docker push "$RI"; docker push "$GI"; docker push "$BI"; fi
