# Azure Files stand-in rig (Samba SMB 3 over Docker CIFS volumes)

Written by the evm agent. Everything runs in Docker on one host; nothing touches a cluster.

## What it stands in for

The owner's validators keep `/data/quorum` on an Azure Files share mounted by azurefile-csi with
`file_mode=0777 dir_mode=0777 actimeo=30 mfsymlinks nosharesock` (no `nobrl`, no uid/gid, kernel default
`cache=`, negotiated `vers=`). The rig mounts a Samba 4.19 share the same way
(`docker volume create --driver local --opt type=cifs --opt device=//172.30.0.2/share/<dir>
--opt o=addr=172.30.0.2,username=azure,password=azurepw,file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock`).
Samba cannot tell us Azure's lock timeout for a vanished client, Azure's directory fsync/rename error codes, or
its latency; those stay open.

## Pieces

| file | use |
|---|---|
| `samba/` | Dockerfile, smb.conf (SMB 3.0-3.1.1), start.sh (user `azure`/`azurepw`); container `evmcifs-smb` at 172.30.0.2 on network `evmcifs` (172.30.0.0/24) |
| `genesis.json`, `cfg/`, `node.sh`, `net.sh` | five QBFT validators (owner's genesis shape, extraData rebuilt for 5 validators, block period 1 s / empty 1 s), the owner's pod script (`init` every start, cp steps, his flag line), `net.sh start N IMAGE VOLUME` starts validator N (v1 with `--cpus 1 --memory 2g`) |
| `phases.sh`, `phase.py`, `tools.py`, `rpc.py` | Phase 0 restart all, 1 Go->Go control, 2 Go->Rust, 3 Rust->Go on the same datadir; checks rotation, v1's turns, late blocks, error lines |
| `kills.sh` | SIGKILL of v1 then restart (rs->rs, rs->go, go->go, go->rs) with a keeper container holding the mount |
| `dbprobe.sh`, `dbprobe-all.sh` | database-level lock matrix with the Go oracle `hold`/`fhold` and `examples/lockprobe` (see crates/ethdb) |

Build inputs not in the tree: a Rust binary at `bin-head/geth` (Linux release build of the commit under test, e.g.
`docker run ... rust:1.100.1-bookworm cargo build --release --locked -p quorum-geth`) and the file `rs-args.txt` containing
`--user 0 -v <dir>/bin-head/geth:/usr/local/bin/geth:ro quorum-rs-evmcifs:<tag>` (any image with `sh`, `cp`, `rm`, `mkdir`);
for dbprobe the Go oracle cross built for linux (`oracle/oracle-linux`, from crates/ethdb/tests/oracle) and `bin-fix/lockprobe`.
Set up: `docker network create --subnet 172.30.0.0/24 evmcifs`, build and run the Samba image with `-v evmcifs-backing:/share`
at 172.30.0.2, create the CIFS volume `evmcifs-a` on a share subdirectory, start v1..v5, wait until the chain has more than 1024 blocks.

## The validators and the proposer order

| node | checksummed address |
|---|---|
| v1 | 0xcBAd4513dD85131C804fC2B0d494b29aA0073Ac4 |
| v2 | 0x856428Ab8702445Ee2eACb81eD6e3c8b02C13C51 |
| v3 | 0xA32DF58c7C5E24540C42a44755818C69564916E1 |
| v4 | 0xF1A36915D27fD41e2D9d7C0EB40D0DA5824DFB5a |
| v5 | 0x0DE0a6C48D0B7cF36828C46C4D5C4568e30104B9 |

`acceptance/profile/addrorder.py`: byte order v5 v2 v3 v1 v4, string order v5 v2 v3 v4 v1 (DIFFER). A network that has never been
restarted rotates in byte order; after every node has restarted once it rotates in string order. Only the second state counts:
one restarted validator among never-restarted ones never gets its turn (the four disagree with it about the proposer) whichever binary it runs.

## Result of 2026-12-03 (`phases-cifs-2026-12-03.txt`)

Rust (quorum-rs c2d8513, root, 1 CPU / 2 GB) opens the CIFS datadir of Go v1 at block ~3160, seals every one of its own turns at round 0
(22 own blocks in 108), 0 error lines on the five nodes, one late block as in the Go control; rollback to Go the same. The checkpoint
snapshot written by Rust at block 4096 is byte identical to Go's. Database and instance locks exclude Go and Rust in both directions on the same and
on a second mount and no stale lock remains after SIGKILL (needs commit ae9fc0a: before it Rust could not open the database on this mount).

## More scripts and what they measured (2026-12-03, `results-2026-12-03/`)

Build input for the later runs: a release `geth` of the commit under test at `bin-rel/geth` (`build-rel.sh CTXDIR OUTDIR`; the commit
used was 9e3e9f4, sha256 272eccfd83107571e911b5ab7f9880a5fb547891d442353bdf3ecdcc8b9a1847). `killrep.py` and `big/` use it; the older
scripts use `rs-args.txt`. Docker VM: 12 CPUs, 8 GB; the Samba share is a Docker volume `evmcifs-backing`.

| script | what | result file |
|---|---|---|
| `kills.sh` | SIGKILL of v1 and restart, once per combination (first run, binary c2d8513) | `kills-first-run-c2d8513.txt` |
| `killrep.py [combos] [reps] [own,pre]` + `killrep-sum.py` | SIGKILL of v1 on the CIFS mount, restart, 5 repetitions x {rs,go}->{rs,go} x kill right after v1's own block (`own`) or right after v4's block (`pre`); per run seconds to first peer / all 4 peers / first imported block / first own block, late blocks, logs | `killrep-head.jsonl`, `killrep-summary.txt`, `killrep-c2d8513-own-rs-rs.jsonl` (old binary) |
| `stall.sh IMPL SECONDS`, `stalls-all.sh` | `docker pause` of the Samba container for 10/30/120 s right after v4 sealed (v1 proposes next); does v1 miss its turn, exit, restart | `stall-{rs,go}-{10,30,120}.txt` |
| `stall2.sh IMPL s\|b SECONDS` | `s`: SIGTERM (`docker stop`) while the share is paused; `b`: geth starts (`node-delay.sh`, 6 s after the container) while the share is paused | `stall2-*.txt` |
| `lockvanish.sh IMPL [MAXSECS]` | holder geth on one mount, its TCP connection to Samba dropped with iptables (source port, no FIN), holder killed, a second mount of the same directory tries to start geth every 15 s | `lockvanish-{rs,go}.txt` |
| `blockgen/` (`main.go`, `split.py`) | writes N sealed empty QBFT blocks with the real Go istanbul engine (4 validators, 3 commit seals, `period` seconds apart) as an RLP stream for `geth import`; needs the GoQuorum checkout (see `go.mod` replace line) | not committed (1.7 GB for 2,000,000 blocks) |
| `big/mkgold.sh` | `geth init` + `geth import` of part 1 and part 2 with Go 24.4 into volumes; the datadir must then run in Go until "Finished upgrading chain index" (bloombits sections, a running node has them) | |
| `big/bigrun.sh TAG IMPL FS SRCVOL STEPS`, `big/bigall.sh`, `big/catchall.sh`, `big/bigtable.py` | copy of the golden datadir to a fresh local or CIFS volume; steps g (graceful stop), k (SIGKILL), c (catch up 5,000 blocks from the peer `big/peer.sh`); cgroup v2 memory every 100 ms, phase marks, oom events, `web3_clientVersion` of the binary measured | `big-startup-2M.txt` |
| `big/attr.sh` | anon memory of the Rust node on the 2M-block datadir for flag variants | |

Memory samples are labelled with the binary's `web3_clientVersion` (`client` file in each run directory), not with the container name.

### Summary of the results (details in the files)

- Production-shaped datadir (2,000,000 empty sealed QBFT blocks, 1.0 GB chaindata, `--cpus 1 --memory 2g`, owner's script with `geth init` every start):
  Rust and Go start in 1.3-3.5 s (HTTP up), peak cgroup memory 55-140 MiB (the 135-140 MiB peaks are the first start after a copy, page cache of a cold DB), anon 30-63 MiB, no OOM kill, graceful stop 0.4-0.6 s, SIGKILL then restart without a repair step (both).
  Local disk and CIFS give the same numbers within noise. Catching up 5,000 blocks from a peer: Rust 16.5-22 s and 158-165 MiB peak (anon 71-81); Go 24-28.6 s and 374-385 MiB peak (anon 297-306).
- A Go node that has no bloombits sections for a 2M-block chain (a datadir made by `geth import`) re-indexes all of them at start: 1.2-1.5 GB anon, about 2.5 minutes. Rust at the build measured here (9e3e9f4) did not build them (peak 55 MiB on the same datadir); since 0373415 the node runs the same indexer as Go (figures in the bloombits paragraph below), and on a datadir Go has already indexed it rebuilds nothing (`results-2026-12-03/big-startup-2M-0373415.txt`).
- The first Rust open of a database that Go closed gracefully replays Go's journal: about 46 MB of glibc heap (C++ LevelDB) and 2 s CPU, in the `geth init` process of the owner's script. It scales with the unflushed journal (Go's write buffer is 128 MiB at cache 1024).
- Share stall (Samba paused 10/30/120 s mid-seal): steady-state sealing never touches the share synchronously (buffered writes only), no missed turn, no exit, no error, Go and Rust. A SIGTERM during the stall waits for the share (docker stop returns when it comes back; exit 0); start during the stall waits for the share.
- Vanished client (connection cut, process unkillable in D state): the second mount is refused ("permission denied", the locks the server still holds) for about 200 s on Samba, Go 201 s and Rust 205 s. What Azure Files does is not known from this.

## First open after Go, bloombits and eth_getLogs (2026-12-03, `results-2026-12-03/journal-*`, `getlogs-*`, `bloom-*`)

Extra tools: `tailgen/` (sealed QBFT tail with real transactions on top of block N: modes `state`, `logs` = two event emitters, `bulk` = 62 KB
transactions; Go `core.GenerateChain` + the real istanbul engine), `bloomtool/` (offline `dump` / `drop` / `count` of the bloombits index of a
datadir, goleveldb), `big/mkjournal.sh`, `big/journalall.sh`, `big/oomfollow.sh`, `big/logq.py` + `big/logsrun.sh` (eth_getLogs battery with sha of
each result), `big/nodeonce.sh`, `big/partial.sh`, `big/reorg.sh`, `big/sealcheck.sh`, `big/cmpall.sh`.

- Journal worst case (Go-closed datadir with 66 MB / 143 MB `*.log`, owner's script, `--memory 1g|2g`, local and CIFS, Go and Rust): HTTP up in 1.2-3.1 s,
  peak 169-388 MiB, no OOM. `geth init` opens with the minimum cache (4 MiB write buffer), so the journal is replayed in 4 MiB pieces there (Rust
  `crates/ethdb/leveldb/db/db_impl.cc` `RecoverLogFile`, flush at `write_buffer_size`; Go `leveldb/db.go` `recoverJournal`). Without `geth init` the node
  open replays up to the 192 MiB write buffer (Go 170 MiB anon, Rust 185 MiB); at a 160 MiB limit Rust was OOM-killed once, the journal was already
  consumed, the second start came up in 1 s and Go opened the datadir.
- Bloombits: with the indexer wired (`quorum_core::bloom_indexer::start_bloom_indexer`, `ChainBackend::with_bloom_indexer`) eth_getLogs over 2M blocks
  takes 0.4-1.5 s instead of 25 s, results equal to Go (`getlogs-ra-*`). The index written by Rust is byte-identical to Go's (`bloomtool dump`), a catch-up
  interrupted by SIGKILL can be continued by the other implementation (`bloom-partial-kill-continue.txt`), a reorg across sections gives identical datadirs
  (`bloom-reorg.txt`); catch-up of 494 sections on an un-indexed 2M-block datadir: Rust 112 s / 538 MiB anon, Go 214 s / 1,362 MiB; sealing is not blocked
  (`bloom-sealcheck-*.txt`). Timings were taken one container at a time on a shared host (host load1 40-65, Docker VM load1 1.6-2.7).
