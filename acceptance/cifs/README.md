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
