# Footprint and differential harness

Everything here is bash + python3 3.9 stdlib, except `gen/main.go`, the input generator, which
must use the Go reference implementation for keys, signatures, RLP and IBFT/QBFT extra-data
(Python 3.9's `hashlib.sha3_256` is not Keccak-256). Its outputs are deterministic and pinned
in `inputs/MANIFEST.sha256`; `run.py` refuses to run when an input differs.

| File | Purpose |
|---|---|
| `gen_inputs.sh [OUT]` | regenerate all inputs (Go generator through `go run -overlay`, Go checkout untouched) and verify the manifest |
| `gen/main.go` | keys, genesis files (clique, ibft1, qbft1, qbft4, raft; chainId 2026, `isQuorum`), 6,000 presigned W5/W6 txs, the 3,000-block clique W4 chain |
| `gen_programs.py` | assembles the W2 EVM programs |
| `inputs/` | checked-in small inputs: W1 file list, F-FIX-2 sample, W2 programs, genesis/keys/nodekeys (`inputs/gen/`) |
| `run.py` | runs a workload for one or more binary dirs (interleaved), writes a JSON record per run |
| `compare.py` | applies the CRITERIA.md 2.3 decision rule (strict max/min, inconclusive, noise gate, digest equality) |
| `fix2_check.py` | F-FIX-2: state roots and opcode traces from `evm --json statetest`, checked by the harness |
| `rpc_surface.py` | F-RPC-1: method surface and arity probe |
| `baseline.sh` | the Go reference run (5 runs per workload) |
| `stub/`, `stub-constant/` | negative-control candidates (CRITERIA 0.3) |
| `lib/` | process timing (`/usr/bin/time -l -o`), node control, JSON-RPC load |

## Typical use

```sh
# inputs (once; ~1 min)
./gen_inputs.sh
# decision run for one workload: Go and Rust interleaved, 5 runs each, on a quiet machine
./run.py --workload W4 --bin go=/Users/henry/source/quorum-rs-toolchain/gobin \
         --bin rust=/Users/henry/source/quorum-rs/target-<agent>/release --runs 5 --out results/W4.json
./compare.py --oracle-label go --candidate-label rust results/W4.json
```

The Rust binaries must be named like the Go ones (`geth`, `evm`) in their directory.

## Workload definitions (summary; normative text is CRITERIA.md 2.2)

* **W1** `evm statetest <file>` per file of `inputs/w1-files.txt` (181 files, 13,567 subtests), run on
  copies whose expected post-state root is set to ff..ff (`gen_w1_mutated.py`) so the output carries every computed root.
  Digest: per-file sorted (name, fork, pass, error).
* **W2a/W2b** `evm --codefile <prog> --gas <G> --statdump run`. Digest: return data + gas used.
* **W3-<engine>** init, then idle node for 120 s (clique/ibft/qbft make ~1 block/s, raft makes none).
  Digest: genesis hash, block count in the expected range, candidate's own export imported by Go
  reaching the same head hash.
* **W4** `geth import chain-w4.gen.rlp` (3,000 clique blocks, 12,003 txs incl. contract creations,
  storage writes, logs, out-of-gas failures). Digest: candidate's `export 1 3000` byte-identical to
  the input, Go `dump 3000` of the candidate's datadir (sha256).
* **W5** single QBFT validator, 6,000 presigned txs at 50 tx/s plus 20 eth_call/s and 5 eth_getLogs/s.
  Digest: per-tx receipts without block fields, state root, contract reads, logs without block fields,
  error counts (must be 0).
* **W6-qbft / W6-raft** 4 nodes, same load spread over the 4 RPC endpoints; digest as W5 on every
  node, plus identical block hash at every height on all nodes.

Node workloads bind only 127.0.0.1 (HTTP flag, p2p via TOML `ListenAddr`, `--nodiscover --nat none
--ipcdisable`). Raft's rafthttp listener is hard-coded to `0.0.0.0` in Go (`raft/handler.go:630`);
the Go raft baseline therefore uses a build of the oracle with that one string changed to
`127.0.0.1` (built with `go build -overlay`, `scratch/auditor/gobin-raftlo/geth`).
