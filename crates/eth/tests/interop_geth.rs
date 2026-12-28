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

// ---------------------------------------------------------------------------------------------
// Bounded failure and shutdown behaviour: a Rust node must not hang a Go peer, nor be hung by one.
// ---------------------------------------------------------------------------------------------

async fn peers_of(go: &Geth) -> usize {
    go.rpc("admin_peers", json!([])).as_array().unwrap().len()
}

async fn wait_until<F: FnMut() -> bool>(secs: u64, what: &str, mut f: F) {
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(std::time::Instant::now() < end, "timed out after {secs}s waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The Rust node announces a different network id: its handshake fails ("network ID mismatch")
/// and both sides drop the peer within seconds, whoever dialled.
async fn wrong_network_id(rust_dials: bool) {
    let name = format!("wrong_network_id_rust_dials_{rust_dials}");
    if skip_without_go_oracle(&name) {
        return;
    }
    with_deadline(&name, async {
        let go_dir = unpack_datadir("D2-qbft-full-snap", "go");
        let rs_dir = unpack_datadir("D2-qbft-full-snap", "rs");
        let go = Geth::start_on(&go_dir, short_dir("gw"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        let c = open_chain(&rs_dir);
        let (backend, _rx) = InteropBackend::new(&c, NETWORK + 1);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[ETH66]).await;
        if rust_dials {
            srv.add_peer(Node::must_parse(&go.enode_url())).await;
        } else {
            assert_eq!(go.rpc("admin_addPeer", json!([srv.self_node().url_v4()])), json!(true));
        }
        // Rust sees the failed handshake
        wait_until(20, "Rust handshake failure", || !backend.failures.lock().unwrap().is_empty()).await;
        let f = backend.failures.lock().unwrap()[0].clone();
        assert!(f.starts_with("handshake:") && (f.contains("network ID mismatch") || f.contains("EOF") || f.contains("disconnect")), "unexpected failure: {f}");
        // and both ends end up without the peer
        wait_until(20, "Rust server drops the peer", || futures_lite_block(srv.peer_count()) == 0).await;
        let mut go_dropped = false;
        for _ in 0..100 {
            if peers_of(&go).await == 0 {
                go_dropped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(go_dropped, "Go still lists the peer 10 s after the failed handshake; Go log tail:\n{}", go.log().lines().rev().take(15).collect::<Vec<_>>().join("\n"));
        assert!(backend.peers.lock().unwrap().is_empty());
        srv.stop().await;
    })
    .await
}

fn futures_lite_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

#[test]
fn wrong_network_id_rust_dials_go() {
    run_test(wrong_network_id(true))
}

#[test]
fn wrong_network_id_go_dials_rust() {
    run_test(wrong_network_id(false))
}

/// Established eth peer, then the Go side removes it (`admin_removePeer`) and, in a second round,
/// the Rust side removes it: both observe the departure within seconds.
#[test]
fn established_peer_is_removed_from_either_side() {
    if skip_without_go_oracle("established_peer_is_removed_from_either_side") {
        return;
    }
    run_test(with_deadline("established_peer_is_removed_from_either_side", async {
        let go_dir = unpack_datadir("D2-qbft-full-snap", "go");
        let rs_dir = unpack_datadir("D2-qbft-full-snap", "rs");
        let go = Geth::start_on(&go_dir, short_dir("gr"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        let c = open_chain(&rs_dir);
        let (backend, _rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[ETH66]).await;
        let go_url = go.enode_url();
        let go_node = Node::must_parse(&go_url);

        // round 1: Rust dials, Go removes
        srv.add_peer(go_node.clone()).await;
        backend.wait_peer().await;
        assert_eq!(go.rpc("admin_removePeer", json!([srv.self_node().url_v4()])), json!(true));
        wait_until(15, "Rust drops the peer Go removed", || backend.peers.lock().unwrap().is_empty()).await;
        wait_until(15, "Go has no peers", || futures_lite_block(peers_of(&go)) == 0).await;
        wait_until(15, "Rust server has no peers", || futures_lite_block(srv.peer_count()) == 0).await;

        // round 2: Go dials, Rust removes
        srv.remove_peer(&go_node).await; // forget the static dial of round 1
        assert_eq!(go.rpc("admin_addPeer", json!([srv.self_node().url_v4()])), json!(true));
        backend.wait_peer().await;
        let go_id = go_node.id();
        let go_in_rust = srv.peers().await.into_iter().find(|p| p.id() == go_id).expect("Go peer in the Rust server");
        go_in_rust.disconnect(quorum_p2p::peer_error::DiscReason::DiscUselessPeer).await;
        let end = std::time::Instant::now() + Duration::from_secs(15);
        while futures_lite_block(peers_of(&go)) != 0 {
            assert!(std::time::Instant::now() < end, "Go still lists the peer after Rust disconnected it; Go log tail:\n{}", go.log().lines().rev().filter(|l| (l.contains("eer") || l.contains("isc")) && !l.contains("Served")).take(25).collect::<Vec<_>>().join("\n"));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        wait_until(15, "Rust drops its own disconnected peer", || backend.peers.lock().unwrap().is_empty()).await;
        srv.stop().await;
    }));
}

// ---------------------------------------------------------------------------------------------
// Transaction exchange: Go's pool -> Rust (Transactions / NewPooledTransactionHashes, then
// GetPooledTransactions answered by Go) and Rust's pool -> Go (Transactions and announcements,
// Go fetching with GetPooledTransactions from the Rust node).
// ---------------------------------------------------------------------------------------------

async fn pooled_transactions(version: u32) {
    let name = format!("pooled_transactions_eth{version}");
    if skip_without_go_oracle(&name) {
        return;
    }
    with_deadline(&name, async {
        use quorum_types::{sign_tx, Transaction};
        // Go only accepts transactions from the network after a sync cycle finished (Go
        // `handler.acceptTxs`), so the Go node starts empty and first syncs the chain from Rust.
        let rs_dir = unpack_datadir("D2-qbft-full-snap", "rs");
        let c = open_chain(&rs_dir);
        let (backend, mut rx) = InteropBackend::new(&c, NETWORK);
        let srv = start_server(backend.clone(), "quorum-rs-interop", &[version]).await;
        let go = Geth::start_fresh(&format!("{GENESIS_DIR}/genesis-qbft1.json"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        assert_eq!(go.rpc("admin_addPeer", json!([srv.self_node().url_v4()])), json!(true));
        let p = tokio::time::timeout(Duration::from_secs(20), backend.wait_peer()).await.expect("no eth peer");
        let target = c.chain.current_block().number_u64();
        wait_until(30, "Go syncs the chain from Rust", || go.block_number() >= target).await;
        // Go (handler.go `doSync`) accepts network transactions only when its head is younger
        // than one month: the fixture age is a precondition of this test, state it clearly.
        let head_time = u64::from_str_radix(go_block(&go, target)["timestamp"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(head_time + 28 * 24 * 3600 > now, "the D2 fixture head is older than a month ({head_time} vs now {now}): Go ignores network transactions then; rebuild the auditor datadirs");

        // a funded sender of the D2 genesis
        let keys: Value = serde_json::from_slice(&std::fs::read(format!("{GENESIS_DIR}/keys.json")).unwrap()).unwrap();
        let sender = &keys["senders"][0];
        let key = quorum_crypto::hex_to_ecdsa(sender["key"].as_str().unwrap().trim_start_matches("0x")).unwrap();
        let addr = sender["address"].as_str().unwrap().to_string();
        let nonce = u64::from_str_radix(go.rpc("eth_getTransactionCount", json!([addr, "latest"])).as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
        // Quorum private-network rule: gas price must be 0 ("Gas price not 0")
        let gas_price = 0u64;
        let signer = quorum_types::latest_signer(c.chain.config());
        let mk = |n: u64| {
            let t = Transaction::new_transaction(n, quorum_common::Address::from_slice(&[0x42; 20]), quorum_common::U256::from(1u64), 21000, quorum_common::U256::from(gas_price), vec![]);
            std::sync::Arc::new(sign_tx(&t, &*signer, &key).unwrap())
        };
        let (tx1, tx2, tx3) = (mk(nonce), mk(nonce + 1), mk(nonce + 2));

        // 1. Go -> Rust: submit to Go's pool, Go broadcasts it to the Rust peer
        let raw1 = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx1)));
        let h1 = go.rpc("eth_sendRawTransaction", json!([raw1]));
        assert_eq!(hash_of(&h1), tx1.hash());
        let announced = next_packet(&mut rx, 20, "Go's transaction broadcast", |pk| match pk {
            Packet::Transactions(t) if t.0.iter().any(|x| x.hash() == tx1.hash()) => Some(("tx", t.0.iter().find(|x| x.hash() == tx1.hash()).cloned())),
            Packet::NewPooledTransactionHashes(h) if h.0.contains(&tx1.hash()) => Some(("hash", None)),
            _ => None,
        })
        .await;
        println!("{name}: Go delivered tx1 as {}", announced.0);
        if let (_, Some(t)) = &announced {
            assert_eq!(quorum_rlp::encode(&**t), quorum_rlp::encode(&*tx1), "broadcast tx bytes");
        }
        // GetPooledTransactions answered by Go
        p.request_txs(vec![tx1.hash(), Hash([0x77; 32])]).await.unwrap();
        let got = next_packet(&mut rx, 20, "PooledTransactions from Go", |pk| if let Packet::PooledTransactions(t) = pk { Some(t.0) } else { None }).await;
        assert_eq!(got.len(), 1, "only the known transaction is returned");
        assert_eq!(quorum_rlp::encode(&*got[0]), quorum_rlp::encode(&*tx1), "pooled tx bytes");

        // 2. Rust -> Go: a transaction in the Rust pool is sent as a Transactions broadcast.
        // Go drops inbound network transactions until its sync cycle has fully finished
        // (`handler.acceptTxs` is set after the head is already updated), so keep
        // broadcasting until the pool has it.
        let r = c.txpool.add_remotes_sync(vec![tx2.clone()]);
        assert!(r[0].is_ok(), "Rust pool rejected tx2: {:?}", r[0]);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if !futures_lite_block_rpc(&go, "eth_getTransactionByHash", json!([format!("{:#x}", tx2.hash())])).is_null() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "timed out after 20s waiting for: Go pool has tx2 (Transactions)");
            p.async_send_transactions(vec![tx2.hash()]).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // 3. Rust -> Go: an announcement; Go fetches the transaction from the Rust node
        let r = c.txpool.add_remotes_sync(vec![tx3.clone()]);
        assert!(r[0].is_ok(), "Rust pool rejected tx3: {:?}", r[0]);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if !futures_lite_block_rpc(&go, "eth_getTransactionByHash", json!([format!("{:#x}", tx3.hash())])).is_null() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "timed out after 20s waiting for: Go pool has tx3 (announce + GetPooledTransactions)");
            p.async_send_pooled_transaction_hashes(vec![tx3.hash()]).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let t3 = go.rpc("eth_getTransactionByHash", json!([format!("{:#x}", tx3.hash())]));
        assert_eq!(hash_of(&t3["hash"]), tx3.hash());
        srv.stop().await;
    })
    .await
}

fn futures_lite_block_rpc(go: &Geth, method: &str, params: Value) -> Value {
    tokio::task::block_in_place(|| go.rpc(method, params))
}

#[test]
fn pooled_transactions_eth66() {
    run_test(pooled_transactions(ETH66))
}

#[test]
fn pooled_transactions_eth65() {
    run_test(pooled_transactions(ETH65))
}

#[test]
fn go_fast_syncs_from_rust_eth65() {
    run_test(go_syncs_from_rust(ETH65, "fast"))
}
