# Go baseline (reference only)

Recorded 2026-12-02 with `bench/baseline.sh` (5 runs per workload, `bench/run.py`), raw records
merged into `baseline-go.json` by `tools/baseline_table.py`.

**These numbers are not the denominator of any pass decision** (CRITERIA.md 3.3.1). They were
taken while four worker agents were compiling Rust on the same machine: the 1-minute load
average before the runs was far above the 2.0 limit of the decision rule (column "load"), so
CPU times are inflated and spreads are wider than on a quiet machine. A Rust result must be
measured interleaved with fresh Go runs on a quiet machine and judged with `bench/compare.py`.

Oracle binaries (built from quorum `5ffacc48`, go1.20.14, `vcs.modified=false`):

| Binary | sha256 |
|---|---|
| gobin/geth | a3ab06b77f10df015b26793134c5da6e4e51fbd0b111edd5f8fc73b1f2c55339 |
| gobin/evm | b26dddf6902c94bd5cf3d99a7f1b7655ba95fb7c11f1915aa1bed67a5ca406d6 |
| gobin/bootnode | 9d247128f8d0bfd78609e9d8b520f79a233f8385472a82a8f53a7348cf2f62ad |
| gobin/ethkey | 7bcc6e4625427e6e893a16d18d74adaf104f381c1cb530ef37a297bed24024b6 |
| gobin/rlpdump | cb6e8d43da0bdee848c2c48ad3ee41727430e88a0120f5142d5326d3a90278fd |
| scratch/auditor/gobin-raftlo/geth (raft workloads only, see below) | 3634d258a18362030899a4b4d618dc8f69016b972f564e1cd9bdca91d9b47261 |

## Table

| Workload | Binary | ok/runs | CPU s median (min–max) | peak RSS MiB median (min–max) | RSS sum MiB median | distinct digests | load avg 1m before (min–max) |
|---|---|---|---|---|---|---|---|
| W1 | go | 5/5 | 65.77 (64.25–71.90) | 580 (577–1024) | 4982 | 1 | 10.22–27.44 |
| W2a | go | 5/5 | 3.27 (2.96–4.72) | 144 (132–152) | 144 | 1 | 21.31–23.75 |
| W2b | go | 5/5 | 6.14 (5.79–7.17) | 925 (832–1036) | 925 | 1 | 16.08–19.76 |
| W3-clique | go | 5/5 | 0.42 (0.40–0.54) | 56 (56–57) | 56 | 1 | 2.98–20.78 |
| W3-ibft | go | 5/5 | 0.66 (0.64–0.75) | 70 (68–71) | 70 | 1 | 6.73–9.14 |
| W3-qbft | go | 5/5 | 0.66 (0.61–0.79) | 73 (73–75) | 73 | 1 | 8.47–18.84 |
| W3-raft | go-raftlo | 5/5 | 0.69 (0.55–0.89) | 50 (49–52) | 50 | 1 | 12.14–40.64 |
| W4 | go | 5/5 | 12.11 (11.29–12.43) | 346 (345–347) | 346 | 1 | 16.64–21.94 |
| W5 | go | 5/5 | 19.15 (17.42–24.55) | 428 (427–432) | 428 | 1 | 4.99–12.3 |
| W6-qbft | go | 5/5 | 105.75 (102.75–138.05) | 455 (452–460) | 1791 | 1 | 6.15–13.9 |
| W6-raft | go-raftlo | 5/5 | 158.72 (133.39–180.97) | 460 (453–462) | 1812 | 1 | 12.33–48.69 |

"RSS sum" is the sum of per-process peaks (W1: 181 sequential `evm` processes, so only the
single-process peak is meaningful there; W6: four concurrent nodes). Functional digests
(all runs of a workload identical, 1 distinct digest each):

| Workload | digest (sha256 of the canonical functional record) |
|---|---|
| W1 | 2e21d9165911424905baae908ff96611bd12b67a34327d28a359acc01131130a |
| W2a | a9b0b58530aeafd58b57025d16ef7fad2122e35395d50c2b094a2c3f93bd4c57 |
| W2b | 49aa894f25e3f592f85bd74fc6ac08032f5b0cb9bf6618a7e90719a4b581e0e6 |
| W3-clique | 82698480034584c9ecace2e53090254eed393529ce5ade6425d1a42a9aa1f482 |
| W3-ibft | d106c40048f7edea49d2ee7dd09001c002dcb497567ecfbc17679ec94fa161e5 |
| W3-qbft | 7e081ce9c5006c386a16642a0840c3d0be327e6f84ab1b398a25b07f57abfd15 |
| W3-raft | 7522868a0b3762f7d9afe40706104e9d9cedcd2e6c55ad9e2967858ff5097f91 |
| W4 | 8819b0af0f3c93f6fa8b75cb599c1a578102a6c5d4ff9787d977fd3d0a69d5fd |
| W5 | 8b8adec4b6d20917f509818b2ae69b885b64888f2ce3574a79892d685b96d38b |
| W6-qbft | 0c09e4ff8a62a82b4e77cca9b2dca40e6bac3f1b581d95eb330328b301f7005f |
| W6-raft | 471951d39475cd576a72eed2b44996c55cb78c2e196b0edf18497110803297f7 |

Digests depend on the harness version; a candidate run compares against Go runs of the same
session (CRITERIA 3.3), never against this table.

## Notes per workload

- **Load.** The 1-minute load average before the runs ranged from 3 to 49 (limit of the decision
  rule: 2.0); other agents' `cargo` builds ran throughout. Expect a quiet-machine Go CPU time
  lower than the table, and spreads narrower (W6-raft CPU 133–181 s here is load, not Go).
- **W1** was recorded on the mutated-root inputs (`bench/gen_w1_mutated.py`, aggregate sha256
  `a187aef5…` in `bench/inputs/MANIFEST.sha256`); every subtest reports
  `post state root mismatch: got <root>`, so the digest carries all 13,567 computed roots.
  An earlier session on unmutated files (digest 3ae0a3aa…) is superseded.
- **W2b** peak RSS varies with GC timing (832–1036 MiB); this is the case the RSS-gate waiver
  of CRITERIA 3.3.2 exists for.
- **W3** CPU is below 1 s per 120 s idle run; see CRITERIA §4.
- **W3-raft / W6-raft** use `scratch/auditor/gobin-raftlo/geth`: the oracle rebuilt from the
  same commit with a `go build -overlay` that changes only `raft/handler.go:630`
  (`0.0.0.0` → `127.0.0.1` for the rafthttp listener), because the brief forbids non-loopback
  binds. Raft logic, storage and RPC are byte-for-byte the oracle's source. A candidate must be
  compared against this binary under the same loopback condition (or both on 0.0.0.0 with
  approval).
- **W6-raft** digest excludes the state root (raft credits ethash block rewards to the minter,
  `raft/minter.go:344`, and the block count depends on timing); it compares receipts, the
  post-load read set, contract storage roots (`eth_getProof` storageHash) and per-height hash
  agreement across the 4 nodes. An earlier W6-raft session that included the root had 5
  different digests and is superseded.
- **W6-qbft** peak RSS is per node (~455 MiB each, 4 nodes, sum ~1.79 GiB).
- Raw per-run records (rusage of every process, load averages, top processes, functional
  records) are in `baseline-go.json`; the run logs are in `scratch/auditor/baseline.log` and
  `scratch/auditor/baseline-rerun.log`.

## Backward compatibility: Go-produced datadirs and Go-side expected answers

Built by `compat/make_datadirs.py` with the oracle (raft: `gobin-raftlo`), archived under
`scratch/auditor/datadirs/<id>.tar.gz` (sha256 in `compat/ARCHIVES.sha256`, build facts and
anti-vacuity invariants in `compat/specs/<id>.json`). The Go answers to the fixed RPC script
(CRITERIA §2.2 phase A) are committed as `compat/expected/<id>.json`, recorded by
`compat/check.py --record-expected` with the oracle as candidate. Every recording passed the
`expected_problems()` rules, and every datadir was then run again end to end with the oracle
as candidate (`compat/run_all.py`, results below); phase A reproduced the committed file
byte-for-byte (oracle determinism).

| Datadir | extra flags | head Go reopens at | frozen blocks | recorded answers | of which errors (all "missing trie node"-class pruned-state reads or by-design errors, see the per-method tally in the file) |
|---|---|---:|---:|---:|---:|
| D1-clique-freezer | `--immutabilitythreshold 90000` | 100,150 | 10,122 | 259 | 41 |
| D2-qbft-full-snap | | 163 | 0 | 195 | 20 |
| D3-ibft | | 163 | 0 | 195 | 20 |
| D4-raft | | 449 | 0 | 191 | 41 |
| D5-private-pe | | 201 | 0 | 262 | 21 |
| D6-mps | | 213 | 0 | 345 | 26 |
| D7-qbft-archive | `--gcmode archive` | 163 | 0 | 203 | 0 |
| D8-qbft-nosnap | `--snapshot=false` | 163 | 0 | 195 | 20 |
| D9-qbft-unclean | `--snapshot=false` | 154 (killed at 165) | 0 | 191 | 20 |
| D9b-qbft-unclean-snap | | 2 (killed at 166; clean head before was 153) | 0 | 86 | 0 |
| D10-keystore-txjournal | | 3,000 (+3 pending, 1 queued) | 0 | 216 | 41 |

Go oracle as candidate, all phases, with the final harness (incl. the every-tx-mined and clean-stop rules; `compat/run_all.py`, summary in
`compat/controls/go-oracle-as-candidate.summary.json`; raft with `gobin-raftlo` on both sides):

| Datadir | pass | A_equals_committed | head | B_answers_equal | B2_answers_equal | C_extended | D_answers_equal | D_reexec_same | E_extended |
|---|---|---|---|---|---|---|---|---|---|
| D1-clique-freezer | True | True | 100150 | True | True | True | True | True | True |
| D10-keystore-txjournal | True | True | 3000 | True | True | True | True | True | True |
| D2-qbft-full-snap | True | True | 163 | True | True | True | True | True | True |
| D3-ibft | True | True | 163 | True | True | True | True | True | True |
| D4-raft | True | True | 449 | True | True | True | True | True | True |
| D5-private-pe | True | True | 201 | True | True | True | True | True | True |
| D6-mps | True | True | 213 | True | True | True | True | True | True |
| D7-qbft-archive | True | True | 163 | True | True | True | True | True | True |
| D8-qbft-nosnap | True | True | 163 | True | True | True | True | True | True |
| D9-qbft-unclean | True | True | 154 | True | True | True | True | True | True |
| D9b-qbft-unclean-snap | True | True | 2 | True | True | True | True | True | True |

Notes:
- Quorum's default `--immutabilitythreshold` is 3,162,240 (`cmd/utils/flags.go`), so a
  Quorum datadir of ordinary size has an *empty* freezer; D1 uses the operator flag. A first
  D1 build without it produced 0 frozen blocks, and its invariant rejected it.
- D9b documents a real Go 24.4.1 behaviour: after `kill -9` with the snapshot on, Go rewinds
  to the snapshot disk layer (block 2 here), discarding ~150 blocks that were cleanly
  persisted. A candidate must reproduce that exact head.
- D5/D6 private state is checked against the mock PTM store shipped in each archive; D6 RPCs
  name a PSI (`?PSI=PS1|PS2`), because an MPS node has no default `private` PSI.
- Full-gcmode datadirs answer "missing trie node" for state at H/2 and block 1 when it is
  not the genesis state; these errors are part of the expected answers and must be
  reproduced verbatim. Historic-state values are checked on D7.
