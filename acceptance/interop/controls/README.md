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
| ctl-I-QBFT | I-QBFT |  | A=go, B=go2 | 600.0 | PASS | PASS | 649.6 | - | earlier | 11 |
| ctl-I-QLIGHT | I-QLIGHT |  | A=go, B=go2 | 300.0 | PASS | PASS | 324.4 | - | earlier | 11 |
| ctl-I-RAFT | I-RAFT |  | A=go, B=go2 | 300.0 | PASS | PASS | 349.4 | - | earlier | 8 |
| ctl-I-SYNC-FULL-swap | I-SYNC-FULL |  | A=go2, B=go | 600.0 | PASS | PASS | 47.0 | - | earlier | 6 |
| ctl-I-SYNC-FULL | I-SYNC-FULL |  | A=go, B=go2 | 600.0 | PASS | PASS | 41.4 | - | earlier | 6 |
| neg-I-GUARD-lax | I-GUARD |  | A=mutant, B=mutant2, R=go-referee | 60.0 | FAIL | FAIL | 664.2 | candidate-stops-where-go-stops | a77d6db77970 | 2 |
| neg-I-GUARD-stub | I-GUARD |  | A=mutant, B=stub, R=go-referee | 60.0 | FAIL | FAIL | 63.1 | harness-step | a77d6db77970 | 1 |
| neg-guard-clique2 | I-CLIQUE | clique2-guard | A=go, B=go2 | 120.0 | FAIL | FAIL | 185.0 | sealed-blocks-per-side>=20 | a77d6db77970 | 10 |
| neg-guard-same-side-peer | I-SYNC-FULL | same-side-peer | A=go, B=go2 | 120.0 | FAIL | FAIL | 63.0 | syncer-peers-only-other-side | a77d6db77970 | 6 |
| neg-mutant-I-CLIQUE | I-CLIQUE |  | A=go, B=mutant | 120.0 | FAIL | FAIL | 1029.9 | harness-step | earlier | 4 |
| neg-mutant-I-QBFT | I-QBFT |  | A=go, B=mutant | 120.0 | FAIL | FAIL | 1027.2 | harness-step | earlier | 4 |
| neg-stub-I-CLIQUE | I-CLIQUE |  | A=go, B=stub | 120.0 | FAIL | FAIL | 1.8 | harness-step | earlier | 1 |
| neg-stub-I-SYNC-FULL | I-SYNC-FULL |  | A=go, B=stub | 120.0 | FAIL | FAIL | 22.0 | harness-step | earlier | 2 |

15 results, 0 not as expected.

Not run (lanes stopped at hand-back, 15:5x): ctl-I-IBFT and ctl2-I-CLIQUE were interrupted
mid-run (their FAIL was the interruption, results discarded); not started: ctl-I-QBFT-CONTRACT,
ctl-I-SYNC-SNAP, ctl-I-PRIV, ctl-I-MPS, neg-mutant-I-SYNC-FULL-2 and the ctl2-* re-runs with the
frozen harness. Go+Go smoke runs (120 s) of I-IBFT, I-QBFT-CONTRACT, I-SYNC-SNAP, I-PRIV, I-MPS,
I-QLIGHT passed earlier (AUDIT-2 §4); they are not full-length controls. Lane files:
`scratch/auditor/interop-controls/lane-*.txt`, driver `drive.sh`.
