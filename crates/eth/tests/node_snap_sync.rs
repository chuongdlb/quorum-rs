//! Snap sync against the Go oracle, both directions, over the real `snap/1` protocol.
//!
//! The same single-signer clique chain as `node_fast_sync` (a block per transaction). The source
//! keeps sealing while the other side syncs: a Go node serves `snap/1` only for roots its
//! snapshot tree still holds, so the pivot (head - 64) has to stay servable and the downloader has
//! to follow a moving pivot, exactly as in the interop row I-SYNC-SNAP.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use common::{addr_of, ACC1_KEY};
use quorum_eth::downloader::SyncMode;
use quorum_p2p::enode::Node;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const DEADLINE: u64 = 230;

fn merge(mut a: Created, b: Created) -> Created {
    a.sinks.extend(b.sinks);
    a.contracts.extend(b.contracts);
    a
}

/// Waits until `f` is true (bounded by the deadlines of the test body).
async fn until(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Rust syncs by snap from a Go signer that keeps sealing while it does.
#[test]
fn rust_snap_syncs_from_go() {
    let name = "rust_snap_syncs_from_go";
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
            let (genesis_file, root) = genesis(&go_addr);

            let datadir = root.join("go");
            let geth = geth_path();
            let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
            ok(std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", &genesis_file]).output().unwrap(), "geth init");
            let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
            std::fs::write(&keyfile, &go_key_hex).unwrap();
            std::fs::write(&pwfile, "pw").unwrap();
            ok(
                std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(),
                "geth account import",
            );
            let go_addr_s = format!("0x{}", addr_hex(&go_addr));
            // no --gcmode archive: the snapshot (which serves snap/1) is off in archive mode
            let go = Geth::start_on(
                &datadir,
                root.clone(),
                &[
                    "--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &go_addr_s, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1",
                    "--miner.etherbase", &go_addr_s,
                ],
            );
            go.set_deadline(Duration::from_secs(DEADLINE));
            let go = Arc::new(go);

            let created = go_workload(&go, 150).await;
            // let Go's snapshot tree get going before the syncer asks for it
            let before = go.block_number();
            assert!(before >= 140, "the workload made {before} blocks");

            // the source keeps sealing during the sync
            let stop = Arc::new(AtomicBool::new(false));
            let bg = {
                let (go, stop) = (go.clone(), stop.clone());
                tokio::spawn(async move {
                    let mut c = Created { sinks: vec![], contracts: vec![] };
                    let mut i = 150u64;
                    while !stop.load(Ordering::SeqCst) {
                        let (tx, sink) = workload_tx(i);
                        let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx)));
                        go.rpc("eth_sendRawTransaction", json!([raw]));
                        let r = wait_receipt(&go, &tx.hash()).await;
                        assert_eq!(r["status"], "0x1");
                        match sink {
                            Some(a) => c.sinks.push((a, i)),
                            None => c.contracts.push((hash_of(&r["contractAddress"]).to_address(), i)),
                        }
                        i += 1;
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                    c
                })
            };

            let rs = start_rust_node_with_mode(&genesis_file, NETWORK, "quorum-rs-snap", None, true, SyncMode::SNAP_SYNC).await;
            assert!(rs.handler.fast_sync_enabled(), "snap sync is requested on an empty chain");
            rs.server.add_peer(Node::must_parse(&go.enode_url())).await;
            wait_rust_block(&rs, before + 20, Duration::from_secs(90), || tail(&go)).await;
            // the cycle ends a moment after the head passes the target (the source keeps sealing)
            until("snap sync to be auto disabled after the cycle", Duration::from_secs(30), || !rs.handler.fast_sync_enabled()).await;

            // Keep the source sealing until the Rust node has caught up with its head. A block
            // sealed while the node is still far behind can legitimately be dropped by the
            // block fetcher (it is more than MAX_QUEUE_DIST ahead), and with the workload
            // stopped no later block would announce it again.
            let caught_up = go.block_number();
            wait_rust_block(&rs, caught_up, Duration::from_secs(60), || tail(&go)).await;

            // stop the workload, let both settle on one head
            stop.store(true, Ordering::SeqCst);
            let created = merge(created, bg.await.unwrap());
            let target = go.block_number();
            wait_rust_block(&rs, target, Duration::from_secs(60), || tail(&go)).await;
            assert_eq!(rs.hash_at(target), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]), "head hash");

            // the sync really was a snap sync: the accounts came over snap/1, none through
            // GetNodeData
            let (accounts, codes, slots, healed) = rs.handler.downloader.snap_syncer.totals();
            println!("snap sync downloaded {accounts} accounts, {codes} codes, {slots} slots, healed {healed} trie nodes");
            assert!(accounts > 100 && slots > 0 && codes > 0, "the snap syncer downloaded nothing: {accounts} {codes} {slots}");
            assert_eq!(rs.handler.downloader.progress().pulled_states, 0, "state entries came through GetNodeData");
            assert!(!rs.chain.has_state(&rs.chain.get_block_by_number(10).unwrap().root()), "the state of block 10 exists: it was executed, not synced");

            assert_same_state(&go, &rs, target, &created);
            assert_complete_state(&rs, target, &created);
            for n in [1, 10, 64, target - 65, target] {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
                let b = rs.chain.get_block_by_number(n).unwrap_or_else(|| panic!("Rust has no block {n}"));
                assert_eq!(b.hash(), hash_of(&g["hash"]), "block {n}");
                assert_eq!(b.header().root, hash_of(&g["stateRoot"]), "state root of block {n}");
            }
            println!("Rust snap-synced {target} blocks from Go ({} accounts created)", created.sinks.len() + created.contracts.len());
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// A fresh Go node snap-syncs from the Rust signer, which keeps sealing, and Go's own
/// `snapshot verify-state` then passes on its datadir.
#[test]
fn go_snap_syncs_from_rust() {
    let name = "go_snap_syncs_from_rust";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let rs = Arc::new(start_rust_clique_miner_snap(&genesis_file, NETWORK, "quorum-rs-signer", rs_key).await);

            // one transaction per block, i is in block i + 1
            let send = {
                let rs = rs.clone();
                move |i: u64| {
                    let rs = rs.clone();
                    async move {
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
                }
            };
            let mut created = Created { sinks: vec![], contracts: vec![] };
            for i in 0..110u64 {
                let (s, c) = send(i).await;
                created.sinks.extend(s);
                created.contracts.extend(c);
            }
            assert!(rs.head() >= 110);

            // a fresh Go node snap-syncs it while the signer keeps going
            let go = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "snap"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go.rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
            let mut i = 110u64;
            let mut stalled = std::time::Instant::now();
            let mut best = 0;
            while go.block_number() < rs.head() || i < 150 {
                let (s, c) = send(i).await;
                created.sinks.extend(s);
                created.contracts.extend(c);
                i += 1;
                let n = go.block_number();
                if n > best {
                    best = n;
                    stalled = std::time::Instant::now();
                }
                assert!(stalled.elapsed() < Duration::from_secs(20), "Go stalled at {n} of {}; {}", rs.head(), sync_log(&go));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            rs.miner.as_ref().unwrap().stop();
            let target = rs.head();
            wait_go_block(&go, target, Duration::from_secs(60)).await;

            for n in [1, 10, 64, target - 65, target - 64, target] {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
                assert_eq!(hash_of(&g["hash"]), rs.hash_at(n), "block {n} synced by Go; {}", tail(&go));
                assert_eq!(hash_of(&g["stateRoot"]), rs.chain.get_block_by_number(n).unwrap().header().root, "state root of block {n}");
            }
            assert_same_state(&go, &rs, target, &created);
            let log = go.log();
            assert!(log.contains("Starting snapshot sync cycle"), "no snapshot sync cycle in Go's log; {}", sync_log(&go));
            assert!(!log.contains("Imported new state entries"), "Go ran a GetNodeData state sync: {}", sync_log(&go));
            println!("Go snap-synced {target} blocks from Rust");

            let mut go = go;
            go.stop_clean();
            let v = go.snapshot_verify_state();
            let out = format!("{}{}", String::from_utf8_lossy(&v.stdout), String::from_utf8_lossy(&v.stderr));
            println!("geth snapshot verify-state: {}", out.lines().rev().take(4).collect::<Vec<_>>().join(" | "));
            assert!(v.status.success(), "geth snapshot verify-state failed on the snap-synced datadir:\n{out}");
            drop(go);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
