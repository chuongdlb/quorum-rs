//! The qlight protocol against the Go oracle, both directions, over the real `qlight/65`
//! protocol on the qlight p2p server: a Rust qlight client full-syncs from and follows a Go
//! `--qlight.server`, and a Go `--qlight.client` does the same from a Rust qlight server.
//!
//! These are crate level tests of public transactions (the same single-signer clique chain as
//! `node_fast_sync`); the private transaction legs are in `node_qlight_private.rs`.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use common::ACC1_KEY;
use quorum_eth::protocols::qlight::QLIGHT65;
use quorum_private::qlightptm::CachingProxyTxManager;
use quorum_qlight::{AuthProvider, BlockPrivateData, PrivateBlockDataResolver};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const DEADLINE: u64 = 200;

/// The resolver of a server with no private transaction manager: no private data at all.
struct NoPrivateData;
impl PrivateBlockDataResolver for NoPrivateData {
    fn prepare_block_private_data(&self, _: &quorum_types::Block, _: &str) -> Result<Option<BlockPrivateData>, String> {
        Ok(None)
    }
}

/// Go `authProviderImpl` without an authentication manager: everything is authorized.
struct AllowAll;
#[async_trait::async_trait]
impl AuthProvider for AllowAll {
    async fn initialize(&self) -> Result<(), String> {
        Ok(())
    }
    async fn authorize(&self, _token: &str, _psi: &str) -> Result<(), String> {
        Ok(())
    }
}

fn go_key() -> (String, quorum_crypto::PrivateKey, quorum_common::Address) {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).unwrap();
    b[0] |= 1;
    let hex = hex::encode(b);
    let key = quorum_crypto::hex_to_ecdsa(&hex).unwrap();
    let addr = quorum_crypto::pubkey_to_address(&key.public_key());
    (hex, key, addr)
}

/// Initializes the datadir of a Go signer; returns the datadir and the password file.
fn init_go_signer(genesis_file: &str, root: &std::path::Path, key_hex: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let datadir = root.join("go");
    let geth = geth_path();
    let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
    ok(std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", genesis_file]).output().unwrap(), "geth init");
    let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
    std::fs::write(&keyfile, key_hex).unwrap();
    std::fs::write(&pwfile, "pw").unwrap();
    ok(
        std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(),
        "geth account import",
    );
    (datadir, pwfile)
}

/// Runs the Go signer as a qlight server on `qport` (plus `extra` flags).
fn run_go_qlight_server(datadir: &std::path::Path, root: &std::path::Path, pwfile: &std::path::Path, addr: &quorum_common::Address, qport: u16, extra: &[&str]) -> Geth {
    let a = format!("0x{}", addr_hex(addr));
    let qp = qport.to_string();
    let nid = NETWORK.to_string();
    let mut args: Vec<&str> = vec![
        "--networkid", &nid, "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &a, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1", "--miner.etherbase", &a, "--qlight.server", "--qlight.server.p2p.port", &qp,
    ];
    args.extend_from_slice(extra);
    let go = Geth::start_on(datadir, root.to_path_buf(), &args);
    go.set_deadline(Duration::from_secs(DEADLINE));
    go
}

/// Starts a Go signer that is also a qlight server, returns it with the qlight port.
fn start_go_qlight_server(genesis_file: &str, root: &std::path::Path, key_hex: &str, addr: &quorum_common::Address) -> (Geth, u16) {
    let (datadir, pwfile) = init_go_signer(genesis_file, root, key_hex);
    let qport = free_tcp_port();
    (run_go_qlight_server(&datadir, root, &pwfile, addr, qport, &[]), qport)
}

fn client_cache(db: Arc<dyn quorum_ethdb::Database>) -> Arc<quorum_qlight::ClientCache> {
    quorum_qlight::ClientCache::new(db, Arc::new(CachingProxyTxManager::new()))
}

/// A Rust qlight client full-syncs the chain of a Go qlight server and then follows it block by
/// block (the server pushes `NewBlock` and the private data message).
#[test]
fn rust_qlight_client_follows_go_server() {
    let name = "rust_qlight_client_follows_go_server";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let (key_hex, _key, addr) = go_key();
            let (genesis_file, root) = genesis(&addr);
            let (go, qport) = start_go_qlight_server(&genesis_file, &root, &key_hex, &addr);
            let created = go_workload(&go, 40).await;
            let before = go.block_number();
            assert!(before >= 40, "the workload made {before} blocks");

            let db = quorum_ethdb::rawdb::new_memory_database();
            let cache = client_cache(db.clone());
            let qenode = enode_with_port(&go.enode_url(), qport);
            let rs = start_rust_qlight_client(&genesis_file, NETWORK, "quorum-rs-qclient", &qenode, "private", "", cache.clone(), Some(cache.clone() as Arc<dyn quorum_qlight::PrivateStateRootHashValidator>), Some(db), None).await;
            wait_rust_block(&rs, before, Duration::from_secs(60), || tail(&go)).await;
            assert_eq!(rs.hash_at(before), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{before:#x}"), false]))["hash"]), "synced head hash");

            // the only peer is the qlight server, over the qlight protocol
            let peers = rs.handler.peers.all();
            assert_eq!(peers.len(), 1, "the client has one peer");
            let q = peers[0].qlight.as_ref().expect("the peer is a qlight peer");
            assert!(q.qlight_server(), "the peer is a qlight server");
            assert_eq!(q.version(), QLIGHT65);
            assert!(go.log().contains("QLight handshake result for peer"), "no qlight handshake in Go's log; {}", tail(&go));

            // follow: new blocks arrive by propagation (the fetcher imports them)
            let imports = rs.handler.fetcher_imports();
            let mut created2 = created;
            for i in 40..52u64 {
                let (tx, sink) = workload_tx(i);
                let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx)));
                go.rpc("eth_sendRawTransaction", json!([raw]));
                let r = wait_receipt(&go, &tx.hash()).await;
                assert_eq!(r["status"], "0x1");
                match sink {
                    Some(a) => created2.sinks.push((a, i)),
                    None => created2.contracts.push((hash_of(&r["contractAddress"]).to_address(), i)),
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let target = go.block_number();
            wait_rust_block(&rs, target, Duration::from_secs(40), || tail(&go)).await;
            assert!(rs.handler.fetcher_imports() > imports, "no block arrived by propagation");
            assert_eq!(rs.hash_at(target), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]), "head hash");
            assert_same_state(&go, &rs, target, &created2);
            println!("Rust qlight client followed {target} blocks of a Go qlight server ({} by propagation)", rs.handler.fetcher_imports() - imports);

            // Go's server never saw a message it could not serve
            let log = go.log();
            assert!(!log.contains("Invalid message code"), "Go server complained: {}", tail(&go));
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// A Go qlight client full-syncs the chain of a Rust qlight server and follows it.
#[test]
fn go_qlight_client_follows_rust_server() {
    let name = "go_qlight_client_follows_rust_server";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let rs = Arc::new(start_rust_qlight_server(&genesis_file, NETWORK, "quorum-rs-qserver", rs_key, Arc::new(AllowAll), Arc::new(|_| Arc::new(NoPrivateData) as Arc<dyn PrivateBlockDataResolver>), None).await);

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
                            None => (None, Some((quorum_crypto::create_address(common::addr_of(ACC1_KEY), i), i))),
                        }
                    }
                }
            };
            let mut created = Created { sinks: vec![], contracts: vec![] };
            for i in 0..40u64 {
                let (s, c) = send(i).await;
                created.sinks.extend(s);
                created.contracts.extend(c);
            }
            assert!(rs.head() >= 40);

            let qurl = rs.qserver.as_ref().unwrap().self_node().url_v4();
            let go = Geth::start_fresh(
                &genesis_file,
                &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "private", "--qlight.client.serverNode", &qurl, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1"],
            );
            go.set_deadline(Duration::from_secs(DEADLINE));
            let mut i = 40u64;
            let mut stalled = std::time::Instant::now();
            let mut best = 0;
            while go.block_number() < rs.head() || i < 52 {
                let (s, c) = send(i).await;
                created.sinks.extend(s);
                created.contracts.extend(c);
                i += 1;
                let n = go.block_number();
                if n > best {
                    best = n;
                    stalled = std::time::Instant::now();
                }
                assert!(stalled.elapsed() < Duration::from_secs(25), "Go stalled at {n} of {}; {}", rs.head(), tail(&go));
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let target = rs.head();
            wait_go_block(&go, target, Duration::from_secs(40)).await;
            for n in [1, 10, target - 1, target] {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
                assert_eq!(hash_of(&g["hash"]), rs.hash_at(n), "block {n} synced by the Go qlight client; {}", tail(&go));
            }
            let log = go.log();
            assert!(log.contains("QLight handshake result for peer"), "no qlight handshake in Go's log; {}", tail(&go));
            assert!(rs.qhandler.as_ref().unwrap().peers.len() == 1, "the Rust qlight server has one peer");
            println!("Go qlight client followed {target} blocks of a Rust qlight server");
            drop(go);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// The server restarts (same datadir and qlight port): the Rust client connects again and
/// follows the chain. Go's own qlight client is run through the same restart for the record.
#[test]
fn qlight_clients_after_server_restart() {
    let name = "qlight_clients_after_server_restart";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE + 40), async {
            let (key_hex, _key, addr) = go_key();
            let (genesis_file, root) = genesis(&addr);
            let (datadir, pwfile) = init_go_signer(&genesis_file, &root, &key_hex);
            let qport = free_tcp_port();
            let mut go = run_go_qlight_server(&datadir, &root, &pwfile, &addr, qport, &[]);
            let first = go_workload(&go, 10).await;
            let qenode = enode_with_port(&go.enode_url(), qport);

            let db = quorum_ethdb::rawdb::new_memory_database();
            let cache = client_cache(db.clone());
            let rs = start_rust_qlight_client(&genesis_file, NETWORK, "quorum-rs-qclient", &qenode, "private", "", cache.clone(), Some(cache.clone() as Arc<dyn quorum_qlight::PrivateStateRootHashValidator>), Some(db), None).await;
            // a Go client of the same server, for the record
            let go_client = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "private", "--qlight.client.serverNode", &qenode, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1"]);
            go_client.set_deadline(Duration::from_secs(DEADLINE + 30));
            let head = go.block_number();
            wait_rust_block(&rs, head, Duration::from_secs(60), || tail(&go)).await;
            wait_go_block(&go_client, head, Duration::from_secs(60)).await;

            // restart the server
            go.stop_clean();
            drop(go);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(rs.handler.peers.len(), 0, "the Rust client still holds the stopped server's peer");
            let go = run_go_qlight_server(&datadir, &root, &pwfile, &addr, qport, &[]);
            let _ = first;
            for i in 10..14u64 {
                let (tx, _) = workload_tx(i);
                let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx)));
                go.rpc("eth_sendRawTransaction", json!([raw]));
                wait_receipt(&go, &tx.hash()).await;
            }
            let target = go.block_number();
            assert!(target > head);
            // static dials are redone after Go's dial history (35 s)
            wait_rust_block(&rs, target, Duration::from_secs(70), || tail(&go)).await;
            assert_eq!(rs.hash_at(target), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]));
            println!("Rust qlight client reconnected after the server restart and reached block {target}");

            // what Go's client did over the same restart
            let go_head = go_client.block_number();
            let mut caught_up = go_head >= target;
            let start = std::time::Instant::now();
            while !caught_up && start.elapsed() < Duration::from_secs(70) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                caught_up = go_client.block_number() >= target;
            }
            println!("Go qlight client after the same restart: head {} of {target}, reconnected: {caught_up}", go_client.block_number());
            // Known difference: Go's client never unregisters its server peer (`defer h.removePeer`
            // only disconnects), so with maxPeers 1 it cannot connect again; the pinned oracle
            // behaves so (observed: stays at block 10), the Rust client does not copy it.
            assert!(!caught_up, "the Go oracle's qlight client reconnected after a server restart: the documented Go behaviour changed ({})", tail(&go_client));
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

struct DenyAll;
#[async_trait::async_trait]
impl AuthProvider for DenyAll {
    async fn initialize(&self) -> Result<(), String> {
        Ok(())
    }
    async fn authorize(&self, _token: &str, _psi: &str) -> Result<(), String> {
        Err("token rejected".to_string())
    }
}

/// Seals `n` blocks on a Rust signer (one transaction each).
async fn rust_seal(rs: &RustNode, n: u64) {
    for i in 0..n {
        let (tx, _) = workload_tx(i);
        let before = rs.head();
        for r in rs.txpool.add_remotes(vec![tx.clone()]) {
            r.expect("Rust pool accepts the transaction");
        }
        let start = std::time::Instant::now();
        while rs.head() <= before {
            assert!(start.elapsed() < Duration::from_secs(20), "the Rust signer did not seal a block for transaction {i}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// A client that connects without a PSI is refused by the server (Go: "client connected without
/// specifying PSI"), in both directions; the client never receives a block.
#[test]
fn client_without_psi_is_refused() {
    let name = "client_without_psi_is_refused";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            // Rust client, Go server
            let (key_hex, _key, addr) = go_key();
            let (genesis_file, root) = genesis(&addr);
            let (go, qport) = start_go_qlight_server(&genesis_file, &root, &key_hex, &addr);
            go_workload(&go, 5).await;
            let db = quorum_ethdb::rawdb::new_memory_database();
            let cache = client_cache(db.clone());
            let qenode = enode_with_port(&go.enode_url(), qport);
            let rs = start_rust_qlight_client(&genesis_file, NETWORK, "quorum-rs-qclient", &qenode, "", "", cache, None, Some(db), None).await;
            let start = std::time::Instant::now();
            while !go.log().contains("client connected without specifying PSI") {
                assert!(start.elapsed() < Duration::from_secs(30), "Go did not refuse the client without PSI; {}", tail(&go));
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(rs.head(), 0, "the refused client received blocks");
            assert_eq!(rs.handler.peers.len(), 0);
            rs.stop().await;
            drop(go);

            // Go client with an empty --qlight.client.psi (its default is "private"), Rust server
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis2, _r2) = genesis(&rs_addr);
            let rsrv = start_rust_qlight_server(&genesis2, NETWORK, "quorum-rs-qserver", rs_key, Arc::new(AllowAll), Arc::new(|_| Arc::new(NoPrivateData) as Arc<dyn PrivateBlockDataResolver>), None).await;
            rust_seal(&rsrv, 5).await;
            let qurl = rsrv.qserver.as_ref().unwrap().self_node().url_v4();
            let gc = Geth::start_fresh(&genesis2, &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "", "--qlight.client.serverNode", &qurl, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1"]);
            gc.set_deadline(Duration::from_secs(DEADLINE - 20));
            let start = std::time::Instant::now();
            while !gc.log().contains("subprotocol error") {
                assert!(start.elapsed() < Duration::from_secs(30), "the Go client was not dropped by the Rust server; {}", tail(&gc));
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(gc.block_number(), 0, "the refused Go client received blocks");
            assert_eq!(rsrv.qhandler.as_ref().unwrap().peers.len(), 0);
            drop(gc);
            rsrv.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// A server whose auth provider refuses the token disconnects the client with "invalid auth
/// error" before registering it.
#[test]
fn refused_token_is_disconnected_with_auth_error() {
    let name = "refused_token_is_disconnected_with_auth_error";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let rs = start_rust_qlight_server(&genesis_file, NETWORK, "quorum-rs-qserver", rs_key, Arc::new(DenyAll), Arc::new(|_| Arc::new(NoPrivateData) as Arc<dyn PrivateBlockDataResolver>), None).await;
            rust_seal(&rs, 5).await;
            let qurl = rs.qserver.as_ref().unwrap().self_node().url_v4();
            let gc = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "private", "--qlight.client.serverNode", &qurl, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1"]);
            gc.set_deadline(Duration::from_secs(DEADLINE - 20));
            let start = std::time::Instant::now();
            while !gc.log().contains("invalid auth error") {
                assert!(start.elapsed() < Duration::from_secs(30), "the Go client was not told 'invalid auth error'; {}", tail(&gc));
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(gc.block_number(), 0);
            assert_eq!(rs.qhandler.as_ref().unwrap().peers.len(), 0);
            drop(gc);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
