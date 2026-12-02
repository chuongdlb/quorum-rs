//! The workload shared by the live sync tests: a single-signer clique chain (period 0: a block
//! per transaction) with value transfers to fresh accounts and contract creations that write
//! storage, and the comparisons of a synced state with the Go node's.
#![allow(dead_code)]

use super::geth::*;
use super::node::*;
use super::{addr_of, ACC1_KEY};
use quorum_common::{Address, Hash, U256};
use quorum_types::{sign_tx, EIP155Signer, Transaction};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const NETWORK: u64 = 2028;

pub fn addr_hex(a: &Address) -> String {
    hex::encode(a.0)
}

pub fn hash_of(v: &Value) -> Hash {
    Hash::from_slice(&hex::decode(v.as_str().unwrap().trim_start_matches("0x")).unwrap())
}

pub fn num_of(v: &Value) -> u64 {
    u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

pub fn tail(go: &Geth) -> String {
    format!("Go log tail:\n{}", go.log().lines().rev().take(30).collect::<Vec<_>>().join("\n"))
}

/// A single signer clique genesis with period 0 (a block only when there are transactions).
pub fn genesis(signer: &Address) -> (String, std::path::PathBuf) {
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
pub fn workload_tx(i: u64) -> (Arc<Transaction>, Option<Address>) {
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
pub struct Created {
    pub sinks: Vec<(Address, u64)>,
    pub contracts: Vec<(Address, u64)>,
}

pub async fn wait_receipt(go: &Geth, h: &Hash) -> Value {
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
pub async fn go_workload(go: &Geth, n: u64) -> Created {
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

pub trait ToAddress {
    fn to_address(&self) -> Address;
}
impl ToAddress for Hash {
    fn to_address(&self) -> Address {
        Address::from_slice(&self.0[12..])
    }
}

/// Reads the account state at block `n` from Go over RPC and from the Rust chain, for every
/// created account.
pub fn assert_same_state(go: &Geth, rs: &RustNode, n: u64, created: &Created) {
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
pub struct Walk {
    pub accounts: usize,
    pub slots: usize,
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
pub fn assert_complete_state(rs: &RustNode, n: u64, created: &Created) {
    let block = rs.chain.get_block_by_number(n).unwrap();
    let (state, _) = rs.chain.state_at(&block.root()).unwrap();
    let mut walk = Walk::default();
    // keep the accounts without a known preimage (a synced state has none)
    state.dump_to_collector(&mut walk, false, false, false, &[], 0);
    let want = created.sinks.len() + created.contracts.len() + 1; // + the sender
    assert_eq!(walk.accounts, want, "accounts in the synced state");
    assert_eq!(walk.slots, created.contracts.len(), "storage slots in the synced state");
}


/// The sync related lines of Go's log (the first 60), for failure messages.
pub fn sync_log(go: &Geth) -> String {
    let noisy = ["Discarded delivered", "Served eth_", "RPC connection", "Enrich call", "Reading JSON-RPC", "Served "];
    let all: Vec<String> = go.log().lines().filter(|l| !noisy.iter().any(|n| l.contains(n)) && !l.contains("Created account sync task") && !l.contains("Scheduled account sync task")).map(|l| l.to_string()).collect();
    let n = all.len();
    let mut lines: Vec<String> = all.iter().take(15).cloned().collect();
    if n > 75 {
        lines.push(format!("... ({} lines) ...", n - 75));
    }
    lines.extend(all.iter().skip(n.saturating_sub(60).max(15)).cloned());
    format!("Go log (filtered):\n{}", lines.join("\n"))
}

/// Like [`genesis`] with a large initial state: `accounts` plain accounts and `contracts`
/// contracts with `slots` storage slots each (large enough for the snap syncer to chunk them).
pub fn genesis_big(signer: &Address, accounts: u64, contracts: u64, slots: u64) -> (String, std::path::PathBuf) {
    let extra = format!("0x{}{}{}", "00".repeat(32), addr_hex(signer), "00".repeat(65));
    let mut alloc = serde_json::Map::new();
    alloc.insert(format!("0x{}", addr_hex(&addr_of(ACC1_KEY))), json!({"balance": "0x56bc75e2d63100000"}));
    for i in 0..accounts {
        let mut a = [0xaau8; 20];
        a[12..].copy_from_slice(&i.to_be_bytes());
        alloc.insert(format!("0x{}", hex::encode(a)), json!({"balance": format!("{:#x}", 1000 + i)}));
    }
    for c in 0..contracts {
        let mut a = [0xccu8; 20];
        a[12..].copy_from_slice(&c.to_be_bytes());
        let mut storage = serde_json::Map::new();
        for s in 0..slots {
            let mut k = [0u8; 32];
            k[24..].copy_from_slice(&(s + 1).to_be_bytes());
            let mut v = [0u8; 32];
            v[16..24].copy_from_slice(&(s + 1 + c * 7919).to_be_bytes());
            v[31] = 1;
            storage.insert(format!("0x{}", hex::encode(k)), json!(format!("0x{}", hex::encode(v))));
        }
        alloc.insert(format!("0x{}", hex::encode(a)), json!({"balance": "0x1", "code": "0x00", "storage": storage}));
    }
    let g = json!({
        "config": {"chainId": NETWORK, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0, "byzantiumBlock": 0,
                   "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0, "isQuorum": true, "clique": {"period": 0, "epoch": 30000}},
        "difficulty": "0x1", "gasLimit": "0x2faf080", "timestamp": "0x5f5e1000", "extraData": extra,
        "alloc": alloc
    });
    let root = short_dir("fsb");
    let file = root.join("genesis.json");
    std::fs::write(&file, g.to_string()).unwrap();
    (file.to_str().unwrap().to_string(), root)
}

/// (accounts, storage slots) reachable from the state root of block `n` of the Rust chain.
pub fn count_state(rs: &RustNode, n: u64) -> (usize, usize) {
    let block = rs.chain.get_block_by_number(n).unwrap_or_else(|| panic!("no block {n}"));
    let (state, _) = rs.chain.state_at(&block.root()).unwrap_or_else(|e| panic!("no state at block {n}: {e}"));
    let mut walk = Walk::default();
    state.dump_to_collector(&mut walk, false, false, false, &[], 0);
    (walk.accounts, walk.slots)
}

/// `enode://<key>@127.0.0.1:<port>` for the node `url` is the URL of.
pub fn enode_with_port(url: &str, port: u16) -> String {
    let key = url.strip_prefix("enode://").unwrap().split('@').next().unwrap();
    format!("enode://{key}@127.0.0.1:{port}")
}

/// The TCP port in an enode URL.
pub fn enode_port(url: &str) -> u16 {
    let host = url.split('@').nth(1).unwrap().split('?').next().unwrap();
    host.rsplit(':').next().unwrap().parse().unwrap()
}

/// The persisted snap sync status (Go's `syncProgress` JSON) of a database, if any.
pub fn read_sync_status(db: &dyn quorum_ethdb::KeyValueReader) -> Option<Value> {
    let raw = quorum_ethdb::rawdb::read_snapshot_sync_status(db);
    if raw.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&raw).expect("the sync status is JSON"))
    }
}

/// Sends the Rust side's log to stderr when `SNAP_LOG` is set (all levels, for diagnosis).
pub fn init_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var("SNAP_LOG").is_ok() {
            quorum_log::root().set_handler(quorum_log::stream_handler(std::io::stderr(), quorum_log::terminal_format(false)));
        }
    });
}
