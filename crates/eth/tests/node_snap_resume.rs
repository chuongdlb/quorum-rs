//! Rule 10 for snap sync: a snap sync interrupted by one implementation is resumed by the other
//! from the same database (Go's `syncProgress` JSON, the flat state written so far, the header
//! chain), in both directions.
//!
//! The interruption is produced by killing the syncing node mid-way: a relay between the syncer
//! and its source stops forwarding after a byte budget (so the sync is part way through the
//! state, with a persisted status that has pending tasks), and the syncer is then stopped with
//! SIGINT (Go) or `Ethereum.Stop` (Rust), which is when both persist their status.

mod common;

use common::geth::*;
use common::node::*;
use common::proxy::StallProxy;
use common::workload::*;
use common::{addr_of, ACC1_KEY};
use quorum_common::Address;
use quorum_eth::downloader::SyncMode;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const DEADLINE: u64 = 280;
const ACCOUNTS: u64 = 40_000;
const CONTRACTS: u64 = 2;
const SLOTS: u64 = 30_000;

/// Bytes the relay forwards before it stalls: about a third of the transfer (the whole sync
/// moves 1.9 MB on the wire, the snap messages are snappy compressed and this state is very
/// regular). `SNAP_RESUME_BUDGET` overrides.
fn budget() -> u64 {
    std::env::var("SNAP_RESUME_BUDGET").ok().and_then(|s| s.parse().ok()).unwrap_or(600_000)
}

fn level_db(dir: &Path, readonly: bool) -> Arc<dyn quorum_ethdb::Database> {
    quorum_ethdb::rawdb::new_level_db_database(dir, 64, 64, "snap-resume", readonly).expect("open the leveldb")
}

/// The pending tasks of a persisted status: (tasks, account tasks with chunked contracts,
/// accounts synced).
fn describe(status: &Value) -> (usize, usize, u64) {
    let tasks = status["Tasks"].as_array().expect("Tasks");
    let chunked = tasks.iter().filter(|t| !t["SubTasks"].as_object().expect("SubTasks").is_empty()).count();
    (tasks.len(), chunked, status["AccountSynced"].as_u64().unwrap())
}

/// A Go status has the exported fields of `syncProgress` in declaration order; a status written
/// by Rust must be byte-compatible with what Go's `json.Marshal` produces.
fn assert_go_field_order(raw: &[u8]) {
    let text = std::str::from_utf8(raw).unwrap();
    let order = [
        "Tasks", "AccountSynced", "AccountBytes", "BytecodeSynced", "BytecodeBytes", "StorageSynced", "StorageBytes", "TrienodeHealSynced", "TrienodeHealBytes", "TrienodeHealDups",
        "TrienodeHealNops", "BytecodeHealSynced", "BytecodeHealBytes", "BytecodeHealDups", "BytecodeHealNops",
    ];
    let mut at = 0;
    for name in order {
        let pos = text.find(&format!("\"{name}\":")).unwrap_or_else(|| panic!("{name} missing in {text}"));
        assert!(pos >= at, "{name} out of order in {text}");
        at = pos;
    }
}

fn copy_files(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "LOCK" || e.file_name() == "ancient" || e.file_type().unwrap().is_dir() {
            continue;
        }
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

fn clear_files(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_name() == "ancient" || e.file_type().unwrap().is_dir() {
            continue;
        }
        std::fs::remove_file(e.path()).unwrap();
    }
}

fn go_init(root: &Path, datadir: &Path, genesis_file: &str) {
    let out = std::process::Command::new(geth_path()).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", genesis_file]).output().unwrap();
    assert!(out.status.success(), "geth init: {}", String::from_utf8_lossy(&out.stderr));
    let _ = root;
}

/// Sends the workload transaction `i` to the Rust signer and waits for its block.
async fn rust_send(rs: &RustNode, i: u64) -> (Option<(Address, u64)>, Option<(Address, u64)>) {
    let (tx, sink) = workload_tx(i);
    let before = rs.head();
    for r in rs.txpool.add_remotes(vec![tx.clone()]) {
        r.expect("Rust pool accepts the transaction");
    }
    let start = std::time::Instant::now();
    while rs.head() <= before {
        assert!(start.elapsed() < Duration::from_secs(20), "the Rust signer did not seal a block for transaction {i} (head {before})");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    match sink {
        Some(a) => (Some((a, i)), None),
        None => (None, Some((quorum_crypto::create_address(addr_of(ACC1_KEY), i), i))),
    }
}

/// Go syncs from the Rust signer through the stalling relay and is interrupted by SIGINT; the
/// Rust node then resumes the sync from Go's datadir.
#[test]
fn rust_resumes_go_interrupted_snap_sync() {
    let name = "rust_resumes_go_interrupted_snap_sync";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            init_log();
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, root) = genesis_big(&rs_addr, ACCOUNTS, CONTRACTS, SLOTS);
            let src = start_rust_clique_miner_snap(&genesis_file, NETWORK, "quorum-rs-signer", rs_key).await;
            for i in 0..110u64 {
                rust_send(&src, i).await;
            }
            // a source serves snap/1 only from a generated snapshot
            if let Some(snaps) = src.chain.snapshots() {
                let s = snaps.clone();
                tokio::task::spawn_blocking(move || s.wait_build()).await.unwrap();
            }
            let src_url = src.server.self_node().url_v4();
            let proxy = StallProxy::start(enode_port(&src_url), budget()).await;

            // Go snap-syncs through the relay until it stalls, then is interrupted
            let mut go = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "snap"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go.rpc("admin_addPeer", json!([enode_with_port(&src_url, proxy.port)])), json!(true));
            assert!(proxy.wait_stalled(Duration::from_secs(90)).await, "the relay forwarded only {} bytes in 90 s; {}", proxy.forwarded.load(Ordering::SeqCst), sync_log(&go));
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(go.block_number(), 0, "Go finished the state before it was interrupted: raise the relay budget; {}", sync_log(&go));
            go.stop_clean();
            let chaindata = go.datadir.join("geth").join("chaindata");

            // what Go persisted
            let status = {
                let db = level_db(&chaindata, true);
                let raw = quorum_ethdb::rawdb::read_snapshot_sync_status(&*db);
                assert!(!raw.is_empty(), "Go persisted no snap sync status; {}", sync_log(&go));
                assert_go_field_order(&raw);
                let v = read_sync_status(&*db).unwrap();
                db.close().unwrap();
                v
            };
            let (tasks, chunked, synced) = describe(&status);
            println!("Go was interrupted with {tasks} pending account tasks ({chunked} with chunked contracts), {synced} accounts synced, relay forwarded {} bytes", proxy.forwarded.load(Ordering::SeqCst));
            assert!(tasks > 0 && synced > 0, "the interruption left nothing to resume: {status}");

            // the source moves on while the syncer is down: the resumed sync has a new pivot
            for i in 110..140u64 {
                rust_send(&src, i).await;
            }

            // Rust resumes on Go's database
            let db = level_db(&chaindata, false);
            let rs = start_rust_node_on(&genesis_file, NETWORK, "quorum-rs-resume", true, SyncMode::SNAP_SYNC, db.clone()).await;
            assert!(rs.handler.fast_sync_enabled(), "snap sync is resumed on a chain without a block");
            rs.server.add_peer(quorum_p2p::enode::Node::must_parse(&src_url)).await;
            let target = src.head();
            wait_rust_block(&rs, target, Duration::from_secs(120), || String::new()).await;
            assert_eq!(rs.hash_at(target), src.hash_at(target), "head hash");
            let (accounts, codes, slots, healed) = rs.handler.downloader.snap_syncer.totals();
            println!("Rust resumed: counters {accounts} accounts, {codes} codes, {slots} slots, {healed} healed trie nodes");
            assert!(accounts >= synced, "the counters of Go's status were not carried on: {accounts} < {synced}");
            assert!(accounts as usize >= ACCOUNTS as usize, "not all accounts were synced: {accounts}");

            // the state is complete and the same as the source's
            assert_eq!(count_state(&rs, target), count_state(&src, target), "accounts and slots of the head state");
            assert_eq!(rs.chain.get_block_by_number(target).unwrap().root(), src.chain.get_block_by_number(target).unwrap().root());
            // Go never deletes the status (`DeleteSnapshotSyncStatus` has no caller): the finished
            // sync leaves one with no pending task
            let left = read_sync_status(&*db).expect("the finished sync keeps its status, as Go does");
            assert!(left["Tasks"].as_array().unwrap().is_empty(), "the finished sync left pending tasks: {left}");

            // Go can read what Rust completed: after the snapshot is built and the node stopped
            // cleanly, `geth snapshot verify-state` walks the state of the head
            if let Some(snaps) = rs.chain.snapshots() {
                snaps.wait_build();
            }
            rs.stop_and_close().await;
            let v = std::process::Command::new(geth_path()).env("PRIVATE_CONFIG", "ignore").args(["--datadir", go.datadir.to_str().unwrap(), "snapshot", "verify-state"]).output().unwrap();
            let out = format!("{}{}", String::from_utf8_lossy(&v.stdout), String::from_utf8_lossy(&v.stderr));
            println!("geth snapshot verify-state on the datadir Go started and Rust finished: {}", out.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
            assert!(v.status.success(), "geth snapshot verify-state failed on the resumed datadir:\n{out}");
            drop(go);
            src.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// Rust syncs from a Go signer (which keeps sealing) through the stalling relay and is stopped;
/// a Go node then resumes from the Rust datadir.
#[test]
fn go_resumes_rust_interrupted_snap_sync() {
    let name = "go_resumes_rust_interrupted_snap_sync";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let go_key_bytes: [u8; 32] = {
                let mut b = [0u8; 32];
                getrandom::fill(&mut b).unwrap();
                b[0] |= 1;
                b
            };
            let go_key_hex = hex::encode(go_key_bytes);
            let go_key = quorum_crypto::hex_to_ecdsa(&go_key_hex).unwrap();
            let go_addr = quorum_crypto::pubkey_to_address(&go_key.public_key());
            let (genesis_file, root) = genesis_big(&go_addr, ACCOUNTS, CONTRACTS, SLOTS);

            let datadir = root.join("go");
            let geth = geth_path();
            let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
            go_init(&root, &datadir, &genesis_file);
            let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
            std::fs::write(&keyfile, &go_key_hex).unwrap();
            std::fs::write(&pwfile, "pw").unwrap();
            ok(
                std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(),
                "geth account import",
            );
            let go_addr_s = format!("0x{}", addr_hex(&go_addr));
            let src = Geth::start_on(
                &datadir,
                root.clone(),
                &[
                    "--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &go_addr_s, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1",
                    "--miner.etherbase", &go_addr_s,
                ],
            );
            src.set_deadline(Duration::from_secs(DEADLINE));
            let src = Arc::new(src);
            go_workload(&src, 110).await;

            // the source keeps sealing: Go serves snap/1 only for roots its snapshot tree holds
            let stop = Arc::new(AtomicBool::new(false));
            let bg = {
                let (src, stop) = (src.clone(), stop.clone());
                tokio::spawn(async move {
                    let mut i = 110u64;
                    while !stop.load(Ordering::SeqCst) {
                        let (tx, _) = workload_tx(i);
                        let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx)));
                        src.rpc("eth_sendRawTransaction", json!([raw]));
                        wait_receipt(&src, &tx.hash()).await;
                        i += 1;
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                })
            };
            let src_url = src.enode_url();
            let proxy = StallProxy::start(src.port, budget()).await;

            // Rust snap-syncs on a persistent database until the relay stalls
            let rsdir = root.join("rs-chaindata");
            std::fs::create_dir_all(&rsdir).unwrap();
            let db = level_db(&rsdir, false);
            let rs = start_rust_node_on(&genesis_file, NETWORK, "quorum-rs-snap", true, SyncMode::SNAP_SYNC, db.clone()).await;
            rs.server.add_peer(quorum_p2p::enode::Node::must_parse(&enode_with_port(&src_url, proxy.port))).await;
            assert!(proxy.wait_stalled(Duration::from_secs(90)).await, "the relay forwarded only {} bytes in 90 s", proxy.forwarded.load(Ordering::SeqCst));
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(rs.head(), 0, "Rust finished the state before it was interrupted: raise the relay budget");
            rs.stop_and_close().await;
            drop(rs);

            let status = {
                let db = level_db(&rsdir, true);
                let raw = quorum_ethdb::rawdb::read_snapshot_sync_status(&*db);
                assert!(!raw.is_empty(), "Rust persisted no snap sync status");
                assert_go_field_order(&raw);
                let v = read_sync_status(&*db).unwrap();
                db.close().unwrap();
                v
            };
            let (tasks, chunked, synced) = describe(&status);
            println!("Rust was interrupted with {tasks} pending account tasks ({chunked} with chunked contracts), {synced} accounts synced, relay forwarded {} bytes", proxy.forwarded.load(Ordering::SeqCst));
            assert!(tasks > 0 && synced > 0, "the interruption left nothing to resume: {status}");

            // a Go node on the Rust datadir resumes (the genesis is the one `geth init` wrote)
            let godir = root.join("go2");
            let genesis_for_init = genesis_file.clone();
            go_init(&root, &godir, &genesis_for_init);
            let gochain = godir.join("geth").join("chaindata");
            clear_files(&gochain);
            copy_files(&rsdir, &gochain);
            let go2_root = root.join("go2root");
            std::fs::create_dir_all(&go2_root).unwrap();
            let go = Geth::start_on(&godir, go2_root, &["--networkid", &NETWORK.to_string(), "--syncmode", "snap"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go.rpc("admin_addPeer", json!([src_url])), json!(true));

            stop.store(true, Ordering::SeqCst);
            bg.await.unwrap();
            let target = src.block_number();
            wait_go_block(&go, target, Duration::from_secs(90)).await;
            let want = src.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]));
            let have = go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]));
            assert_eq!(have["hash"], want["hash"], "head hash; {}", sync_log(&go));
            assert_eq!(have["stateRoot"], want["stateRoot"], "state root");
            let log = go.log();
            assert!(log.contains("Scheduled account sync task"), "Go did not resume Rust's persisted tasks; {}", sync_log(&go));
            println!("Go resumed the interrupted sync: head {target}");

            let mut go = go;
            go.stop_clean();
            let v = go.snapshot_verify_state();
            let out = format!("{}{}", String::from_utf8_lossy(&v.stdout), String::from_utf8_lossy(&v.stderr));
            println!("geth snapshot verify-state: {}", out.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
            assert!(v.status.success(), "geth snapshot verify-state failed on the resumed datadir:\n{out}");
            drop(go);
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
