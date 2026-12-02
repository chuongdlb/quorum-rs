# Interop harness controls (Go oracle only)

Produced by `summarize.py` from the result JSONs here. Runtimes are wall-clock seconds on
a shared machine. `expected`: positive controls (`ctl*`) must PASS; negative controls (`neg*`)
must FAIL, on the check named in `failing checks`. `harness` is the sha256 prefix over
`run.py`+`lib.py`+`ptm_multi.py`; frozen harness: `a77d6db77970` (commit e31a0f4). `earlier`
means a run that predates the sha field: an earlier harness version, re-run as `ctl2-*`
where it is a positive control.

| result | row | control | sides | duration | verdict | expected | runtime s | failing checks | harness | checks |
|---|---|---|---|---|---|---|---|---|---|---|
| ctl-I-CLIQUE | I-CLIQUE |  | A=go, B=go2 | 600.0 | PASS | PASS | 685.0 | - | earlier | 11 |
| ctl-I-GUARD-go | I-GUARD |  | A=mutant, B=go, R=go-referee | 60.0 | PASS | PASS | 134.0 | - | a77d6db77970 | 2 |
| ctl-I-IBFT | I-IBFT |  | A=go, B=go2 | 600.0 | PASS | PASS | 650.6 | - | a77d6db77970 | 11 |
| ctl-I-MPS | I-MPS |  | A=go, B=go2 | 600.0 | PASS | PASS | 61.9 | - | a77d6db77970 | 7 |
| ctl-I-PRIV | I-PRIV |  | A=go, B=go2 | 600.0 | PASS | PASS | 64.0 | - | a77d6db77970 | 10 |
| ctl-I-QBFT-CONTRACT | I-QBFT-CONTRACT |  | A=go, B=go2 | 600.0 | PASS | PASS | 648.5 | - | a77d6db77970 | 11 |
| ctl-I-QBFT | I-QBFT |  | A=go, B=go2 | 600.0 | PASS | PASS | 649.6 | - | earlier | 11 |
| ctl-I-QLIGHT | I-QLIGHT |  | A=go, B=go2 | 300.0 | PASS | PASS | 324.4 | - | earlier | 11 |
| ctl-I-RAFT | I-RAFT |  | A=go, B=go2 | 300.0 | PASS | PASS | 349.4 | - | earlier | 8 |
| ctl-I-SYNC-FULL-swap | I-SYNC-FULL |  | A=go2, B=go | 600.0 | PASS | PASS | 47.0 | - | earlier | 6 |
| ctl-I-SYNC-FULL | I-SYNC-FULL |  | A=go, B=go2 | 600.0 | PASS | PASS | 41.4 | - | earlier | 6 |
| ctl-I-SYNC-SNAP | I-SYNC-SNAP |  | A=go, B=go2 | 600.0 | PASS | PASS | 109.5 | - | a77d6db77970 | 6 |
| neg-I-GUARD-lax | I-GUARD |  | A=mutant, B=mutant2, R=go-referee | 60.0 | FAIL | FAIL | 664.2 | candidate-stops-where-go-stops | a77d6db77970 | 2 |
| neg-I-GUARD-stub | I-GUARD |  | A=mutant, B=stub, R=go-referee | 60.0 | FAIL | FAIL | 63.1 | harness-step | a77d6db77970 | 1 |
| neg-guard-clique2 | I-CLIQUE | clique2-guard | A=go, B=go2 | 120.0 | FAIL | FAIL | 185.0 | sealed-blocks-per-side>=20 | a77d6db77970 | 10 |
| neg-guard-same-side-peer | I-SYNC-FULL | same-side-peer | A=go, B=go2 | 120.0 | FAIL | FAIL | 63.0 | syncer-peers-only-other-side | a77d6db77970 | 6 |
| neg-mutant-I-CLIQUE | I-CLIQUE |  | A=go, B=mutant | 120.0 | FAIL | FAIL | 1029.9 | harness-step | earlier | 4 |
| neg-mutant-I-QBFT | I-QBFT |  | A=go, B=mutant | 120.0 | FAIL | FAIL | 1027.2 | harness-step | earlier | 4 |
| neg-mutant-I-SYNC-FULL-2 | I-SYNC-FULL |  | A=go, B=mutant | 120.0 | FAIL | FAIL | 315.3 | harness-step | a77d6db77970 | 2 |
| neg-stub-I-CLIQUE | I-CLIQUE |  | A=go, B=stub | 120.0 | FAIL | FAIL | 1.8 | harness-step | earlier | 1 |
| neg-stub-I-SYNC-FULL | I-SYNC-FULL |  | A=go, B=stub | 120.0 | FAIL | FAIL | 22.0 | harness-step | earlier | 2 |

21 results, 0 not as expected.

Full-length Go+Go controls now exist for every row, I-IBFT, I-QBFT-CONTRACT, I-SYNC-SNAP, I-PRIV
and I-MPS included (frozen harness `a77d6db7`, 2026-12-02 16:37–16:54).

Still open:
- Re-runs of the positive controls that ran on earlier harness versions (I-CLIQUE, I-QBFT,
  I-RAFT, I-SYNC-FULL both ways, I-QLIGHT) with the frozen harness: the planned `ctl2-*` runs.
- neg-mutant-I-SYNC-FULL-2 is a mutant-as-syncer stall. It shows that the row notices a
  broken side, not that it tests validation (see I-GUARD).
