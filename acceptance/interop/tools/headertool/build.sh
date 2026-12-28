#!/bin/sh
# Builds the interop header checker from this directory into a writable location.
# usage: build.sh [OUT]
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
TOOLCHAIN=${QUORUM_TOOLCHAIN:-/Users/henry/source/quorum-rs-toolchain}
SCRATCH=${ACCEPTANCE_SCRATCH:-${TMPDIR:-/tmp}/quorum-rs-acceptance}
OUT=${1:-${INTEROP_HEADERTOOL:-$SCRATCH/gobin-extra/headertool}}
mkdir -p "$(dirname "$OUT")"
export PATH="$TOOLCHAIN/go1.20/go/bin:$PATH"
export GOROOT="$TOOLCHAIN/go1.20/go"
export GOPATH="${GOPATH:-$TOOLCHAIN/gopath}"
export GOCACHE="${GOCACHE:-$SCRATCH/gocache}"
export GOFLAGS=-mod=readonly
export GOPROXY=off
cd "$HERE"
go build -o "$OUT.tmp.$$" .
mv "$OUT.tmp.$$" "$OUT"
echo "$OUT"
