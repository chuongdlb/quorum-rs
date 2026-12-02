//! Fast sync against the Go oracle, both directions, over the real protocol.
//!
//! A single-signer clique chain (period 0: a block per transaction, `--gcmode archive` on the Go
//! side so the state of the pivot exists) with value transfers to many fresh accounts and
//! contract creations that write storage. The Rust node fast-syncs it (headers, bodies,
//! receipts up to the pivot, the pivot state through `GetNodeData`, then full blocks) and its
//! state is compared with Go's; then the Rust node signs a chain and a Go node fast-syncs it.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use common::{addr_of, ACC1_KEY};
use quorum_common::Address;
use quorum_eth::downloader::SyncMode;
use quorum_p2p::enode::Node;
use serde_json::json;
use std::time::Duration;

const DEADLINE: u64 = 170;

#[test]
fn rust_fast_syncs_from_go() {
    let name = "rust_fast_syncs_from_go";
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
            let go = Geth::start_on(
                &datadir,
                root.clone(),
                &[
                    "--networkid", &NETWORK.to_string(), "--syncmode", "full", "--gcmode", "archive", "--allow-insecure-unlock", "--unlock", &go_addr_s, "--password", pwfile.to_str().unwrap(),
                    "--mine", "--miner.threads", "1", "--miner.etherbase", &go_addr_s,
                ],
            );
            go.set_deadline(Duration::from_secs(DEADLINE));

            let created = go_workload(&go, 150).await;
            let target = go.block_number();
            assert!(target >= 140, "the workload made {target} blocks");
            println!("Go chain: {target} blocks, {} paid accounts, {} contracts", created.sinks.len(), created.contracts.len());

            // The Rust node fast-syncs it
            let rs = start_rust_node_with_mode(&genesis_file, NETWORK, "quorum-rs-fast", None, false, SyncMode::FAST_SYNC).await;
            assert!(rs.handler.fast_sync_enabled(), "fast sync is requested on an empty chain");
            rs.server.add_peer(Node::must_parse(&go.enode_url())).await;
            wait_rust_block(&rs, target, Duration::from_secs(60), || tail(&go)).await;
            assert!(!rs.handler.fast_sync_enabled(), "fast sync was auto disabled after the cycle");

            // The chain is the same, block by block, with the same receipts
            for n in [1, 10, 63, 64, 65, target - 65, target - 64, target - 63, target] {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), true]));
                let b = rs.chain.get_block_by_number(n).unwrap_or_else(|| panic!("Rust has no block {n}"));
                assert_eq!(b.hash(), hash_of(&g["hash"]), "block {n}; {}", tail(&go));
                assert_eq!(b.header().root, hash_of(&g["stateRoot"]), "state root of block {n}");
                let td = rs.chain.get_td(&b.hash(), n).unwrap();
                assert_eq!(format!("{td:#x}"), g["totalDifficulty"].as_str().unwrap(), "td of block {n}");
                for t in g["transactions"].as_array().unwrap() {
                    let th = hash_of(&t["hash"]);
                    let gr = go.rpc("eth_getTransactionReceipt", json!([format!("{th:#x}")]));
                    let rr = rs.chain.get_receipts_by_hash(&b.hash()).unwrap_or_else(|| panic!("Rust has no receipts of block {n}"));
                    let r = rr.iter().find(|r| r.tx_hash == th).unwrap_or_else(|| panic!("Rust has no receipt of {th:x}"));
                    assert_eq!(r.status, 1);
                    assert_eq!(format!("{:#x}", r.cumulative_gas_used), gr["cumulativeGasUsed"].as_str().unwrap());
                    assert_eq!(r.contract_address, if gr["contractAddress"].is_null() { Address::default() } else { hash_of(&gr["contractAddress"]).to_address() }, "contract address in the receipt of {th:x}");
                }
            }
            // Fast sync really happened: the pivot state came over the wire, the blocks before
            // the pivot were never executed (no state), those after it were
            let progress = rs.handler.downloader.progress();
            assert!(progress.pulled_states > 0, "no state entries were downloaded: {progress:?}");
            let pivot = target - 64;
            assert!(!rs.chain.has_state(&rs.chain.get_block_by_number(10).unwrap().root()), "the state of block 10 exists: it was executed, not fast synced");
            assert!(rs.chain.has_state(&rs.chain.get_block_by_number(pivot).unwrap().root()), "no state at the pivot");
            for n in [pivot, target] {
                assert_same_state(&go, &rs, n, &created);
            }
            assert_complete_state(&rs, target, &created);
            println!("Rust fast-synced {target} blocks; {} state entries downloaded", progress.pulled_states);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// The Rust node signs a chain (one block per transaction) and a fresh Go node fast-syncs it:
/// Go picks the pivot 64 blocks below the head, downloads its state with `GetNodeData` from the
/// Rust node (served out of the Rust trie database), then imports the rest block by block.
#[test]
fn go_fast_syncs_from_rust() {
    let name = "go_fast_syncs_from_rust";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let rs = start_rust_clique_miner(&genesis_file, NETWORK, "quorum-rs-signer", rs_key).await;

            // the workload, one transaction per block
            let n = 110u64;
            let mut created = Created { sinks: vec![], contracts: vec![] };
            for i in 0..n {
                let (tx, sink) = workload_tx(i);
                for r in rs.txpool.add_remotes(vec![tx.clone()]) {
                    r.expect("Rust pool accepts the transaction");
                }
                let before = rs.head();
                let start = std::time::Instant::now();
                while rs.head() <= before {
                    assert!(start.elapsed() < Duration::from_secs(20), "the Rust signer did not seal a block for transaction {i} (head {before})");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let b = rs.chain.get_block_by_number(before + 1).unwrap();
                assert!(b.transactions().iter().any(|t| t.hash() == tx.hash()), "transaction {i} is in block {}", before + 1);
                match sink {
                    Some(a) => created.sinks.push((a, i)),
                    None => created.contracts.push((quorum_crypto::create_address(addr_of(ACC1_KEY), i), i)),
                }
            }
            let target = rs.head();
            assert!(target >= n, "the workload made {target} blocks");
            rs.miner.as_ref().unwrap().stop();
            println!("Rust chain: {target} blocks, {} paid accounts, {} contracts", created.sinks.len(), created.contracts.len());

            // a fresh Go node fast-syncs it
            let go = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "fast"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go.rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
            wait_go_block(&go, target, Duration::from_secs(60)).await;

            for n in [1, 10, 63, 64, 65, target - 65, target - 64, target - 63, target] {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
                assert_eq!(hash_of(&g["hash"]), rs.hash_at(n), "block {n} fast-synced by Go; {}", tail(&go));
                assert_eq!(hash_of(&g["stateRoot"]), rs.chain.get_block_by_number(n).unwrap().header().root, "state root of block {n}");
            }
            // Go's state at the head is the Rust node's (balances, nonces, code, storage)
            assert_same_state(&go, &rs, target, &created);
            // receipts: Go imported them from the Rust node's answers
            for i in [0u64, 1, 2, 40, target / 2, target - 1] {
                let (tx, _) = workload_tx(i);
                let gr = go.rpc("eth_getTransactionReceipt", json!([format!("{:#x}", tx.hash())]));
                assert_eq!(gr["status"], "0x1", "receipt of transaction {i} on the Go node; {}", tail(&go));
            }
            let log = go.log();
            assert!(log.contains("Imported new state entries"), "Go did not run a state sync; {}", tail(&go));
            println!("Go fast-synced {target} blocks from Rust");
            // after a clean stop `geth snapshot verify-state` walks the whole state of the head
            let mut go = go;
            go.stop_clean();
            let v = go.snapshot_verify_state();
            let out = format!("{}{}", String::from_utf8_lossy(&v.stdout), String::from_utf8_lossy(&v.stderr));
            println!("geth snapshot verify-state: {}", out.lines().rev().take(6).collect::<Vec<_>>().join(" | "));
            assert!(v.status.success(), "geth snapshot verify-state failed on the fast-synced datadir:\n{out}");
            drop(go);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
