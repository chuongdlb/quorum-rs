//! The qlight p2p transport over TLS against the Go oracle, both directions, with and without
//! client certificates (`--qlight.tls*` of Go, `quorum_qlight::new_tls_config` here).
//!
//! The TLS configuration of the p2p transport is process wide (as in Go), so these tests run one at
//! a time (a lock) and are in their own test binary.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use quorum_qlight::{AuthProvider, BlockPrivateData, PrivateBlockDataResolver, TlsConfig};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEADLINE: u64 = 170;
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct NoPrivateData;
impl PrivateBlockDataResolver for NoPrivateData {
    fn prepare_block_private_data(&self, _: &quorum_types::Block, _: &str) -> Result<Option<BlockPrivateData>, String> {
        Ok(None)
    }
}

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

struct Pki {
    ca: PathBuf,
    server_cert: PathBuf,
    server_key: PathBuf,
    client_cert: PathBuf,
    client_key: PathBuf,
}

fn openssl(dir: &Path, args: &[&str]) {
    let o = Command::new("openssl").current_dir(dir).args(args).output().expect("openssl");
    assert!(o.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// A CA and two certificates (with an IP SAN for 127.0.0.1, usable as server and as client).
fn make_pki(dir: &Path) -> Pki {
    std::fs::write(dir.join("ext.cnf"), "subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n").unwrap();
    openssl(dir, &["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=qlight-test-ca"]);
    for n in ["server", "client"] {
        openssl(dir, &["req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", &format!("{n}.key"), "-out", &format!("{n}.csr"), "-subj", &format!("/CN={n}")]);
        openssl(dir, &["x509", "-req", "-in", &format!("{n}.csr"), "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", &format!("{n}.pem"), "-days", "2", "-extfile", "ext.cnf"]);
    }
    Pki { ca: dir.join("ca.pem"), server_cert: dir.join("server.pem"), server_key: dir.join("server.key"), client_cert: dir.join("client.pem"), client_key: dir.join("client.key") }
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn go_signer() -> (String, quorum_common::Address) {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).unwrap();
    b[0] |= 1;
    let hex = hex::encode(b);
    let key = quorum_crypto::hex_to_ecdsa(&hex).unwrap();
    (hex, quorum_crypto::pubkey_to_address(&key.public_key()))
}

fn start_go_server(genesis_file: &str, root: &Path, key_hex: &str, addr: &quorum_common::Address, extra: &[String]) -> (Geth, u16) {
    let datadir = root.join("go");
    let geth = geth_path();
    let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
    ok(Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", genesis_file]).output().unwrap(), "geth init");
    let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
    std::fs::write(&keyfile, key_hex).unwrap();
    std::fs::write(&pwfile, "pw").unwrap();
    ok(Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(), "geth account import");
    let a = format!("0x{}", addr_hex(addr));
    let qport = free_tcp_port();
    let mut args: Vec<String> = ["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &a, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1", "--miner.etherbase", &a, "--qlight.server", "--qlight.server.p2p.port", &qport.to_string()]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend_from_slice(extra);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let go = Geth::start_on(&datadir, root.to_path_buf(), &refs);
    go.set_deadline(Duration::from_secs(DEADLINE));
    (go, qport)
}

fn cache(db: Arc<dyn quorum_ethdb::Database>) -> Arc<quorum_qlight::ClientCache> {
    quorum_qlight::ClientCache::new(db, Arc::new(quorum_private::qlightptm::CachingProxyTxManager::new()))
}

/// Rust qlight client over TLS against a Go qlight server with TLS. `mutual`: the Go server
/// requires and verifies a client certificate and the Rust client presents one. With
/// `expect_refused` the Rust client presents none to a server that requires one.
fn rust_client(mutual: bool, expect_refused: bool) {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let name = "rust_tls_client";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async move {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async move {
            let pki = make_pki(&short_dir("pki"));
            let (key_hex, addr) = go_signer();
            let (genesis_file, root) = genesis(&addr);
            let mut extra = vec!["--qlight.tls".to_string(), "--qlight.tls.cert".into(), s(&pki.server_cert), "--qlight.tls.key".into(), s(&pki.server_key)];
            if mutual {
                extra.extend(["--qlight.tls.cacerts".to_string(), s(&pki.ca), "--qlight.tls.clientauth".into(), "4".into()]);
            }
            let (go, qport) = start_go_server(&genesis_file, &root, &key_hex, &addr, &extra);
            go_workload(&go, 20).await;
            let head = go.block_number();
            let qenode = enode_with_port(&go.enode_url(), qport);

            let tls = quorum_qlight::new_tls_config(&TlsConfig {
                ca_cert_file_name: s(&pki.ca),
                cert_file_name: if mutual && !expect_refused { s(&pki.client_cert) } else { String::new() },
                key_file_name: if mutual && !expect_refused { s(&pki.client_key) } else { String::new() },
                server_name: "127.0.0.1".into(),
                ..Default::default()
            })
            .expect("tls config")
            .into_p2p();
            let db = quorum_ethdb::rawdb::new_memory_database();
            let c = cache(db.clone());
            let rs = start_rust_qlight_client(&genesis_file, NETWORK, "quorum-rs-qclient", &qenode, "private", "", c.clone(), Some(c as Arc<dyn quorum_qlight::PrivateStateRootHashValidator>), Some(db), Some(tls)).await;
            if expect_refused {
                tokio::time::sleep(Duration::from_secs(8)).await;
                assert_eq!(rs.head(), 0, "a client without a certificate was served");
                assert_eq!(rs.handler.peers.len(), 0);
                assert!(go.log().contains("Failure setting up qlight server transport"), "Go did not report the failed TLS handshake; {}", tail(&go));
            } else {
                wait_rust_block(&rs, head, Duration::from_secs(40), || tail(&go)).await;
                assert_eq!(rs.hash_at(head), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{head:#x}"), false]))["hash"]));
                assert!(go.log().contains("Qlight server tls transport established successfully"), "no TLS in Go's log; {}", tail(&go));
                println!("Rust qlight client over TLS (mutual: {mutual}) synced {head} blocks from a Go server");
            }
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// Go qlight client over TLS against a Rust qlight server with TLS.
fn go_client(mutual: bool) {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let name = "go_tls_client";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async move {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async move {
            let pki = make_pki(&short_dir("pki"));
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let tls = quorum_qlight::new_tls_config(&TlsConfig {
                cert_file_name: s(&pki.server_cert),
                key_file_name: s(&pki.server_key),
                client_ca_cert_file_name: if mutual { s(&pki.ca) } else { String::new() },
                client_auth: if mutual { 4 } else { 0 },
                ..Default::default()
            })
            .expect("tls config")
            .into_p2p();
            let rs = Arc::new(start_rust_qlight_server(&genesis_file, NETWORK, "quorum-rs-qserver", rs_key, Arc::new(AllowAll), Arc::new(|_| Arc::new(NoPrivateData) as Arc<dyn PrivateBlockDataResolver>), Some(tls)).await);
            for i in 0..20u64 {
                let (tx, _) = workload_tx(i);
                let before = rs.head();
                for r in rs.txpool.add_remotes(vec![tx.clone()]) {
                    r.expect("Rust pool accepts the transaction");
                }
                let start = std::time::Instant::now();
                while rs.head() <= before {
                    assert!(start.elapsed() < Duration::from_secs(20), "no block for transaction {i}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            let qurl = rs.qserver.as_ref().unwrap().self_node().url_v4();
            let mut args: Vec<String> = ["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "private", "--qlight.client.serverNode", &qurl, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1", "--qlight.tls", "--qlight.tls.cacerts", &s(&pki.ca)]
                .iter()
                .map(|s| s.to_string())
                .collect();
            if mutual {
                args.extend(["--qlight.tls.cert".to_string(), s(&pki.client_cert), "--qlight.tls.key".into(), s(&pki.client_key)]);
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let go = Geth::start_fresh(&genesis_file, &refs);
            go.set_deadline(Duration::from_secs(DEADLINE - 20));
            let target = rs.head();
            wait_go_block(&go, target, Duration::from_secs(40)).await;
            assert_eq!(hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]), rs.hash_at(target));
            assert!(go.log().contains("Qlight client tls transport established successfully"), "no TLS in Go's log; {}", tail(&go));
            println!("Go qlight client over TLS (mutual: {mutual}) synced {target} blocks from a Rust server");
            drop(go);
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

#[test]
fn rust_client_tls_go_server() {
    rust_client(false, false)
}

#[test]
fn rust_client_mutual_tls_go_server() {
    rust_client(true, false)
}

#[test]
fn rust_client_without_certificate_refused_by_go_mutual_tls_server() {
    rust_client(true, true)
}

#[test]
fn go_client_tls_rust_server() {
    go_client(false)
}

#[test]
fn go_client_mutual_tls_rust_server() {
    go_client(true)
}
