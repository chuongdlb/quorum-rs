//! Private transactions through the qlight protocol, against the Go oracle, both directions, with
//! the auditor's mock Tessera (`acceptance/interop/ptm_multi.py`): the qlight server holds the
//! private payloads, the client gets the private transaction data and the private state root of
//! every block over the `qlight/65` private data message (and `eth_getQuorumPayloadExtra` over
//! RPC for what was not pushed), executes the private transactions and has to arrive at the
//! server's private state root at every height.
//!
//! The private transaction manager is process wide (`quorum_private::set_p`, as `private.P` in
//! Go), so these tests run one at a time.

mod common;

use common::geth::*;
use common::node::*;
use common::workload::*;
use common::{addr_of, ACC1_KEY};
use quorum_common::{EncryptedPayloadHash, Hash, U256};
use quorum_private::qlightptm::CachingProxyTxManager;
use quorum_private::RpcClientCaller;
use quorum_types::{sign_tx, Transaction};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEADLINE: u64 = 190;
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const KEYS: [&str; 3] = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=", "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=", "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="];

fn counter_init() -> String {
    // the harness' COUNTER_INIT: a contract that stores the sender's counter, `0x01` increments
    "0x6026600c60003960266000f3".to_string() + "3660201460195733546001018033556000523360206000a1005b6000355460005260206000f3"
}

/// The mock Tessera as a child process, killed when dropped.
struct Ptm {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Ptm {
    fn start(keys: &str) -> Ptm {
        let port = free_tcp_port();
        let dir = short_dir("ptm");
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../acceptance/interop/ptm_multi.py");
        let child = Command::new("python3")
            .args([script, "--log-dir", dir.to_str().unwrap(), "--node", &format!("srv:{port}:{keys}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("python3 ptm_multi.py");
        watch_register(child.id(), "ptm");
        let start = std::time::Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(start.elapsed() < Duration::from_secs(10), "the mock PTM did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Ptm { child, port, dir }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// POST /send as a Tessera client does: returns the base64 key of the stored payload.
    fn send(&self, payload: &[u8], from: &str, to: &[&str]) -> String {
        let body = json!({"payload": quorum_common::base64::encode_std(payload), "from": from, "to": to});
        let r = http_post(self.port, "/send", &body.to_string());
        serde_json::from_str::<Value>(&r).unwrap()["key"].as_str().unwrap().to_string()
    }
}

impl Drop for Ptm {
    fn drop(&mut self) {
        watch_unregister(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = &self.dir;
    }
}

fn http_post(port: u16, path: &str, body: &str) -> String {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(s, "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
}

/// The JSON-RPC client of the qlight client's caching proxy (Go's `rpc.Client` to `serverNodeRPC`).
struct HttpRpc(u16, Arc<std::sync::atomic::AtomicUsize>);
impl RpcClientCaller for HttpRpc {
    fn call(&self, method: &str, args: Vec<Value>) -> Result<Value, String> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": args});
        let resp = http_post(self.0, "/", &req.to_string());
        let v: Value = serde_json::from_str(&resp).map_err(|e| format!("{e}: {resp}"))?;
        if let Some(e) = v.get("error") {
            return Err(e["message"].as_str().unwrap_or("rpc error").to_string());
        }
        Ok(v["result"].clone())
    }
}

fn go_signer() -> (String, quorum_common::Address) {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).unwrap();
    b[0] |= 1;
    let hex = hex::encode(b);
    let key = quorum_crypto::hex_to_ecdsa(&hex).unwrap();
    (hex, quorum_crypto::pubkey_to_address(&key.public_key()))
}

/// Sends a private transaction from the Go signer (`personal_sendTransaction`), waits for its
/// receipt and returns the contract address (if any).
async fn go_private(go: &Geth, from: &quorum_common::Address, to: Option<&str>, data: &str, private_for: &str) -> Option<String> {
    let mut tx = json!({"from": format!("0x{}", addr_hex(from)), "gas": "0x40000", "gasPrice": "0x0", "data": data, "privateFor": [private_for]});
    if let Some(t) = to {
        tx["to"] = json!(t);
    }
    let h = go.rpc("personal_sendTransaction", json!([tx, "pw"]));
    assert!(h.is_string(), "personal_sendTransaction: {h}");
    let r = wait_receipt(go, &hash_of(&h)).await;
    assert_eq!(r["status"], "0x1", "private transaction failed: {r}");
    r["contractAddress"].as_str().map(String::from)
}

/// A private transaction that the signer's PTM is not party to (stored in the mock under other
/// keys): it executes in the public state only, and its payload is never available.
fn non_party_private_tx(ptm: &Ptm, nonce: u64) -> Arc<Transaction> {
    let key = ptm.send(&[0x60, 0x01], KEYS[1], &[KEYS[2]]);
    let hash = quorum_common::base64::decode_std(key.as_bytes()).unwrap();
    assert_eq!(hash.len(), 64);
    let mut tx = Transaction::new_contract_creation(nonce, U256::ZERO, 0x40000, U256::ZERO, hash);
    tx.set_private();
    let k = quorum_crypto::hex_to_ecdsa(ACC1_KEY).unwrap();
    Arc::new(sign_tx(&tx, &quorum_types::QuorumPrivateTxSigner, &k).unwrap())
}

struct Counting {
    inner: Arc<quorum_qlight::ClientCache>,
    calls: std::sync::atomic::AtomicUsize,
}
impl quorum_qlight::PrivateStateRootHashValidator for Counting {
    fn validate_private_state_root(&self, block_hash: &Hash, public_state_root: &Hash) -> Result<(), String> {
        if self.inner.cached_private_state_root(block_hash).is_some() {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.validate_private_state_root(block_hash, public_state_root)
    }
}

/// A Rust qlight client of a Go qlight server with a (mock) PTM: private contracts, calls and a
/// private transaction the server is not party to; the client's private state root equals the
/// server's at every height.
#[test]
fn rust_qlight_client_private_state_equals_go_server() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let name = "rust_qlight_client_private_state_equals_go_server";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let ptm = Ptm::start(KEYS[0]);
            let (key_hex, addr) = go_signer();
            let (genesis_file, root) = genesis(&addr);
            // the Go signer with the PTM, qlight server and an HTTP RPC (the client's proxy)
            let datadir = root.join("go");
            let geth = geth_path();
            let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
            ok(Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", &genesis_file]).output().unwrap(), "geth init");
            let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
            std::fs::write(&keyfile, &key_hex).unwrap();
            std::fs::write(&pwfile, "pw").unwrap();
            ok(Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(), "geth account import");
            let a = format!("0x{}", addr_hex(&addr));
            let (qport, hport) = (free_tcp_port(), free_tcp_port());
            let args: Vec<String> = [
                "--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &a, "--password", pwfile.to_str().unwrap(), "--mine", "--miner.threads", "1", "--miner.etherbase", &a, "--qlight.server",
                "--qlight.server.p2p.port", &qport.to_string(), "--http", "--http.addr", "127.0.0.1", "--http.port", &hport.to_string(), "--http.api", "eth,debug,personal,net,web3,admin",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let go = Geth::start_on_ptm(&datadir, root.clone(), &refs, Some(&ptm.url()));
            go.set_deadline(Duration::from_secs(DEADLINE));

            // public load, private contracts (two parties; the server's PTM manages KEY0), calls
            go_workload(&go, 4).await;
            let c1 = go_private(&go, &addr, None, &counter_init(), KEYS[1]).await.expect("contract");
            go_private(&go, &addr, Some(&c1), "0x01", KEYS[1]).await;
            let c2 = go_private(&go, &addr, None, &counter_init(), KEYS[2]).await.expect("contract");
            go_private(&go, &addr, Some(&c2), "0x01", KEYS[2]).await;
            // a private transaction the server is not party to
            let np = non_party_private_tx(&ptm, 4);
            let h = go.rpc("eth_sendRawTransaction", json!([format!("0x{}", hex::encode(quorum_rlp::encode(&*np)))]));
            let r = wait_receipt(&go, &hash_of(&h)).await;
            println!("non-party private tx receipt status {}", r["status"]);
            go_workload(&go, 0).await;
            let before = go.block_number();
            assert!(before >= 8, "only {before} blocks");

            // the Rust client
            let db = quorum_ethdb::rawdb::new_memory_database();
            let caching = Arc::new(CachingProxyTxManager::new());
            let rpc_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            caching.set_rpc_client_caller(Arc::new(HttpRpc(hport, rpc_calls.clone())));
            let _ = quorum_private::new_qlight_tx_manager(); // marks privacy as enabled
            quorum_private::set_p(Some(caching.clone()));
            quorum_private::install_vm_fetcher();
            let cache = quorum_qlight::ClientCache::new(db.clone(), caching);
            let counting = Arc::new(Counting { inner: cache.clone(), calls: Default::default() });
            let qenode = enode_with_port(&go.enode_url(), qport);
            let rs = start_rust_qlight_client(&genesis_file, NETWORK, "quorum-rs-qclient", &qenode, "private", "", cache.clone(), Some(counting.clone()), Some(db.clone()), None).await;
            wait_rust_block(&rs, before, Duration::from_secs(60), || tail(&go)).await;

            // one more private call after the client caught up (arrives by propagation)
            go_private(&go, &addr, Some(&c1), "0x01", KEYS[1]).await;
            let target = go.block_number();
            wait_rust_block(&rs, target, Duration::from_secs(30), || tail(&go)).await;
            assert_eq!(rs.hash_at(target), hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]), "head hash");

            let mut nonzero = 0;
            for h in 0..=target {
                let want = go.rpc("debug_privateStateRoot", json!([format!("{h:#x}")]));
                let block = rs.chain.get_block_by_number(h).unwrap();
                let have = rs.chain.state_at_psi(&block.root(), &quorum_types::PrivateStateIdentifier("private".into())).unwrap_or_else(|e| panic!("private state at {h}: {e:?}")).1.intermediate_root(true);
                assert_eq!(want.as_str().unwrap_or_else(|| panic!("Go: {want}")), format!("{have:#x}"), "private state root at height {h}");
                if have != Hash::default() && format!("{have:#x}") != "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421" {
                    nonzero += 1;
                }
            }
            assert!(nonzero >= 4, "the private roots are all empty ({nonzero})");
            // the server's roots at heights below the first private transaction are the empty trie

            let checks = counting.calls.load(std::sync::atomic::Ordering::SeqCst);
            assert!(checks >= 4, "the private state root hash check ran only {checks} times");
            println!("client private state roots equal at {} heights ({nonzero} non-empty), {checks} root checks against the server's private data", target + 1);
            // everything the client needed was pushed with the blocks (or known to be absent): no
            // payload had to be fetched from the server over RPC
            assert_eq!(rpc_calls.load(std::sync::atomic::Ordering::SeqCst), 0, "the client fetched private payloads over RPC");
            let _ = (addr_of(ACC1_KEY), EncryptedPayloadHash::default());
            rs.stop().await;
            quorum_private::set_p(None);
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

/// Sends a private transaction from the Rust node's ACC1 account: the payload goes to the PTM
/// (through the node's own Tessera client), the transaction carries the payload hash. Returns the
/// transaction after its block was sealed.
async fn rust_private(rs: &RustNode, nonce: u64, to: Option<quorum_common::Address>, payload: &[u8], private_for: &str) -> Arc<Transaction> {
    let ptm = quorum_private::p().expect("private transaction manager");
    let (_, _, hash) = ptm.send(payload, KEYS[0], &[private_for.to_string()], &Default::default()).expect("PTM send");
    let mut tx = match to {
        Some(a) => Transaction::new_transaction(nonce, a, U256::ZERO, 0x40000, U256::ZERO, hash.0.to_vec()),
        None => Transaction::new_contract_creation(nonce, U256::ZERO, 0x40000, U256::ZERO, hash.0.to_vec()),
    };
    tx.set_private();
    let k = quorum_crypto::hex_to_ecdsa(ACC1_KEY).unwrap();
    let tx = Arc::new(sign_tx(&tx, &quorum_types::QuorumPrivateTxSigner, &k).unwrap());
    let before = rs.head();
    for r in rs.txpool.add_remotes(vec![tx.clone()]) {
        r.expect("Rust pool accepts the private transaction");
    }
    let start = std::time::Instant::now();
    while rs.head() <= before {
        assert!(start.elapsed() < Duration::from_secs(20), "the Rust signer did not seal the private transaction (head {before})");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tx
}

/// A Go qlight client (no PTM) of a Rust qlight server with a (mock) PTM: the Go client executes
/// the Rust server's private transactions from the pushed private data and its private state
/// root equals the server's at every height (and passes its own root check against the server's).
#[test]
fn go_qlight_client_private_state_equals_rust_server() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let name = "go_qlight_client_private_state_equals_rust_server";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            let ptm = Ptm::start(KEYS[0]);
            let mut cfg = quorum_private::get_legacy_environment_config().expect("private config");
            cfg.set_http_url(&ptm.url());
            cfg.validate().expect("private config");
            quorum_private::initialise_connection(&cfg, false).expect("connect to the mock PTM");
            quorum_private::install_vm_fetcher();

            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let (genesis_file, _root) = genesis(&rs_addr);
            let rs = start_rust_qlight_server(
                &genesis_file,
                NETWORK,
                "quorum-rs-qserver",
                rs_key,
                Arc::new(AllowAllAuth),
                Arc::new(|chain: &Arc<quorum_core::blockchain::BlockChain>| quorum_qlight::new_private_block_data_resolver(chain.private_state_manager(), quorum_private::p().unwrap())),
                None,
            )
            .await;

            // public txs, private contracts (two parties), calls, and a private tx whose payload the
            // server's PTM never sees (stored under other keys)
            let acc1 = addr_of(ACC1_KEY);
            let mut nonce = 0u64;
            for i in 0..3u64 {
                let (tx, _) = workload_tx(i);
                let before = rs.head();
                for r in rs.txpool.add_remotes(vec![tx]) {
                    r.expect("public tx");
                }
                while rs.head() <= before {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                nonce += 1;
            }
            let c1 = quorum_crypto::create_address(acc1, nonce);
            rust_private(&rs, nonce, None, &hex::decode(counter_init().trim_start_matches("0x")).unwrap(), KEYS[1]).await;
            nonce += 1;
            rust_private(&rs, nonce, Some(c1), &[0x01], KEYS[1]).await;
            nonce += 1;
            let c2 = quorum_crypto::create_address(acc1, nonce);
            rust_private(&rs, nonce, None, &hex::decode(counter_init().trim_start_matches("0x")).unwrap(), KEYS[2]).await;
            nonce += 1;
            rust_private(&rs, nonce, Some(c2), &[0x01], KEYS[2]).await;
            nonce += 1;
            let np = non_party_private_tx(&ptm, nonce);
            let before = rs.head();
            for r in rs.txpool.add_remotes(vec![np]) {
                r.expect("non-party private tx");
            }
            while rs.head() <= before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(rs.head() >= 8);

            let qurl = rs.qserver.as_ref().unwrap().self_node().url_v4();
            let go = Geth::start_fresh(&genesis_file, &["--networkid", &NETWORK.to_string(), "--syncmode", "full", "--qlight.client", "--qlight.client.psi", "private", "--qlight.client.serverNode", &qurl, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1"]);
            go.set_deadline(Duration::from_secs(DEADLINE - 20));
            wait_go_block(&go, rs.head(), Duration::from_secs(40)).await;
            // one more private call while the client follows
            rust_private(&rs, nonce + 1, Some(c1), &[0x01], KEYS[1]).await;
            let target = rs.head();
            wait_go_block(&go, target, Duration::from_secs(30)).await;
            assert_eq!(hash_of(&go.rpc("eth_getBlockByNumber", json!([format!("{target:#x}"), false]))["hash"]), rs.hash_at(target));

            let mut nonzero = 0;
            for h in 0..=target {
                let want = go.rpc("debug_privateStateRoot", json!([format!("{h:#x}")]));
                let block = rs.chain.get_block_by_number(h).unwrap();
                let have = rs.chain.state_at_psi(&block.root(), &quorum_types::PrivateStateIdentifier("private".into())).unwrap_or_else(|e| panic!("private state at {h}: {e:?}")).1.intermediate_root(true);
                assert_eq!(want.as_str().unwrap_or_else(|| panic!("Go: {want}")), format!("{have:#x}"), "private state root at height {h}; {}", tail(&go));
                if format!("{have:#x}") != "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421" {
                    nonzero += 1;
                }
            }
            assert!(nonzero >= 4, "the private roots are all empty ({nonzero})");
            let log = go.log();
            assert!(log.contains("QLight - Private state root hash check successful for block"), "the Go client did not check a private state root; {}", tail(&go));
            assert!(!log.contains("Private root hash missmatch"), "the Go client found a private root mismatch");
            println!("Go qlight client private state roots equal the Rust server's at {} heights ({nonzero} non-empty)", target + 1);
            drop(go);
            rs.stop().await;
            quorum_private::set_p(None);
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}

struct AllowAllAuth;
#[async_trait::async_trait]
impl quorum_qlight::AuthProvider for AllowAllAuth {
    async fn initialize(&self) -> Result<(), String> {
        Ok(())
    }
    async fn authorize(&self, _token: &str, _psi: &str) -> Result<(), String> {
        Ok(())
    }
}
