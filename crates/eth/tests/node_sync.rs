//! The protocol manager (`Handler`: peer set, chain syncer, downloader, block and tx fetcher)
//! against the Go `geth` oracle on the auditor datadirs: a Rust node full-syncs from a Go node
//! block by block through the real protocol (QBFT D2 completely, clique D1 across the freezer
//! boundary), and then serves the chain it synced to a fresh Go node. Hard deadlines, private
//! copies of the datadirs, Go nodes killed on every path; the sync waits fail only when the
//! head stops advancing.

mod common;

use common::geth::*;
use common::node::*;
use quorum_common::Hash;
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

fn tail(go: &Geth) -> String {
    format!("Go log tail:\n{}", go.log().lines().rev().take(25).collect::<Vec<_>>().join("\n"))
}

/// The Rust chain equals the Go chain at the given heights (hash, state root, total difficulty).
fn assert_same_chain(go: &Geth, rs: &RustNode, heights: &[u64]) {
    for &n in heights {
        let g = go_block(go, n);
        let b = rs.chain.get_block_by_number(n).unwrap_or_else(|| panic!("Rust has no block {n}"));
        assert_eq!(b.hash(), hash_of(&g["hash"]), "block {n}");
        assert_eq!(b.header().root, hash_of(&g["stateRoot"]), "state root of block {n}");
        let td = rs.chain.get_td(&b.hash(), n).unwrap();
        assert_eq!(format!("{td:#x}"), g["totalDifficulty"].as_str().unwrap(), "td of block {n}");
    }
}

async fn d2_sync_and_serve() {
    let name = "d2_rust_full_syncs_from_go_then_serves_fresh_go";
    if skip_without_go_oracle(name) {
        return;
    }
    tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
        let genesis = format!("{GENESIS_DIR}/genesis-qbft1.json");
        let go1_dir = unpack_datadir("D2-qbft-full-snap", "go");
        let go1 = Geth::start_on(&go1_dir, short_dir("g1"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        go1.set_deadline(Duration::from_secs(DEADLINE));
        let target = go1.block_number();
        assert!(target >= 100, "unexpected D2 head {target}");

        // The Rust node, empty chain, dials Go. (With one peer the syncer starts on its 10 s force
        // timer, like Go's.)
        let rs = start_rust_node(&genesis, NETWORK, "quorum-rs-node", None, true).await;
        rs.server.add_peer(Node::must_parse(&go1.enode_url())).await;
        wait_rust_block(&rs, target, Duration::from_secs(40), || tail(&go1)).await;
        let n = rs.head();
        assert_eq!(n, target, "Rust head");
        assert_same_chain(&go1, &rs, &[0, 1, target / 2, target - 1, target]);
        // the txs of the synced chain are accepted for the network now that a sync cycle is done
        assert!(rs.handler.accept_txs(), "acceptTxs after a finished sync cycle");
        println!("Rust full-synced {n} blocks of D2 from Go");
        // admin_nodeInfo's `eth` entry (the protocol's NodeInfo): the same JSON as Go's, difficulty
        // being a JSON number; the handler's own NodeInfo adds the consensus name
        let go_info = go1.rpc("admin_nodeInfo", json!([]))["protocols"]["eth"].clone();
        let proto_info = quorum_eth::protocols::eth::node_info(&rs.chain, NETWORK);
        assert_eq!(proto_info, go_info, "protocol NodeInfo differs from Go's");
        let mut handler_info = rs.handler.node_info();
        assert_eq!(handler_info["consensus"], json!("istanbul"));
        handler_info.as_object_mut().unwrap().remove("consensus");
        // Go's handler.NodeInfo sets Config.MaxCodeSize to the current limit in KiB (24); the
        // protocol-level NodeInfo behind admin_nodeInfo reports the configured value (0)
        assert_eq!(handler_info["config"]["maxCodeSize"], json!(24));
        handler_info["config"]["maxCodeSize"] = json!(0);
        assert_eq!(handler_info, go_info, "handler NodeInfo (without consensus, maxCodeSize) differs from Go's");

        // Go #1 leaves; a fresh Go node syncs the same chain from the Rust node.
        drop(go1);
        let go2 = Geth::start_fresh(&genesis, &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
        go2.set_deadline(Duration::from_secs(DEADLINE));
        assert_eq!(go2.block_number(), 0);
        assert_eq!(go2.rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
        wait_go_block(&go2, target, Duration::from_secs(40)).await;
        assert_eq!(hash_of(&go_block(&go2, target)["hash"]), rs.hash_at(target), "head served by Rust to Go");
        assert_same_chain(&go2, &rs, &[1, target / 2, target]);
        println!("fresh Go synced {target} blocks from the Rust node");
        rs.stop().await;
    })
    .await
    .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
}

#[test]
fn d2_rust_full_syncs_from_go_then_serves_fresh_go() {
    run_test(d2_sync_and_serve())
}

/// Go dials the (empty) Rust node, which then syncs from it: the connection is inbound for Rust.
#[test]
fn d2_go_dials_rust_which_syncs() {
    if skip_without_go_oracle("d2_go_dials_rust_which_syncs") {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let genesis = format!("{GENESIS_DIR}/genesis-qbft1.json");
            let go_dir = unpack_datadir("D2-qbft-full-snap", "go");
            let go = Geth::start_on(&go_dir, short_dir("g1"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
            go.set_deadline(Duration::from_secs(DEADLINE));
            let target = go.block_number();
            let rs = start_rust_node(&genesis, NETWORK, "quorum-rs-node", None, false).await;
            assert_eq!(go.rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
            wait_rust_block(&rs, target, Duration::from_secs(40), || tail(&go)).await;
            assert_same_chain(&go, &rs, &[target / 3, target]);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("d2_go_dials_rust_which_syncs: deadline exceeded"))
    })
}

/// Clique D1 (100,150 blocks, 10,122 in the Go freezer): the Rust node syncs the first 10,600
/// blocks, across the freezer boundary of the serving side, and serves them on to a fresh Go node.
#[test]
fn d1_rust_full_syncs_from_go_then_serves_fresh_go() {
    let name = "d1_rust_full_syncs_from_go_then_serves_fresh_go";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let genesis = format!("{GENESIS_DIR}/genesis-clique.json");
            let go_dir = unpack_datadir("D1-clique-freezer", "go");
            let go1 = Geth::start_on(&go_dir, short_dir("g1"), &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--immutabilitythreshold", "90000"]);
            go1.set_deadline(Duration::from_secs(DEADLINE));
            let rs = start_rust_node(&genesis, NETWORK, "quorum-rs-node", None, false).await;
            rs.server.add_peer(Node::must_parse(&go1.enode_url())).await;
            let target = 10_600u64;
            wait_rust_block(&rs, target, Duration::from_secs(40), || tail(&go1)).await;
            let n = rs.head();
            assert_same_chain(&go1, &rs, &[1, 5_000, 10_121, 10_122, 10_123, target.min(n)]);
            println!("Rust full-synced {n} blocks of D1 from Go");

            drop(go1);
            let go2 = Geth::start_fresh(&genesis, &["--networkid", &NETWORK.to_string(), "--syncmode", "full"]);
            go2.set_deadline(Duration::from_secs(DEADLINE));
            assert_eq!(go2.rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
            let goal = 5_000u64;
            wait_go_block(&go2, goal, Duration::from_secs(40)).await;
            let m = go2.block_number();
            assert_eq!(hash_of(&go_block(&go2, m)["hash"]), rs.hash_at(m), "block {m} served by Rust to Go");
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// QBFT network of three Go validators (nodekeys 0-2) and the Rust node as the fourth validator
/// (nodekey 3): the Go validators gossip consensus messages to it on istanbul/100 (found through
/// `FindPeers`), the Rust engine runs the QBFT rounds and answers through `SendQBFTConsensus`,
/// and the blocks reach it through the fetcher/downloader. Checks that the Rust node (a) sees
/// the consensus messages of every QBFT phase, (b) follows the chain head, and (c) that Go
/// blocks carry committed seals of the Rust validator, i.e. its messages were accepted by Go
/// bit for bit.
#[test]
fn qbft_rust_validator_among_go_validators() {
    let name = "qbft_rust_validator_among_go_validators";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            // the round change timeout is lowered to 2 s (config only, the genesis hash is
            // unchanged): every fourth height has the Rust validator as proposer, and a Rust node
            // without a miner cannot propose, so that height costs a round change
            let mut g: Value = serde_json::from_slice(&std::fs::read(format!("{GENESIS_DIR}/genesis-qbft4.json")).unwrap()).unwrap();
            g["config"]["qbft"]["requesttimeoutseconds"] = json!(2);
            let genesis = short_dir("qbft4-genesis").join("genesis.json").to_str().unwrap().to_string();
            std::fs::write(&genesis, g.to_string()).unwrap();
            let keys: Value = serde_json::from_slice(&std::fs::read(format!("{GENESIS_DIR}/keys.json")).unwrap()).unwrap();
            let addr = |i: usize| keys["nodes"][i]["address"].as_str().unwrap().to_string();
            let key_hex = |i: usize| std::fs::read_to_string(format!("{GENESIS_DIR}/nodekey-{i}")).unwrap().trim().to_string();

            // three Go validators
            let mut gos = vec![];
            for i in 0..3 {
                let root = short_dir(&format!("v{i}"));
                let datadir = root.join("d");
                let out = std::process::Command::new(geth_path()).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", &genesis]).output().expect("geth init");
                assert!(out.status.success(), "geth init: {}", String::from_utf8_lossy(&out.stderr));
                let nodekey = root.join("nodekey");
                std::fs::write(&nodekey, key_hex(i)).unwrap();
                let go = Geth::start_on(&datadir, root.clone(), &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--nodekey", nodekey.to_str().unwrap(), "--mine", "--miner.threads", "1", "--miner.etherbase", &addr(i)]);
                go.set_deadline(Duration::from_secs(DEADLINE));
                gos.push(go);
            }
            // the Rust validator
            let key = quorum_crypto::hex_to_ecdsa(&key_hex(3)).unwrap();
            assert_eq!(format!("{:#x}", quorum_crypto::pubkey_to_address(&key.public_key())).to_lowercase(), addr(3).to_lowercase());
            let rs = start_rust_node(&genesis, NETWORK, "quorum-rs-validator", Some(key), false).await;
            rs.start_validator_engine();
            // full mesh
            for i in 0..3 {
                for j in (i + 1)..3 {
                    assert_eq!(gos[i].rpc("admin_addPeer", json!([gos[j].enode_url()])), json!(true));
                }
                assert_eq!(gos[i].rpc("admin_addPeer", json!([rs.server.self_node().url_v4()])), json!(true));
            }
            // the network produces blocks and the Rust node follows
            let target = 20u64;
            wait_go_block(&gos[0], target, Duration::from_secs(60)).await;
            wait_rust_block(&rs, target, Duration::from_secs(60), || tail(&gos[0])).await;
            let counts = rs.consensus_counts();
            println!("Rust validator at block {}, consensus messages offered to the engine by code: {counts:?}", rs.head());
            // QBFT codes: 0x12 preprepare, 0x13 prepare, 0x14 commit, 0x15 round change
            for code in [0x12u64, 0x13, 0x14, 0x15] {
                assert!(counts.get(&code).copied().unwrap_or(0) > 0, "no consensus message with code {code:#x} reached the Rust engine: {counts:?}");
            }
            assert_same_chain(&gos[0], &rs, &[1, 10, target]);
            // committed seals of the Rust validator in Go's blocks
            let rust_addr = addr(3).to_lowercase();
            let mut sealed = 0;
            let head = gos[0].block_number();
            for n in 2..=head.min(rs.head()) {
                let signers = gos[0].rpc("istanbul_getSignersFromBlock", json!([format!("{n:#x}")]));
                // BlockSigners {Number, Hash, Author, Committers}
                let committers = signers.get("Committers").and_then(|c| c.as_array()).unwrap_or_else(|| panic!("istanbul_getSignersFromBlock({n}) = {signers}"));
                if committers.iter().any(|s| s.as_str().unwrap().to_lowercase() == rust_addr) {
                    sealed += 1;
                }
            }
            println!("{sealed} of the first {head} blocks carry a committed seal of the Rust validator");
            assert!(sealed > 0, "no block carries a committed seal of the Rust validator: its commit messages did not reach Go");
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
