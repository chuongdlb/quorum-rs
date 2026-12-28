//! Criterion 5 / KNOWN-ISSUES.md #2 regressions in the raft handler: `Node::ip()` no longer
//! performs DNS, so raft must resolve hostname peers explicitly where Go called `node.IP()`
//! (`newAddress` and `isNodeAlreadyInCluster`).

mod common;

use common::*;
use quorum_common::{Address, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::tx_pool::{TxPool, TxPoolChain, TxPoolConfig};
use quorum_p2p::enode::{self, Node as EnodeNode};
use quorum_p2p::server::CheckPeerInRaft;
use quorum_raft::handler::*;
use quorum_raft::minter::{Minter, MinterParams};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const RAFT_PORT: u16 = 62149;
const K2: &str = "ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef";
const K3: &str = "1dd9d65c4552b5eb43d5ad55a2ee3f56c6cbc1c64a5c8d659f51fcd51bace24351232b8d7821617d2b29b54b81cdefb9b3e9c37d7fd5f63270bcc9e1a6f6a439";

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

impl Running {
    fn stop(self) {
        self.pm.stop();
        self.pool.stop();
        self.chain.stop();
        self.db.close().unwrap();
    }
}

fn bootstrap_nodes(datadir: &Path) -> Vec<EnodeNode> {
    let raw = std::fs::read_to_string(datadir.join("static-nodes.json")).unwrap();
    let urls: Vec<String> = serde_json::from_str(&raw).unwrap();
    urls.iter().map(|u| enode::parse_v4(u).unwrap()).collect()
}

fn start_rust(datadir: &Path, use_dns: bool) -> Running {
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
            use_dns,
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

/// Go `newAddress` without `useDns` stores `node.IP()`, which resolves a hostname. A static
/// hostname node has no parse-time IP (`Node::ip()` stays DNS-free), so the raft handler has
/// to resolve it explicitly; on the old value this produced `<nil>`.
#[test]
fn new_address_resolves_static_hostname_without_dns() {
    let n = EnodeNode::parse_static(&format!("enode://{K2}@localhost:21001?discport=0&raftport=50402")).unwrap();
    assert_eq!(n.ip(), None, "Node::ip() must not resolve the static hostname");
    let a = new_address(2, n.raft_port(), &n, false);
    assert_eq!(a.hostname_str(), "127.0.0.1");
}

/// Go `ProposeNewPeer` / `isNodeAlreadyInCluster` compare `node.IP()` and `peerNode.IP()`,
/// both of which resolve hostnames. A second node at `localhost:21001` (an existing peer's
/// resolved IP and p2p port) must be rejected, while an unresolvable name has no IP and must
/// not be treated as clashing with the existing peer.
#[test]
fn propose_new_peer_compares_resolved_hostname_ips() {
    // The raft handler listens on the datadir's fixed raft port 62149.
    let _ports = lock_fixed_ports(&[RAFT_PORT]);
    let dir = extract_datadir("D4-raft").unwrap();
    let r = start_rust(&dir, true);
    wait_for("minter role", 60, || (r.pm.role() == MINTER_ROLE).then_some(()));
    let first = r.pm.propose_new_peer(&format!("enode://{K2}@localhost:21001?discport=0&raftport=50402"), true);
    assert_eq!(first, Ok(2), "first hostname peer");
    let k2 = enode::parse_v4(&format!("enode://{K2}@127.0.0.1:21001?discport=0&raftport=50402")).unwrap();
    wait_for("K2 in peers", 30, || r.pm.peer_exist(&k2).then_some(()));

    let dup = r.pm.propose_new_peer(&format!("enode://{K3}@localhost:21001?discport=0&raftport=50403"), true);
    let msg = dup.expect_err("duplicate localhost:21001 must be rejected like Go").to_string();
    assert!(msg.contains("already using eth p2p at 127.0.0.1:21001"), "unexpected error: {msg}");

    let unres = r.pm.propose_new_peer(&format!("enode://{K3}@node6.invalid:21001?discport=0&raftport=50402"), true);
    assert_eq!(unres, Ok(3), "an unresolvable hostname has no IP and does not clash with 127.0.0.1:21001");
    r.stop();
}
