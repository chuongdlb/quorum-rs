# quorum-rs

A Rust port of [GoQuorum](https://github.com/Consensys/quorum) 24.4.1 (go-ethereum 1.10.3 fork).

**Status: work in progress. This is not yet a working node.** The table below is the source of
truth for what exists; anything not listed as verified must be assumed missing.

## Goal

1. Every function of GoQuorum behaves the same in the port (same encodings, hashes, state
   roots, RPC answers, CLI, on-disk formats, wire protocols).
2. CPU time and peak memory are at most half of the Go binary on the same workload.

The mechanical pass criteria, the measurement harness and the Go baseline numbers live in
`acceptance/`. Porting rules for contributors are in `PORTING.md`.

## Status

| Go package | Crate | Ported | Verified against Go |
|---|---|---|---|
| `common` (core types, hexutil) | `crates/common` | partial | unit vectors only |
| `rlp` | `crates/rlp` | partial | unit vectors only |
| `crypto` | `crates/crypto` | in progress | no |
| `params` | `crates/params` | in progress | no |
| `core/types` | `crates/types` | in progress | no |
| `ethdb`, `core/rawdb` | `crates/ethdb` | in progress | no |
| `trie` | `crates/trie` | in progress | no |
| `core/vm` | `crates/vm` | in progress | no |
| `core/state` | `crates/state` | no | no |
| `core` (blockchain, tx pool, genesis) | `crates/core` | no | no |
| `consensus` (ethash, clique, IBFT, QBFT) | `crates/consensus` | no | no |
| `raft` | `crates/raft` | no | no |
| `p2p` | `crates/p2p` | no | no |
| `eth`, `les`, `light` | `crates/eth` | no | no |
| `rpc`, `internal/ethapi`, `graphql` | `crates/rpc`, `crates/ethapi` | no | no |
| `node`, `cmd/*` | `crates/node`, `bin/*` | no | no |
| `accounts`, `signer` | `crates/accounts` | no | no |
| `private`, `permission`, `extension`, `plugin`, `multitenancy`, `qlight` | matching crates | no | no |
| `mobile`, `cmd/puppeth`, `cmd/faucet` | — | no | no |

Footprint criterion: not measured yet (no runnable Rust binary).

## Layout

- `crates/` — one crate per Go package (see the crate map in `PORTING.md`)
- `bin/` — command-line tools (`geth`, `evm`, `bootnode`, …) once they exist
- `acceptance/` — pass criteria, benchmark scripts, Go baseline

## Building

```sh
cargo build --release
cargo test --workspace
```

## Licence

Derived from GoQuorum and go-ethereum. The library is licensed under the GNU Lesser General
Public License v3.0 (`COPYING.LESSER`) and the binaries under the GNU General Public License
v3.0 (`COPYING`), as in the original project.
