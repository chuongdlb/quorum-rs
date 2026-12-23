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

**Go behaviour and deliberate node-level difference.** GoQuorum resolves the hostname in a static enode URL
once, when it parses `static-nodes.json`; a name that does not resolve is skipped and never retried, and a
resolved IP is kept for the life of the process. quorum-rs deliberately differs at the node level (no protocol
change): it keeps the hostname of each static/trusted node (via the lenient static parser
`enode::Node::parse_static`, while `enode::parse` keeps Go's parse-time resolution), re-resolves it through the
dial scheduler's injected resolver (in the node a `ServerResolver` that does DNS for hostnames off the async
workers) when a dial fails, and keeps names that did not resolve at start-up in the static set, retrying them
on every dial-history cycle (about 35 s, capped at that interval) instead of dropping them. A resolved node keeps its hostname for the next lookup
and carries the resolved IP, so async dial paths use the stored IP and do no blocking DNS through `Node::ip()`.
Documented in `README.md` ("Static peer DNS re-resolution").

**Tests.** `crates/p2p/src/dial_tests.rs` uses a scripted resolver (injected via `DialConfig::resolver`) and a
recording dialer (no real DNS or sockets): `static_dial_failure_reresolves_to_new_ip` proves IP1 -> IP2 after a
failed dial, `static_dial_unresolved_at_startup_is_retried` proves a name that fails at start-up stays and is
retried on the next dial-history cycle (about 35 s), and `static_dial_hostname_failure_resolves_again` proves
repeated failures re-resolve the preserved hostname. `static_dial_hostname_net_restrict_checks_resolved_ip`
proves netrestrict checks the freshly resolved address, and the `dns_wiring_*` tests exercise the production
wiring (`Node::parse_static` -> static node list -> `static_dial_resolver` -> `ServerResolver`, with the DNS
lookup injected) including multi-A records.
`bin/geth/tests/owner_line.rs` (`init_twice_then_start_with_the_pod_line`) starts the real node with an
unresolvable static name from a `static-nodes.json`, checks it still comes up, stays in the static set, and logs
a second `Resolving node failed` retry. For a full local network check, start all nodes at once with DNS names
that resolve only after a delay, change one peer's IP, and assert every node reaches the expected peer count.
