# quorum-rs

A Rust port of [GoQuorum](https://github.com/Consensys/quorum) 24.4.1 (go-ethereum 1.10.3 fork).

**Status: work in progress. This is not yet a working node.** The table below is the source of
truth for what exists; anything not listed as verified must be assumed missing.

## Goal

1. Every function of GoQuorum behaves the same in the port (same encodings, hashes, state
   roots, RPC answers, CLI, on-disk formats, wire protocols).
2. CPU time and peak memory are at most half of the Go binary on the same workload.
3. Backward compatibility with existing data: the port opens a data directory produced by the
   Go version as it is (chain database, freezer, state, private state, raft logs, keystore,
   node files) and continues from there, with no export/import or migration. Data written by
   the port stays readable by the Go version.

The mechanical pass criteria, the measurement harness and the Go baseline numbers live in
`acceptance/`. Porting rules for contributors are in `PORTING.md`.

## Status

| Go package | Crate | Ported | Verified against Go |
|---|---|---|---|
| `common` (types, hexutil, math, bitutil, prque, mclock, formatting) | `crates/common` | yes, gaps listed below | Go vectors + Go-generated differential data (103 tests) |
| `rlp` (+ derive macro) | `crates/rlp`, `crates/rlp-derive` | yes, gaps listed below | Go vectors, RLPTests fixtures, Go-generated differential data (50 tests) |
| `crypto` (secp256k1, ECIES, blake2b F, bn256, BLS12-381, signify) | `crates/crypto` | yes, gaps listed below | Go vectors + differential data (73 tests) |
| `params` | `crates/params` | yes, gaps listed below | Go tests + differential data (22 tests) |
| `core/types` | `crates/types` | yes, gaps listed below | Go tests, TransactionTests fixtures (93/93 of Go's run set), byte-identical differential data (62 tests) |
| `ethdb`, `core/rawdb` | `crates/ethdb` | in progress | not yet reviewed |
| `trie` | `crates/trie` | in progress | not yet reviewed |
| `core/vm` | `crates/vm` | in progress | not yet reviewed |
| `core/state` | `crates/state` | no | no |
| `core` (blockchain, tx pool, genesis) | `crates/core` | no | no |
| `consensus` (ethash, clique, IBFT, QBFT) | `crates/consensus` | no | no |
| `raft` | `crates/raft` | no | no |
| `p2p` | `crates/p2p` | in progress | no |
| `eth`, `les`, `light` | `crates/eth` | no | no |
| `rpc` | `crates/rpc` | in progress | no |
| `internal/ethapi`, `graphql` | `crates/ethapi` | no | no |
| `node`, `cmd/*` | `crates/node`, `bin/*` | no | no |
| `accounts`, `signer` | `crates/accounts` | no | no |
| `private`, `permission`, `extension`, `plugin`, `multitenancy`, `qlight` | matching crates | no | no |
| `mobile`, `cmd/puppeth`, `cmd/faucet` | — | no | no |

### Known differences from Go in the crates marked "yes"

- Go `*big.Int` fields (header, transaction, receipt, chain config) are 256-bit here; larger values fail at decode instead of later. A nil big integer is zero.
- Go's nil-versus-empty slice distinction is lost (a nil log list serialises as `[]`, Go prints `null`).
- Private-state receipts are iterated in sorted order; Go's map order is random.
- Some decode error texts differ where Go prints reflection type names (`ExtractIstanbulExtra`, `ExtractQBFTExtra`, TOML/JSON syntax errors).
- RLP decoding into `String` is lossy for non-UTF-8 bytes (use byte types where it matters).
- Not ported: `Block.String()`, `Bloom.Big`, `common/compiler` (solc wrapper), blake2b hash constructors, `signature_nocgo.go`, ECIES on P-256/384/521, the HTTP/TLS client helpers of `common/http`, `fdlimit` on Windows.
- `DeriveSha` is verified against Go only with a test stand-in hasher until the trie crate is reviewed.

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
