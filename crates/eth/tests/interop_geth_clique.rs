//! Live interop of the Rust `eth` protocol with the Go `geth` oracle on the auditor datadir D1
//! (clique, 100,150 blocks, 10,122 of them in the freezer): headers/bodies/receipts across the
//! freezer boundary are fetched from Go and compared with Go's JSON-RPC, and a fresh Go node
//! syncs the first part of the chain from the Rust node (whose blocks below 10,122 are read from
//! the freezer). Private copies of the datadir, hard deadlines, Go nodes killed on every path.

mod common;

use common::geth::*;
use common::interop::*;
use quorum_common::Hash;
use quorum_eth::protocols::eth::*;
use quorum_p2p::enode::Node;
use serde_json::{json, Value};
use std::time::Duration;

const NETWORK: u64 = 2026;
const DEADLINE: u64 = 170;

fn hash_of(v: &Value) -> Hash {
    Hash::from_slice(&hex::decode(v.as_str().unwrap().trim_start_matches("0x")).unwrap())
}

fn go_block(g: &Geth, n: u64) -> Value {
    let b = g.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
    assert!(!b.is_null(), "Go has no block {n}");
    b
}

/// Fetches headers, bodies and receipts of `[from, from+count)` from the Go peer and compares
/// them with the Go RPC (and the block roots).
async fn check_range(go: &Geth, p: &std::sync::Arc<Peer>, rx: &mut tokio::sync::mpsc::UnboundedReceiver<(String, Packet)>, from: u64, count: usize) -> usize {
    p.request_headers_by_number(from, count, 0, false).await.unwrap();
    let headers = next_packet(rx, 30, "BlockHeaders", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert_eq!(headers.len(), count, "headers of {from}..+{count}");
    let hashes: Vec<Hash> = headers.iter().map(|h| h.hash()).collect();
    for (i, h) in headers.iter().enumerate() {
        let n = from + i as u64;
        assert_eq!(header_number(h), n);
        // all of them against Go's RPC
        assert_eq!(hashes[i], hash_of(&go_block(go, n)["hash"]), "header {n}");
    }
    p.request_bodies(hashes.clone()).await.unwrap();
    let bodies = next_packet(rx, 30, "BlockBodies", |pk| if let Packet::BlockBodies(b) = pk { Some(b.0) } else { None }).await;
    // serving limits: the answer may be shorter than asked (2 MiB soft limit), never longer
    assert!(!bodies.is_empty() && bodies.len() <= hashes.len());
    let mut txs = 0;
    for (i, b) in bodies.iter().enumerate() {
        let root = quorum_types::derive_sha(&b.transactions, &mut quorum_trie::StackTrie::new(None));
        assert_eq!(root, headers[i].tx_hash, "body {} tx root", from + i as u64);
        txs += b.transactions.len();
    }
    p.request_receipts(hashes.clone()).await.unwrap();
    let receipts = next_packet(rx, 30, "Receipts", |pk| if let Packet::Receipts(r) = pk { Some(r.0) } else { None }).await;
    assert!(!receipts.is_empty() && receipts.len() <= hashes.len());
    for (i, rs) in receipts.iter().enumerate() {
        let root = quorum_types::derive_sha(rs, &mut quorum_trie::StackTrie::new(None));
        assert_eq!(root, headers[i].receipt_hash, "receipts of block {} do not match the header", from + i as u64);
    }
    println!("range {from}..+{count}: {} headers, {} bodies ({txs} txs), {} receipt lists match Go", headers.len(), bodies.len(), receipts.len());
    bodies.len()
}

async fn d1_rust_dials_go(version: u32) {
    let name = format!("d1_rust_dials_go_eth{version}");
    if skip_without_go_oracle(&name) {
        return;
    }
    tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
        let go_dir = unpack_datadir("D1-clique-freezer", "go");
        let rs_dir = unpack_datadir("D1-clique-freezer", "rs");
        let go = Geth::start_on(&go_dir, short_dir("g1"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--immutabilitythreshold", "90000"]);
        go.set_deadline(Duration::from_secs(DEADLINE));
        let c = open_chain(&rs_dir);
        let (backend, mut rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[version]).await;
        srv.add_peer(Node::must_parse(&go.enode_url())).await;
        let p = tokio::time::timeout(Duration::from_secs(30), backend.wait_peer()).await.unwrap_or_else(|_| panic!("no eth peer after 30s; Go log:\n{}", go.log()));
        let head = go.block_number();
        let (phash, _) = p.head();
        assert_eq!(phash, hash_of(&go_block(&go, head)["hash"]), "head hash in Go's status");
        assert!(head >= 100_000);
        // in the freezer / at the freezer boundary / in the key-value store / at the head
        for (from, count) in [(0u64, 256usize), (10_122 - 128, 256), (50_000, 64), (head - 63, 64)] {
            check_range(&go, &p, &mut rx, from, count).await;
        }
        // a header query reaching across the boundary with skip and reverse
        p.request_headers_by_number(10_200, 40, 7, true).await.unwrap();
        let h = next_packet(&mut rx, 30, "BlockHeaders(skip,reverse)", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
        assert_eq!(h.len(), 40);
        for (k, hd) in h.iter().enumerate() {
            assert_eq!(header_number(hd), 10_200 - 8 * k as u64);
        }
        // the state root node of the head
        let root = c.chain.current_header().root;
        p.request_node_data(vec![root]).await.unwrap();
        let nodes = next_packet(&mut rx, 30, "NodeData", |pk| if let Packet::NodeData(n) = pk { Some(n.0) } else { None }).await;
        assert_eq!(nodes.len(), 1);
        assert_eq!(quorum_common::keccak256(&nodes[0]), root);
        srv.stop().await;
    })
    .await
    .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
}

#[test]
fn d1_rust_dials_go_eth66() {
    run_test(d1_rust_dials_go(ETH66))
}

#[test]
fn d1_rust_dials_go_eth65() {
    run_test(d1_rust_dials_go(ETH65))
}

/// A fresh Go node syncs the first part of the clique chain from the Rust node (the Rust chain
/// is the D1 copy; serving reads the freezer for the first 10,122 blocks).
#[test]
fn d1_go_full_syncs_from_rust() {
    if skip_without_go_oracle("d1_go_full_syncs_from_rust") {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let rs_dir = unpack_datadir("D1-clique-freezer", "rs");
            let c = open_chain(&rs_dir);
            let (backend, _rx) = InteropBackend::new(&c, NETWORK);
            let srv = start_server(backend.clone(), "quorum-rs-interop", &[ETH66]).await;
            let go = Geth::start_fresh(&format!("{GENESIS_DIR}/genesis-clique.json"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go.rpc("admin_addPeer", json!([srv.self_node().url_v4()])), json!(true));
            // the freezer boundary (10,122) is crossed
            let target = 12_000u64;
            let deadline = std::time::Instant::now() + Duration::from_secs(90);
            while go.block_number() < target {
                assert!(std::time::Instant::now() < deadline, "Go reached block {} of {target} in 90 s; Go log tail:\n{}", go.block_number(), go.log().lines().rev().take(25).collect::<Vec<_>>().join("\n"));
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let n = go.block_number();
            for k in [1u64, 5_000, 10_121, 10_122, 10_123, n] {
                let gb = go_block(&go, k);
                assert_eq!(hash_of(&gb["hash"]), c.chain.get_block_by_number(k).unwrap().hash(), "block {k}");
            }
            println!("Go synced {n} blocks from the Rust node");
            srv.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("d1_go_full_syncs_from_rust: deadline exceeded"))
    })
}
