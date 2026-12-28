# Interop harness (CRITERIA §5)

Go and candidate nodes run in one network on 127.0.0.1. `run.py` starts every process,
records its PID, and kills every process group at the end, also on failure or on SIGINT/SIGTERM.
A row's verdict is PASS only if every check passes. Each check is written to the result JSON
together with its evidence.

```
python3 run.py --row ROW --a LABEL=BIN[:ADAPTER] --b LABEL=BIN[:ADAPTER] [--duration S]
               [--workdir DIR] [--out FILE] [--keep] [--control clique2-guard|same-side-peer]
```

For the criterion, one side is the Go oracle and the other the candidate. Each row is run once,
then again with `--a` and `--b` swapped. Go+Go runs, with `go` and `go2` labels on the same
binary, are the positive controls.

## Files

| File | Purpose |
|---|---|
| `run.py` | rows, checks, load, verdict |
| `lib.py` | node lifecycle, RPC, per-height collection and comparison, peer and seal guards |
| `adapters/go.py` | maps the abstract node description to geth's command line. A candidate with different flags supplies its own adapter: the same four functions (`init_cmd`, `import_cmd`, `prepare`, `start_cmd`), passed as `--b rust=BIN:adapters/rust.py` |
| `ptm_multi.py` | mock Tessera for several nodes: one shared store, per-node resident keys, a 404 for non-parties, and a request log per node |
| `gen/main.go` | builds the inputs in `scratch/auditor/interop-inputs`: genesis files, node and sender keys, keystores, and the validator contract |
| `tools/headertool/main.go` | Go code that checks each header hash rebuilt from the RPC JSON and recovers the sealer (clique, ibft, qbft) or the raft id |
| `mutants/addgas/` | broken-peer mutant: Go geth with ADD costing 4 gas, built with `-overlay` (`build.sh`) |

The Go helpers are built into a writable scratch (`$ACCEPTANCE_SCRATCH`, default
`$TMPDIR/quorum-rs-acceptance`; never into the read-only toolchain). If the header checker
(`gobin-extra/headertool`) is missing, it is built from `tools/headertool` (or `tools/headertool/build.sh`)
and may be overridden with `$INTEROP_HEADERTOOL`. The Go repository is never modified. Inputs are
taken from `$INTEROP_INPUTS` (default: the writable scratch if present, else the toolchain's
`scratch/auditor/interop-inputs`). Read-only inputs and Go binaries are never written.

## Rows

| Row | Network | Main checks |
|---|---|---|
| I-CLIQUE | clique, signers 0–3 (A A B B), period 1 s, plus node 4 (A); `clique_propose` for node 4 from n0, n2, n3 | same block, receipts and state root at every height; header hashes; ≥ 100·d/600 blocks sealed per side; all 6,000 txs status 1; ≥ 50 % blocks with txs; vote in effect on all nodes; late joiners per side peer only with the other side and reach the same chain |
| I-IBFT | IBFT, 4 validators (A A B B) | as I-CLIQUE, plus n0 stopped for 30 s at d/2 (≥ 4 blocks in that window: the round change completes) and restarted |
| I-QBFT | IBFT genesis, QBFT from block 30, blockperiod 2 s from block 60 | as I-IBFT, plus block time deltas over blocks 55–70 |
| I-QBFT-CONTRACT | QBFT with a validator contract from block 20 (nodes 0–2) | as I-QBFT, plus `istanbul_getValidators` (4 at block 10, nodes 0–2 at head) on every node |
| I-RAFT | raft, nodes 0–2 (A A B); node 3 (B) added with `raft_addLearner`, then `raft_promoteToPeer`; leader killed until both sides have led | same chain on all nodes; ≥ 20 blocks minted per side (attributed by raft id); learner reaches `verifier` |
| I-SYNC-FULL | A imports the W4 chain (3,000 blocks, 12,003 txs); a fresh B full-syncs, with A as its only static peer | B's only peer is A; same blocks and receipts at every height; header hashes; head-state reads (proofs, balances, calls) equal; if B is the Go oracle, Go `snapshot verify-state` on B's datadir passes |
| I-SYNC-SNAP | as I-SYNC-FULL with `--syncmode snap`. The source keeps sealing so that its snapshot still serves the pivot | as I-SYNC-FULL, reads at a fixed height |
| I-PRIV | QBFT, n0 (A) and n1 (B) validators, n2 (A) non-party; privacy enhancements and precompile from block 0 | private deploys and calls with flags 0, 1 and 3 in both directions, then PMTs; PMT inner tx and receipt equal on the parties and absent on n2; private state equal on the parties and absent on n2; `debug_privateStateRoot` equal at every height; PTM request multisets equal after normalisation |
| I-MPS | as I-PRIV with MPS: PSIs A1/A2 on n0, B1/B2 on n1, C1 on n2 | per-PSI visibility; per-PSI private roots of (A1,B1) and (A2,B2) equal at every height |
| I-GUARD | `--a` is the broken peer (ADD-gas mutant), the only clique signer, sealing 1,200 W5 txs; a fresh `--b` node and a fresh Go referee full-sync from it alone | the referee stops below the mutant's head; the `--b` node's head hash equals the referee's |
| I-QLIGHT | single QBFT validator on side A as qlight server (mock PTM); side B is its qlight client (PSI `private`, no PTM) | client's only peer is the server; same blocks and receipts; every block sealed by the server; private state and per-height private roots of the client equal to the server's |

The load is the 6,000 presigned W5 txs, sent at an even pace over `--duration` and spread over
all nodes. If a node is stopped, its txs fail over to another node.

## Controls

The control results are in `controls/*.json`. A summary of results and runtimes is in
`controls/README.md`.

- Positive: Go+Go on every row (`ctl-*`).
- Negative:
  - The no-op stub (`bench/stub/geth`) as side B fails.
  - The ADD-gas mutant as side B of I-CLIQUE, I-QBFT or I-SYNC-FULL fails. Its blocks are BAD
    BLOCKs to Go, and the network stalls or forks; the failing checks record the heads and the
    fork height. This only shows that the harness notices a broken side. It does not test the
    other side's validation: see I-GUARD.
  - I-GUARD with the mutant as `--b` (a node that follows the broken peer) fails
    `candidate-stops-where-go-stops`. With the stub as `--b`, it fails.
  - `--control clique2-guard` (only side A may seal) fails only the sealed-blocks guard.
  - `--control same-side-peer` (the syncer also gets a peer of its own side) fails only the
    peer-set guard.

For a candidate, the CRITERIA §5.3 guard is row I-GUARD:
`--a mutant=geth-mutant-addgas --b candidate`, which must PASS.

Every result JSON records `harness_sha256`, the sha256 over `run.py`, `lib.py` and
`ptm_multi.py`. `controls/README.md` says which harness version each control ran with.
