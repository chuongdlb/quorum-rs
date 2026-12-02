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
| scratch/auditor/gobin-raftlo/geth (raft workloads only, see below) | RAFTLO_SHA |

## Table

TABLE

## Notes per workload

NOTES
