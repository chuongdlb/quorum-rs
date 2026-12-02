#!/bin/bash
# build-rel.sh CTXDIR OUTDIR : release geth (profile as acceptance/k8s/Dockerfile.rust: --release --locked -p quorum-geth)
ctx=$1; out=$2
docker run --rm --cpus 2 --memory 6g -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=2 -e CARGO_HOME=/cargohome -v evmcifs-rel:/target -v evmcifs-reg:/cargohome -v $ctx:/src:ro -v $out:/out -w /src rust:1.100.1-bookworm sh -c '
apt-get update -qq && apt-get install -y -qq --no-install-recommends libpcsclite-dev pkg-config clang >/dev/null 2>&1
nice -n 15 cargo build --release --locked -p quorum-geth 2>&1 | tail -5
cp /target/release/geth /out/geth && sha256sum /out/geth && ls -l /out'
