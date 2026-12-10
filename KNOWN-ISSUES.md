# Known issues (to fix)

Found on the production network after the switch to quorum-rs (5 nodes, QBFT, 4 validators + 1 non-validator
node, Kubernetes StatefulSets with DNS names in `static-nodes.json`). Noted 2026-12-09, not fixed yet.

## 1. Non-validator node does not persist its head while following the chain

**Symptom.** Each restart of the non-validator node logs
`Loaded most recent local header number=934015` (the head it had on 2026-12-04, when it was resynced with
quorum-rs), while the chain is at ~2,084,650. The node then re-imports ~1.15 M blocks (about 4 minutes at
~100k–200k blocks/min, CPU ~0.75 core, RSS ~830 MiB) before it catches up. Seen twice on 2026-12-09
(08:53 and 15:10 UTC). The 4 validators restarted at the same moments and loaded a head within 0–1 block of the
chain, so the problem is specific to a node that only imports blocks from peers (sync / block propagation) and
never commits them through consensus.

**Impact.** No data loss and no consensus impact (the node is not a validator), but each restart costs minutes of
full CPU and the on-disk head stays stale, so a crash during that window repeats the work. Not Go-compatible
behaviour: GoQuorum writes the head marker whenever a block becomes canonical.

**Where to look.**
- `crates/core/src/blockchain.rs`: head marker writes at ~799/814 (`set_head`), ~1068–1073 (`write_head_block`),
  ~1460 (fast head). Check that the insert path used by block import from peers (`insert_chain` →
  `write_block_with_state` → canonical update) reaches `write_head_block` and that the batch is flushed, as Go's
  `writeBlockWithState` / `writeHeadBlock` do.
- `crates/core/src/headerchain.rs` ~281/287/615 (header head).
- `crates/eth` downloader / block fetcher: whether the import path differs from the consensus commit path.
- Also check whether the head is persisted only on clean shutdown (Go also writes it in `BlockChain.Stop`); the pod
  is stopped with SIGTERM, so a missing graceful-stop write would explain a head that never moves.

**Test.** Local network: 4 validators + 1 non-validator; let the non-validator follow N blocks, kill it (SIGTERM
and SIGKILL variants), restart, assert `Loaded most recent local header` is within a few blocks of the chain head.

## 2. Static peers are not re-resolved after a peer gets a new IP

**Symptom.** After validators 4 and 5 were restarted one at a time (new pod IPs, same DNS names), validator 1
kept only 2 peers and logged `Looking for peers peercount=2 tried=1 static=5` for minutes: it never reconnected
to 4 and 5. Consensus kept working because QBFT messages are relayed through the other peers. When all 5 nodes
start at the same instant and the DNS names do not resolve yet, the same mechanism leaves the validators
unconnected and the chain stalls (27 minutes on 2026-12-09 during an AKS upgrade, fixed by restarting one node).

**Go behaviour.** GoQuorum resolves the hostname in a static enode URL once, when it parses `static-nodes.json`;
a name that does not resolve is skipped and never retried, and a resolved IP is kept for the life of the process.
quorum-rs copies this on purpose (`bin/geth/tests/owner_line.rs`). So this is Go parity, not a regression, but
it is node-level behaviour and Henry allows node-level changes.

**Fix idea (node level, no protocol change).** Keep the hostname of each static node; when a static dial fails
(or periodically, e.g. every 30 s while the peer is not connected), resolve the hostname again and dial the new
IP. Names that did not resolve at start-up stay in the static set and are retried instead of being dropped.
- `crates/p2p/src/dial.rs`: `DialTask::resolve` (~641) only asks the discovery resolver, which is absent with
  `--nodiscover`; add a DNS re-resolve for static tasks that came from a hostname.
- `crates/node/src/config.rs` `static_nodes()` (~276) and `crates/p2p/src/server.rs` (~759): keep the hostname
  instead of dropping it after the first lookup.
- Update `bin/geth/tests/owner_line.rs` and document the deliberate difference from Go.

**Test.** Local network with DNS names (e.g. a hosts file or a small DNS server): start all nodes at once with
names that resolve only after a delay; change one peer's IP; assert every node reaches the expected peer count.
