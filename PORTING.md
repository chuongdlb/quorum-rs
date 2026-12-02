# Porting rules (read fully before writing code)

This workspace is a Rust port of GoQuorum 24.4.1 (go-ethereum 1.10.3 fork).
Acceptance: every function behaves the same as the Go implementation, and CPU and memory
footprint are at most half of the Go binary on the same workload.

## Locations

| What | Path |
|---|---|
| Go source (the specification; READ-ONLY) | `/Users/henry/source/quorum` |
| Rust workspace (this repo) | `/Users/henry/source/quorum-rs` |
| Go 1.20 toolchain | `/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin` |
| Go oracle binaries (`geth`, `evm`, `bootnode`, `rlpdump`, `ethkey`) | `/Users/henry/source/quorum-rs-toolchain/gobin` |
| ethereum/tests fixtures at the commit the Go repo pins | `/Users/henry/source/quorum-rs-toolchain/ethereum-tests` |
| Scratch space for oracle programs and temp data | `/Users/henry/source/quorum-rs-toolchain/scratch/<your-agent-name>/` |

Environment for every shell command:

```sh
export PATH=$HOME/.cargo/bin:/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin:$PATH
export GOPATH=/Users/henry/source/quorum-rs-toolchain/gopath GOCACHE=/Users/henry/source/quorum-rs-toolchain/gocache GOFLAGS=-mod=mod
export CARGO_TARGET_DIR=/Users/henry/source/quorum-rs/target-<your-agent-name>   # avoids build-lock contention
```

## Hard rules

1. Never modify, commit to, or push from `/Users/henry/source/quorum`. Never push anywhere.
   Running `go test`/`go run` there is fine (it writes nothing into the tree with the env above).
2. Edit only the crates you own (named in your brief). If you need something from another
   agent's crate, use what is there; if it is missing, work on parts that do not need it and
   say so in your hand-back. Additive entries in the root `Cargo.toml`
   `[workspace.dependencies]` are allowed (re-read the file right before editing it).
   The working tree is shared and `crates/*`, `bin/*` are workspace members by glob: a new
   crate directory with a manifest but no `src/lib.rs` (or `src/main.rs`) breaks `cargo` for
   every agent. Create the source file first, then the `Cargo.toml`, and never leave the
   workspace unable to load its manifests.
3. Commit your own work often: `git add <your crate dirs> Cargo.toml Cargo.lock && git commit -m "..."`.
   Never `git add -A`, never reset/checkout/stash/rebase/amend, never touch other agents' files.
   If the index is locked, wait a few seconds and retry.
4. The Go code is the specification. Port behaviour, including edge cases and error text that
   is observable (RPC errors, CLI output, log-independent results). Byte-identical encodings,
   hashes, roots, signatures and on-disk formats are mandatory.
5. Every ported unit comes with tests: port the Go `_test.go` vectors, run the
   ethereum/tests fixtures where they exist, and add differential tests against the Go oracle
   (small Go programs in your scratch dir with
   `replace github.com/ethereum/go-ethereum => /Users/henry/source/quorum` in their `go.mod`,
   or the oracle binaries) for anything without fixtures. Never weaken, skip or special-case
   a test to make it pass; a failing test you cannot fix is reported, not hidden.
6. No silent stubs. `todo!()`, `unimplemented!()`, empty function bodies and "simplified"
   behaviour are not allowed unless listed under "Gaps" in your hand-back with the Go symbol name.
7. Footprint: the Rust binary must use at most half of Go's CPU time and peak RSS. Avoid
   needless clones and allocations on hot paths, prefer borrowing and fixed-size types, do not
   add caches larger than the Go defaults, do not spawn threads Go does not have a goroutine for.
8. Crates from crates.io are for primitives only (hashing, curves, compression, async runtime,
   serde, an on-disk LevelDB-format store). Anything GoQuorum modified relative to upstream
   Ethereum (EVM, state, transactions, consensus, p2p handlers, RPC APIs) is hand-ported.
   Check a crate's real API with `cargo doc`/its source in `~/.cargo/registry` instead of guessing.
9. Do not spawn subagents. The owner allows five subagents for the whole project and you are
   one of them. Do not idle in `sleep` loops either.
10. Backward compatibility with existing Go data is an owner requirement, not a nice-to-have.
    The Rust binaries must open a data directory produced by the Go binaries as it is — no
    export/import, no migration step the Go version would not also run — and carry on from
    the Go head: read all history and state, keep producing/validating blocks, serve the same
    RPC answers. This covers everything under `--datadir`: `geth/chaindata` (LevelDB, every
    key schema incl. legacy formats Go still reads: old receipt encodings, tx-lookup entry
    versions, database version upgrades), `chaindata/ancient` (freezer), the state snapshot
    and its journal, trie journal/clean-cache files, Quorum private state (private state
    roots, MPS/PSI metadata, private receipts, account extra data, privacy metadata),
    `quorum-raft-state`, `raft-wal`, `raft-snap` (etcd WAL/snapshot formats),
    `geth/nodes` (p2p node DB), `geth/nodekey`, `keystore`, `transactions.rlp` (tx journal),
    `static-nodes.json`, `trusted-nodes.json`, `permissioned-nodes.json`,
    `disallowed-nodes.json`, `permission-config.json`, `LOCK` files, TOML config, and the
    unclean-shutdown markers. Data written by Rust must remain readable by the Go binary
    (so an operator can roll back). Every crate that reads or writes one of these must prove
    it with a test on real Go-produced data, in both directions.

11. No test may pass by doing nothing. A test that needs a Go oracle binary or a Go data
    directory looks for it at its default location on this machine (oracle binaries:
    `/Users/henry/source/quorum-rs-toolchain/gobin`; Go data directory archives D1–D10 with
    their specs and expected answers: `/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs`
    and `acceptance/compat/`) and **fails** when it is missing. The only allowed opt-out is the
    environment variable `QUORUM_NO_GO_ORACLE=1`, and the test must print that it was skipped.
    Environment variables may override the locations but must not be required to run the test.
    Always work on a copy of a data directory archive, never in place.

## Frozen foundation API

- `quorum-common`: `Address`, `Hash`, `EncryptedPayloadHash`, `Bytes`, `U256` (`ruint`),
  `keccak256`, `keccak256_concat`, `hexutil::*`, `EMPTY_CODE_HASH`, `EMPTY_ROOT_HASH`.
- `quorum-rlp`: `Encodable`, `Decodable`, `encode`, `decode`, `encode_list`, `encode_slice`,
  `ListDecoder`, `decode_vec`, `RawValue`, `split*`, `count_values`, `Error`.
  `Vec<u8>`/`[u8; N]` are strings; there is no blanket `Vec<T>` impl by design.

These may gain items but existing signatures do not change.

## Crate map (Go package -> crate dir)

`common`->`crates/common`, `rlp`->`crates/rlp`, `crypto`->`crates/crypto`,
`params`->`crates/params`, `core/types`->`crates/types`, `ethdb`+`core/rawdb`->`crates/ethdb`,
`trie`->`crates/trie`, `core/state`->`crates/state`, `core/vm`->`crates/vm`,
`core`->`crates/core`, `consensus` (interfaces, `misc`, `ethash`)->`crates/consensus`,
`consensus/clique`->`crates/clique`, `consensus/istanbul`->`crates/istanbul` (separate crates:
they sit above `crates/consensus` and avoid a dependency cycle with `core`), `p2p/*`->`crates/p2p`,
`eth/*`->`crates/eth`, `rpc`->`crates/rpc`, `internal/ethapi`->`crates/ethapi`,
`node`->`crates/node`, `accounts/*`->`crates/accounts`, `private/*`->`crates/private`,
`permission`->`crates/permission`, `extension`->`crates/extension`, `plugin`->`crates/plugin`,
`multitenancy`->`crates/multitenancy`, `qlight`->`crates/qlight`, `raft`->`crates/raft`,
`cmd/<tool>`->`bin/<tool>`. Package names are `quorum-<dir>`.

## Hand-back format (your final message)

1. Ported: Go file -> Rust module, one line each.
2. Tests: exact commands run and their pass/fail counts copied from the output.
3. Gaps: every Go symbol not ported or not behaviour-identical, with the reason.
4. Uncertain: anything you could not verify against Go.
5. Needs from other crates.
