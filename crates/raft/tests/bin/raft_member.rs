//! `raft-member <datadir> <p2p-port> <raft-port> <http-port> <join-existing-id>`: a node that
//! wires the pieces the way `geth --raft` has to (see the docs of `quorum_raft`), for the mixed
//! Go/Rust cluster tests. The datadir was initialised by `geth init` with the raft genesis and
//! holds `geth/nodekey` (and `static-nodes.json` unless the node joins an existing cluster).
//!
//! Besides `raft_*` it serves a small `tst` namespace over HTTP: `tst_head`, `tst_hashAt`,
//! `tst_sendRaw`, `tst_snapshotIndex`, `tst_appliedIndex`. SIGTERM stops the node cleanly.

use quorum_common::{Address, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::tx_pool::{TxPool, TxPoolConfig};
use quorum_eth::handler::{Handler, HandlerConfig};
use quorum_node::{Lifecycle, Node};
use quorum_raft::service::{register_raft_service, RaftFlags, RaftServiceConfig};
use quorum_rpc::{Api, Service};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, _m: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        eprintln!("[{}] {}", r.level(), r.args());
    }
    fn flush(&self) {}
}

struct EthLifecycle {
    handler: Arc<Handler>,
    pool: Arc<TxPool>,
    chain: Arc<BlockChain>,
    db: Arc<dyn quorum_ethdb::Database>,
    rt: tokio::runtime::Handle,
}

impl Lifecycle for EthLifecycle {
    fn start(&self) -> Result<(), quorum_node::Error> {
        let _g = self.rt.enter();
        self.handler.start(25);
        Ok(())
    }
    fn stop(&self) -> Result<(), quorum_node::Error> {
        self.rt.block_on(self.handler.stop());
        self.pool.stop();
        self.chain.stop();
        let _ = self.db.close();
        Ok(())
    }
    fn type_name(&self) -> String {
        "*eth.Ethereum".into()
    }
    fn as_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let datadir = PathBuf::from(&a[1]);
    let (p2p, raft, http): (u16, u16, u16) = (a[2].parse().unwrap(), a[3].parse().unwrap(), a[4].parse().unwrap());
    let join: u16 = a[5].parse().unwrap();
    let _ = log::set_logger(&StderrLog).map(|()| log::set_max_level(log::LevelFilter::Debug));
    unsafe {
        libc::signal(libc::SIGTERM, on_term as usize);
        libc::signal(libc::SIGINT, on_term as usize);
    }

    let mut c = quorum_node::Config::default();
    c.name = "geth".into();
    c.data_dir = datadir.to_string_lossy().into_owned();
    c.raft_log_dir = c.data_dir.clone();
    c.use_lightweight_kdf = true;
    c.p2p.listen_addr = format!("127.0.0.1:{}", p2p);
    c.p2p.max_peers = 25;
    c.p2p.no_discovery = true;
    c.http_host = "127.0.0.1".into();
    c.http_port = http as i64;
    c.http_modules = vec!["raft".into(), "net".into(), "web3".into(), "admin".into(), "tst".into()];
    c.http_virtual_hosts = vec!["*".into()];
    let stack = Node::new(&c).expect("node");
    let static_nodes = c.static_nodes();

    let chaindata = datadir.join("geth/chaindata");
    let db: Arc<dyn quorum_ethdb::Database> = quorum_ethdb::rawdb::new_level_db_database_with_freezer(&chaindata, 128, 128, chaindata.join("ancient"), "eth/db/chaindata/", false).expect("chaindata");
    let res = quorum_core::genesis::setup_genesis_block(&db, None);
    assert!(res.err.is_none(), "stored genesis: {:?}", res.err);
    let engine = quorum_consensus::ethash::Ethash::new_full_faker();
    let chain = BlockChain::new(db.clone(), Some(quorum_core::blockchain::CacheConfig { snapshot_limit: 0, ..Default::default() }), Arc::new(res.config.clone()), engine, quorum_vm::interpreter::Config::default(), None, None, Some(Default::default())).expect("blockchain");
    let mut pc = TxPoolConfig::default();
    pc.journal = String::new();
    pc.price_limit = 0;
    let pool = TxPool::new(pc, chain.config().clone(), chain.clone() as Arc<dyn quorum_core::tx_pool::TxPoolChain>);

    let handle = stack.runtime_handle();
    let handler = {
        let _g = handle.enter();
        Handler::new(HandlerConfig {
            database: db.clone(),
            chain: chain.clone(),
            tx_pool: pool.clone(),
            network: 2026,
            sync: quorum_eth::downloader::SyncMode::FULL_SYNC,
            checkpoint: None,
            authorization_list: Default::default(),
            raft_mode: true,
            consensus_handler: None,
            consensus_algorithm: Default::default(),
            quorum_protocol: None,
            mined_blocks: None,
            sync_status_hook: None,
        })
        .expect("handler")
    };
    stack.register_protocols(handler.protocols(None, None, false).expect("protocols"));
    stack.register_lifecycle(Arc::new(EthLifecycle { handler: handler.clone(), pool: pool.clone(), chain: chain.clone(), db: db.clone(), rt: handle }));

    let cfg = chain.config().clone();
    let flags = RaftFlags { block_time_millis: 50, join_existing_id: join, use_dns: false, raft_port: raft, raft_log_dir: datadir.clone() };
    let service = register_raft_service(
        &stack,
        &flags,
        static_nodes,
        RaftServiceConfig {
            raft_id: 0,
            raft_port: 0,
            join_existing: false,
            block_time: Duration::ZERO,
            blockchain: chain.clone(),
            tx_pool: pool.clone(),
            downloader: handler.downloader.clone(),
            start_peers: vec![],
            raft_log_dir: PathBuf::new(),
            use_dns: false,
            etherbase: Address::default(),
            calc_gas_limit: Arc::new(move |parent| {
                let n = U256::from(parent.number_u64() + 1);
                let min = cfg.get_miner_min_gas_limit(&n, quorum_params::DEFAULT_MIN_GAS_LIMIT);
                quorum_core::block_validator::calc_gas_limit(parent, min, 700_000_000, 800_000_000)
            }),
            pending_logs: None,
            on_sync_status: None,
        },
    )
    .unwrap_or_else(|e| {
        println!("Fatal: {e}");
        std::process::exit(1)
    });

    // the test namespace
    let (c1, c2, c3, c4, c5) = (chain.clone(), chain.clone(), pool.clone(), service.clone(), service.clone());
    let svc = Service::named("*tst.Api")
        .method("head", move || Ok::<_, quorum_rpc::Error>(c1.current_block().number_u64()))
        .method("hashAt", move |n: u64| Ok::<_, quorum_rpc::Error>(c2.get_block_by_number(n).map(|b| format!("{:#x}", b.hash())).unwrap_or_default()))
        .method("sendRaw", move |raw: String| {
            let b = hex_dec(&raw);
            let tx = quorum_types::Transaction::unmarshal_binary(&b).map_err(|e| quorum_rpc::Error::Other(e.to_string()))?;
            c3.add_local(Arc::new(tx)).map_err(|e| quorum_rpc::Error::Other(e.to_string()))
        })
        .method("snapshotIndex", move || Ok::<_, quorum_rpc::Error>(c4.protocol_manager().snapshot_index()))
        .method("appliedIndex", move || Ok::<_, quorum_rpc::Error>(c5.protocol_manager().applied_index()));
    stack.register_apis(vec![Api { namespace: "tst".into(), version: "1.0".into(), service: svc, public: true }]);

    if let Err(e) = stack.start() {
        println!("Fatal: node start: {e}");
        std::process::exit(1);
    }
    println!("READY");
    while !TERM.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = stack.close();
    println!("BYE");
}

fn hex_dec(s: &str) -> Vec<u8> {
    let s = s.trim_start_matches("0x");
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}
