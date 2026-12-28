//! The raft `ProtocolManager` on the Go-written D4 datadir (rule 10): Rust restarts from the Go
//! WAL, snapshots and applied-index database, becomes the minter and extends the chain; Go
//! (the same binary that wrote D4) then restarts from what Rust wrote and extends it further;
//! Rust restarts once more from what Go wrote.

mod common;

use common::*;
use quorum_common::{Address, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::tx_pool::{TxPool, TxPoolChain, TxPoolConfig};
use quorum_p2p::enode::{self, Node as EnodeNode};
use quorum_p2p::server::CheckPeerInRaft;
use quorum_raft::api::PublicRaftApi;
use quorum_raft::handler::*;
use quorum_raft::minter::{build_extra_seal, Minter, MinterParams, EXTRA_VANITY};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const RAFT_PORT: u16 = 62149;
const GO_RAFTLO_GETH: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/gobin-raftlo/geth";
const SENDER_KEY: &str = "d2d978ce5b85e1e6be2500deff7620b35a95c09c91e29e4f716196fcafd67fc9";

struct NullP2p {
    local: EnodeNode,
}

impl P2pControl for NullP2p {
    fn add_peer(&self, _node: EnodeNode) {}
    fn remove_peer(&self, _node: &EnodeNode) {}
    fn set_check_peer_in_raft(&self, _f: CheckPeerInRaft) {}
    fn local_node(&self) -> EnodeNode {
        self.local.clone()
    }
}

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, _m: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        if r.target().starts_with("quorum_raft") {
            eprintln!("[{}] {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

fn init_log() {
    let _ = log::set_logger(&StderrLog).map(|()| log::set_max_level(log::LevelFilter::Debug));
}

struct NoSync;

impl ChainSyncer for NoSync {
    fn synchronise(&self, _peer_id: &str, _hash: quorum_common::Hash) -> Result<(), String> {
        Err("no peers".into())
    }
}

struct Running {
    db: Arc<dyn quorum_ethdb::Database>,
    chain: Arc<BlockChain>,
    pool: Arc<TxPool>,
    pm: Arc<ProtocolManager>,
}

fn bootstrap_nodes(datadir: &Path) -> Vec<EnodeNode> {
    let raw = std::fs::read_to_string(datadir.join("static-nodes.json")).unwrap();
    let urls: Vec<String> = serde_json::from_str(&raw).unwrap();
    urls.iter().map(|u| enode::parse_v4(u).unwrap()).collect()
}

fn start_rust(datadir: &Path) -> Running {
    init_log();
    let (db, chain) = open_chain(datadir);
    let cfg = chain.config().clone();
    let mut pool_cfg = TxPoolConfig::default();
    pool_cfg.journal = String::new();
    pool_cfg.price_limit = 0;
    let pool = TxPool::new(pool_cfg, cfg.clone(), chain.clone() as Arc<dyn TxPoolChain>);
    let key = quorum_crypto::load_ecdsa(datadir.join("geth/nodekey")).expect("nodekey");
    let nodes = bootstrap_nodes(datadir);
    let c2 = cfg.clone();
    let minter = Minter::new(MinterParams {
        config: cfg,
        chain: chain.clone(),
        tx_pool: pool.clone(),
        block_time: Duration::from_millis(50),
        coinbase: Address::default(),
        node_key: key,
        raft_id: 1,
        calc_gas_limit: Arc::new(move |parent| {
            let n = U256::from(parent.number_u64() + 1);
            let min = c2.get_miner_min_gas_limit(&n, quorum_params::DEFAULT_MIN_GAS_LIMIT);
            quorum_core::block_validator::calc_gas_limit(parent, min, 700_000_000, 800_000_000)
        }),
        pending_logs: None,
    });
    let pm = ProtocolManager::new(
        ProtocolManagerConfig {
            raft_id: 1,
            raft_port: RAFT_PORT,
            join_existing: false,
            bootstrap_nodes: nodes.clone(),
            raft_log_dir: datadir.to_path_buf(),
            use_dns: false,
            on_sync_status: None,
        },
        chain.clone(),
        minter,
        Arc::new(NoSync),
        Arc::new(NullP2p { local: nodes[0].clone() }),
    )
    .expect("protocol manager");
    pm.start().expect("start");
    Running { db, chain, pool, pm }
}

impl Running {
    fn stop(self) {
        self.pm.stop();
        self.pool.stop();
        self.chain.stop();
        self.db.close().unwrap();
    }
}

/// Sends `n` transactions one after the other, each waiting for the block that carries it.
fn mint_with_rust(r: &Running, nonce: u64, n: u64) {
    for tx in signed_txs(&r.chain, nonce, n) {
        let before = r.chain.current_block().number_u64();
        r.pool.add_local((*tx).clone().into()).expect("add tx");
        wait_for("a block for the tx", 60, || (r.chain.current_block().number_u64() > before).then_some(()));
    }
}

fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        if Instant::now() > end {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `n` zero-gas-price transfers from the funded sender, nonces from `next_nonce`.
fn signed_txs(chain: &BlockChain, next_nonce: u64, n: u64) -> Vec<Arc<quorum_types::Transaction>> {
    let key = quorum_crypto::hex_to_ecdsa(SENDER_KEY).unwrap();
    let signer = quorum_types::latest_signer(&chain.config());
    (0..n)
        .map(|i| {
            let to = Address::from_slice(&[0xab; 20]);
            let tx = quorum_types::Transaction::new_transaction(next_nonce + i, to, U256::from(7 + i), 21000, U256::ZERO, Vec::new());
            Arc::new(quorum_types::sign_tx(&tx, &*signer, &key).unwrap())
        })
        .collect()
}

/// The minter rules of `minter_d4.rs` for block `n`, plus the raft id in the seal.
fn check_block(chain: &BlockChain, key: &quorum_crypto::PrivateKey, n: u64) {
    let cfg = chain.config().clone();
    let b = chain.get_block_by_number(n).unwrap_or_else(|| panic!("block {n} missing"));
    let parent = chain.get_block_by_number(n - 1).unwrap();
    let h = b.header();
    assert_eq!(h.parent_hash, parent.hash(), "block {n} parent");
    assert!(h.time > parent.time() && h.time > 1_000_000_000_000_000_000, "block {n} nanosecond time");
    assert_eq!(h.difficulty, quorum_consensus::ethash::calc_difficulty(&cfg, h.time, &parent.header()), "block {n} difficulty");
    let min = cfg.get_miner_min_gas_limit(&h.number, quorum_params::DEFAULT_MIN_GAS_LIMIT);
    assert_eq!(h.gas_limit, quorum_core::block_validator::calc_gas_limit(&parent, min, 700_000_000, 800_000_000), "block {n} gas limit");
    let seal = &h.extra[EXTRA_VANITY..];
    let mut unsealed = h.clone();
    unsealed.extra = Vec::new();
    unsealed.uncle_hash = Default::default();
    unsealed.tx_hash = Default::default();
    unsealed.receipt_hash = Default::default();
    unsealed.bloom = Default::default();
    assert_eq!(hex_enc(&build_extra_seal(&unsealed.hash(), key, 1)), hex_enc(seal), "block {n} seal");
}

// ---------------------------------------------------------------------------------------------
// Go side: the geth that wrote D4

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn rpc(port: u16, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    write!(s, "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
    // (chunked bodies carry the JSON between the size line and the terminator)
    let start = body.find('{').expect("json body");
    let end = body.rfind('}').unwrap();
    let v: serde_json::Value = serde_json::from_str(&body[start..=end]).unwrap_or_else(|e| panic!("bad rpc reply {resp:?}: {e}"));
    v
}

struct Go {
    child: Child,
    http: u16,
}

fn start_go(datadir: &Path, work: &Path) -> Go {
    std::fs::create_dir_all(work).unwrap();
    let toml = work.join("node.toml");
    std::fs::write(&toml, "[Node.P2P]\nListenAddr = \"127.0.0.1:62150\"\nNoDiscovery = true\nDiscoveryV5 = false\n").unwrap();
    let http = free_port();
    let log = std::fs::File::create(work.join("geth.log")).unwrap();
    let home = work.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let child = Command::new(GO_RAFTLO_GETH)
        .args(["--datadir"])
        .arg(datadir)
        .args(["--config"])
        .arg(&toml)
        .args(["--nodiscover", "--nat", "none", "--ipcdisable", "--networkid", "2026", "--syncmode", "full", "--http", "--http.addr", "127.0.0.1", "--http.port"])
        .arg(http.to_string())
        .args(["--http.api", "admin,eth,net,web3,txpool,debug,personal,raft", "--allow-insecure-unlock", "--verbosity", "3", "--raft", "--raftport"])
        .arg(RAFT_PORT.to_string())
        .args(["--raftblocktime", "50"])
        .env("HOME", &home)
        .env("PRIVATE_CONFIG", "ignore")
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("spawn go geth");
    Go { child, http }
}

impl Go {
    fn call(&self, m: &str, p: serde_json::Value) -> serde_json::Value {
        rpc(self.http, m, p)
    }
    fn head(&self) -> u64 {
        let v = self.call("eth_blockNumber", serde_json::json!([]));
        u64::from_str_radix(v["result"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }
    fn stop(mut self) -> i32 {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            if Instant::now() > end {
                let _ = self.child.kill();
                panic!("go geth did not stop");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn go_ready(go: &mut Go) {
    wait_for("go rpc", 180, || {
        if let Some(st) = go.child.try_wait().unwrap() {
            panic!("go geth exited early: {st}");
        }
        std::net::TcpStream::connect(("127.0.0.1", go.http)).ok().map(|_| ())
    });
}

#[test]
fn d4_rust_restarts_from_go_then_go_from_rust() {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    // The D4 datadir pins 127.0.0.1:62150 (p2p) and 62149 (raft); serialize with the compat
    // D4-raft check and other runs of this test that bind the same ports.
    let _ports = lock_fixed_ports(&[RAFT_PORT, 62150]);
    assert!(Path::new(GO_RAFTLO_GETH).exists(), "the Go geth that wrote D4 is missing: {GO_RAFTLO_GETH}");
    let dir = extract_datadir("D4-raft").unwrap();
    let key = quorum_crypto::load_ecdsa(dir.join("geth/nodekey")).unwrap();
    let node_addr = quorum_crypto::pubkey_to_address(&key.public_key());
    let _ = node_addr;

    // ---- R1: Rust restarts from what Go wrote
    let r = start_rust(&dir);
    assert_eq!(r.chain.current_block().number_u64(), 449);
    wait_for("minter role", 60, || (r.pm.role() == MINTER_ROLE).then_some(()));
    check_raft_api(&r);
    let applied0 = r.pm.applied_index();
    println!("R1: leader; applied index {applied0}, snapshot index {}, conf state {:?}", r.pm.snapshot_index(), r.pm.conf_state());
    assert!(applied0 >= 451, "applied index {applied0}");
    let n = r.pool.nonce(&Address::from_hex_lossy("0x6D0DAd6F48f767ADd2Ae263534fCA1f1E47D5E89"));
    mint_with_rust(&r, n, 6);
    let rust_head = r.chain.current_block().number_u64();
    assert!(rust_head >= 449 + 6);
    println!("R1: head {rust_head}");
    for b in 450..=rust_head {
        check_block(&r.chain, &key, b);
    }
    let rust_hashes: Vec<_> = (450..=rust_head).map(|b| r.chain.get_block_by_number(b).unwrap().hash()).collect();
    let applied1 = r.pm.applied_index();
    assert!(applied1 > applied0);
    r.stop();

    // ---- G1: Go restarts from what Rust wrote
    let work = scratch("handler-d4-go");
    let mut go = start_go(&dir, &work);
    go_ready(&mut go);
    let leader = wait_for("go raft_leader", 90, || {
        let v = go.call("raft_leader", serde_json::json!([]));
        v["result"].as_str().map(|s| s.to_string())
    });
    let role = go.call("raft_role", serde_json::json!([]));
    println!("G1: leader {leader}, role {role}");
    assert_eq!(role["result"], "minter");
    assert_eq!(go.head(), rust_head, "Go head after reopening Rust's data");
    for (i, h) in rust_hashes.iter().enumerate() {
        let b = go.call("eth_getBlockByNumber", serde_json::json!([format!("{:#x}", 450 + i), false]));
        assert_eq!(b["result"]["hash"].as_str().unwrap(), format!("{:#x}", h), "block {} hash as Go sees it", 450 + i);
    }
    // extend: 8 transactions signed by Rust, sent as raw transactions
    let go_nonce = go.call("eth_getTransactionCount", serde_json::json!(["0x6D0DAd6F48f767ADd2Ae263534fCA1f1E47D5E89", "latest"]));
    let go_nonce = u64::from_str_radix(go_nonce["result"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    let raws = signed_raw_txs(go_nonce, 6);
    for raw in raws {
        let before = go.head();
        let v = go.call("eth_sendRawTransaction", serde_json::json!([raw]));
        assert!(v.get("error").is_none(), "go rejected tx: {v}");
        wait_for("go to mine the tx", 60, || (go.head() > before).then_some(()));
    }
    let go_head = wait_for("go minted blocks", 90, || {
        let h = go.head();
        (h >= rust_head + 5).then_some(h)
    });
    println!("G1: head {go_head}");
    let code = go.stop();
    assert_eq!(code, 0, "go geth exit code");

    // ---- R2: Rust restarts from what Go wrote
    let r = start_rust(&dir);
    assert!(r.chain.current_block().number_u64() >= go_head, "Rust head after Go's run");
    wait_for("minter role again", 60, || (r.pm.role() == MINTER_ROLE).then_some(()));
    for b in (rust_head + 1)..=go_head {
        check_block(&r.chain, &key, b);
    }
    let n = r.pool.nonce(&Address::from_hex_lossy("0x6D0DAd6F48f767ADd2Ae263534fCA1f1E47D5E89"));
    mint_with_rust(&r, n, 3);
    wait_for("rust extends Go's chain", 60, || (r.chain.current_block().number_u64() > go_head).then_some(()));
    println!("R2: head {}", r.chain.current_block().number_u64());
    r.stop();
}

/// Raw (hex) transactions signed with the sender key (chain id 2026, EIP-155).
fn signed_raw_txs(nonce: u64, n: u64) -> Vec<String> {
    let key = quorum_crypto::hex_to_ecdsa(SENDER_KEY).unwrap();
    let signer = quorum_types::latest_signer_for_chain_id(Some(U256::from(2026u64)));
    (0..n)
        .map(|i| {
            let tx = quorum_types::Transaction::new_transaction(nonce + i, Address::from_slice(&[0xcd; 20]), U256::from(5 + i), 21000, U256::ZERO, Vec::new());
            let tx = quorum_types::sign_tx(&tx, &*signer, &key).unwrap();
            format!("0x{}", hex_enc(&tx.marshal_binary()))
        })
        .collect()
}

/// The `raft_*` answers of D4's recorded Go run (acceptance/compat/expected/D4-raft.json), over
/// the in-process RPC server so the registered method names are exercised too.
fn check_raft_api(r: &Running) {
    let expected: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/compat/expected/D4-raft.json")).unwrap()).unwrap();
    let answers = expected["answers"].as_array().unwrap();
    let want = |m: &str| answers.iter().find(|a| a[0][0] == m).unwrap_or_else(|| panic!("no recorded {m}"))[1]["result"].clone();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let server = Arc::new(quorum_rpc::Server::new());
    let api = PublicRaftApi::new(r.pm.clone()).rpc_api();
    server.register_api(&api).unwrap();
    let got = rt.block_on(async {
        let c = server.dial_inproc().await;
        let mut out = Vec::new();
        for m in ["raft_role", "raft_leader", "raft_cluster"] {
            let v: serde_json::Value = c.call(m, Vec::<u8>::new()).await.unwrap_or_else(|e| panic!("{m}: {e}"));
            out.push((m, v));
        }
        // a not-yet-known enode and an unknown raft id behave as in Go
        let e = c.call::<serde_json::Value, _>("raft_getRaftId", vec!["enode://bf6969319fa5183cbcd9aa98f527a0bda8e20d0f7cc09e56e718627a9a3485206f56cc0936ce7b170e1fcd1083bcfc153f9bc7b545d4accf6870bc3e42b3920c@127.0.0.1:62150?discport=0&raftport=62149"]).await;
        println!("raft_getRaftId on self: {e:?}");
        assert!(e.is_err(), "getRaftId only searches the other peers");
        let e = c.call::<serde_json::Value, _>("raft_promoteToPeer", vec![7u16]).await;
        assert!(e.unwrap_err().to_string().contains("is not a learner"), "promote of a non-learner");
        out
    });
    for (m, v) in got {
        assert_eq!(v, want(m), "{m}");
    }
}
