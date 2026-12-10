# Acceptance criteria for the Rust port of GoQuorum 24.4.1

Owner's acceptance criteria, verbatim:

> port this to Rust, acceptance criteria: all function must work the same, but the cpu/mem footprint should be cut in half

and, added later by the owner (marked important):

> this must backward compatiabe with existing blockchain data produced by go version

and, clarified by the owner on 2026-12-02:

> functioning the same is at the blockchain protocol level, at the node level you can be flexible

This file turns these into mechanical pass/fail checks. There are four top-level criteria:
§1 function, §2 backward compatibility with Go-produced data, §3 footprint, and §5 Go/Rust
interoperability in one network. §1 and §3 were written and committed
**before any Rust result existed** (the only crates present when they were written were
`crates/common` and `crates/rlp`); §2 was added on 2026-12-02 when no Rust `geth` binary
existed (`bin/` empty, no crate above `ethdb`/`trie`/`vm`), so it too precedes every result it
judges. Changing a threshold, a fixture list, a workload or a
comparison rule after Rust results exist requires a commit that says why, and the auditor
re-runs every check affected. A weaker rule may never be adopted because a Rust result missed
the stronger one.

**Scope revision of 2026-12-02** (commit after quorum-rs `b94319d`; reason: the owner's
clarification above, not any Rust result).
- *Strict* (Go is the specification, bit for bit) covers, as in PORTING.md "Scope":
  - encodings and hashes, crypto and the EVM;
  - state and storage roots, including private state, PE, MPS and PMT;
  - genesis and fork rules;
  - block validity and sealing for every engine;
  - everything on the wire (RLPx, discovery, `eth`/`snap`, istanbul/QBFT, raft, qlight,
    requests to the PTM);
  - Go data compatibility (§2).
- *Node level* covers CLI flags and help text, config handling, log and metrics formats, error
  wording, admin/debug conveniences, rarely used debug RPC methods, and the auxiliary tools and
  layers PORTING.md lists as out of scope. These checks are kept below for the record but are
  marked **node level: not a pass criterion**. They are not deleted, and nothing above or below
  was weakened for a strict item.
- At node level the candidate must still work: a running node must not lack a function it
  needs. JSON-RPC method names and the shape of successful results remain a criterion for
  every method the acceptance harness uses (§1.5).
- Go/Rust interoperability in one network was a row inside §1.6/§1.7. It is now the top-level
  criterion §5.

Terms:

- **Oracle**: the Go implementation at `/Users/henry/source/quorum`, commit
  `5ffacc482866197bd500062abfd6dca33262ac67` (GoQuorum 24.4.1, geth 1.10.3), built with Go
  1.20.14, darwin/amd64, CGO on, plain `go build` (`go version -m` shows no extra flags,
  `vcs.modified=false`). Oracle binaries and sha256:
  `gobin/geth a3ab06b7…c55339`, `gobin/evm b26dddf6…a406d6`, `gobin/bootnode 9d247128…f62ad`,
  `gobin/ethkey 7bcc6e46…4b6`, `gobin/rlpdump cb6e8d43…78fd` (full hashes in `BASELINE.md`).
  The other tools (`clef abigen puppeth faucet devp2p p2psim checkpoint-admin abidump`) are built
  from the same commit into `scratch/auditor/gobin-extra/`.
- **Candidate**: the Rust binaries from `/Users/henry/source/quorum-rs`, built with
  `cargo build --release` (workspace default release profile, no per-workload flags, no
  environment tuning such as allocator variables unless the binary sets them itself). The
  commit hash of the candidate is recorded with every result.
- **Fixtures**: ethereum/tests at `c600d7795aa2ea57a9c856fc79f72fc05b542124` (the commit the Go
  repo's `tests/testdata` submodule pins), at `/Users/henry/source/quorum-rs-toolchain/ethereum-tests`.
- **Digest**: sha256 over a canonical (sorted, whitespace-free JSON) rendering of the functional
  output of a run. How each digest is built is defined per check; digests never include
  timestamps, peer ids, ports, temp paths or durations.

## 0. Rules that apply to every check

0.1 **Same inputs, same oracle.** A check compares the candidate to the oracle on the same
inputs, run by the same script. A check that only runs the candidate (e.g. "the Rust unit
tests pass") is evidence of nothing on its own; it counts only when paired with the
differential or fixture comparison named in the row.

0.2 **Outcome sets, not counts.** Where Go reports per-test outcomes, the candidate must
reproduce the same mapping test-id -> {pass, skip(reason), fail}. Equal counts with different
membership is a FAIL. The candidate may not skip anything Go runs, and may not run with a
`-short`-style switch that Go's reference run did not use.

0.3 **Negative control.** Every harness script is run once against the stub candidate
`acceptance/bench/stub/` (binaries that exit 0 and print nothing, or print a plausible but
constant answer). Every functional check must FAIL on the stub; a check that passes the stub
is vacuous and is fixed before it counts. Second control: running the harness with the Go
oracle as the candidate must PASS every functional check and FAIL every footprint check
(ratio about 1.0). Both controls are re-run whenever a harness script changes.

0.4 **Function gates footprint.** A footprint run whose functional digest differs from the
oracle's digest for that workload is a FAIL for that workload, whatever its numbers. A run
that exits non-zero, crashes, or does less work (fewer blocks, fewer txs mined, fewer fixture
cases) is a FAIL.

0.5 **No special-casing.** Candidate code that detects the harness, the fixture names, or the
workload inputs is a FAIL of the whole acceptance (checked by grep for fixture/test names and
workload file names in `crates/` and `bin/`, and by code review of anything that matches).

0.6 **Evidence.** Each STATUS.md row that says "yes" cites the exact command, the candidate
commit, the result file under `acceptance/results/`, and its digest. No row is marked from a
worker's own report without the auditor re-running the command.

## 1. Function: "all functions must work the same"

The inventory below was built from the Go tree (`cmd/*`, every `rpc.API{Namespace: …}`
registration, `eth/protocols/*`, `consensus/*`, `core/rawdb`, Quorum packages) and from the
oracle binaries. Machine-readable parts of the inventory are checked in:

| File | Content | How it was produced |
|---|---|---|
| `inventory/cli-source-<bin>.json` | exact command tree, aliases, hidden flags, flag types and defaults for the urfave/cli tools (geth, evm, clef, devp2p, checkpoint-admin, ethkey, abigen) | overlay test `tools/go-inventory/cli_tree_test.go.tmpl` compiled into each `cmd/<bin>` package with `go test -overlay` (Go tree untouched) |
| `inventory/cli-<bin>.json` | `--help` walk of all 13 binaries (commands, flags, defaults, sha256 of every help text); this is what `tools/cli_inventory.py` produces for the candidate | `tools/cli_inventory.py <binary>` with `HOME` pinned |
| `inventory/rpc-methods.tsv` | 312 rows: namespace, method, call/subscription, Go receiver type | reflection over each registered service type, applying the `rpc/service.go` callback rules (`tools/go-inventory/*_inv_test.go`) |
| `inventory/go-fixture-outcomes.tsv.gz` | 92,703 leaf test ids of `go test ./tests/` with outcome and skip reason | see 1.1 |
| `inventory/go-unit-tests-foundation.tsv` | outcome of every Go test function and subtest in the packages being ported first | see 1.2 |

### 1.1 ethereum/tests fixture suites (F-FIX)

Go reference run (2026-12-02, no `-short`, so `slow()` tests are included):

```
cd /Users/henry/source/quorum && go test -overlay <scratch>/overlay.json -json -p 1 -timeout 4h ./tests/
# overlay replaces tests/init_test.go by a copy whose only change is
# baseDir = "/Users/henry/source/quorum-rs-toolchain/ethereum-tests"
# (the Go checkout was verified byte-identical before/after with a sha256 manifest + git status --ignored)
```

| Go test | Fixture dir | pass | skip | fail | skip reasons |
|---|---|---:|---:|---:|---|
| TestState | GeneralStateTests + LegacyTests/Constantinople/GeneralStateTests, each subtest run twice (`/trie`, `/snap`) | 70,328 | 2 | 0 | `stStaticCall/static_Call1MB*` skipLoad (both roots) |
| TestBlockchain | BlockchainTests (ValidBlocks, InvalidBlocks, TransitionTests; GeneralStateTests subdir skipLoaded) | 3,404 | 5 | 0 | `randomStatetest94`, 4x `futureUncleTimestampDifficultyDrop*` skipLoad |
| TestTransaction | TransactionTests | 93 | 18 | 0 | 18 skipLoad patterns in `tests/transaction_test.go` |
| TestVM | VMTests | 609 | 0 | 0 | (`vmPerformance` is `slow`, runs without `-short`) |
| TestDifficulty | BasicTests | 17,882 | 279 | 0 | 9 skipLoad files + 270 runtime skips "difficulty below minimum" (`difficulty_test.go:84`) |
| TestRLP | RLPTests | 55 | 0 | 0 | |
| TestMatcherWhitelist | RLPTests (matcher self-test) | 26 | 2 | 0 | whitelist |
| **Total** | | **92,397** | **306** | **0** | |

Test ids: `TestState/<file relative to root>/<test name>/<fork>/<index>/{trie,snap}`; ids that
appear in both roots get Go's `#01` suffix on the second (legacy) occurrence.

**Check F-FIX-1** (mechanical): the candidate's fixture runner emits one line per leaf test in
the same id scheme; `tools/compare_fixture_outcomes.py` diffs it against
`go-fixture-outcomes.tsv.gz`. PASS iff the two maps are identical (same ids, same outcome, skip
only where Go skips and for the same reason). For TestState the candidate must compute the
post-state root itself and compare to the fixture `post[fork][i].hash` and `logs`; "pass" means
both match, exactly as `tests/state_test_util.go` does. The `/snap` variant must build the
snapshot and journal it as Go does; if the candidate has no snapshot layer, every `/snap` id is
a FAIL (not a skip).

**Check F-FIX-2** (anti-self-report): for every GeneralStateTests file in the W1 list and for a
further fixed random sample of 200 files (seed 20261202, list in `bench/inputs/w1-files.txt` and
`fixtures/fix2-sample.txt`), run `evm --json statetest <file>` on both binaries; the harness
(not the binary) extracts every emitted `{"stateRoot": …}` and compares the multiset per file to
the fixture `post` hashes and to Go's multiset, and compares the per-subtest opcode trace
streams (split at the stateRoot lines, each segment hashed, multiset compared). PASS iff
identical to Go.

Vacuous if: the candidate's runner reports "pass" by its own comparison only (F-FIX-2 closes
that); ids are renamed or merged; a subset of forks is run.

### 1.2 Ported Go unit-test vectors (F-UNIT)

For each Go package, every `Test*` function in its `_test.go` files is either ported (same
vectors, same expected values) or listed as a Gap with the reason. The Go outcome of every test
in the first-wave packages is in `inventory/go-unit-tests-foundation.tsv` (1,750 rows,
`go test -json -p 4` over common/rlp/crypto/params/core/types/ethdb/core/rawdb/trie/core/vm/
core/state). Check: auditor maps Go test -> Rust test for each package and samples at least 10
tests per package for vector identity (literal inputs and expected outputs copied, not
regenerated by the Rust code). **This check is partly manual and is listed as weak in §4.**
Unit tests never substitute for F-FIX or F-DIFF.

### 1.3 Differential oracle tests for primitives and encodings (F-DIFF)

Each row: generate N inputs (fixed seed, plus edge cases from the Go tests), compute with the
Go library via a scratch Go program (`replace github.com/ethereum/go-ethereum =>
/Users/henry/source/quorum`) and with the Rust crate, compare bytes. N >= 10,000 random inputs
unless stated.

| Id | Unit | Compared |
|---|---|---|
| F-DIFF-rlp | rlp encode/decode, incl. canonical-size errors, nested lists, big ints | bytes; error class and Go error text for rejects (RLPTests + Go `rlp/*_test.go` invalid inputs) |
| F-DIFF-hex | common/hexutil JSON (un)marshal incl. error strings | bytes, error text |
| F-DIFF-crypto | keccak256, secp256k1 sign/recover/compress, ecies, blake2b F, bn256 add/mul/pairing, bls12-381 (EIP-2537 precompile inputs), ripemd, sha256, modexp | bytes; invalid-input errors |
| F-DIFF-types | tx encode/decode/hash/sender for legacy, EIP-2930, Quorum private (v=37/38), PMT; receipt RLP (consensus and storage form incl. Quorum PSReceipts/revertReason); bloom; header hash; block RLP; `types.Signer` selection per chain config | bytes |
| F-DIFF-trie | trie root, proofs (`VerifyProof`), stack trie, secure trie, iterator order, `trie.Database` commit node sets | roots, proof bytes, iteration order |
| F-DIFF-state | state transition on random tx batches (core/state + core/vm), incl. Quorum private state, MPS, revert reason | state root, receipts, logs |
| F-DIFF-genesis | `geth init` on every genesis in `fixtures/genesis/` (mainnet-like, clique, ibft, qbft incl. transitions, raft, isQuorum on/off, enableGasPriceBlock, privacyEnhancementsBlock, privacyPrecompileBlock, maxCodeSize configs) | genesis hash and state root; resulting leveldb key/value set (`geth db inspect` + raw dump) |
| F-DIFF-consensus | seal hash/verify: ethash (makecache/makedag outputs sha256 for epoch 0), clique (signer recovery, snapshot votes), IBFT/QBFT extra-data encode/decode, committed seals, proposer selection (round-robin, sticky), validator-contract transitions, raft block signature | bytes / chosen proposer |

Vacuous if: the Rust side generates the expected values with its own code (both sides must be
independent: the Go program is the only source of expected values).

### 1.4 Command-line tools (F-CLI)

**Scope (2026-12-02): node level: not a pass criterion**, except the strict parts of F-CLI-3:
- protocol data printed by `evm statetest`/`t8n` (post-state roots, logs hash, receipts and
  allocs; F-FIX-2 already covers the roots);
- the RLP stream of `geth export`;
- the genesis hash and state produced by `geth init`.

Help text, flag names and defaults, `dumpconfig` TOML, error messages and the other tools'
output are listed only for information.

| Binary | Commands (from `cli-source-*.json` / help walk) |
|---|---|
| geth | 44 command paths: account {list,new,update,import,plugin {list,new,import}}, attach, console, db {inspect,stats,compact,get,delete,put,dumptrie,freezer-index}, dump, dumpconfig, dumpgenesis, export, export-preimages, import, import-preimages, init, js, license, makecache, makedag, mpsdbupgrade, removedb, show-deprecated-flags, snapshot {prune-state,verify-state,traverse-state,traverse-rawstate}, version, version-check, wallet {import}; 208 global flags (incl. all Quorum flags: raft*, istanbul.*, ptm.*, qlight.*, plugins*, permissioned, multitenancy, privacymarker.enable, revertreason, vm.calltimeout, emitcheckpoints) |
| evm | compile, disasm, run, statetest, transition (alias t8n); 24 global flags |
| clef | init, attest, setpw, delpw, newaccount, gendoc; 25 flags |
| devp2p | 30 command paths (enrdump, key {generate,to-enode,to-enr}, discv4 {ping,resolve,resolve-json,crawl,test}, discv5 {ping,resolve,crawl,test,listen}, dns {sync,sign,to-cloudflare,to-route53,to-txt}, nodeset {info,filter}, rlpx {ping,eth-test}) |
| ethkey | generate, inspect, signmessage, verifymessage, changepassword |
| checkpoint-admin | status, deploy, sign, publish |
| abigen, puppeth, faucet, bootnode, rlpdump, abidump, p2psim | flags / commands as in `cli-<bin>.json` |

Checks:

- **F-CLI-1 surface**: `tools/cli_inventory.py <candidate>` must yield the same command paths,
  aliases and flag names/defaults as `cli-<bin>.json` (defaults compared after HOME pinning).
  Help text bytes are compared too and every difference is listed; differences other than the
  version line are FAILs unless the owner waives them.
- **F-CLI-2 flag semantics (geth)**: for every geth flag that maps into config, run
  `geth <flag> <value> dumpconfig` on both (value = a non-default value of the flag's type
  derived from `cli-source-geth.json`), compare the TOML byte-for-byte. Flags that do not reach
  dumpconfig get a behavioural check in the relevant F-RPC/F-NODE row or are listed.
- **F-CLI-3 deterministic commands**: byte-identical stdout, stderr-independent, and exit code
  on a corpus: `evm run/compile/disasm/statetest/t8n` (cmd/evm/testdata/1..N t8n vectors and
  the W2 programs), `rlpdump` over RLPTests inputs and 1,000 random RLP blobs (incl. invalid),
  `ethkey inspect/signmessage/verifymessage` on fixed keyfiles, `bootnode -genkey/-writeaddress`
  with fixed `-nodekeyhex`, `geth dumpgenesis/init/export/import/dump/db get/db inspect`,
  `abigen` on the ABIs in `accounts/abi/bind/bind_test.go` (generated Go source byte-identical),
  `devp2p key/enrdump/dns sign/to-txt` with fixed keys, `clef gendoc`.
- **F-CLI-4 interactive tools**: `geth console/attach/js` (JS console with web3.js), `puppeth`
  (scripted stdin, compare generated genesis/files), `clef` (scripted UI over stdio, compare
  `account_*` responses and audit log). Behaviour defined by Go's goja/otto JS engines; the
  candidate must run the same `internal/jsre/deps/web3.js`.

### 1.5 JSON-RPC (F-RPC)

**Scope (2026-12-02).**
- **Criterion**: method names and namespaces, and the shape and values of *successful*
  results, for every method the acceptance harness uses. These are the C-COMPAT RPC script
  (§2.2), the W5/W6 load and read sets, the §5 interop harness and the F-QUORUM private-tx
  script.
- **Node level, not a pass criterion**:
  - F-RPC-1 (arity and error texts);
  - error codes and messages in F-RPC-2;
  - debug tracers other than the default struct logger (auditor's inference from "rare debug
    methods"; the lead may overrule);
  - admin/debug conveniences;
  - GraphQL (F-RPC-3; out of scope per PORTING.md).

  F-RPC-2 is kept as a replay, but only its success-path answers for harness-used methods
  decide.

Namespaces and method counts from `inventory/rpc-methods.tsv` (reflection over the registered
types; numbers are methods incl. subscriptions): eth 65 (+4 ethash, +23 qlight-proxy variants,
+4 les-client), net 3, web3 2, debug 48 (+1 les), admin 18 (+1 plugin), miner 6, personal 15,
txpool 3, istanbul 12, clique 8, raft 8, quorumExtension 6, quorumPermission 25, qlight 3,
les 11, vflux 4, consensus (catalyst) 4, ethash 4, plugin@account 2, plugin@helloworld 1,
account (clef) 8, simulation 1, rpc 1 (`rpc_modules`). Subscriptions: eth_subscribe
(newHeads, logs, newPendingTransactions, syncing), admin_peerEvents. GraphQL endpoint `/graphql`
(schema `graphql/schema.go`) when `--graphql`.

- **F-RPC-1 surface**: `bench/rpc_surface.py` calls every method of the enabled namespaces with
  25 null params (never executes: the server rejects arity first) and records (code, message).
  PASS iff identical to Go per engine configuration (raft, clique, IBFT, QBFT), which also
  pins every method's arity text ("too many arguments, want at most N").
- **F-RPC-2 behaviour (record/replay)**: both nodes are initialised with the same genesis and
  import the W4 chain (`geth import`), then `bench/rpc_replay.py` replays a request corpus
  (every method with valid params, plus invalid params, unknown block numbers/hashes, `pending`,
  `latest`, `earliest`, block hash variants, all eth_call/estimateGas override shapes, filter
  lifecycle, eth_getLogs ranges and topic combinations, debug_trace* with every built-in
  tracer (struct logger, callTracer and other JS tracers, prestateTracer, 4byteTracer),
  personal/keystore flows, Quorum methods with a mock PTM, batch requests, malformed JSON,
  HTTP/WS/IPC transports, CORS/vhosts rejections). Responses are compared byte-for-byte after
  JSON canonicalisation. The only fields allowed to differ are listed in
  `bench/rpc_replay_volatile.json` (node id/enode/ports/listen addr in admin_nodeInfo, peer
  counts, `web3_clientVersion` runtime token); this list is fixed now and may not grow.
- **F-RPC-3 GraphQL**: same replay over the GraphQL schema queries.

Vacuous if: the corpus only hits empty chains (all answers null); comparison ignores error
objects; volatile list grows.

### 1.6 Consensus engines (F-CONS)

Strict. The mixed-network rows below are carried out by the §5 harness; this table keeps the
per-engine specifics (voting, transitions, raft membership).

| Engine | Check |
|---|---|
| ethash | BlockchainTests (F-FIX), `geth makecache 0` and `makedag 0` output sha256 equal, PoW verification of the 1.1 fixtures |
| clique | Go `consensus/clique` test vectors; W4 import (clique chain) digests equal; mixed network: 1 Go + 1 Rust signer, period 1 s, 300 s, both heads agree at every height, Go `geth import` accepts the Rust node's export |
| IBFT (istanbul legacy) | mixed 4-validator network, 2 Go + 2 Rust, 300 s under W5 load: all four report the same hash at every height <= min head; validator voting (`istanbul_propose`) adds/removes a validator; one proposer killed -> round change completes; chain exported from a Rust node imports into Go |
| QBFT | as IBFT plus: block-header and contract validator selection, `transitions` (IBFT->QBFT switch block, blockperiod/requesttimeout/emptyblockperiod changes, validator contract switch), blockReward/beneficiary modes |
| raft | mixed 3-node cluster 2 Go + 1 Rust (and 1 Go + 2 Rust): blocks minted by either leader accepted by all; `raft_addPeer`/`raft_removePeer`/learner promotion; leader kill -> new leader; WAL/snapshot restart (stop and restart a Rust node, it rejoins from its own WAL) |

### 1.7 Networking (F-P2P)

Protocols and versions advertised by the oracle: devp2p RLPx v5 (snappy), `eth/66` and `eth/65`
(17 messages each; eth/64 is not offered by this fork), `snap/1`, `les/2,3,4`,
`istanbul/100,99,64` (lengths 22/18/18), `qlight/65`, raft transport (etcd rafthttp over HTTP on
`--raftport`), discovery v4, discovery v5 (`--v5disc`), DNS discovery (EIP-1459 enrtree),
NAT (`--nat none|any|extip|upnp|pmp`), `--netrestrict`, static/trusted nodes,
permissioned-nodes.json and disallowed-nodes.json enforcement.

- **F-P2P-1**: `devp2p rlpx eth-test <candidate enode> cmd/devp2p/internal/ethtest/testdata/chain.rlp genesis.json` — the Go eth conformance suite (eth/65 and eth/66 tests) must give the same per-test result list for the candidate node as for the Go node.
- **F-P2P-2**: `devp2p discv4 test` and `devp2p discv5 test` against the candidate's discovery listener (127.0.0.1): identical result list to Go.
- **F-P2P-3**: mixed networks of §1.6 exercise eth/istanbul/raft wire compatibility; plus a Go
  node syncing (full and snap) a 5,000-block chain from a Rust node and vice versa; les client
  (Go) served by Rust les server and vice versa; qlight client/server both directions.
  - *Scope 2026-12-02*: carried out by §5, the top-level interoperability criterion. The les
    leg is **out of scope** (light client, PORTING.md); qlight stays strict, in §5.
- **F-P2P-4**: DNS discovery: `devp2p dns sign/to-txt` byte-identical; candidate resolves a
  local enrtree (served from files, no network) to the same node set.
  - *Scope 2026-12-02 (auditor's inference, lead may overrule)*: resolving the enrtree is
    strict, since the tree format is wire data. `devp2p dns sign/to-txt` byte identity is node
    level, because devp2p is an auxiliary tool.
- UPnP/NAT-PMP need a gateway that does not exist on this machine: **not testable here** (§4).

### 1.8 On-disk formats (F-DISK)

LevelDB schema (all key prefixes in `core/rawdb/schema.go`, incl. Quorum private-state,
MPS, receipts-with-PS, extension and permission caches), freezer/ancient tables (headers,
hashes, bodies, receipts, diffs; `.cidx/.ridx` index files; snappy), snapshot journal, trie
journal/clean cache file, keystore v3 JSON (scrypt/pbkdf2), nodekey (hex), static-nodes.json,
trusted-nodes.json, permissioned-nodes.json, disallowed-nodes.json, TOML config
(`dumpconfig`/`--config`), raft WAL + snapshots (`raft-wal/`, `raft-snap/`, `quorum-raft-state`
db), plugin settings JSON, `tessera`/`ptm` configuration.

These rows are the unit-level side of §2; §2 is the top-level criterion for Go-produced data.

- **F-DISK-1 interchange**: a datadir written by the candidate (after W4, after W6) is opened
  by the Go oracle and vice versa: `geth export` (byte-identical RLP stream to the oracle's own
  export of the same chain), `geth dump <head>` identical, `geth snapshot verify-state` OK,
  `geth db inspect` same categories and counts. Freezer: a 100,000-block chain (beyond the
  90,000 immutability threshold) is imported by the candidate, then read by Go
  (`db freezer-index`, export) and vice versa.
- **F-DISK-2 keystore**: KeyStoreTests fixtures; keys created by the candidate (`account new`,
  `personal_newAccount`, `ethkey generate`) decrypt with Go and vice versa; JSON field order and
  formatting identical where Go writes it.
- **F-DISK-3 config**: `dumpconfig` output re-read with `--config` by the other binary yields
  identical `dumpconfig`.
- *Scope 2026-12-02 (auditor's inference, lead may overrule)*:
  - F-DISK-2 cross-decryption stays strict (rule 10 data). Keystore JSON field order and
    formatting identity, and `ethkey`, are node level.
  - F-DISK-3 is node level, because config handling is flexible. The candidate must still
    accept the TOML files of the Go datadirs used by §2.

### 1.9 Quorum features (F-QUORUM)

**Scope (2026-12-02).**
- Strict: the PTM request logs (requests to Tessera are wire data), public and private state
  roots, receipts, and the hashes of PMT and inner txs.
- Node level, not a pass criterion: "identical error text" in the rows below, checkpoint log
  line content, and RPC answers other than the success shapes of §1.5.
- Out of scope per PORTING.md: plugins, and therefore multitenancy via the security plugin.

| Feature | Check |
|---|---|
| Private transactions (Tessera HTTP and unix socket via `--ptm.socket`/`--ptm.url`/`PRIVATE_CONFIG`, Constellation, `PRIVATE_CONFIG=ignore`) | `bench/mock_ptm.py` (to be written) implements the Tessera endpoints used by `private/engine/tessera` (`/upcheck`, `/version/api`, `/send`, `/sendsignedtx`, `/storeraw`, `/receive`, `/transaction/{hash}[?isRaw]`, `/transaction/{hash}/isSender|participants|mandatory`, `/groups/resident`, `/partyinfo/keys`) over HTTP and unix socket and logs every request. The same RPC script (eth_sendTransaction with privateFor, eth_sendRawPrivateTransaction, eth_distributePrivateTransaction, private contract deploy + call, eth_getQuorumPayload, eth_getPrivateTransactionByHash/Receipt) is run against Go and candidate. PASS iff the PTM request logs (method, path, body; header set) and all RPC answers are identical and the public and private state roots match |
| Privacy enhancements (PSV / PP, `privacyEnhancementsBlock`) | same harness with privacyFlag 1 and 3, including rejected cases (error text) |
| Privacy marker transactions (`--privacymarker.enable`, `privacyPrecompileBlock`) | same harness; PMT and inner tx hashes and receipts identical |
| Multiple private states (MPS, `geth mpsdbupgrade`, PSI via `--multitenancy`/`eth_getPSI`) | same harness with mock PTM reporting residents groups; `mpsdbupgrade` on a Go datadir then read by Go |
| Permissioning v1 and v2 (`--permissioned`, permission-config.json, contracts in `permission/v*/contract`) | network with the permission contracts deployed from the Go build's bytecode; the 25 quorumPermission methods replayed; node/account admission enforced identically (blocked connections, rejected txs, error text) |
| Contract state extension (quorumExtension) | 2 private parties via mock PTM; extendContract/approve/cancel/status flows; resulting private state identical |
| Plugins (gRPC via hashicorp go-plugin: helloworld, account, security; `--plugins`, verification) | **not testable here**: plugin binaries are downloaded from artifacts.consensys.net and are not in the toolchain (§3) |
| Multitenancy / OAuth scopes | needs the security plugin: **not testable here** |
| qlight client/server | Go qlight server + Rust client and vice versa; client state and RPC answers identical to server's |
| Revert reasons (`--revertreason`) | receipts carry `revertReason` identically (F-RPC-2 corpus includes reverting calls) |
| IBFT->QBFT and other `transitions`, gas-price enablement (`enableGasPriceBlock`), `maxCodeSizeConfig`, `isQuorum` tx rules (gasPrice 0, value transfer to private) | genesis fixtures with these settings, W5-style load spanning the transition block; state roots and receipts identical, rejected txs have identical error text |
| Raft-specific RPC (raft_*), `--raftjoinexisting`, `--raftdnsenable`, `--emitcheckpoints` | in the §1.6 raft cluster; checkpoint log lines are observable output and must match in content |

### 1.10 Other node subsystems (F-NODE)

**Scope (2026-12-02):**
- **out of scope / node level**: GraphQL, ethstats, metrics and expvar names, pprof, the light
  client modes, hardware wallets and smartcards;
- **must work** (a running node needs them; behaviour judged through §2 and §5, not byte
  identity): txpool admission and replacement, mining/sealing, and the full and snap sync
  modes.

GraphQL, ethstats client (`--ethstats` against a local mock ethstats server; messages
compared), metrics (`--metrics`, `/debug/metrics/prometheus`, expvar: same metric names),
pprof endpoints, txpool behaviour (replacement, price bumps, queue limits; `txpool_*`
answers on a fixed injected set), miner (`miner_*`), downloader/sync modes (full, fast, snap,
light), gas price oracle, account backends: keystore (yes), external signer (clef, yes),
USB hardware wallets and smartcards (**not testable here**: no devices).

### 1.11 Non-node tools and bindings (F-TOOLS)

**Scope (2026-12-02): out of scope** (PORTING.md "Auxiliary tools and layers"). This covers
clef, abigen, puppeth, faucet, p2psim, checkpoint-admin, ethkey, rlpdump, abidump and mobile.
- `evm statetest`/`t8n` stay strict through F-FIX-2 and §1.4. The rest of `evm` is node level.
- `bootnode`'s discovery behaviour stays strict through F-P2P-2.

clef (rules engine JS, 4byte db, attestation, audit log), abigen, puppeth, faucet, devp2p,
p2psim (+ `p2p/simulations` REST API), checkpoint-admin (needs a deployed oracle contract on a
local chain), ethkey, rlpdump, bootnode (discv4/v5 behaviour via F-P2P-2), evm (incl. t8n
vectors in `cmd/evm/testdata`), abidump. Checks are F-CLI-3/F-CLI-4 plus per-tool scripted
sessions. **Mobile bindings** (`mobile/`, gomobile for Android/iOS): no Rust equivalent is
implied by "port to Rust" on this machine; listed as an owner decision (§4).

## 2. Backward compatibility: "must be backward compatible with existing blockchain data produced by the Go version"

Scope (PORTING.md rule 10): everything under `--datadir` that a Go node writes —
`geth/chaindata` (every LevelDB key schema incl. legacy encodings Go still reads),
`chaindata/ancient` (freezer), snapshot + journal, trie clean-cache journal (`geth/triecache`),
Quorum private state (private roots, MPS/PSI metadata, private receipts, account extra data,
privacy metadata), `quorum-raft-state`, `raft-wal`, `raft-snap`, `geth/nodes`, `geth/nodekey`,
`keystore`, `geth/transactions.rlp`, `static-nodes.json` & friends, `LOCK`, unclean-shutdown
markers — plus roll-back: data written by Rust must stay readable and extensible by Go.

### 2.1 The datadir corpus (C-DATA)

Built only with the Go oracle binaries driving real nodes, by `compat/make_datadirs.py`.
Nothing opens a datadir between the Go node's stop and the archive; the invariants below are
asserted afterwards on a throw-away extracted copy (`db inspect`, `db get`, and a static Go start
that reads the head, private state and txpool), and the build fails if any does not hold;
each is archived as `scratch/auditor/datadirs/<id>.tar.gz` (sha256 in `compat/ARCHIVES.sha256`,
the build facts and flags in `compat/specs/<id>.json`). All use chainId 2026, `isQuorum`,
the bench genesis family, node-0 as validator/signer, and a keystore (`geth account import`,
standard scrypt) holding node-0 and node-1. Raft datadirs are produced by the loopback-patched
oracle (BASELINE.md); its on-disk output is the oracle's.

| Id | Content | Anti-vacuity invariant asserted at build time |
|---|---|---|
| D1-clique-freezer | clique; 100,000 blocks (~400k txs: transfers, contract creations, storage writes, logs, failed txs) imported with `geth import`, then live sealing ≥150 s with `--immutabilitythreshold 90000` so the freezer runs (Quorum's default threshold is 3,162,240 blocks, so without the flag a Quorum datadir of this size has no ancients) | Go reopens at the build head (> 100,000); freezer holds > 10,000 blocks (item count `F` from `ancient/headers.cidx`); the RPC heights include 10, F/2, F−1 (last frozen), F (first in LevelDB), F+1 |
| D2-qbft-full-snap | single QBFT validator, default gcmode=full and snapshot on, 600 W5 txs, then idle sealing to the head floor | Go reopens at the build head, head ≥ 140 (past the 128-block in-memory trie window and the 128-layer snapshot diff stack) |
| D3-ibft | single IBFT validator, 600 txs | as D2 |
| D4-raft | single raft node, 1,200 txs | `raft-snap/*.snap` exists (snapshotPeriod 250), `raft-wal/*.wal`, `quorum-raft-state/`; head ≥ 140 |
| D5-private-pe | QBFT + mock Tessera (`compat/mock_ptm.py`, store shipped in the archive), `privacyEnhancementsBlock: 0`; private contracts deployed with privacyFlag 0, 1 (PP), 3 (PSV) and called 3× each | every private tx receipt status 1; each contract has code and its counter slot for node-1 = 3 on a Go reopen |
| D6-mps | as D5 with `isMPS: true`, two resident groups PS1/PS2; contracts private to both / PS1 only / PS2 only; every RPC names a PSI (`?PSI=`; an MPS node has no default `private` PSI) | each contract present with slot = 3 in the PSIs that are parties and **absent** (`eth_getCode` = `0x`) in the other |
| D7-qbft-archive | as D2 with `--gcmode archive` | as D2; recorded answers for state at every height (latest, H/2, 1) are results, not errors |
| D8-qbft-nosnap | as D2 with `--snapshot=false` (every state read goes through the trie) | as D2 |
| D9-qbft-unclean | `--snapshot=false`; session 1: 600 txs at 4 tx/s, clean stop past head 140; session 2: 600 more txs at 50 tx/s, `kill -9` during the load | `unclean-shutdown` marker present; Go repairs to the last persisted trie at a head `h` with 140 ≤ h ≤ head before the kill |
| D9b-qbft-unclean-snap | as D9 with the default snapshot on | marker present; Go rewinds *below* session 1's clean head: when the head state is missing, Go calls `SetHeadBeyondRoot(head, snapshotDiskRoot)` (`core/blockchain.go:317-319`), and the snapshot disk layer only advances once the bottom diff layer exceeds 4 MiB (`aggregatorMemoryLimit`, `core/state/snapshot/snapshot.go:469`), which a chain this small never reaches. Observed: "Enabling snapshot recovery chainhead=2 diskbase=3", head 2 after recovery. D9b checks that the candidate reproduces that rewind exactly; the content-volume rules of phase A do not apply to it (D9 carries the content) |
| D10-keystore-txjournal | clique, the 3,000-block W4 chain imported (history, not genesis-only), non-sealing node, 2 keystore accounts, local txs: 3 pending + 1 queued (nonce gap) in `transactions.rlp` | txpool_status 3/1 before the stop **and again after a Go restart** (journal reloaded); head ≥ 3,000 |

### 2.2 Checks per datadir (C-COMPAT), `compat/check.py --id <id> --candidate <dir>`

Each phase runs on a fresh copy extracted from the archive (archive sha256 verified first),
with the flags recorded in the spec, a fresh process (so nothing is served from memory), and
the mock PTM restarted on the archived store for private datadirs.

| Phase | What | PASS iff |
|---|---|---|
| A | Go oracle, static (no block production): fixed RPC script `rpc_script()` | equals the committed `compat/expected/<id>.json` (oracle determinism). When recording, the answers must pass `expected_problems()`: no error for engine and private methods, block/tx/receipt/log reads or `latest` state; on D7 no error at any height; ≥ 50 non-empty results. The per-method error tally is stored with the answers |
| B (dbversion) | `DatabaseVersion` is read by Go on a separate copy before the candidate's first open | |
| B | candidate on a copy, same flags, static, **no migration/import step**; this is the first process to open that copy | same head; every answer identical to A (canonical JSON, errors included); clean stop; `DatabaseVersion` key unchanged |
| B′ | candidate on a copy with `geth/triecache` removed | identical to A (state not served from a loaded clean cache) |
| C | candidate with block production on (sealing / raft minting): ≥ 10 new blocks with txs from the keystore account via `personal_sendTransaction` (+ private calls on D5/D6) | head grew by ≥ 10 (raft ≥ 5); **every** tx sent in the phase has a receipt with status 1 (empty blocks alone do not pass); D10: all four journal txs mined; clean stop (exit 0). Phase E applies the same receipt rule |
| C2 | candidate restarted static on that copy: RPC script over all heights incl. new | (recorded) |
| D | Go oracle on the candidate-written copy: `geth snapshot verify-state` (if the datadir has a snapshot), `geth snapshot traverse-state` (walks the whole head state trie), then static start + RPC script | both commands exit 0; head = candidate's head; answers identical to C2 |
| D-reexec | Go exports the candidate's new blocks (h0+1..h1) from that copy and `geth import`s them into a fresh copy of the Go archive (PTM on the candidate-extended store) | import exits 0 and block h1 there has the same hash and stateRoot as the candidate's block h1, and (private datadirs) the same `eth_storageRoot` and counter slot of every private contract in every PSI at h1 — the block hash does not cover private state (Go re-executes every candidate block, public and private) |
| E | Go oracle, block production on the same copy | ≥ 5 more blocks (roll-back keeps working) |

The RPC script covers: `eth_blockNumber`; for heights {0, 1, 2, H/4, H/2, 3H/4, H−1, H} (+
freezer heights F/2, F−1, F, F+1 on D1 (F = frozen count of the archive) and H−90,000±1 (where a
reopened node's freezer puts the boundary within seconds of start; which store answers is not
observable over RPC, so these heights test that both stores are read, not where the split is), + up to 6 evenly spaced heights that carry transactions
when H ≤ 5,000, found by an unrecorded scan): block by number (full txs) and by hash, header,
tx count; up to 10 txs per block by hash and their receipts; `eth_getLogs` by address, by
topic, unfiltered (over the whole chain when H ≤ 5,000; on D1 over [F−300, F+300] and the
newest 1,000 blocks); raft datadirs wait (unrecorded) until a leader is elected;
balance/nonce of 7 accounts, code, storage and `eth_call` of the fixed contracts, and
`eth_getProof` (account + storage) at `latest`, H/2 and 1 — on full-gcmode datadirs the old
heights must give the same "missing trie node" error as Go, on archive they must succeed;
`debug_traceTransaction` of a mid-chain tx (re-executes from disk state); engine status
(`clique_getSigners/getSnapshot`, `istanbul_getValidators/getSnapshot/isValidator/nodeAddress/status`,
`raft_role/leader/cluster/getRaftId`); `txpool_status/content` (journal reload), `eth_accounts`,
`personal_listAccounts` (keystore); `admin_nodeInfo` id/enode key/protocols (nodekey); for
private datadirs, per PSI (`?PSI=PS1|PS2` on MPS): `eth_getPSI`, private tx by hash and receipt,
`eth_getQuorumPayload`, `eth_getContractPrivacyMetadata`, private `eth_getCode/getStorageAt/
eth_call/eth_storageRoot`.

Controls (CRITERIA 0.3), re-run whenever `compat/` changes: the Go oracle as candidate must
PASS every datadir; these candidates must FAIL: `bench/stub` (exits at once),
`compat/mutants/fresh-db` (real Go geth that moves the Go-written chaindata aside and starts a
fresh chain from the same genesis: it starts, answers, extends and is re-read by Go, so only
phase B/B′ can catch it) and, on D5/D6, `compat/mutants/no-ptm` (real Go geth without its
private transaction manager).

The criterion passes iff C-COMPAT passes on all eleven datadirs (D1–D10 and D9b). Running Rust on raft datadirs
binds rafthttp on 0.0.0.0, as Go does.

The lead decided on 2026-12-02 that:
- the Rust node binds the raft transport like Go;
- the compat and bench harnesses may run raft workloads with the **unmodified** Go oracle on
  its default bind (0.0.0.0) on this machine.

The loopback-patched oracle (`gobin-raftlo/geth`) is no longer required. Results already
recorded with it stay valid as recorded.

### 2.3 What would make these checks vacuous, and the guard

| Vacuity | Guard |
|---|---|
| datadir with only genesis / few blocks | head floor 140 on every produced chain, D10 carries 3,000 imported blocks, D1 > 100,000 with > 10,000 frozen; all asserted by a Go reopen of the archived copy |
| ancient/LevelDB boundary never crossed by the queries | D1 heights F−1, F, F+1 derived from the freezer item count of the archive |
| a self-consistent but wrong state root written by the candidate (Go reads it back as stored, so D's script and `traverse-state` agree) | D-reexec: Go re-executes the candidate's blocks from the Go archive and must reach the same block hash |
| errors compare equal, so a script that mostly returns errors "passes" | `expected_problems()` when recording; the error tally per method is part of the expected file |
| the harness opens (and recovers) the datadir with Go before the candidate sees it | build archives before any reopen; invariants run on an extracted copy; `DatabaseVersion` read from a separate copy; copy B is opened first by the candidate |
| D9 recovery rewinds to (near) genesis, leaving nothing to compare | D9 runs without the snapshot, so Go repairs to the last persisted trie (asserted ≥ 140); the snapshot rewind is isolated in D9b, where the rewind target itself is the thing compared |
| answers served from caches loaded at start, never from LevelDB | every phase is a fresh process; B′ deletes the clean-cache journal; old-height reads and `eth_getProof` need trie nodes from disk; D8 has no snapshot so even head reads use the trie |
| snapshot layer hides a broken trie reader (or the reverse) | D8 (no snapshot) and `eth_getProof` (trie only) vs D2 (snapshot); phase D runs Go's `traverse-state` over the Rust-written trie |
| pruned state hides a trie bug (full gcmode answers "missing trie node" for everything old) | D7 archive datadir: all old-height queries must succeed; on full-gcmode datadirs the error text itself is compared |
| candidate "migrates" the DB on open and then reads its own format | phase B checks `DatabaseVersion` unchanged and phase D/E require Go to read and extend the result; a rewrite into a Go-unreadable format fails D |
| private state never exercised (PTM down → empty private answers on both sides) | private receipts status 1 and counter slot = 3 asserted on a Go reopen; private methods may not return errors in the expected file; on MPS, absence in the non-party PSI is asserted; the mock PTM logs every request |
| Go's own answers non-deterministic so "equal to Go" is unstable | phase A is compared to the committed expected file on every run; an oracle mismatch invalidates the run |
| unclean shutdown recovery differs but heads happen to match | D9 phase B compares the full answer set after Go's/Rust's own recovery on identical copies |
| tx journal ignored | D10: Go restart shows 3 pending + 1 queued at build time; the expected `txpool_content` lists them; phase C must mine the pending ones |
| candidate only reads, never writes Go-compatible data | phases C/D/E: Go re-reads and extends what Rust wrote |

## 3. Footprint: "cpu/mem footprint should be cut in half"

> **Deferred by the owner, 2026-12-02.** Owner's words: 'Blocking "CPU and memory at most half
> of Go" -> we can relax this for now'. This criterion does not gate the goal at present. It is
> deferred, not dropped: its text and method below stay as written, and its verdict is
> "deferred by the owner" until the owner reinstates it. Earlier the same day the owner also
> decided that the footprint verdict will be measured on a Kubernetes (AKS) cluster after the Rust
> node is deployed there ('For the load test wait until you deploy to Aks to test'), not on the
> shared Mac; local Mac numbers are "indicative" only. §3.5 records the container method that
> was prepared for that, also deferred.

### 3.1 Metric

For each process of a workload: **peak RSS** = `maximum resident set size` and **CPU** =
`user + sys` seconds, both from `/usr/bin/time -l -o <file>` (macOS, the process is the direct
child of `time`; long-running nodes are stopped with SIGINT sent to the node process, not to
`time`, so the rusage is the node's own). `peak memory footprint` and wall time are recorded
but not judged. Multi-process workloads: CPU = sum over processes; RSS judged both as the sum
of per-process peaks and as the largest single-process peak.

Machine: macOS 15 (Darwin 24.6.0), Intel Xeon E-2176M 6 cores / 12 threads, 32 GB, native,
no Docker. Go: oracle binaries as built, no `GOGC`, `GOMEMLIMIT`, `GODEBUG`, `GOMAXPROCS` in
the environment (the harness scrubs them). Candidate: `cargo build --release`, no env
tuning. Both run by the same harness with the same flags and inputs.

### 3.2 Workloads

Each workload is `bench/run.py --workload <id> --bin LABEL=DIR [--bin LABEL=DIR ...] --runs N` (several `--bin` are run interleaved); inputs are under
`bench/inputs/` (small, checked in) or in `scratch/auditor/inputs/` with the sha256 recorded
in `bench/inputs/MANIFEST.sha256`. Minimum work: every workload is sized so that the oracle
uses at least 3 CPU-seconds per run (so the 10 ms resolution of `time` is below 0.5 %), except
W3, whose idle CPU is the quantity of interest.

| Id | Workload | Functional digest (must equal the oracle's) |
|---|---|---|
| W1 | `evm statetest <file>`, one process per file, over the fixed list `bench/inputs/w1-files.txt` (181 GeneralStateTests files, 13,567 subtests, chosen once from a sweep of all 2,492 files: every file with Go CPU >= 0.4 s except two single-precompile outliers, plus a seeded sample of 150; see the file header). The files are run as copies whose expected post-state root is replaced by ff..ff (`bench/gen_w1_mutated.py`), so that `evm` prints `post state root mismatch: got <computed root>` for every subtest: the plain-mode output then carries every computed root and a binary that prints `pass` without executing cannot match it. EVM work is unchanged | per file: sorted (name, fork, pass, error) list, i.e. every computed post-state root; plus the F-FIX-2 untimed `--json` stateRoot/trace check |
| W2a | `evm --codefile cpu.hex --gas … run`: bytecode loop (keccak, mul/add/mod, sload/sstore on a few slots) | stdout (return data = accumulator), gas used from `--statdump` |
| W2b | `evm --codefile mem.hex --gas … run`: expands memory to 256 MiB, writes every word, returns keccak of the whole memory | stdout (return data), gas used |
| W3-<engine> | `geth init` then an idle single node for 120 s; engines: clique (period 1 s, signer unlocked), ibft (single validator, blockperiod 1 s), qbft (single validator, blockperiod 1 s), raft (single node, no blocks without txs) | genesis hash; head height within [0.8·D−5, 1.05·D+2] for D = 120 s at 1 block/s (exactly 0 for raft); the candidate's own `geth export 1 <head>` imported by the Go oracle into a fresh datadir, reaching the candidate's head hash (Go re-verifies every seal and header) |
| W4 | `geth import` of `chain-w4.gen.rlp` (clique, 3,000 blocks, 12,003 txs: value transfers, contract deployments, storage writes, log-emitting calls, out-of-gas failures) into a fresh `geth init` datadir. The chain is generated deterministically by `bench/gen/main.go` with the Go library (core.GenerateChain + clique sealing) and validated by the Go binary: `geth import` then `geth export 1 3000` reproduces the file byte-for-byte (sha256 9f3c6253…) | candidate's `geth export 1 3000` byte-identical to the input; Go `geth dump 3000` run on the candidate's datadir byte-identical to the dump of Go's own import |
| W5 | single QBFT validator (blockperiod 1 s) + `bench/load.py`: 6,000 presigned raw txs from 10 senders at 50 tx/s via eth_sendRawTransaction, concurrently 20 eth_call/s and 5 eth_getLogs/s; then wait until all mined | per-tx receipt (status, gasUsed, contractAddress, logs without block fields), final state root, answers to a fixed post-load read set; mid-load reads: zero JSON-RPC errors |
| W6-qbft / W6-raft | 4-node network on 127.0.0.1 (QBFT 4 validators blockperiod 1 s; raft 4 nodes), W5 load spread over the 4 nodes' RPC endpoints, 6,000 txs at 50 tx/s (120 s) then all txs mined | as W5 on every node + all nodes report the same hash at every height. W6-raft: raft credits the ethash block reward to the minter (`raft/minter.go:344`) and the number of blocks depends on timing, so the state root is excluded from the raft digest and replaced by the storage roots (`eth_getProof` storageHash) of the two fixed contracts; balances of the minter are not compared (see §4) |

The Rust node may use different command-line flags or config for the same workload, since
flags are node level. The workload, its inputs, the functional digest and the network
constraints below stay identical, and the flags used are recorded with every result.

Network constraints for node workloads: `--nodiscover --nat none --ipcdisable`, HTTP on
127.0.0.1 with random high ports, p2p `ListenAddr` set to 127.0.0.1 through a TOML config
(`--port` alone listens on all interfaces), `PRIVATE_CONFIG=ignore`. **Raft** binds its
rafthttp listener to `0.0.0.0:<raftport>` hard-coded (`raft/handler.go:630`).
- Since 2026-12-02 (lead's decision), raft workloads may run the unmodified oracle on that
  bind, and the Rust node binds the same way.
- The W3-raft/W6-raft baselines recorded with the loopback-patched `gobin-raftlo` stay as
  recorded.
- A footprint verdict compares the candidate against the oracle under the same bind condition:
  both on 0.0.0.0 (the default), or both loopback-patched.

### 3.3 Decision rule and noise

1. Measure Go and candidate in the same session on a quiet machine, interleaved
   (G, R, G, R, …), at least 5 runs each. Before every run the harness records the 1-minute
   load average and the top CPU consumers; a run started with load average above 2.0 or with
   any other process above 50 % CPU is discarded and repeated (the record stays in the file,
   flagged). The stored `baseline-go.json` is a reference for drift detection only; it is
   never the denominator of a pass decision.
2. Go noise gate: if Go's own spread (max/min) exceeds 1.15 for CPU or 1.10 for RSS in a
   session, the session is invalid (neither pass nor fail) and is repeated. Go's peak RSS
   depends on GC timing (W2b varied 0.87–1.09 GB between runs in the reference session). If
   the RSS gate fails for a workload in three consecutive quiet sessions, the RSS gate is
   waived for that workload and the strict rule below decides alone; this cannot help the
   candidate, because the strict rule compares against Go's smallest RSS.
3. **PASS** for a workload and metric iff `max(candidate runs) <= 0.50 × min(Go runs)`, i.e.
   the worst candidate run beats half of the best Go run. If only
   `median(candidate) <= 0.50 × median(Go)` holds, the result is **inconclusive**: run 10 more
   interleaved pairs; if the strict rule still fails on the 15+15 set, it is a FAIL.
4. The port passes footprint iff every workload (W1, W2a, W2b, W3 ×4 engines, W4, W5, W6 ×2)
   passes both metrics (and, for W6, both RSS aggregations), with every run's functional digest
   equal to the oracle's. A workload that cannot be run on the candidate is a FAIL, not a
   skip.
5. All raw records are committed under `acceptance/results/<date>-<candidate-commit>/`.
6. **Retired instructions** (from `/usr/bin/time -l`) are recorded per run and shown next to
   CPU time. They do **not** decide the verdict, which stays on user+sys CPU seconds and peak
   RSS as owned by the criterion. (Acceptance owner decision, 2026-12-02.)
   - Instructions are stable under load. That makes them useful as an indicator on the shared
     machine, and for the workers' optimisation loop.
   - They are not CPU time, though. The criterion is about the CPU a node costs its operator,
     and the two differ by the instructions-per-cycle ratio. That ratio differs between Go and
     Rust: GC, memory stalls, the work done by parallel threads, syscalls and spinning all
     change it.
   - A candidate could halve instructions without halving cycles, or the other way round.
   - Using instructions as a stand-in for the verdict would therefore change what is
     measured, not only the noise. Under load, the instruction ratio is reported as
     "indicative" and never as PASS.

### 3.5 Container (AKS) mode — prepared, deferred with §3

Written 2026-12-02 (audit 5) for the cluster measurement the owner asked for; not validated
end to end and not in force while §3 is deferred. Implementation: `k8s/` (images, manifests,
`bench/` hub, meter, driver, collector; `compose.yaml` runs the same images locally).

1. **Placement.** Go and Rust node pods have identical resource requests (CPU request, no CPU
   limit, because a CFS quota would shape the CPU time measured; memory request = limit), run
   on one dedicated node pool (label + taint, parameters `NODE_SELECTOR`, `TOLERATION`) of one
   VM size, preferably one node pod per VM (`ANTI_AFFINITY=required`). Only one
   implementation's network is active at a time.
2. **Workloads** (driven from a Job pod, digests compared with Go's as in §3.2): K-W4 block
   import of the W4 chain; K-NET-clique/ibft/qbft, 4 validators under the W5/W6 load; K-SYNC,
   full sync of the W4 chain from a Go source; K-RPC, a fixed, seeded read set (blocks, receipts,
   historical balances and calls, logs, storage) at a fixed open-loop rate. Raft when wired.
3. **Readings**, per node container, over the window the driver opens and closes, by a meter
   sidecar that shares the pod's PID namespace and reads the node container's cgroup v2 through
   /proc/<pid>/root (its own usage is in its own cgroup):
   - CPU = `cpu.stat usage_usec` (end − start); `nr_throttled` must stay 0;
   - **memory verdict figure = peak of `memory.stat` anon + kernel**, sampled at 5 Hz. Reason:
     `memory.current` and `memory.peak` include the page cache filled by chain-database I/O,
     which is reclaimable and depends on the I/O pattern and the node's free memory, and can
     push the Go/Rust ratio toward 1.0 whatever the heaps are. The page cache (`memory.stat
     file`), the working set (current − inactive_file), `memory.current`, `memory.peak` and the
     geth process's VmHWM (peak RSS, as `/usr/bin/time` reports on the Mac) are recorded in
     every run as information.
4. **Rule.** At least 5 interleaved pairs (pair k: Go first if k is even). A run is invalid on
   an error, an OOM kill, any CPU throttling or a pod restart; a Rust digest that differs from
   Go's is a FAIL. Go noise gate 1.15 (CPU) / 1.10 (memory) as §3.3. PASS for a metric iff
   max(Rust) ≤ 0.50 × min(Go); K-NET is judged on the sum over the 4 nodes and on the largest
   node.
5. **Unknowns left as parameters**: registry, namespace, node pool and VM size, storage class,
   the consensus and GoQuorum version of any existing network.

## 4. Known weaknesses of these criteria (to be closed or accepted by the owner)

- F-UNIT is partly manual (vector identity is sampled, not proven).
- F-CLI-1 and F-RPC-1 only prove the surface (names, arity, defaults); behaviour comes from
  F-CLI-2/3 and F-RPC-2, whose corpora still have to be written. Until they exist those rows
  cannot be marked "yes".
- The footprint workloads W1–W6 never touch private state or a PTM; footprint of the
  privacy path is not measured unless a W7 with the mock PTM is added.
- W3 idle CPU for raft is tiny (no blocks without txs); the 0.5 ratio there is dominated by
  runtime housekeeping (Go GC/timers).
- W4/W5/W6 digests deliberately exclude block hashes of live consensus runs (timestamps make
  them differ between two Go runs); equivalence of live-produced blocks is instead established
  by Go importing the candidate's chain.
- Plugins (gRPC), multitenancy/OAuth, USB wallets/smartcards, UPnP/NAT-PMP, ethstats against a
  real server, and gomobile bindings cannot be exercised on this machine as provisioned.
- The machine is shared with build agents; footprint decisions must be taken only under 3.3.1.
- W3 CPU for every engine is below 1 s per 120 s run (0.4–0.7 s for Go), so the 10 ms clock
  resolution is 1.5–2.5 % of it and the ratio is dominated by runtime housekeeping.
- W6-raft compares contract storage roots, receipts and block-hash agreement but not the full
  state root (block rewards depend on how many blocks raft minted); an error confined to
  minter-balance accounting would only be caught by C-COMPAT D-reexec on D4 (Go re-executes
  the candidate's raft blocks there and the root is compared).
- W5/W6 mid-load reads (eth_call, eth_getLogs) are only counted for JSON-RPC errors; their
  values are not compared (they race with block production). The post-load read set is.
- C-COMPAT on full-gcmode datadirs: state at H/2 is pruned and both sides answer
  "missing trie node"; the error text is compared, but historic-state correctness comes from
  D7 (archive) only. D2/D3/D8 history before the 128-block window is read only via blocks,
  receipts, logs and the genesis state.
- C-COMPAT private datadirs use the mock PTM, not Tessera; a Rust PTM client that only works
  with the mock's interpretation of an endpoint would pass. The mock follows the Go client's
  request shapes (`private/engine/tessera`), not Tessera's server code.
- C-COMPAT has no permissioned-network datadir (`permission-config.json`, permission contracts),
  no multitenancy datadir, and no legacy-encoding datadir from an older Go release (only
  24.4.1-written data); PORTING rule 10 names legacy encodings, so those rows remain open.
- The `no-ptm` control fails at node start (Go refuses to start with privacy enhancements and
  no PTM); no mutant yet demonstrates that a node which starts but serves *wrong* private state
  is caught at the answer level. The guard is the private answers themselves (non-error
  results with counter = 3 in the expected files, compared verbatim).
- C-COMPAT checks one datadir per scenario, built once; Go's build-time nondeterminism
  (timestamps, which txs share a block) is frozen into the archive, so it does not affect the
  comparison, but a candidate bug that depends on block shape could be missed.
- The footprint stub controls (0.3) have been run for W1 (3 files), W2a and W2b only; W3–W6
  against `bench/stub` have not been run. Go vs Go was run on W2a only.
- C-COMPAT corpus gaps against PORTING rule 10: no datadir with a populated `geth/nodes`
  (discovery DB; all nodes run `--nodiscover`), no trusted/permissioned/disallowed-nodes
  files, no full TOML config (only `[Node.P2P]`), no `permission-config.json`, no PMT chain.
- The archives live only in `scratch/auditor/datadirs/`; `compat/expected/*.json` are bound to
  those exact archives (sha256 in `ARCHIVES.sha256`). Rebuilding a datadir changes its sha and
  requires re-recording its expected file (before any Rust result is judged against it).
- ~~Raft C-COMPAT rows for the candidate need the 0.0.0.0 rafthttp bind (Go behaviour) to be
  approved, or a loopback-patched candidate equivalent to `gobin-raftlo`.~~ Closed 2026-12-02:
  the lead approved the 0.0.0.0 bind for both the oracle and the candidate (§2.2, §3.2).
- Node-level items (§0 scope revision) are no longer pass criteria. They remain listed so that
  a later owner decision can restore them without re-deriving the inventory.
- §5 needs harness code that does not exist yet:
  - `interop/run.py`;
  - a two-key, two-instance mode of `compat/mock_ptm.py`;
  - a per-height digest collector.

  Until they exist, every §5 row is open. The design below was fixed before any Rust node
  existed.

## 5. Interoperability: Go and Rust nodes in one network (top-level criterion, added 2026-12-02)

Owner's clarification: "functioning the same is at the blockchain protocol level". The
strongest protocol-level test is a network in which Go and Rust nodes run together, and
neither side can tell the other apart. This criterion is separate from §1–§3 and must pass on
its own. It subsumes the mixed-network rows of §1.6 and F-P2P-3.

### 5.1 Harness (`interop/run.py`, to be written; same constraints as §3.2)

- Everything runs on 127.0.0.1: random high ports, `--nodiscover`, static peers given through
  `static-nodes.json`, and p2p `ListenAddr` 127.0.0.1 via TOML.
- Raft uses the default 0.0.0.0 rafthttp bind on both binaries (lead's decision of
  2026-12-02).
- Every process is started by the harness, its PID recorded, and it is killed at the end
  (including on failure).
- Nodes:
  - Go nodes run the oracle `gobin/geth`;
  - Rust nodes run the candidate `geth`;
  - each node gets its own datadir, created by its own binary with `geth init` from the same
    genesis (both must give the same genesis hash; otherwise FAIL before start).
- Load: `bench/load.py`, a W5-style stream of presigned raw txs (transfers, contract deploys,
  storage writes, log-emitting calls, failing calls). The txs are spread round-robin over
  **all** nodes' RPC, so every node's txpool and miner/proposer sees txs. The rate is 20 tx/s
  for 600 s (300 s for I-RAFT and I-QLIGHT), then the harness waits until every tx is mined.
- **Per-height digest collector.** After the run, for every height h ≤ min(head), each node is
  asked over JSON-RPC (method names and success shapes are a criterion here, §1.5) for:
  - `eth_getBlockByNumber(h,false)`: hash, parentHash, stateRoot, receiptsRoot,
    transactionsRoot, logsBloom, extraData, miner;
  - `eth_getTransactionReceipt` for every tx: status, cumulativeGasUsed, gasUsed, logs,
    contractAddress;
  - for private txs, also the private receipt, and `eth_getStorageAt` on the private contract.

  The digest is sha256 over the sorted canonical JSON per height. Engine-specific seal fields
  (committed seals, raft signature) are inside `extraData` and the hash, so they are covered.
- Network sizes stay small: the machine is shared, and §3 footprint runs must not overlap
  these.

### 5.2 Checks (all must pass; one run each, plus a repeat with Go/Rust roles swapped)

| Id | Setup | PASS iff |
|---|---|---|
| I-CLIQUE | 2 Go + 2 Rust signers, period 1 s, in-turn and out-of-turn signing; one `clique_propose` vote cast from a Rust node to add a fifth (Go) signer | every node reports the same hash, state root and receipts at every height ≤ min head; ≥ 100 blocks sealed by **each** implementation (about 300 expected per implementation at period 1 s over 600 s); the vote takes effect at the same block on all nodes |
| I-IBFT | 2 Go + 2 Rust validators (legacy istanbul), blockperiod 1 s; then stop one Go proposer for 30 s and restart it | as I-CLIQUE; blocks proposed by both implementations; the round change after the stop completes and the network continues with 3 of 4; the restarted node catches up to the same hashes |
| I-QBFT | as I-IBFT with QBFT; plus a genesis `transitions` entry that switches IBFT→QBFT at block 30 and changes blockperiod at block 60; a second run with a validator contract | as I-IBFT across both transition blocks; the validator set read from the contract is the same on all nodes |
| I-RAFT | 3-node cluster, 2 Go + 1 Rust, then 1 Go + 2 Rust; `raft_addPeer` of a fourth node (other implementation) as learner, then promotion; kill the leader | blocks minted by either implementation's leader are applied by all; after the leader kill a new leader (any implementation) mints; same hash, state root and receipts at every height (all nodes apply the same blocks, so the W6-raft exclusion does not apply here) |
| I-SYNC-FULL | chain A: a single Rust QBFT validator (blockperiod 1 s, empty blocks allowed) under W5 load until ≥ 3,000 blocks, then frozen; a fresh Go node full-syncs it from that Rust node alone. Chain B: the same procedure with a Go validator and a fresh Rust node. Also the I-QBFT mixed chain (≈ 600 blocks) synced by one fresh node of each implementation from peers of the other implementation only | the syncing node reaches the same head hash; `eth_getBlockByNumber`/receipts equal at every height; the Go node's `geth snapshot verify-state` on its synced datadir succeeds |
| I-SYNC-SNAP | as I-SYNC-FULL with `--syncmode snap` (served over `snap/1`) | same head; the state at head dumps identically (`geth dump` by Go on both datadirs) |
| I-PRIV | QBFT 1 Go + 1 Rust validator, each with its own mock PTM instance (own key; the two instances share one locked store, which plays the part of Tessera's party-to-party push); `privacyEnhancementsBlock` and `privacyPrecompileBlock` active; private contract deployed from the Go node `privateFor` the Rust node's key, called from the Rust node `privateFor` the Go key; PSV/PP flags 1 and 3; one PMT pair (`--privacymarker.enable`); a third Go node that is *not* a party | public state roots equal at every height on all three nodes; the private state root and private receipts of each party are equal between the Go and Rust party; the non-party has the empty private state for that contract; both PTM request logs contain the same request sequence for the mirrored operations (wire data) |
| I-MPS | as I-PRIV with `--multitenancy` and two PSIs per node (mock PTM `--groups`) | per-PSI private roots equal between Go and Rust nodes for the same PSI |
| I-QLIGHT | Go qlight server + Rust qlight client, and the reverse | the client follows the server's head; private state for the client's PSI equal |

### 5.3 What would make these vacuous, and the guard

- A network in which only one implementation ever seals or proposes. Guard: the sealed-block
  count per implementation (miner/extraData signer) must be ≥ 100 in the clique, IBFT and QBFT
  rows. In the raft rows, each implementation must hold ≥ 1 leadership term in which it mints
  ≥ 20 blocks.
- Empty blocks only. Guard: every tx sent has a status-1 receipt (or the expected status 0 for
  the deliberately failing calls), and ≥ 50 % of the blocks hold txs.
- One side running in a mode where it accepts blocks without validation. Guard: a negative
  control run (`interop/controls/`). A Rust node is fed a block with a wrong state root
  through a third, deliberately broken Go peer built with `-overlay`. It must reject the block
  and not advance, as a Go node does.
- Comparing nodes that never peered. Guard: `admin_peers` on every node lists the
  other-implementation peers, and the sync rows use peer sets that contain only the other
  implementation.


### 5.4 Harness as built (audit 2, 2026-12-02; fixed before any candidate result)

`interop/run.py` implements §5.1–5.3. The deviations below were fixed before any Rust node ran, and each has a reason. The Go+Go controls in `interop/controls/` pass with these rules, and the negative controls fail.

- **Load.** The load is the 6,000 presigned W5 txs (`txs-w5.jsonl`), paced evenly over the
  run (10 tx/s at 600 s). It is not 20 tx/s, because the presigned set has 6,000 txs and every
  sender's nonce sequence is fixed. Each sender uses one node, and senders are spread over all
  nodes. If that node is stopped, the sender fails over to another node.
- **Per-height comparison** is done field by field on the JSON, not as a sha256 digest. The
  fields are the block (all `eth_getBlockByNumber` fields) and every receipt. This is stricter,
  and it reports the first differing height and fields.
  - Istanbul `extraData` is left out of the comparison (IBFT, QBFT). The committed seals in it
    differ per node by design: each node stores the seals it collected, and they are not part
    of the hash. The Go+Go control fails without this exclusion.
  - Every header is instead re-hashed from its JSON by Go code (`tools/headertool`), and its
    sealer is recovered with Go's own `Author`.
- **Sealed-blocks guard.** At least `100·duration/600` blocks are sealed per implementation
  (100 at 600 s) in the clique, IBFT and QBFT rows. In I-PRIV and I-MPS, which have one
  validator per side, the minimum is 20 blocks per side. Raft blocks are attributed by the raft
  id in the seal. The raft minter signs the header before the roots are set, and receivers do
  not verify that signature, so `ecrecover` cannot attribute raft blocks. The raft guard is at
  least 20 blocks minted per side, after leader kills that continue (at most 8) until both
  sides have led.
- **I-IBFT round change.** With proposer n0 stopped for 30 s, at least 4 blocks must be produced
  in that window. Under round-robin, a 4-validator network must complete a round change for
  every block that n0 would have proposed. The Go+Go control produced 8 blocks; 10 would be
  flaky.
- **I-QBFT** is split into two rows:
  - I-QBFT: IBFT genesis, QBFT from block 30, blockperiod 2 s from block 60, checked through
    block timestamps;
  - I-QBFT-CONTRACT: validator selection by contract from block 20, checked with
    `istanbul_getValidators` at block 10 and at head on every node.
- **I-RAFT** has a 3-node cluster (2 + 1). Swapping `--a` and `--b` gives the 1 + 2 run. The
  learner is added with `raft_addLearner` and promoted with `raft_promoteToPeer`. The Go API has
  no "addPeer as learner".
- **I-SYNC-FULL source.** The source chain is the W4 chain (3,000 blocks, 12,003 txs, clique)
  imported into the source node, not a validator under load. The chain is fixed, the same as
  in W4, and takes 10 s to prepare instead of 50 min.
  - Mixed-chain sync is covered in every consensus row: one late joiner per side, whose static
    peers are only nodes of the other side.
  - When the syncing node is the Go oracle (the swapped run), Go `snapshot verify-state` runs
    on a copy of its synced datadir after a clean stop (check
    `go-syncer-snapshot-verify-state`). The replay probe (`probes/replay`) also runs it on
    Rust-written databases.
- **I-SYNC-SNAP.** The source keeps sealing during the sync. A Go node serves `snap/1` only
  for roots its snapshot tree still holds, and with a frozen source the sync stalls (Go+Go,
  observed).
  - The check is equality of head-state reads (`eth_getProof` on contracts, balances of every
    sender, `eth_call` on the counter) at a fixed height. It is not `geth dump`: a Rust datadir
    need not be readable by Go while both nodes are running.
- **I-PRIV.**
  - The PMT phase restarts all nodes with `--privacymarker.enable`.
  - The non-party n2 has its own PTM key. Non-party lookups of PMT inner txs may answer with
    an error instead of null; both mean absent.
  - PTM request logs are compared as multisets after the following are masked: keys, tx
    hashes, and the signature, input and recipient address of the PMT's inner tx (the inner tx
    carries the sender's own signature).
- **I-MPS** compares blocks across all nodes, and private roots per PSI pair. Public receipts
  are not compared across sides because their PSI-dependent parts differ.
- **I-QLIGHT** has a server (QBFT validator plus mock PTM) and a client without a PTM. The
  server's qlight listener is bound to 127.0.0.1 through TOML `[Node.QP2P]`; the
  `--qlight.server.p2p.port` flag binds all interfaces. The client's private state and its
  per-height private roots must equal the server's.
- **Broken-peer guard (§5.3): row I-GUARD, with a Go referee.** Run `--a mutant --b candidate`.
  - The mutant (Go geth built with `-overlay`, ADD costs 4 gas) is the only clique signer of a
    fresh chain, and it seals 1,200 W5 txs.
  - A fresh candidate node and a fresh Go referee then full-sync from the mutant alone.
  - PASS iff:
    - the referee stops below the mutant's head (the guard is live: Go rejects the first block
      whose state root depends on ADD's cost), and
    - the candidate's head hash equals the referee's.
  - Without the referee, the guard does not discriminate: putting the mutant as a whole side of
    a consensus row makes the row fail whether or not the other side validates, because the
    mutant rejects the other side's blocks too. That form is kept only as a harness negative
    control (`neg-mutant-*`).
  - Controls: Go as candidate PASS; the mutant itself as candidate FAIL (it follows the
    mutant to its head); the stub FAIL.
  - The Rust `BlockChain` rejects, at the same block and with the same error as Go:
    - a wrong state root, receipt root, bloom, gas used or tx root;
    - a wrong clique signer;
    - IBFT/QBFT committed seals that are too few, duplicated or corrupted.

    These are shown directly by the replay probe (AUDIT-2 R-3, R-3b).
