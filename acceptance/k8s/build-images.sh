#!/bin/bash
# Build the images of the Rust node, the Go reference and the test-network harness from clean
# sources. Never pushes: it prints the `docker push` lines for the registry owner to run.
#
#   build-images.sh [RUST_COMMIT] [GO_COMMIT]
#
# RUST_COMMIT: quorum-rs commit (default HEAD). GO_COMMIT: GoQuorum commit of the reference
# (default 5ffacc482, the oracle's source). Both are taken with `git archive`, so neither
# checkout is touched and uncommitted files never reach an image.
#
# Environment:
#   GOQ                GoQuorum checkout (required); QRS quorum-rs checkout (default: this repo)
#   REGISTRY           e.g. docker.io/<account> or <name>.azurecr.io (empty: local names only)
#   TAG                tag of the Rust image (default: the commit id; `latest` is refused)
#   PLATFORM           target platform (default linux/amd64). For an ARM node pool use
#                      linux/arm64; for one multi-arch manifest see README ("Other platforms")
#   WORKDIR            staging directory (default ./k8s-build)
#   JOBS               cargo jobs in the Rust build (default 6); LOCKED (default --locked)
#   DOCKER_BUILD_ARGS  extra docker build options, e.g. "--cpuset-cpus 0-2" on a shared machine
#   SKIP_BENCH=1       do not build the harness image (kbench)
# Output: images <REGISTRY/>quorum-rs:<TAG>, <REGISTRY/>goquorum-ref:<GO_COMMIT>,
# <REGISTRY/>kbench:<hash of the harness files>, WORKDIR/images.env (RUST_IMAGE, GO_IMAGE,
# BENCH_IMAGE) and WORKDIR/push.txt (the push commands, image ids, sizes and OCI revision labels).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
QRS=${QRS:-$(cd "$HERE/../.." && pwd)}
GOQ=${GOQ:?set GOQ to the GoQuorum checkout}
RC=$(git -C "$QRS" rev-parse --short=7 "${1:-HEAD}")
GC=$(git -C "$GOQ" rev-parse --short=9 "${2:-5ffacc482}")
TAG=${TAG:-$RC}
[ "$TAG" != latest ] || { echo "refusing the tag 'latest': use an immutable commit tag" >&2; exit 2; }
PLATFORM=${PLATFORM:-linux/amd64}
WD=${WORKDIR:-$PWD/k8s-build}
REG=${REGISTRY:-}
REG=${REG%/}
rm -rf "$WD" && mkdir -p "$WD/rust" "$WD/go" "$WD/bench/acceptance"
git -C "$QRS" archive "$RC" | tar -x -C "$WD/rust"
git -C "$GOQ" archive "$GC" | tar -x -C "$WD/go"
name() { if [ -n "$REG" ]; then echo "$REG/$1"; else echo "$1"; fi; }
RI=$(name quorum-rs):$TAG; GI=$(name goquorum-ref):$GC
B="docker build ${DOCKER_BUILD_ARGS:-} --platform $PLATFORM"
# the owner builds from the repository root's Dockerfile; this copy must be the same bytes
cmp -s "$HERE/Dockerfile.rust" "$QRS/Dockerfile" || { echo "acceptance/k8s/Dockerfile.rust differs from the root Dockerfile" >&2; exit 2; }
$B -f "$HERE/Dockerfile.go" --build-arg COMMIT="$GC" -t "$GI" "$WD/go"
$B -f "$HERE/Dockerfile.rust" --build-arg COMMIT="$RC" --build-arg CARGO_BUILD_JOBS="${JOBS:-6}" \
  --build-arg LOCKED="${LOCKED---locked}" -t "$RI" "$WD/rust"
BI=""
if [ "${SKIP_BENCH:-0}" != 1 ]; then
  # the harness image takes the acceptance files of this directory's checkout
  cp -R "$WD/go" "$WD/bench/go"
  mkdir -p "$WD/bench/acceptance/bench/gen" "$WD/bench/acceptance/interop/gen" "$WD/bench/acceptance/k8s"
  cp "$HERE/../bench/gen/main.go" "$WD/bench/acceptance/bench/gen/"
  cp "$HERE/../interop/gen/main.go" "$WD/bench/acceptance/interop/gen/"
  cp -R "$HERE/bench" "$WD/bench/acceptance/k8s/"
  BT=$(cat "$WD"/bench/acceptance/bench/gen/main.go "$WD"/bench/acceptance/interop/gen/main.go "$WD"/bench/acceptance/k8s/bench/* | shasum -a 256 | cut -c1-12)
  BI=$(name kbench):$BT
  $B -f "$HERE/Dockerfile.bench" -t "$BI" "$WD/bench"
fi
printf 'RUST_IMAGE=%s\nGO_IMAGE=%s\nBENCH_IMAGE=%s\n' "$RI" "$GI" "$BI" > "$WD/images.env"
{
  echo "# built $(date -u +%FT%TZ) for $PLATFORM; quorum-rs $RC, GoQuorum $GC"
  for i in $RI $GI $BI; do
    echo "# $i id=$(docker image inspect -f '{{.Id}}' "$i") size=$(docker image inspect -f '{{.Size}}' "$i") revision=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$i")"
  done
  if [ -n "$REG" ]; then
    echo "# not run by this script: the registry owner pushes, then records the registry digests"
    for i in $RI $GI $BI; do echo "docker push $i"; done
    for i in $RI $GI $BI; do echo "docker image inspect -f '{{index .RepoDigests 0}}' $i"; done
  else
    echo "# no REGISTRY set: local images only (set REGISTRY to get the push commands)"
  fi
} | tee "$WD/push.txt"
cat "$WD/images.env"
