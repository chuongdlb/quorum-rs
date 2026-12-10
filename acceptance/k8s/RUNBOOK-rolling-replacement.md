# Runbook: replace GoQuorum validators with quorum-rs, one at a time

Owner's plan, in his words: "when deploy you should replace validator-1 with quorum-rs", "that the first test", "then we rolling to validator2,3,4,5".

This runbook is written for the Lead, who runs every command. No agent touches the cluster.

Sources, read on 2026-12-02 and not modified:
- `Quorum-Infras/helm/charts/goquorum-node` and `helm/values/validator.yml`;
- `azure/genesis.json`, `azure/upgradeQuorumNodes.yml`;
- the Lead's description of the live objects.

The live StatefulSets differ from every chart in the repository. The change is therefore **one field of one live StatefulSet**, not a Helm re-render.

Local rehearsal of every step: `acceptance/profile/rehearse.py`, with results in STATUS "Deploy readiness", row "owner's network profile".

## 0. Facts this runbook relies on

**Network**
- Five nodes, each a single-replica StatefulSet `goquorum-node-validator-N` in namespace `quorum`. Despite the names, only **nodes 1, 3, 4 and 5 are QBFT validators** (the genesis extraData lists 4 addresses). Node 2 runs `--mine` but is not in the validator set: it follows. Node 2 is also the pod that wipes and restores its data on every start.
- Topology: `static-nodes.json` has 3 entries (nodes 2, 3, 4), with `--nodiscover`. Peer counts are 3-4-4-4-3 for nodes 1..5: nodes 1 and 5 are not connected to each other.
- One container per pod, `goquorum-node-validator-N-quorum`, image `quorumengineering/quorum:24.4`.
- podManagementPolicy OrderedReady, updateStrategy RollingUpdate, no probes, no imagePullSecrets.
- The QBFT quorum for 4 validators is 3 (ceil(2N/3), `ceil2Nby3Block 0`). While one validator is down or wrong, the other three must all be healthy: there is no spare. Node 2 being down costs no quorum, but nodes 1 and 5 then reach each other's messages only through nodes 3 and 4.

**Pod start**
- The pod starts with `/bin/sh -c` and the chart's script: `geth init` on every start, copy nodekey, static-nodes and keystore, then geth with his flags.
- An init container runs `chown -R 1000:1000 /data/quorum` as root.
- A second init container, `remove-chain-data`, deletes `geth/chaindata` **only when `quorumFlags.clearDb` is true**.

**Storage**
- Production data shares are inline CSI Azure Files mounts with `file_mode=0777 dir_mode=0777 actimeo=30 mfsymlinks nosharesock`, without uid/gid, and **without `nobrl`**. The Lead read this from the CSI driver log; the chart's StorageClass is not what production uses.
- The Go image runs as root. The Rust image also runs as root by default (`k8s/Dockerfile.rust`), the same as production Go. It is debian slim, so it has `/bin/sh`, `cp`, `mkdir`, `rm` and `cat`, as his script needs.
- **Open blocker:** without `nobrl`, byte-range locks on the share are real SMB locks. The EVM agent's Samba stand-in shows the Rust geth failing to open its database: `chaindata/LOCK: Permission denied`, because it takes a double lock, flock plus fcntl. Go opens the same database. **Do not swap a validator until STATUS row "data directory on the owner's mount options (CIFS, no nobrl)" is READY.**

**Hooks**
- The chart's hooks are pre-install, pre-delete and post-delete. Changing the image of the live StatefulSet with `kubectl` triggers none of them.
- It does not trigger `remove-chain-data` either, unless the live spec already has `clearDb` behaviour baked in. Check this in step 1 for each validator. The Lead reports that one validator wipes and restores its data on every start.

## 1. Pre-checks, before validator-1

```
kubectl -n quorum get sts goquorum-node-validator-1 -o yaml > validator-1.before.yaml   # keep: this is the rollback
kubectl -n quorum get sts goquorum-node-validator-1 -o jsonpath='{.spec.template.spec.containers[*].name}{"\n"}{.spec.template.spec.containers[*].image}{"\n"}'
kubectl -n quorum get sts goquorum-node-validator-1 -o jsonpath='{range .spec.template.spec.initContainers[*]}{.name}: {.args}{"\n"}{end}'   # no `rm -rf .../chaindata`
```

- **Image pull.** The image `<registry>/quorum-rs:<commit>` has been pushed, and the cluster can pull it. The StatefulSets have no imagePullSecrets, so the repository must be public or attached to the cluster. A private repository needs a pull secret added, which is a second field.
- **Network healthy.** Every node's head advances. Peer counts are 3-4-4-4-3 for nodes 1..5. Note the Go baseline of round changes and block gaps over 30 min; the round changes come from `istanbul_status` over the last 1,000 blocks.
- **Resources.** The node has room for validator-1's memory limit. The Rust node's peak memory in the rehearsal is listed in STATUS.
- **Backup of validator-1's data share** while it is stopped. On Azure Files, take a share snapshot (`az storage share snapshot` on the PV's share). Or, for a clean copy, stop it first:

  ```
  kubectl -n quorum scale sts goquorum-node-validator-1 --replicas=0     # outage starts: quorum = validators 3, 4, 5, all needed
  # snapshot the Azure Files share behind pvc/data-goquorum-node-validator-1-0
  ```

## 2. The change: validator-1 to quorum-rs

```
kubectl -n quorum set image sts/goquorum-node-validator-1 goquorum-node-validator-1-quorum=<registry>/quorum-rs:<commit>
kubectl -n quorum scale sts goquorum-node-validator-1 --replicas=1     # if it was scaled to 0 for the backup
kubectl -n quorum rollout status sts/goquorum-node-validator-1 --timeout=10m
```

What happens next, in order:
1. The RollingUpdate deletes pod `-0`.
2. The init containers run.
3. His script runs in the Rust image: `geth init` on the existing datadir, then the Rust geth with the same flags, node key, static-nodes and volume.

The node then catches up and takes its proposer turns. In the rehearsal the outage window and the catch-up time are recorded in STATUS.

## 3. Health checks after the swap

All checks go through the services `goquorum-node-validator-N:8545`.
- **Height advancing on all five nodes.** Compare `eth_blockNumber` on N = 1..5. With the tx stream, blocks come every 10 s; idle, every 60 s (genesis periods).
- **Same block on all five.** Compare `eth_getBlockByNumber(h).hash` at a common height.
- **Peers.** `admin_peers` length is 3 on validator-1 (nodes 2, 3, 4), and nodes 2, 3 and 4 each list it. Node 5 does not, as before the swap.
- **The Rust validator proposed blocks.** The `miner` field of `eth_getBlockByNumber(h)` equals validator-1's address for some h after the swap; for QBFT the header's coinbase is the proposer. Do not rely on `istanbul_getSignersFromBlock` on the live network: on the live Go nodes it returns `Author: null` and no committers (Lead's reading), although the local Go 24.4 nodes return them filled. The rehearsal compares `miner` and `istanbul_getSignersFromBlock` between a Go node and the Rust node for the same blocks; see STATUS.
- **Round changes.** Compare `istanbul_status(from, to)` (sealer activity and round-change counts) with the Go baseline.
- **Logs.** Check `kubectl -n quorum logs goquorum-node-validator-1-0 -c goquorum-node-validator-1-quorum` for errors, `Fatal` and panics. The start shows the `geth init` result ("Successfully wrote genesis state") before the node starts.

## 4. Abort criteria: roll back at once

Roll back on any one of these:
- no new block on the network for more than 3 × 60 s;
- validator-1 not caught up within 10 min;
- a block hash that differs on any node;
- validator-1 has proposed no block within 30 min of catching up (its turn comes every 4 blocks, so about 7 turns at the 60 s idle period);
- repeated round changes above the baseline;
- the container restarting;
- memory near the limit;
- any panic in the log.

## 5. Rollback

Go reads the datadir that the Rust node wrote. The rehearsal does this both after the Rust node sealed blocks and after it only followed, without `removedb`.

```
kubectl -n quorum set image sts/goquorum-node-validator-1 goquorum-node-validator-1-quorum=quorumengineering/quorum:24.4
kubectl -n quorum rollout status sts/goquorum-node-validator-1 --timeout=10m
```

Then run the checks of section 3 for Go.

Last resort: restore the share snapshot from section 1 and restart with the Go image. The node then re-syncs the blocks after the snapshot from its peers.

## 6. Validators 2..5

Repeat sections 1–5 for one validator at a time, only after the previous one has run clean for the agreed observation period:
- the order is the owner's: validator-2, 3, 4, 5 (validator-2 is the follower, so its swap costs no quorum);
- after the last swap, all five nodes are Rust.

Watch for:
- **Majority.** The quorum is 3 of the 4 validators (1, 3, 4, 5). With validators 1 and 3 Rust, neither side commits alone. From the swap of validator-4 on, the Rust validators (1, 3, 4) form a quorum alone, and the last Go validator (5) only follows their commits, so a Rust consensus fault would no longer stall the chain but would carry it.
- **Node 2, whose pod wipes and restores its data on start.** In the owner's order it is the second swap. Its first Rust start replays a restore into a Rust datadir; give it an explicit catch-up window. Being a follower, a slow catch-up there costs no quorum.
- **Full restart.** An all-Rust network restarted together (all five pods at once) is rehearsed: STATUS row, stage "rolling".
