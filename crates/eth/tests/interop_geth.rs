//! Live interop of the Rust `eth` protocol (eth/65 and eth/66) with the Go `geth` oracle on the
//! auditor datadir D2 (QBFT, 163 blocks): Rust dials Go and Go dials Rust, the status handshake
//! (with fork id), and every request message (headers by number/hash/skip/reverse, bodies,
//! receipts, node data, pooled transactions) answered by Go to Rust (compared with Go's own
//! JSON-RPC view of the chain) and by Rust to Go (a fresh Go node full/fast-syncs the chain from
//! the Rust node through the real protocol). Work happens on private copies of the datadir.
//! Every test has a 50 s deadline and the Go nodes are killed on every exit path.

mod common;

use common::geth::*;
use common::interop::*;
use quorum_common::Hash;
use quorum_eth::protocols::eth::*;
use quorum_p2p::enode::Node;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const NETWORK: u64 = 2026;

fn hash_of(v: &Value) -> Hash {
    let b = hex::decode(v.as_str().unwrap().trim_start_matches("0x")).unwrap();
    Hash::from_slice(&b)
}

fn hex_num(n: u64) -> String {
    format!("{n:#x}")
}

/// Go's view of block `n` (hashes only).
fn go_block(g: &Geth, n: u64) -> Value {
    let b = g.rpc("eth_getBlockByNumber", json!([hex_num(n), false]));
    assert!(!b.is_null(), "Go has no block {n}");
    b
}

/// Requests everything of the Go chain from the Go peer `p` and compares it with the Go RPC.
async fn exercise_go_peer(go: &Geth, p: &Arc<Peer>, rx: &mut tokio::sync::mpsc::UnboundedReceiver<(String, Packet)>, label: &str) {
    let head = go.block_number();
    assert!(head >= 100, "{label}: unexpected D2 head {head}");
    let want: Vec<Value> = (0..=head).map(|n| go_block(go, n)).collect();

    // status: the head and td Go announced in its status packet
    let (phash, ptd) = p.head();
    assert_eq!(phash, hash_of(&want[head as usize]["hash"]), "{label}: head hash in Go's status");
    assert_eq!(format!("{ptd:#x}"), want[head as usize]["totalDifficulty"].as_str().unwrap(), "{label}: td in Go's status");

    // headers by number: the whole chain in one request (serving limit 1024)
    p.request_headers_by_number(0, (head + 1) as usize, 0, false).await.unwrap();
    let headers = next_packet(rx, 20, "BlockHeaders", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert_eq!(headers.len() as u64, head + 1, "{label}: header count");
    for (i, h) in headers.iter().enumerate() {
        assert_eq!(h.hash(), hash_of(&want[i]["hash"]), "{label}: header {i} hash");
        assert_eq!(header_number(h), i as u64);
    }
    let hashes: Vec<Hash> = headers.iter().map(|h| h.hash()).collect();

    // headers by hash with skip + reverse: head, head-3, head-6, ...
    p.request_headers_by_hash(hashes[head as usize], 10, 2, true).await.unwrap();
    let rev = next_packet(rx, 20, "BlockHeaders(hash,skip,reverse)", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert_eq!(rev.len(), 10);
    for (k, h) in rev.iter().enumerate() {
        assert_eq!(h.hash(), hashes[head as usize - 3 * k], "{label}: reverse skip header {k}");
    }
    // forward by hash from genesis
    p.request_headers_by_hash(hashes[0], 5, 9, false).await.unwrap();
    let fwd = next_packet(rx, 20, "BlockHeaders(hash,skip)", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert_eq!(fwd.iter().map(|h| h.hash()).collect::<Vec<_>>(), (0..5).map(|k| hashes[k * 10]).collect::<Vec<_>>());
    // beyond the head: empty answer
    p.request_headers_by_number(head + 1, 1, 0, false).await.unwrap();
    let none = next_packet(rx, 20, "empty BlockHeaders", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert!(none.is_empty(), "{label}: headers beyond the head");
    // unknown hash: empty answer
    p.request_headers_by_hash(Hash([0xab; 32]), 1, 0, false).await.unwrap();
    let none = next_packet(rx, 20, "empty BlockHeaders (unknown hash)", |pk| if let Packet::BlockHeaders(h) = pk { Some(h.0) } else { None }).await;
    assert!(none.is_empty());

    // bodies: all blocks
    p.request_bodies(hashes.clone()).await.unwrap();
    let bodies = next_packet(rx, 20, "BlockBodies", |pk| if let Packet::BlockBodies(b) = pk { Some(b.0) } else { None }).await;
    assert_eq!(bodies.len(), hashes.len(), "{label}: body count");
    let mut ntx = 0usize;
    let mut tx_blocks = vec![];
    for (i, b) in bodies.iter().enumerate() {
        let txs: Vec<Hash> = want[i]["transactions"].as_array().unwrap().iter().map(hash_of).collect();
        assert_eq!(b.transactions.iter().map(|t| t.hash()).collect::<Vec<_>>(), txs, "{label}: body {i} transactions");
        assert_eq!(b.uncles.len(), want[i]["uncles"].as_array().unwrap().len());
        // the body must hash to the header's roots
        let tx_root = quorum_types::derive_sha(&b.transactions, &mut quorum_trie::StackTrie::new(None));
        assert_eq!(tx_root, headers[i].tx_hash, "{label}: body {i} tx root");
        ntx += txs.len();
        if !txs.is_empty() {
            tx_blocks.push(i);
        }
    }
    println!("{label}: {} blocks, {ntx} transactions in {} blocks", head + 1, tx_blocks.len());

    // receipts: all blocks, compared with Go's per-transaction receipts
    p.request_receipts(hashes.clone()).await.unwrap();
    let receipts = next_packet(rx, 20, "Receipts", |pk| if let Packet::Receipts(r) = pk { Some(r.0) } else { None }).await;
    assert_eq!(receipts.len(), hashes.len(), "{label}: receipts count");
    let mut checked = 0;
    for (i, rs) in receipts.iter().enumerate() {
        let txs = want[i]["transactions"].as_array().unwrap();
        assert_eq!(rs.len(), txs.len(), "{label}: block {i} receipt count");
        for (j, r) in rs.iter().enumerate() {
            let g = go.rpc("eth_getTransactionReceipt", json!([txs[j]]));
            assert_eq!(format!("{:#x}", r.status), g["status"].as_str().unwrap(), "{label}: receipt {i}/{j} status");
            assert_eq!(format!("{:#x}", r.cumulative_gas_used), g["cumulativeGasUsed"].as_str().unwrap(), "{label}: receipt {i}/{j} cumulative gas");
            assert_eq!(r.logs.len(), g["logs"].as_array().unwrap().len(), "{label}: receipt {i}/{j} logs");
            checked += 1;
        }
        // the receipts hash to the header's receipt root
        let root = quorum_types::derive_sha(rs, &mut quorum_trie::StackTrie::new(None));
        assert_eq!(root, headers[i].receipt_hash, "{label}: block {i} receipt root");
    }
    println!("{label}: {checked} receipts match Go");

    // node data: the state root node of the head block
    let root = headers[head as usize].root;
    p.request_node_data(vec![root, Hash([0xcd; 32])]).await.unwrap();
    let nodes = next_packet(rx, 20, "NodeData", |pk| if let Packet::NodeData(n) = pk { Some(n.0) } else { None }).await;
    assert!(!nodes.is_empty(), "{label}: Go served no state root node");
    assert_eq!(quorum_common::keccak256(&nodes[0]), root, "{label}: node data hash");

    // pooled transactions: nothing pending in the Go pool
    p.request_txs(vec![Hash([0x11; 32])]).await.unwrap();
    let txs = next_packet(rx, 20, "PooledTransactions", |pk| if let Packet::PooledTransactions(t) = pk { Some(t.0) } else { None }).await;
    assert!(txs.is_empty());
}

async fn with_deadline<F: std::future::Future>(name: &str, f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(50), f).await.unwrap_or_else(|_| panic!("{name}: deadline of 50 s exceeded"))
}

async fn rust_dials_go(version: u32) {
    let name = format!("rust_dials_go_eth{version}");
    if skip_without_go_oracle(&name) {
        return;
    }
    with_deadline(&name, async {
        let go_dir = unpack_datadir("D2-qbft-full-snap", "go");
        let rs_dir = unpack_datadir("D2-qbft-full-snap", "rs");
        let go = Geth::start_on(&go_dir, short_dir("g1"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        let c = open_chain(&rs_dir);
        let (backend, mut rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[version]).await;
        srv.add_peer(Node::must_parse(&go.enode_url())).await;
        let p = tokio::time::timeout(Duration::from_secs(20), backend.wait_peer()).await.unwrap_or_else(|_| panic!("no eth peer after 20s; Go log:\n{}", go.log()));
        assert_eq!(p.version(), version, "negotiated version");
        exercise_go_peer(&go, &p, &mut rx, &name).await;
        srv.stop().await;
    })
    .await
}

async fn go_dials_rust(version: u32) {
    let name = format!("go_dials_rust_eth{version}");
    if skip_without_go_oracle(&name) {
        return;
    }
    with_deadline(&name, async {
        let go_dir = unpack_datadir("D2-qbft-full-snap", "go");
        let rs_dir = unpack_datadir("D2-qbft-full-snap", "rs");
        let go = Geth::start_on(&go_dir, short_dir("g2"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        let c = open_chain(&rs_dir);
        let (backend, mut rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[version]).await;
        let url = srv.self_node().url_v4();
        assert_eq!(go.rpc("admin_addPeer", json!([url])), json!(true));
        let p = tokio::time::timeout(Duration::from_secs(20), backend.wait_peer()).await.unwrap_or_else(|_| panic!("no eth peer after 20s; Go log:\n{}", go.log()));
        assert_eq!(p.version(), version, "negotiated version");
        exercise_go_peer(&go, &p, &mut rx, &name).await;
        srv.stop().await;
    })
    .await
}

#[test]
fn rust_dials_go_eth66() {
    run_test(rust_dials_go(ETH66))
}

#[test]
fn rust_dials_go_eth65() {
    run_test(rust_dials_go(ETH65))
}

#[test]
fn go_dials_rust_eth66() {
    run_test(go_dials_rust(ETH66))
}

#[test]
fn go_dials_rust_eth65() {
    run_test(go_dials_rust(ETH65))
}

/// A fresh Go node (same genesis, empty chain) syncs the whole chain from the Rust node.
async fn go_syncs_from_rust(version: u32, mode: &str) {
    // fast sync needs the state of the pivot block, so it is served from the archive node copy
    let archive = if mode == "fast" { "D7-qbft-archive" } else { "D2-qbft-full-snap" };
    let name = format!("go_{mode}_syncs_from_rust_eth{version}");
    if skip_without_go_oracle(&name) {
        return;
    }
    with_deadline(&name, async {
        let src = unpack_datadir(archive, "rs");
        let c = open_chain(&src);
        let (backend, _rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[version]).await;
        let genesis = format!("{GENESIS_DIR}/genesis-qbft1.json");
        let go = Geth::start_fresh(&genesis, &["--networkid", &NETWORK.to_string(), "--syncmode", mode]);
        assert_eq!(go.block_number(), 0);
        let want_head = c.chain.current_block();
        let url = srv.self_node().url_v4();
        assert_eq!(go.rpc("admin_addPeer", json!([url])), json!(true));
        let target = want_head.number_u64();
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            if go.block_number() >= target {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "Go reached block {} of {target} in 40 s; Go log tail:\n{}", go.block_number(), go.log().lines().rev().take(25).collect::<Vec<_>>().join("\n"));
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let b = go_block(&go, target);
        assert_eq!(hash_of(&b["hash"]), want_head.hash(), "Go's synced head differs from the Rust chain's head");
        for n in [1, target / 2, target - 1] {
            let gb = go_block(&go, n);
            assert_eq!(hash_of(&gb["hash"]), c.chain.get_block_by_number(n).unwrap().hash(), "block {n}");
        }
        srv.stop().await;
    })
    .await
}

#[test]
fn go_full_syncs_from_rust_eth66() {
    run_test(go_syncs_from_rust(ETH66, "full"))
}

#[test]
fn go_full_syncs_from_rust_eth65() {
    run_test(go_syncs_from_rust(ETH65, "full"))
}

#[test]
fn go_fast_syncs_from_rust_eth66() {
    run_test(go_syncs_from_rust(ETH66, "fast"))
}
