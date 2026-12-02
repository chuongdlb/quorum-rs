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
use common::{addr_of, ACC1_KEY};
use quorum_common::{Address, Hash, U256};
use quorum_eth::downloader::SyncMode;
use quorum_p2p::enode::Node;
use quorum_types::{sign_tx, EIP155Signer, Transaction};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const NETWORK: u64 = 2028;
const DEADLINE: u64 = 170;

fn addr_hex(a: &Address) -> String {
    hex::encode(a.0)
}

fn hash_of(v: &Value) -> Hash {
    Hash::from_slice(&hex::decode(v.as_str().unwrap().trim_start_matches("0x")).unwrap())
}

fn num_of(v: &Value) -> u64 {
    u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

fn tail(go: &Geth) -> String {
    format!("Go log tail:\n{}", go.log().lines().rev().take(30).collect::<Vec<_>>().join("\n"))
}

/// A single signer clique genesis with period 0 (a block only when there are transactions).
fn genesis(signer: &Address) -> (String, std::path::PathBuf) {
    let extra = format!("0x{}{}{}", "00".repeat(32), addr_hex(signer), "00".repeat(65));
    let g = json!({
        "config": {"chainId": NETWORK, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0, "byzantiumBlock": 0,
                   "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0, "isQuorum": true, "clique": {"period": 0, "epoch": 30000}},
        "difficulty": "0x1", "gasLimit": "0x2faf080", "timestamp": "0x5f5e1000", "extraData": extra,
        "alloc": { format!("0x{}", addr_hex(&addr_of(ACC1_KEY))): {"balance": "0x56bc75e2d63100000"} }
    });
    let root = short_dir("fs");
    let file = root.join("genesis.json");
    std::fs::write(&file, g.to_string()).unwrap();
    (file.to_str().unwrap().to_string(), root)
}

/// The transaction `i` of the workload: every third one creates a contract that stores a
/// value in slot 0 and returns a one byte runtime, the others pay a fresh account.
fn workload_tx(i: u64) -> (Arc<Transaction>, Option<Address>) {
    let key = quorum_crypto::hex_to_ecdsa(ACC1_KEY).unwrap();
    let signer = EIP155Signer::new(Some(U256::from(NETWORK)));
    let (tx, sink) = if i % 3 == 2 {
        // PUSH1 v PUSH1 0 SSTORE; PUSH1 0 PUSH1 0 MSTORE8; PUSH1 1 PUSH1 0 RETURN
        let init = vec![0x60, (i % 251) as u8 + 1, 0x60, 0x00, 0x55, 0x60, 0x00, 0x60, 0x00, 0x53, 0x60, 0x01, 0x60, 0x00, 0xf3];
        (Transaction::new_contract_creation(i, U256::ZERO, 200_000, U256::ZERO, init), None)
    } else {
        let mut to = [0x77u8; 20];
        to[18..].copy_from_slice(&(i as u16).to_be_bytes());
        let to = Address(to);
        (Transaction::new_transaction(i, to, U256::from(1000 + i), 21000, U256::ZERO, vec![]), Some(to))
    };
    (Arc::new(sign_tx(&tx, &signer, &key).unwrap()), sink)
}

/// Everything the workload created, with the chain it is on.
struct Created {
    sinks: Vec<(Address, u64)>,
    contracts: Vec<(Address, u64)>,
}

async fn wait_receipt(go: &Geth, h: &Hash) -> Value {
    for _ in 0..1000 {
        let r = go.rpc("eth_getTransactionReceipt", json!([format!("{h:#x}")]));
        if !r.is_null() {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("transaction {h:x} was not mined; {}", tail(go));
}

/// Sends the workload to the Go signer, one transaction at a time (one block each).
async fn go_workload(go: &Geth, n: u64) -> Created {
    let mut created = Created { sinks: vec![], contracts: vec![] };
    for i in 0..n {
        let (tx, sink) = workload_tx(i);
        let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&*tx)));
        let h = go.rpc("eth_sendRawTransaction", json!([raw]));
        assert_eq!(hash_of(&h), tx.hash());
        let r = wait_receipt(go, &tx.hash()).await;
        assert_eq!(r["status"], "0x1", "transaction {i} failed: {r}");
        match sink {
            Some(a) => created.sinks.push((a, i)),
            None => created.contracts.push((hash_of(&r["contractAddress"]).to_address(), i)),
        }
    }
    created
}

trait ToAddress {
    fn to_address(&self) -> Address;
}
impl ToAddress for Hash {
    fn to_address(&self) -> Address {
        Address::from_slice(&self.0[12..])
    }
}

/// Reads the account state at block `n` from Go over RPC and from the Rust chain, for every
/// created account.
fn assert_same_state(go: &Geth, rs: &RustNode, n: u64, created: &Created) {
    let block = rs.chain.get_block_by_number(n).expect("Rust block");
    let (state, _) = rs.chain.state_at(&block.root()).unwrap_or_else(|e| panic!("no state at block {n} on the Rust node: {e}"));
    let tag = format!("{n:#x}");
    let signer = addr_of(ACC1_KEY);
    // the transaction i is in block i + 1
    for a in created.sinks.iter().map(|(a, i)| (a, Some(*i))).chain(std::iter::once((&signer, None))) {
        let g = go.rpc("eth_getBalance", json!([format!("0x{}", addr_hex(a.0)), tag]));
        assert_eq!(format!("{:#x}", state.get_balance(a.0)), g.as_str().unwrap(), "balance of 0x{}", addr_hex(a.0));
        if let Some(i) = a.1 {
            let want = if i + 1 <= n { U256::from(1000 + i) } else { U256::ZERO };
            assert!(state.get_balance(a.0) == want, "the recipient of transaction {i} at block {n}");
        }
        let nonce = go.rpc("eth_getTransactionCount", json!([format!("0x{}", addr_hex(a.0)), tag]));
        assert_eq!(state.get_nonce(a.0), num_of(&nonce));
    }
    for (c, i) in created.contracts.iter().filter(|(_, i)| i + 1 <= n) {
        let code = go.rpc("eth_getCode", json!([format!("0x{}", addr_hex(c)), tag]));
        assert_eq!(code.as_str().unwrap(), "0x00", "Go's code of the contract");
        let slot = go.rpc("eth_getStorageAt", json!([format!("0x{}", addr_hex(c)), "0x0", tag]));
        let rust_slot = state.get_state(c, &Hash::ZERO);
        assert_eq!(hash_of(&slot), rust_slot, "storage slot 0 of contract 0x{}", addr_hex(c));
        assert_eq!(rust_slot.0[31], (*i % 251) as u8 + 1);
        assert_ne!(state.get_code_hash(c), Hash::ZERO);
    }
}

/// Counts the accounts (and storage slots) of a state walk, keyed by secure key.
#[derive(Default)]
struct Walk {
    accounts: usize,
    slots: usize,
}

impl quorum_state::DumpCollector for Walk {
    fn on_root(&mut self, _: Hash) {}
    fn on_account(&mut self, _addr: Address, account: quorum_state::DumpAccount) {
        self.accounts += 1;
        self.slots += account.storage.as_ref().map_or(0, |s| s.len());
    }
}

/// The whole account set of the Rust state at `n` is the workload's (every account is
/// reachable: the walk reads the state trie and every storage trie).
fn assert_complete_state(rs: &RustNode, n: u64, created: &Created) {
    let block = rs.chain.get_block_by_number(n).unwrap();
    let (state, _) = rs.chain.state_at(&block.root()).unwrap();
    let mut walk = Walk::default();
    // keep the accounts without a known preimage (a synced state has none)
    state.dump_to_collector(&mut walk, false, false, false, &[], 0);
    let want = created.sinks.len() + created.contracts.len() + 1; // + the sender
    assert_eq!(walk.accounts, want, "accounts in the synced state");
    assert_eq!(walk.slots, created.contracts.len(), "storage slots in the synced state");
}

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
