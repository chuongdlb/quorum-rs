# Audit 5 (2026-12-02)

Auditor: opus-high subagent. Candidates:
- c9ce3cd (round-5 start);
- f6a92aa (c9ce3cd + Cargo.lock fix; first Linux image);
- ff2a4ac (raft wired at ae75a39, snap syncer a1594d1).

HEAD b09d17c differs from ff2a4ac only in README.md.

Load conditions: the shared Mac ran at a 1-minute load of 80–200 on 12 cores for most of this round. From the Lead's 21:2x instruction on:
- rows run one at a time;
- each row's JSON records `loadavg_start` / `loadavg_end`;
- a timing failure is re-run alone, with its Go/Go control, before any verdict.

## A. Re-judgement

### Compat

| candidate | where | result |
|---|---|---|
| c9ce3cd | macOS | 10/11. D4-raft refused at start: raft not wired yet (cmds.rs:423–445 at c9ce3cd). |
| ff2a4ac | macOS | D4-raft **PASS**: all phases A, B, B', C, C2, D, E. |
| f6a92aa | Linux containers (`kbench-compat` runner, Linux Go reference and Linux Rust image binaries) | D1, D5, D6 **PASS**. |

### Interop at c9ce3cd (macOS, under load)

| row | result |
|---|---|
| I-PRIV, both ways | PASS. `ptm-request-multisets-equal` holds, so L-1 is fixed. |
| I-MPS, both ways | PASS |
| I-CLIQUE, both ways | PASS |
| I-IBFT, both ways | PASS |
| ctl-I-QBFT-B1 | PASS |
| I-QBFT-B1, go A / rust B | PASS |
| I-QBFT-B1, rust A / go B | harness FAIL, see below |

I-QBFT-B1 with Rust as A: a node's RPC closed the connection while the harness collected blocks. Collection was slow: 125–250 s for 227 blocks, at a load of about 180. This is a load symptom, not a judged result. It is re-run alone at ff2a4ac.

Fast-sync row (new, `I-SYNC-FAST`):
- The source is a sealing Go validator. A static imported source cannot serve the pivot state, because `geth import` keeps only the head states.
- The evidence check asks the syncer for state at block 1000 and requires it to be absent.
- Go/Go controls at 21:1x: fast PASS 185 s, snap PASS 169 s, full PASS 87 s.
- Rust as syncer at c9ce3cd, run at a load of about 180: the state download ran, but then "Pivot became stale, moving" every ~66 s for 15 min and never finished. I stopped it at 932 s.
- It is re-run alone at ff2a4ac before any verdict.

## B. Raft: is the Rust `addPeer` reordering (bed7ce7) observable to Go members?

How the Go code at 5ffacc482 behaves:
- `raft/handler.go:795` `addPeer` holds `pm.mu` (write lock) across `p2pServer.AddPeer` and `transport.AddPeer`.
- `p2pServer.AddPeer` is `dialScheduler.addStatic` (p2p/dial.go:191), a channel send received by the dial loop. The dial loop never takes `pm.mu`.
- `peerExist` (handler.go:318, read lock) is reached only from `Server.setupConn` (p2p/server.go:982, `checkPeerInRaft`). That is the per-connection handshake goroutine, not the server run loop and not the dial loop.
- So `addPeer` holding `pm.mu` can delay inbound handshakes at the Go member until it returns. From the source alone, this does not form the cycle "pm.mu in addPeer ↔ p2p loop in peerExist". The hang the agent reports may have another cause; its harness keeps goroutine dumps (`QUORUM_HANG_DUMP_DIR`).

What the Rust change does:
- The Rust member now records the peer before dialing, and does not hold its handler lock while dialing.
- This changes only the Rust member's own lock order. Nothing different goes on the wire.
- A Go member can observe it only through timing: a Rust peer may dial or accept slightly earlier.

On the test harness (`crates/raft/tests/common/cluster.rs`):
- `assert_no_go_hang` fails a mixed test if any Go member hung, even after the restart. The restart therefore does not hide a hang in the verdict.
- `QUORUM_CLUSTER_ALL_GO=1` gives the Go-only control.
- Confound: a "hang" is declared when one `raft_leader` RPC gets no reply within 3 s during the first 5 s. At the load seen this round, a healthy Go member can miss that, so the counter can report false hangs. A hang should be confirmed by the goroutine dump, not by the RPC timeout alone.
- The measured hang rate, Go-only against mixed, is pending. It needs the cluster tests run alone; see the hand-back.

## C. Linux images and the test network

- `quorum-rs:f6a92aa` builds with `--locked`: no compile errors, 62 warnings. Linux finding 1 (stale Cargo.lock at c9ce3cd) was fixed at f6a92aa.
- `goquorum-ref:5ffacc482` builds with go1.20.14.
- Compose validation, with the same images and cgroup readings:
  - K-W4: Go and Rust export digests are equal.
  - K-SYNC: digests equal.
  - K-RPC: digests equal.
  - K-NET-qbft: functional digest equal on the Go and Rust 4-validator networks.
- One indicative Linux W4 pair (footprint deferred, not a verdict): CPU 0.535, memory (anon+kernel) 0.571.

## B. Extension: the 2^256 balance divergence (code reading; tests not re-run)

The two implementations behave differently:
- **Go** decodes an account balance into a `big.Int` with no size limit. `rlp/decode.go:222` `decodeBigInt` rejects only leading zeros. Go therefore applies a share whose balance is ≥ 2^256, commits it, and reads it back.
- **Rust** rejects such a share, because `set_state` returns false. The recipient's private state stays unchanged.

The consequences:
- After a hand-made PTM extension payload with such a balance, a Go participant and a Rust participant of the same private contract hold different private states.
- Public consensus is not affected, because private state roots are not in the block header.
- A Rust node taking over the volume of a Go node that applied such a share could not decode that account. This is outside the compat datadirs.
- No EVM execution can produce such a balance, so reaching the divergence needs a malicious extension creator.

Verdict:
- Correctly recorded as an open, adversarial-only divergence.
- The pinning test `known_divergence_balance_of_257_bits_or_more` is not vacuous. It runs the Go oracle, asserts that Go applies the share and that Rust refuses it, and skips only under the explicit `QUORUM_NO_GO_ORACLE=1`.
- It stays a known difference for the "contract extension" readiness row.

## A. W-4 fix (469b510): code reading

`wait_for_first_consensus_peer` (bin/geth/src/cmds.rs) runs before `start_mining`, only when all of these hold:
- the node is an IBFT/QBFT validator (it mines);
- its static-nodes list holds at least one node other than itself.

It sleeps in 1 ms steps until the eth handler has one registered peer, or for 1 s at most.

Is the change visible to Go peers other than through timing? From the code, no:
- Nothing is sent or withheld that a slower-starting Go node would not also send or withhold.
- Before `start_mining`, the QBFT core is not running. Consensus messages that arrive in that window (at most 1 s) get the same treatment as for a Go node whose core has not started yet.
- RPC answers are the same. One exception: `eth_mining` reads false for that window, as it does for Go before its miner starts.

Is a validator that restarts alone into a running network delayed? Only by the time it takes the first static peer to connect and complete the eth handshake.
- On a LAN this takes milliseconds to tens of milliseconds, against a bound of 1 s.
- Every rehearsal start logs it in "Starting the miner after the first eth peer registered peers=… waited=…", and the readiness record reports those values.
- In the owner's topology, node 1 has exactly 3 static peers (nodes 2, 3, 4). Any one of them ends the wait.

Before the fix (ff2a4ac), I-QBFT-B1 with Rust as A FAILED (macOS, load 17–50): the network sealed 13 blocks in 600 s and put all 6,000 transactions into 10 blocks. The rows after the fix are run next to their Go/Go controls (STATUS).

## D. CIFS without `nobrl`: audit of the EVM agent's rig and of the fix (ae9fc0a), 2026-12-02

Rig: `scratch/evm-cifs/` (Samba 4.19.9 in `evmcifs-smb`, SMB 3.1.1, `unix extensions = no`, `strict locking = yes`, `posix locking = yes`, share forced to root with 0777 masks). I used my own subdirectory of the share and my own Docker volumes, removed afterwards; nothing of the EVM agent's was changed.

**Is the mount really without `nobrl`?** Yes. `/proc/mounts` inside a container on a volume made with the production options (`file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock`) lists `nounix,serverino,mapposix,mfsymlinks,...,nosharesock,actimeo=30` and no `nobrl`; the control volume with `,nobrl` lists it. This matches the flavours `prod` / `prodnb` in `excl.sh` and `dbprobe.sh`.

**Are the contenders really on a second mount?** Yes. Two volumes over the same share path, mounted in one container: different superblocks (`stat -c %d` 90 and 75; `/proc/self/mountinfo` 0:90 and 0:75). With `nosharesock` each is its own SMB connection; `smbstatus -b` showed 2 sessions while a holder and a contender were up.

**Does the mutant fail for the stated reason?** Yes. `bin-mut/lockprobe leveldb` on the no-`nobrl` mount: `IO error: lock .../LOCK: Permission denied`, rc 1. Same probe with `nobrl`: opens. `freezer` opens in both (the freezer was never affected). `bin-fix/lockprobe` opens LevelDB and freezer on both mounts. The fix sources in the rig's build context (`evm-cifs-ctxfix`) are byte-identical to ae9fc0a for every `crates/ethdb` file that ae9fc0a changes.

**Real binaries (my addition).** Release images, the owner's genesis, on the no-`nobrl` mount:
- `quorum-rs:25bea79` (before the fix): `geth init` fails, `Fatal: Failed to open database: IO error: lock .../geth/chaindata/LOCK: Permission denied`. This is the production blocker, reproduced with the image that would have been deployed.
- `quorumengineering/quorum:24.4`: init and start.
- `quorum-rs:c2d8513` (contains ae9fc0a): init and start (`Started P2P networking`).

Exclusion with real nodes (`profile/cifs/cifs-excl.sh`, output in `profile/cifs/results-2026-12-02.txt`): a holder node runs on a datadir; a contender node is started on the same datadir through the same mount or a second mount, then the holder is SIGKILLed while a keeper container keeps its mount (as kubelet does) and the contender is started again. All 8 cases (holder/contender go/rs, rs/go, rs/rs, go/go; same mount and second mount): refused while held (`Fatal: Failed to create the protocol stack: permission denied`), started at once (0.3 s) after the SIGKILL.

Limit: with real binaries the refusal comes from the node's datadir lock, which both implementations take before opening LevelDB, so these 8 cases do not reach the LevelDB or freezer lock. Those two locks rest on the EVM agent's probe matrix (12 + 24 cases) and the mutant above, which I reproduced.

Verdict: the storage blocker is fixed at ae9fc0a. On the owner's mount options the Rust node opens its database, and two nodes cannot use one datadir, in either direction or across mounts. Recovery after a crash is immediate.

## E. Proposer order (byte vs EIP-55 string): audit of the two agents' evidence, 2026-12-03

The condition (Lead, from the Go source): a set built by startQBFT at genesis is byte-sorted. A set loaded from a stored snapshot is sorted by the checksummed string. A network that has never restarted rotates in byte order; once every node has restarted, it rotates in string order. Production (read by the Lead): byte order `0x37 0x41 0xae 0xBF`, string order `0x37 0x41 0xBF 0xae`; the live rotation over 4,000 blocks is the string order.

**Storage agent's order differential** (`crates/istanbul/tests/empty_block/order.py`, results in `scratch/storage/eb/order/matrix.jsonl`). Each case: a datadir is written by Go or Rust (init plus import of blocks 0..h of a Go chain where a fifth validator is voted in at block 150, epoch 500), then started twice by Go or Rust. The case records the validator order and proposer of the first `start new round`, and the stored `istanbul-snapshot` bytes read with Go's `db get`. My own summary of the 44 lines: the Rust restarter equals the Go restarter on every field in 22 of 22 (writer, height) pairs, at heights 0, 5, 400, 1023, 1024, 1025, 1500, 2047, 2048, 2049 and 2100. At height 0 both start in byte order and restart in string order; from height 5 on, both start in string order. The mutant matrix (`matrix-mutF.jsonl`) has a Rust restarter in byte order at height 5, where Go is in string order, so the differential detects the defect. Limit: a node started on imported data is not a live network. The live behaviour comes from the next item and from stage 1.

**EVM agent's CIFS swap in the production order state** (`acceptance/cifs`, 9e3e9f4). Checked:
- v1's datadir is the CIFS volume `evmcifs-a` (`docker volume inspect`: `type=cifs`, production options, no `nobrl`).
- Phase 0 restarts all five nodes, and the checker finds strict string rotation over 91 blocks.
- The phases run Go→Go, Go→Rust (c2d8513) and Rust→Go, around block 2950–3360, so above the 1024 and 2048 checkpoints: this covers the Lead's item (d).
- Go→Rust: strict string rotation over 108 blocks, v1 sealed 22 blocks, 0 digest/justification/non-proposer lines on the five nodes.

Notes on the checker (`phase.py`):
- It checks strict consecutive rotation and ignores rounds. So the Go→Go and Rust→Go phases read "rotation=string order: False" only because one block at the restart boundary came after a round change (3055 and 3269, 10 s, by v2).
- With a 5-validator set, strict rotation over 108 blocks implies every v1 turn was sealed at round 0.
- n = 1 per phase; 5 validators (quorum 4) instead of production's 4 + 1 follower (quorum 3); periods 1 s / 1 s, not 10 / 60.

Verdict: both are sound for what they claim. Rust takes the same proposer order as Go on every start path, and as a swapped validator in a string-order network it seals its turns at round 0. The production-shaped rehearsal (4 + 1, 10 / 60, below 1024) is stage 1 (STATUS).

**My never-restarted control (stage 1, c2d8513, owner's profile).** The fresh network rotated purely in byte order: 28 blocks, no round changes. After a Go→Go restart of validator-1 (cBAd, byte position 3, string position 4), validator-1 lost all 4 of its turns. Each was round-changed: under the byte order of the other three validators the turn was cBAd's, while cBAd itself expected F1A3. That gave 4 of 12 blocks after a round change, max round 2, and "invalid PREPARE message digest" on nodes 1, 3 and 4, with no wedge. This is Go's own defect and the baseline. The same control with Rust is pending the image at 9a39c8f (the c2d8513 run stopped at the repeated-flag refusal, F-1 below).

## F. Findings this round

**F-1, the Rust geth refused a repeated flag** (found 2026-12-03, fixed in f5eb7df and f375cd9). clap rejected `--allow-insecure-unlock` given twice (`cannot be used multiple times`) and exited before opening anything; Go accepts repeats and the last one wins. The same held for every flag (`--nodiscover`, `--mine`, `--verbosity 3 --verbosity 4`). The chart in Quorum-Infras renders the flag twice when `account.unlock` is set (lines 279 and 297), so a helm-rendered validator would have crash-looped. The live StatefulSets (Lead, 2026-12-03) carry 31 flags with none repeated and no `--unlock` or `--password`, so production's own line would not have hit it. Stage 1 therefore uses the live line for its verdict (`LINE=live`, the default) and the chart line as a second variant (`LINE=chart`).

F-1 re-verified on `quorum-rs:9a39c8f` (`profile/flagclass.sh`; outputs in `profile/flagclass-c2d8513.txt` and `profile/flagclass-9a39c8f.txt`). There are 16 cases, each `geth <flags> dumpconfig` in the release images, comparing exit codes and config lines:
- Repeated bool flags, repeated value flags with the last value winning (`--networkid 5 --networkid 7` gives 7; `--http.port`, `--http.api`, `--txpool.lifetime`, `--miner.gasprice`, `--verbosity`).
- The `=false` forms (`--nodiscover=false` disables discovery, as Go's IsSet does).
- Parse errors exit 1 as in Go (`--no-such-flag`, a missing value, `--networkid abc`).
- On c2d8513, all 16 fail, which shows the check is not vacuous. On 9a39c8f, 15 pass.
- The one remaining difference is a printing gap, not a behaviour difference. Rust `dumpconfig` does not print `InsecureUnlockAllowed = true`. At runtime, `personal_unlockAccount` over HTTP gives the same answers in Go and Rust for the flag absent ("account unlock with HTTP access is forbidden"), single, repeated ("unknown wallet", so allowed) and `=false` (forbidden).

**F-2, `dumpconfig` omits fields** (minor, not a deploy item). The Rust `dumpconfig` leaves out `[Eth.TxPool] Locals, Rejournal, Lifetime` and `[Node] InsecureUnlockAllowed`, which Go prints. The flags behind them are applied: `--txpool.lifetime` is parsed into the pool config at `bin/geth/src/config.rs:349`, and insecure unlock behaves as shown above. A config file written with the Rust `dumpconfig` and fed back with `--config` would therefore lose these settings.

**F-3: the Rust geth refuses a flag placed after a subcommand** (found 2026-12-03; owner: the chain agent, bin/geth CLI). `geth removedb --datadir /d` prints `error: unexpected argument '--datadir' found` and exits 1. Go opens the database and asks before deleting. The same happens for `init`, `dumpconfig`, `export` and `account list` with `--datadir` after the command: Go exits 0, Rust exits 1. The form `geth --datadir X <command>` works.
- On node 2's live line (`geth removedb --datadir /data/quorum;` with stdin closed), both implementations exit 1 and delete nothing. Go reads EOF at its prompt (`Fatal: EOF`); Rust fails to parse. That is why the stage-1 `removedb-no-terminal-same-as-go` row passed.
- With `y` on stdin, Go removes the database and Rust still exits 1.

**F-4: the Rust image never delivered SIGTERM to geth** (found 2026-12-03; image defect, mine, fixed in 1a7cbce).
- Cause: the chart runs `/bin/sh -c "...; geth ..."`. In `debian:bookworm-slim`, `/bin/sh` is dash, which does not exec the last command. So PID 1 was `sh`, which ignores SIGTERM, and every stop became a SIGKILL at the end of the grace period. The Go image's busybox ash execs the last command, so there PID 1 is `geth`.
- Probe (init, then geth, as two commands):
  - Rust image with dash: pid1=sh, `docker stop -t 20` took 20 s, exit 137, no "Got interrupt", no "Blockchain stopped".
  - Go 24.4: pid1=geth, 1 s, exit 0, both lines present.
  - Rust geth run with `exec`: 1 s, exit 0, both lines present. The binary handles SIGTERM; only the image shell was wrong.
- Fix: busybox as `/bin/sh` (`quorum-rs:d15a5b7-bb`; the same geth sha256 as `quorum-rs:d15a5b7`). The Lead's pipeline probe `/bin/sh -c 'command -v cp rm mkdir cat cut geth >/dev/null && geth version; cut -d" " -f1 /proc/self/stat'` prints 1 (dash image: 8). The stop probe gives pid1=geth, 1 s, exit 0, both lines present.
- Effect on earlier results: every Rust stop in every `profile/rehearse.py` run before this fix was a SIGKILL after 60 s. That covers stage 1 in prof-s1 on 9a39c8f, try2–try6, and the never-restarted controls. So those swap-out times and rollback rows describe a kill, not a stop. In prof-s1:
  - none of the 7 Rust starts logged "Got interrupt", while all 8 Go starts did;
  - both Go starts on a Rust-stopped datadir logged "Head state missing, repairing" (head 208 rewound to 114, head 248 to 236).
- Not affected: the EVM agent's CIFS rig (`node.sh` runs `exec geth`; its 4 v1 stops exited 0) and the chain agent's dock.py (`exec geth`).

**F-5: two CLI differences outside the grammar** (found 2026-12-03 by `profile/f3audit.sh` on 744b1e6; owner: the chain agent, bin/geth).
- (a) `geth account new --datadir /d` with stdin closed and no `--password`: Go exits 1 (`Fatal: Failed to read password: EOF`) and writes no key. Rust exits 0 and writes a keystore file encrypted with an empty password.
- (b) `geth dumpconfig <file>`: Go writes the config into the file and prints nothing. Rust ignores the argument and prints to stdout.

F-3 audit on the Linux images (`quorum-rs:744b1e6` against `quorumengineering/quorum:24.4`):
- `flagclass.sh` part 1: 15/16, the remaining case being the known F-2 print gap. Part 2: 45/45.
- `f3audit.sh`: 34 cases chosen by the auditor, judged by what is on disk afterwards. All grammar cases are equal; the failures are F-5 (a) and (b), plus the LevelDB file count after `export` (25 vs 39 files, export output the same size), which is a storage-layout difference and not a grammar one.
- Node 2's live line `geth removedb --datadir /data/quorum`:
  - stdin closed: rc=1 and 12 files kept, in both;
  - `y\ny\n`: rc=0 and 12 files down to 2, in both.

## G. Stage-1 verdict, validator-1 on the owner's network profile (live line), 2026-12-03

Run `prof-s1` on `quorum-rs:9a39c8f` gave 33 PASS and 3 FAIL. All three FAILs were check errors, re-judged offline from `stage1.json` and not re-run (`prof-s1/rejudge-offline.txt`).
1. `authorship-rpc-same-on-go-and-rust`:
   - The committed seals sit outside the block hash, and each node keeps the set it received, so they differ between Go nodes too. At block 120 the hash is the same everywhere, but node 4's extraData differs from that of nodes 2, 3 and 5.
   - Under the corrected rule (keys, miner and author equal; committers a quorum of validators on each node), both heights pass: 125 and 120.
2. `rust-rotates-in-string-order`:
   - The old count included the turn missed while the node was held down (block 122).
   - Counting from the rejoin, Rust had 6 own turns, all 6 sealed by it at round 0 (from block 125). The Go→Go control on the same history had 6 own turns, 6 at round 0 (from block 98; turn 95 was missed while down).
   - Rotation over 27 blocks is identical for Rust and the control: string 20, both 7, byte 0, neither 0. Each has one round>0 block and no wedge signatures.
3. `timestamps-rust-proposed-like-go` (`empty/rust {60: 3, 62: 1}`), class (b), Go does the same:
   - The odd block is 125, the Rust node's first proposal after the Go→Rust swap. Its parent, 124, was proposed by 0xF1A3, empty, round 0, timestamp 19:36:57.
   - Rust log:
     - started 19:36:59.287;
     - "Block synchronisation started" (the 10 s tick), then blocks 121–124 imported as one segment at 19:37:09.295;
     - "Commit new mining work number=125 txs=0" at 19:37:09.296, with `BlockTime=1796240229`, i.e. 19:37:09 = parent+12. The parent arrived 12 s after its own timestamp, so header.Time = max(parent+10, now) = now (engine.go:333-335). The block was built late; the header time was not set to 62 up front;
     - pre-prepare broadcast 19:37:59.304 after the 50 s empty-block delay (request.go:72-77); committed 19:37:59.326. Block 125 timestamp is 19:37:59.
   - Go side (node 3): Accept request 19:36:57.016; pre-prepare received (Preprepared) 19:37:59.308; Prepared .317; COMMIT quorum and Committed .321; imported 19:37:59.331.
   - The Go→Go control did not exercise the same case: its first own block after the rejoin (98) had transactions. It was built at the catch-up import (+13 s), and header time = now, the same rule.
   - The like-for-like Go sample comes from the storage agent's Linux runs (`lx-late-*`, checked by the auditor):
     - The Go binary is the 24.4 image's binary (sha256 3ee29539…). The rotation after restart-all follows EIP-55 string order (indices 3→0→1→2, which differs from byte order for that key set).
     - Go return: 62, 62, with "Block synchronisation started", the import and "Commit new mining work number=8" within 15 ms.
     - Rust return (9a39c8f): 62, 63.
     - The next empty block of the returned node is 60 in all four runs.
     - The third Go 62 the Lead quoted comes from a run without restart-all (`lx-late-NOrestartall-backg-1`), which is not this case and is not counted.
   - The timestamp check now puts a proposer's first own block after its catch-up import in its own kind for both implementations; a Rust kind with no Go sample fails as unjudged (0d2caa4). Re-judged that way, every ordinary kind agrees (txs/rust 10 ×9, empty/rust 60 ×3). The catch-up kind (Rust 62) has its Go sample from `lx-late`.
- Lone rounds (`profile/lone_rounds.py`, chain read from a copy of node 3's datadir served offline):
  - Control window, blocks 94–120: one round>0 block, by a Go proposer (95, round 1, the absent node's turn).
  - Mixed window, blocks 121–176: one round>0 block, by a Go proposer (122, round 1, while the Rust node was held down).
  - No round was entered alone by any node and none with only one other node; each round change was followed by all three Go nodes. The Rust node logged no TIMER round change.
- Kills (Rust, offsets 0.3 / 5.0 / 9.6 / 10.3 s): outage max gap 108.7 / 42.0 / 60.3 / 23.1 s.
  - Go kill control (`prof-kc`, Go 24.4, the same offsets on the same profile after restart-all): 144.6 / 112.0 / 118.2 / 118.2 s.
  - After its first SIGKILL Go rewound to genesis as Rust did (snapshot disk layer still at the genesis root; core/blockchain.go:309-320 SetHeadBeyondRoot), switched to fast sync, then failed fast sync ("trie node … failed with all peers") for about 28 min. It did not rejoin within 300 s on kills 1–3. Rust rejoined after every kill.
  - The 108.7 s at 0.3 s is therefore not worse than Go.
- Rollback rows, removedb and final agreement PASS. But under F-4, every Rust stop in this run was a SIGKILL after the 60 s grace period, so the swap-out times and the rollback rows describe a kill, not a stop. Both Go starts on a Rust-stopped datadir logged "Head state missing, repairing". These rows are re-run on 744b1e6, with the clean-stop-and-start check, before stage 1 can PASS.

### G (final): stage 1 on `quorum-rs:0373415`, run `prof-s2`, 2026-12-03 06:39–09:25: PASS, 44/44

Image: `quorum-rs:0373415`, sha256:146cc2bdf006b3359d8684b1e6550a8f84e7f3fa145eb682e4beaaf03f76c722, 183 MB. It was built with the owner's command and the root `Dockerfile` from `git archive 0373415`. The commit contains the F-3, F-4, F-5 and bloom-indexer fixes and the root Dockerfile.
- Image probes: the pipeline probe prints 1. The stop probe gives pid1=geth, exit 0, "Got interrupt" and "Blockchain stopped".
- F-5(a) on this image: `account new` with stdin closed exits 1 with no key, as Go does.
- Bloom audit (`profile/bloomaudit.py`, `bloomaudit-0373415.txt`), on an 8800-block tailgen logs chain with 2 sections and a tail:
  - The Rust index is byte-identical to Go's: 4099 keys and values.
  - eth_getLogs gives 15/15 identical answers for Go on the Go datadir, Rust on the Rust datadir, and Rust on the Go-indexed datadir. Logs are found in section 0 (423), section 1 (423) and the tail (63).
  - The dry run on the unwired 744b1e6 had no Rust index, so the check is not vacuous.

Stage 1: load1 was between 1.8 and 10.8 at every check, and every check passed.
- Clean stops: all 7 swaps logged `clean-stop-and-start`, 2 of them Rust stops. Each stop exited 0 in 0.3–0.6 s with both "Got interrupt" and "Blockchain stopped". The next start (Go on a Rust datadir and Rust on a Go datadir) loaded exactly the head it stopped at (264→264 and 299→299 after Rust stops), with no "Head state missing".
- Rotation: the Rust run and the Go→Go control on the same history are identical. Over 26 blocks: string 20, both 6, byte 0, neither 0; 1 round>0 block each.
- Own turns after the rejoin: 6/6 sealed by the node itself at round 0, for Rust and for Go.
- Authorship: equal under the corrected rule.
- Timestamps: every kind is in the Go-only set. txs/rust 10 ×9, empty/rust 60 ×3. The first own block after the catch-up import is 61 for both: Rust at block 182, Go control at block 155, both empty.
  - The run's JSON labels the Go control's 155 sample `/rust`, because the implementation label is taken from validator-1's implementation at the time of the check. That is a cosmetic labelling error; the kinds are compared without the label.
- Prometheus scrape: every 15 s through the mixed phase, 40/40 OK on the Rust validator (365–369 samples, at most 7 ms) and 40/40 OK on a Go validator (732–740 samples). All 7 Rust turns in that window (blocks 204–231) were sealed by it at round 0.
  - The Rust page has about half Go's series. Coverage of the owner's dashboard is not audited here.
- Lone rounds (`lone_rounds.py`):
  - Control window 151–177 and mixed window 178–233: one round>0 block each, both by a Go proposer while validator-1 was down (152 and 179).
  - No round was entered alone, and none with only one other node.
  - The Rust validator logged no TIMER round change in the mixed window. It logged 3 in the never-restarted control and 3 while resyncing after kill 1.
  - No block in the whole run reached round 2. The per-opportunity comparison rests on this run alone, because the storage agent's c4 runs were discarded for load.
- Kills at 0.3 / 5.0 / 9.6 / 10.3 s: all four rejoined. Outage max gap 105.8 / 42.6 / 60.5 / 22.7 s, against 144.6 / 112.0 / 118.2 / 118.2 s for the Go kill control.
  - Kill 1 rewound to genesis and synced after 184 s, as Go's first kill did (162 s, and then Go failed fast sync for about 28 min).
  - Kills 2–4 rewound to block 171 and were back in about 11.5 s.
- Rollbacks: Rust→Go after sealing (Go sealed 271) and Rust→Go after following (Go sealed 308) passed. Go→Rust again passed.
- removedb: node 2's line exits 1 with the files left in both implementations.
- Final agreement passed.

SIGKILL parity (`prof-sk`, 744b1e6): Rust rewinds no further than Go. After the first kill, Go-killed and Rust-killed datadirs, whichever implementation started on them, all reloaded block 63, the last graceful stop. The rule is the same in both: core/blockchain.go:1685-1714, :1164 and :309-330; crates/core/src/blockchain.rs:1835-1867, :1309 and :466-474.

Not tested: rolling stages 2–5 (Rust majority, all-Rust restart, short epoch, Go rejoin), the chart-line variant, W-4 cold-start rows, block numbers above the first 1024 checkpoint in a production-shaped run, Go start on a Rust-killed datadir alone on a quiet machine (79.5 s under load 70), and the node on a CIFS volume in a network (stage 1 ran on local volumes).

## H. Rolling stages 2–5 and W-4 on `quorum-rs:0373415`, 2026-12-04

Runs, all on `quorum-rs:0373415` against `quorumengineering/quorum:24.4`, owner profile, live start line, local volumes. Evidence is under `quorum-rs-toolchain/scratch/auditor/`:
- `prof-roll`: `rehearse.py rolling`, 06:51–09:14, `rolling.json` and `rolling.out`. load1 was 0.8–4.9 at every check before the W-4 tail.
- `prof-w4`: `rehearse.py w4`, 10:15–11:17, `w4.json`. It contains the stale-timer probe for Go and Rust and the cold starts. The first attempt at 09:33 died on a docker exec timeout under foreign load (fixed in 0c146c5).
- `prof-w4go`: `W4_GO_ONLY=1 rehearse.py w4`, 11:17–11:39. It re-measures the Go cold-start control at load1 4.4–12.8, because a foreign load spike (load5 44.7) confounded the Go reps in `prof-w4`.

Load came from another user's container (`rl-forest-cpu`, pytest, about 400 % CPU) that ran on and off; it was not touched. No artificial load was added.

### Rolling (prof-roll): 53/59 raw. Re-judged: PASS for the five-node rolling replacement and the all-Rust operations, one harness crash in the W-4 tail (re-run separately). The short-epoch stage was not run
Production state: all Go restarted once, and the rotation is in string order after restart-all. Then a Go→Go control swap of validator-1, then validators 1, 2 (follower, `removedb` line), 3, 4 and 5 replaced by Rust one at a time. Every step passed:
- clean stop and start;
- catch-up and peers 3-4-4-4-3;
- quorum margin while the node was down, for validators 1, 3, 4 and 5: the chain committed 4 blocks with 3 of the 4 validators up, at most round 1 (node 2 is the follower, so its outage has no validator margin);
- no wedge;
- agreement after the step.

Own turns at round 0 were all sealed by the node itself for v1, v3 and v5. Node 2 is a follower with no turns; its `removedb` line behaves as Go's, as in stage 1.

On the all-Rust network:
- The rotation is in string order, with no wedge.
- validator-3 clean restart passed.
- validator-4 SIGKILL at 5.0 s rejoined.
- validator-5 rolled back to Go on Rust-written data (it loaded head 303, caught up and showed no wedge) and was switched back to Rust: passed.
- The Prometheus scrape passed every 15 s through the whole run.
- `rolling-final-agreement` passed.

The six raw FAILs, re-judged:
1. `timestamps:after-v1`: the first empty block after the catch-up is 62 s on Rust. The Go control sample in this run is 60; Go gives 61 in prof-s2 and 62 in lx-late. The rule in Go is max(parent+60, now) (engine.go:333-335, request.go:72-77), so the extra seconds are when the catch-up import finished. This is a check error, and Rust matches Go.
2. `timestamps:after-v3` and `timestamps:all-rust`: a txs block at 15 s is not in the Go-only set {10, 18, 21, 24, 27}. The exact-set rule is too strict: Go lands a txs block anywhere in [10, 60] when a transaction arrives during the empty wait, and in this same run Go itself produced 25 s in the after-v4 window. This is a check error.
3. `timestamps:after-v4`: txs-first-after-catch-up 10 s is "unjudged" because there is no Go sample of that kind. 10 is the minimum Go allows. This is a check error.
4. `own-turns-round0:v4`: turn 206 was lost and sealed at round 1 by another node, 6/7 at round 0. The cause is the stale empty-block timer:
   - v4 imported 204 late and issued its request for 205 at once, which armed the 50 s `newRoundTimer`.
   - 205 was committed before that timer fired. The timer then fired in sequence 206, where v4 was the proposer waiting its own empty delay, and v4 changed round alone.
   - Go has the same code: request.go:58-63 stops the timer only on the next request, and final_committed.go:25 does not stop it. Rust mirrors it in request.rs:52-96 and final_committed.rs:15.
   - Empirical check (`prof-w4`, `measure.stale_timer`): the node that will propose N+1 was stopped 1 s after N-1 arrived and restarted 13 s later. In 2/2 Go reps and 2/2 Rust reps the turn N+1 was lost, sealed at round 1 by another node, with 2 TIMER round changes in N+1 on the restarted node.
   - Timing is the same on both sides: in all four reps the first TIMER line is 53–54 s before the probe's record line and the second follows 20.0 s later.
   - Load: the Go probes ran at 10:27–10:35, which has no stamp of its own. The stamps around them are 2.9 at 10:24 and 16.1 (load15 41.9) at 10:54, so the Go probes may have run under the foreign load. The identical timing makes a load effect unlikely.
   - Class (b): Go behaviour reproduced, not a Rust defect.
5. `w4-cold-start/harness-step`: `docker logs` timed out at 120 s under load 42–52. This was a harness crash, fixed (try/except), and re-measured below.

### W-4 cold starts: Rust = Go
Method: full stop of all 5 nodes, then start of all 5 on the same implementation, idle network, 3 reps each. Mesh means peers back to 3-4-4-4-3. The load figures are stamps taken at the checks, not per rep.

| run | load1 at check | mesh s | first block s | blocks at round > 0 in the first 3 |
|---|---|---|---|---|
| Go, prof-w4go (quiet) | 4.4–12.8 | 36.4 / 36.7 / 36.3 | 55.4 / 56.7 / 55.5 | rep 3: 1 block at round 1 (rep 1: 2 TIMER lines on v5, no round > 0 block) |
| Rust, prof-w4 (quiet) | 5.5 | 36.5 / 37.4 / 37.6 | 54.4 / 55.9 / 56.6 | none (rep 1: 2 TIMER lines on v5, no round > 0 block) |
| Go, prof-w4 (load5 up to 44.7, confounded) | 16.1 at end | 36.5 / 38.8 / 37.3 | 51.4 / 38.9 / 52.6 | rep 1 round 4, rep 3 round 3 |
| Rust, prof-roll (load 42–52, confounded) | 42+ | 37.9 / 38.7 / 38.6 | 104.7 / 54.0 / 38.6 | rep 1: 1 block at round 1 |

On a quiet machine Rust and Go are equal within about 1 s on both measures:
- about 37 s to a full static mesh;
- about 55 s to the first block.

The first block wait is mostly the 60 s empty period counted from the last block. Round changes on a cold start happen in both implementations, and under load the Go control needed rounds 3 and 4. Nothing here is specific to Rust.

Not covered: the short-epoch stage of stages 2–5 and the chart-line variant; a checkpoint crossing (the epoch stays 30000, so no checkpoint was crossed); block numbers above 1024 in a production-shaped run; CIFS volumes in a network; more than one run per stage. The Go cold-start control has 3 reps on a quiet machine, and its first-attempt numbers are kept above only as a confounded record.

## I. Feature wirings never audited (permissioning, contract extension, qlight) and the Rust snap syncer, 2026-12-04

Binary: Rust `geth` built natively from `git archive ad23d04` (product code as at 0373415), release, sha256 38b854653f044de3…. Go: `quorum-rs-toolchain/gobin/geth` (24.4.1). All nodes bind 127.0.0.1 on ports 42000–52000 (`INTEROP_PORTS`, lib.py), except where noted under qlight. load1 was 2.2–9.6 at every start. Evidence: `quorum-rs-toolchain/scratch/auditor/wire/` (driver `drive.sh`, outputs `*.out`, row JSONs and logs; datadirs removed).

### I.1 Permissioning (3aedf42): PASS
- (a) Vacuity, by code reading of `bin/geth/tests/permission_matrix.py`. Verdict: partly vacuous.
  - Service start, list agreement and connection enforcement are real checks. A Rust node that ignored `--permissioned` would not log "permission service: is now ready" (`every-node-ready`). As n0 in rust-* pairings it would accept the unlisted n4 (`n4-refused-before-org1`).
  - Transaction enforcement is vacuous: `row.check("enforcement-answers-recorded", True, …)` always passes. The peer lists after `updateNodeStatus` (deactivation) are recorded but not checked. The always-true enforcement assertion is a test defect for the test's owner.
- (b) Re-run, `permission_matrix.sh`, v2 model:
  - All four pairings pass, 12/12 checks each: go-go (control), rust-rust, go-rust, rust-go.
  - I closed the vacuous parts by comparing with the Go-Go control. In every pairing, the 7 transaction-enforcement answers, the 13 operation answers (including the two errors, `changeAccountRole` and `removeRole`) and the peer counts after the deactivation (3/3/3/3/0) are identical to the control.
- (c) Not covered:
  - the v1 model;
  - permissioning on raft;
  - `disallowed-nodes.json` and the file-only `permissioned-nodes.json` without contracts;
  - a restart of a permissioned network with populated contracts;
  - the qlight server's permissioning prefix;
  - the network-boot path with more than one admin account;
  - `permission_shapes.py` and `exitwhensynced.py`, which 3aedf42 cites, were not re-run.

### I.2 Contract extension (89c9fac): PASS
- (a) Vacuity, by code reading. Verdict: the committed test is vacuous for the feature, and the mixed flow is not.
  - The committed geth test `bin/geth/tests/extension.rs` only checks that the `quorumExtension` namespace is registered with a PTM and absent without one. It would pass with a service that does nothing.
  - The mixed flow the commit message cites is not in the repo. It is the chain agent's `quorum-rs-toolchain/scratch/chain/ext_run.py` (deploy, `extendContract`, approve, state share, recipient transacts). The copy that was run is kept at `scratch/auditor/wire/ext_run.py`, sha256 3ceb44191c414809….
  - By code reading that flow is not vacuous. The recipient gets the code only through the creator's service: `on_can_perform_state_share` → `SetSharedStateHash` (crates/extension/src/backend.rs:328-462), registered by bin/geth/src/cmds.rs:496. Without the service, `recipient-has-the-contract-code` fails in the rust-* pairings. In go-rust the Rust recipient's state hook must apply the shared state.
- (b) Re-run, `ext_run.py` with the multi-node PTM mock: go-go (control), go-rust, rust-go and rust-rust all PASS, 8/8 checks each.
- (c) Not covered:
  - cancelling an extension;
  - a rejected vote;
  - multitenancy and multiple private states (PSI other than private);
  - privacy-enhanced (PSV) contracts;
  - privacy marker transactions;
  - extension across a node restart;
  - the flow not being in the repo (it should be committed with the tests if it is to count as the feature's test).

### I.3 qlight (e8278a7): Rust client PASS; Rust server FAIL (F-6), its function otherwise not judged
- (a) Vacuity, by code reading. Verdict: `qlight_matrix.py` is not vacuous for what it checks: a client that ignored its flags would not sync from the qlight port, and a refused proxy fails the hash check. It does not test private state, so it is weak for the PSI path.
  - The committed `bin/geth/tests/qlight_matrix.py` checks sync, follow, proxied `eth_sendTransaction` and `eth_sign`, and the namespace rule.
  - It has no private transactions. It uses fixed ports with the flag form, which binds all interfaces, so I did not run it under the binding rule.
  - Instead I ran the auditor's I-QLIGHT row (`acceptance/interop/run.py`): a QBFT server with a mock PTM, a client with PSI `private`, two private contracts plus 120 s of public load. It checks that the client's private state and its `debug_privateStateRoot` at every height equal the server's.
  - The client has no PTM, so equal private state can only come over qlight. A client that ignored `--qlight.client` would not peer only with the server's qlight port. The row is not vacuous.
- (b) Re-run:
  - go-go control: PASS, 11/11.
  - Go server / Rust client: PASS, 11/11 (sync, private state at every height, proxied load all mined).
  - Rust server / Go client: FAIL, the client never connected.
- **F-6 (new):** the Rust binary ignores the `[Node.QP2P]` section of the `--config` TOML.
  - The Node table is read for `P2P` (bin/geth/src/config.rs:1049) but never for `QP2P`. A grep of `bin/geth/src` and `crates/node` finds no other parse site; only `dumpconfig.rs:360` writes the section. The key is accepted without error (:1196), so nothing warns.
  - `set_qlight_config` therefore falls back to `listen_addr ":30305"` (config.rs:494-497). The Rust server announced its qlight listener on 30305, all interfaces, instead of the file's 127.0.0.1:42506. The client, configured for the file's port, found nothing.
  - Go reads `QP2P *p2p.Config` from the file (node/config.go:84) and applies the flags over it (cmd/utils/flags.go:1544, :1903-1914).
  - Impact: a qlight server configured by file listens on the wrong port and on every interface. Class (a), owner: geth config (`bin/geth/src/config.rs`).
  - During that 90 s run the Rust server's qlight listener was on `:30305`. Its log shows the enode at port 30305, and `":30305"` (config.rs:495) means all interfaces; the socket itself was not observed. Nothing else was exposed.
- (c) Not covered:
  - the Rust server's function through the flag form (`--qlight.server.p2p.port`, binds all interfaces; the porting agent's matrix reports it PASS, not re-run here);
  - TLS on the qlight P2P link and on the client's RPC to the server (`--qlight.tls*`, `--qlight.client.rpc.tls*`);
  - token management `external` and the `qlight_*` namespace;
  - multitenancy;
  - the server permissioning prefix;
  - a client restart.

#### I.3 re-judged after the F-6 fix (cc02579, built from `git archive 0af2b1e`, sha256 134d9aa26663d696…): F-6 FIXED, Rust qlight server PASS
- Run: I-QLIGHT with the Rust server and the Go client, config-file form, 127.0.0.1 ports. PASS 11/11, 120 s of load, load1 5.2 at the start.
  - The Rust server's qlight listener came up on the file's address (`127.0.0.1:48276` in `serverA.toml`, the same port in its "Started P2P networking" line).
  - The Go client peered only with it and holds the same private state, with an equal `debug_privateStateRoot` at every height.
  - The Go-Go control from §I.3 is reused as is: same Go binary, same harness and lib.py, 11/11.
  - With Go server / Rust client passing too, qlight passes in both arrangements.
- Precedence, by code reading against Go: the fix matches Go.
  - `SetNodeConfig` applies `SetQP2PConfig` over a QP2P read from the file (flags.go:1544), and `SetQLightConfig` creates the `:30305` default only when there is none (flags.go:1903-1914).
  - Rust does the same in `set_qlight_config` / `set_qp2p_config` (bin/geth/src/config.rs:458-504): the port flag overrides `ListenAddr`; `MaxPeers` is reset to 10 unless the flag is given; `EnableNodePermission` comes only from its flag; `NAT` is nil; `NoDial`, `NoDiscovery`, `DiscoveryV5` and `MaxPendingPeers` are forced; `NetRestrict` is replaced only by a non-empty flag; other file keys are kept.
- The worker's tests (bin/geth/tests/cli.rs, 5 `qp2p_*`) are not vacuous. Run: all 5 pass on the fix.
  - Mutant: the `[Node.QP2P]` parse disabled in a copy of the source. 4 of the 5 fail: file address, flags over file, NAT refused, dumpconfig round trip.
  - `qp2p_default_is_unchanged` passes on the mutant, correctly: it tests the no-file default.
- Open point (a), an empty `[Node.QP2P]` table. There is no difference from Go. Run with Go and Rust `dumpconfig` on a file holding only `[Node.QP2P]`, with `--qlight.server`:
  - Both decode a zero config and both dump `ListenAddr = ""` with `MaxPeers = 10`.
  - With `--qlight.server.p2p.port 42999` both dump `ListenAddr = ":42999"`.
  - With an empty address neither server listens. Go p2p/server.go:460, :486 and Rust crates/p2p/src/server.rs:554, :616 both take the "neither dialing nor listening" path.
- Open point (b), the round-trip test needing `--datadir`. The test is sound, and the lock was real but not a geth node.
  - Run: Go and Rust `dumpconfig` on a datadir whose `geth/LOCK` is held both exit 1 with "datadir already used by another process". `makeConfigNode` builds the node and takes the instance lock in both implementations.
  - Code reading: `unknown_toml_keys_are_warned_about` (cli.rs:107) runs `dumpconfig` on the default datadir. cargo runs the tests of one file in parallel, so a round trip on the default datadir would race with it for that lock.
  - An own `--datadir` does not change what the round trip checks.
  - Side finding: cli.rs:107 uses the user's real default datadir (`~/Library/Ethereum` on this Mac). It should get its own `--datadir` as well. That is a test-hygiene item for the test's owner.
- Still not covered: TLS on the qlight link and on the client RPC, external token management, multitenancy, the server permissioning prefix, a client restart.

### I.4 Snap sync, Rust as syncer: PASS (the STATUS row was stale)
- (a) Vacuity, by code reading of the row and by a run for the discriminator. Verdict: not vacuous against a full sync; snap versus fast is settled by the run.
  - The I-SYNC-SNAP row's `syncer-used-snap-sync(no-state-at-1000-on-archive-syncer)` rules out a silent full sync: the archive full-syncer has that state, as I-SYNC-FULL checks.
  - The row cannot tell snap from fast. I added the discriminator with `INTEROP_VERBOSITY=4`. The Rust syncer logs 3 "Starting snapshot sync cycle", 32 "Scheduled account sync task" and 3 "Terminating snapshot sync cycle", the same counts as the Go syncer in the control. It runs the snap/1 path.
- (b) Re-run:
  - Go → Go control: PASS 7/7.
  - Go source → Rust syncer: PASS 6/6, 84 s.
  - Rust source → Go syncer: PASS 7/7, including Go `snapshot verify-state`.
  - Go `snapshot verify-state` on a copy of the Rust-synced datadir: "Verified the state" (4017 accounts, 27046 slots). This output went only to the terminal, and the copy is deleted; the row's PASS does not depend on it.
- (c) Not covered:
  - a resumed snap sync after a stop (the `resume` scenario of `bin/geth/tests/smoke_snap_sync.py`, not run);
  - Rust → Rust;
  - several peers;
  - a pivot move during the sync;
  - state larger than about 4000 accounts;
  - healing under heavy writes.

Harness changes (acceptance/interop/lib.py): `INTEROP_PORTS=LO-HI` picks ports from that range, and `INTEROP_VERBOSITY` sets node verbosity. Defaults are unchanged.
