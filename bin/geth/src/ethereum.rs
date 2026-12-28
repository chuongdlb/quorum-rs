//! Port of `eth/backend.go` `eth.New` (the part a node without a network handler needs):
//! the chain database, the genesis, the consensus engine, the block chain, the transaction pool
//! and the RPC APIs. The p2p protocol handler is the network layer's.

use crate::config::EthConfig;
use quorum_consensus::{ethash::Ethash, Engine};
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::{setup_genesis_block_with_override, Genesis, SetupError};
use quorum_core::tx_pool::TxPool;
use quorum_ethapi::chain_backend::{ChainBackend, ChainBackendConfig, CoreTxPool, PendingProvider};
use quorum_ethdb::{rawdb, Database};
use quorum_node::{Error as NodeError, Lifecycle, Node};
use quorum_eth::downloader::{Event as DownloaderEvent, SyncMode};
use quorum_eth::handler::{ConsensusAlgorithm, Handler, HandlerConfig};
use quorum_miner::{EngineSet, IsLocalBlock, Miner};
use quorum_params::ChainConfig;
use quorum_common::{Address, U256};
use std::any::Any;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The consensus engine of the chain with the handles the node needs later.
pub struct Consensus {
    pub engine: Arc<dyn Engine>,
    pub istanbul: Option<Arc<quorum_istanbul::istanbul_backend::IstanbulBackend>>,
    pub clique: Option<quorum_clique::Clique>,
    /// the ethash engine (a faker for Quorum chains), the only engine with mining threads
    pub ethash: Option<Arc<Ethash>>,
}

/// Go `ethclient.NewClient(stack.Attach())` as far as the BFT validator contract binding needs it:
/// `eth_call` against the node's own RPC API. The engine is created before the API backend
/// exists, so the backend is set once it is built.
#[derive(Default)]
pub struct SelfClient {
    backend: Mutex<Option<Arc<dyn quorum_ethapi::backend::Backend>>>,
}

impl SelfClient {
    pub fn set_backend(&self, b: Arc<dyn quorum_ethapi::backend::Backend>) {
        *self.backend.lock().unwrap() = Some(b);
    }
}

impl quorum_istanbul::ContractCaller for SelfClient {
    /// Go `ethclient.CallContract`: `eth_call {to, data}` at the block (latest for `nil`).
    fn call_contract(&self, to: &Address, input: &[u8], block_number: Option<U256>) -> Result<Vec<u8>, String> {
        let b = self.backend.lock().unwrap().clone().ok_or_else(|| "the RPC API of the node is not available yet".to_string())?;
        let args = quorum_ethapi::args::CallArgs { to: Some(*to), data: Some(quorum_common::Bytes(input.to_vec())), ..Default::default() };
        let nr = match block_number {
            None => quorum_rpc::BlockNumber(-1),
            Some(n) => quorum_rpc::BlockNumber(u64::try_from(n).map_or(i64::MAX, |v| v as i64)),
        };
        let api = quorum_ethapi::eth_api::PublicBlockChainApi::new(b);
        api.call(&quorum_rpc::CallContext::background(), args, quorum_rpc::BlockNumberOrHash::with_number(nr), None).map(|r| r.0).map_err(|e| e.to_string())
    }
}

/// Go `setBFTConfig`: the genesis values override what the command line set (so a genesis
/// `blockperiodseconds` wins over `--istanbul.blockperiod`, which only matters when the genesis has none).
pub fn set_bft_config(icfg: &mut quorum_istanbul::Config, b: &quorum_params::BFTConfig) {
    use quorum_istanbul::ProposerPolicy;
    if b.block_period_seconds != 0 {
        icfg.block_period = b.block_period_seconds;
    }
    if let Some(e) = b.empty_block_period_seconds {
        icfg.empty_block_period = e;
    }
    if b.request_timeout_seconds != 0 {
        icfg.request_timeout = b.request_timeout_seconds * 1000;
    }
    if b.epoch_length != 0 {
        icfg.epoch = b.epoch_length;
    }
    if b.proposer_policy != 0 {
        icfg.proposer_policy = ProposerPolicy::new(b.proposer_policy);
    }
    if b.ceil2_nby3_block.is_some() {
        icfg.ceil2_nby3_block = b.ceil2_nby3_block;
    }
}

/// Go `ethconfig.CreateConsensusEngine`.
pub fn create_consensus_engine(node: &Node, chain_config: &mut ChainConfig, cfg: &EthConfig, db: Arc<dyn Database>, client: Arc<SelfClient>) -> Consensus {
    use quorum_istanbul::{Config as IstanbulConfig, ProposerPolicy};
    // If proof-of-authority is requested, set it up
    if let Some(c) = &mut chain_config.clique {
        c.allowed_future_block_time = cfg.allowed_future_block_time;
        let clique = quorum_clique::Clique::new(c, db);
        return Consensus { engine: Arc::new(clique.clone()), istanbul: None, clique: Some(clique), ethash: None };
    }
    let mut icfg = IstanbulConfig::default();
    icfg.client = Some(client);
    if let Some(v) = cfg.istanbul_request_timeout {
        icfg.request_timeout = v;
    }
    if let Some(v) = cfg.istanbul_block_period {
        icfg.block_period = v;
    }
    if !chain_config.transitions.is_empty() {
        icfg.transitions = chain_config.transitions.clone();
    }
    let key = node.get_node_key();
    let finish = |icfg: IstanbulConfig| -> Consensus {
        let b = quorum_istanbul::istanbul_backend::IstanbulBackend::new(Arc::new(icfg), key.clone(), db.clone());
        b.set_core_factories(
            Arc::new(|backend, config| quorum_istanbul::ibft_core::new(backend, config) as Arc<dyn quorum_istanbul::Core>),
            Arc::new(|backend, config| quorum_istanbul::qbft_core::new(backend, config) as Arc<dyn quorum_istanbul::Core>),
        );
        Consensus { engine: b.clone(), istanbul: Some(b), clique: None, ethash: None }
    };
    let set_bft = set_bft_config;
    // If Istanbul is requested, set it up
    if let Some(i) = &chain_config.istanbul {
        log::warn!("WARNING: The attribute config.istanbul is deprecated and will be removed in the future, please use config.ibft on genesis file");
        if i.epoch != 0 {
            icfg.epoch = i.epoch;
        }
        icfg.proposer_policy = ProposerPolicy::new(i.proposer_policy);
        icfg.ceil2_nby3_block = i.ceil2_nby3_block;
        icfg.allowed_future_block_time = cfg.allowed_future_block_time;
        icfg.test_qbft_block = i.test_qbft_block;
        return finish(icfg);
    }
    if chain_config.ibft.is_none() && !chain_config.transitions.is_empty() {
        let mut found = None;
        chain_config.get_transition_value(&quorum_common::U256::ZERO, |t| {
            if t.algorithm.eq_ignore_ascii_case("ibft") {
                found = Some(quorum_params::BFTConfig {
                    epoch_length: t.epoch_length,
                    block_period_seconds: t.block_period_seconds,
                    empty_block_period_seconds: t.empty_block_period_seconds,
                    request_timeout_seconds: t.request_timeout_seconds,
                    validator_contract_address: t.validator_contract_address,
                    ..Default::default()
                });
            }
        });
        if let Some(b) = found {
            log::info!("new chain config with ibft");
            chain_config.ibft = Some(quorum_params::IBFTConfig { bft: Some(b) });
        }
    }
    if let Some(ibft) = &chain_config.ibft {
        set_bft(&mut icfg, ibft.bft());
        icfg.test_qbft_block = None;
        if ibft.bft().validator_contract_address != quorum_common::Address::default() {
            icfg.validator_contract = ibft.bft().validator_contract_address;
        }
        return finish(icfg);
    }
    if chain_config.qbft.is_none() && !chain_config.transitions.is_empty() {
        let mut found = None;
        chain_config.get_transition_value(&quorum_common::U256::ZERO, |t| {
            if t.algorithm.eq_ignore_ascii_case("qbft") {
                found = Some(quorum_params::BFTConfig {
                    epoch_length: t.epoch_length,
                    block_period_seconds: t.block_period_seconds,
                    empty_block_period_seconds: t.empty_block_period_seconds,
                    request_timeout_seconds: t.request_timeout_seconds,
                    validator_contract_address: t.validator_contract_address,
                    ..Default::default()
                });
            }
        });
        if let Some(b) = found {
            log::info!("new chain config with qbft");
            chain_config.qbft = Some(quorum_params::QBFTConfig { bft: Some(b), ..Default::default() });
        }
    }
    if let Some(q) = &chain_config.qbft {
        set_bft(&mut icfg, q.bft());
        icfg.test_qbft_block = Some(quorum_common::U256::ZERO);
        if q.bft().validator_contract_address != quorum_common::Address::default() {
            icfg.validator_contract = q.bft().validator_contract_address;
        }
        icfg.block_reward = q.block_reward.as_ref().map(|r| r.0);
        icfg.beneficiary_mode = q.beneficiary_mode.clone();
        icfg.mining_beneficiary = q.mining_beneficiary;
        icfg.validator_selection_mode = q.validator_selection_mode.clone();
        icfg.validators = q.validators.clone().unwrap_or_default();
        if let Some(m) = q.max_request_timeout_seconds {
            if m > 0 {
                icfg.max_request_timeout_seconds = m;
            }
        }
        return finish(icfg);
    }
    // For Quorum, Raft run as a separate service, so the Ethereum service still needs a
    // consensus engine, use the consensus with the lightest overhead
    let engine: Arc<Ethash> = Ethash::new_full_faker();
    engine.set_threads(-1); // Disable CPU Mining
    Consensus { engine: engine.clone(), istanbul: None, clique: None, ethash: Some(engine) }
}

/// Go `Ethereum`.
pub struct Ethereum {
    pub config: EthConfig,
    pub chain_db: Arc<dyn Database>,
    pub chain_config: Arc<ChainConfig>,
    pub consensus: Consensus,
    pub blockchain: Arc<BlockChain>,
    pub tx_pool: Arc<TxPool>,
    /// `eth.bloomIndexer` (none for the commands that do not go through `eth.New` in Go)
    bloom_indexer: Option<Arc<quorum_core::chain_indexer::ChainIndexer>>,
    pub backend: Arc<ChainBackend>,
    pub node: Arc<Node>,
    pub miner: Arc<Miner>,
    /// `s.etherbase`
    etherbase: Arc<Mutex<Address>>,
    /// `s.gasPrice`
    gas_price: Mutex<U256>,
    closed: Mutex<bool>,
    /// `s.handler`: the protocol manager (none for the commands that do not network)
    pub handler: Option<Arc<Handler>>,
    /// `s.consensusServicePendingLogsFeed`
    consensus_service_pending_logs_feed: Arc<quorum_core::feed::Feed<Vec<quorum_types::Log>>>,
    /// the forwarder of the downloader's events to the miner
    downloader_sub: Mutex<Option<quorum_core::feed::Subscription<DownloaderEvent>>>,
    /// Go `qlightServerHandler` (`--qlight.server`)
    qlight_server_handler: Option<Arc<Handler>>,
    /// the RPC client of the server node (qlight client, Go `APIBackend.proxyClient`)
    qlight_rpc_client: Option<quorum_rpc::Client>,
}

/// The RPC client of a qlight client's server node as the API backend's proxy and the caching
/// private transaction manager's RPC caller (Go uses the `*rpc.Client` for both). The calls are
/// made on the node's runtime and awaited by the calling thread.
pub struct RpcProxy {
    client: quorum_rpc::Client,
    handle: tokio::runtime::Handle,
}

impl RpcProxy {
    fn call_blocking(&self, method: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value, quorum_rpc::Error> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (c, m) = (self.client.clone(), method.to_string());
        self.handle.spawn(async move {
            let _ = tx.send(c.call::<serde_json::Value, _>(&m, args).await);
        });
        // the caller can be a worker of the node's runtime (an RPC handler): hand its queue (the spawned task sits in its
        // LIFO slot, which other workers cannot steal) to another worker while waiting
        tokio::task::block_in_place(|| rx.recv()).map_err(|_| quorum_rpc::Error::Other("rpc client closed".into()))?
    }
}

impl quorum_ethapi::tx_api::ProxyClient for RpcProxy {
    fn call(&self, method: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value, quorum_ethapi::backend::ApiError> {
        self.call_blocking(method, args)
    }
}

impl quorum_private::RpcClientCaller for RpcProxy {
    fn call(&self, method: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value, String> {
        self.call_blocking(method, args).map_err(|e| e.to_string())
    }
}

/// The `Downloader` of the API (`eth_syncing`) over the eth handler's downloader.
struct DownloaderProgress(Arc<quorum_eth::downloader::Downloader>);

impl quorum_ethapi::backend::Downloader for DownloaderProgress {
    fn progress(&self) -> quorum_ethapi::backend::SyncProgress {
        let p = self.0.progress();
        quorum_ethapi::backend::SyncProgress {
            starting_block: p.starting_block,
            current_block: p.current_block,
            highest_block: p.highest_block,
            pulled_states: p.pulled_states,
            known_states: p.known_states,
        }
    }
}

/// The `miner.Backend` of the Ethereum service.
struct MinerBackend {
    chain: Arc<BlockChain>,
    pool: Arc<TxPool>,
    db: Arc<dyn Database>,
}

impl quorum_miner::Backend for MinerBackend {
    fn blockchain(&self) -> Arc<BlockChain> {
        self.chain.clone()
    }
    fn tx_pool(&self) -> Arc<TxPool> {
        self.pool.clone()
    }
    fn chain_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }
}

/// The miner's pending block as the API backend's `PendingProvider`.
struct MinerPending {
    miner: Arc<Miner>,
    /// Go `SubscribePendingLogs`: with `RaftMode` the logs come from the consensus service's feed
    consensus_feed: Option<Arc<quorum_core::feed::Feed<Vec<quorum_types::Log>>>>,
}

impl PendingProvider for MinerPending {
    fn pending_block(&self) -> Option<Arc<quorum_types::Block>> {
        self.miner.pending_block()
    }
    fn pending(&self, psi: &quorum_types::PrivateStateIdentifier) -> Option<(Arc<quorum_types::Block>, Rc<quorum_state::StateDb>, Rc<quorum_state::StateDb>)> {
        self.miner.pending(psi)
    }
    fn subscribe_pending_logs_event(&self) -> Option<quorum_ethapi::backend::Sub<Vec<quorum_types::Log>>> {
        match &self.consensus_feed {
            Some(feed) => Some(feed.subscribe()),
            None => Some(self.miner.subscribe_pending_logs()),
        }
    }
}

/// `runtime.Version()` of the Go toolchain the reference node (`quorum-rs-toolchain`) is built with.
const GO_RUNTIME_VERSION: &str = "go1.20.14";

/// `runtime.GOOS`
fn go_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    }
}

/// Go `makeExtraData`.
fn make_extra_data(extra: &[u8], is_quorum: bool) -> Vec<u8> {
    let mut extra = extra.to_vec();
    if extra.is_empty() {
        // create default extradata
        let version = quorum_params::VERSION_MAJOR << 16 | quorum_params::VERSION_MINOR << 8 | quorum_params::VERSION_PATCH;
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            use quorum_rlp::Encodable;
            (version as u64).rlp_append(o);
            "geth".rlp_append(o);
            // `runtime.Version()` and `runtime.GOOS`: this port reports the Go runtime of the
            // GoQuorum release it is compatible with (the extra data of a locally sealed block
            // is the only place it shows) and the Go name of the operating system
            GO_RUNTIME_VERSION.rlp_append(o);
            go_os().rlp_append(o);
        });
        extra = out;
    }
    let limit = quorum_params::get_maximum_extra_data_size(is_quorum);
    if extra.len() as u64 > limit {
        log::warn!("Miner extra data exceed limit extra={} limit={}", quorum_common::hexutil::encode(&extra), limit);
        extra = Vec::new();
    }
    extra
}

/// Go `eth.New`: `etherbase: config.Miner.Etherbase`, which is forced to the address of the node
/// key when the chain config has Istanbul, IBFT or QBFT (after `CreateConsensusEngine` derived
/// them from the transitions), even when `--miner.etherbase` was given.
pub fn initial_etherbase(chain_config: &ChainConfig, configured: Option<Address>, node_key_address: impl FnOnce() -> Address) -> Address {
    if chain_config.istanbul.is_some() || chain_config.ibft.is_some() || chain_config.qbft.is_some() {
        return node_key_address();
    }
    configured.unwrap_or_default()
}

fn err<E: std::fmt::Display>(e: E) -> NodeError {
    NodeError::Other(e.to_string())
}

/// The blockchain `CacheConfig` of a real node, built from the `EthConfig` exactly as
/// `ethereum.New` does. Kept as a function so the node configuration (including the
/// KNOWN-ISSUES.md #1 `persist_head_state` setting) is testable without constructing a full
/// node stack.
pub fn cache_config_from_eth(config: &EthConfig, trie_clean_journal: String) -> CacheConfig {
    CacheConfig {
        trie_clean_limit: config.trie_clean_cache,
        trie_clean_journal,
        trie_clean_rejournal: config.trie_clean_cache_rejournal,
        trie_clean_no_prefetch: config.no_prefetch,
        trie_dirty_limit: config.trie_dirty_cache,
        trie_dirty_disabled: config.no_pruning,
        trie_time_limit: config.trie_timeout,
        snapshot_limit: config.snapshot_cache,
        preimages: config.preimages,
        // Go `eth.New` builds the CacheConfig without `SnapshotWait` (false): a snapshot that has to
        // be (re)generated is built in the background; waiting for it would keep the node (RPC, p2p,
        // sealing) down for as long as the generation takes
        snapshot_wait: false,
        // Deliberate difference from Go (KNOWN-ISSUES.md issue 1): persist the head state on
        // canonical import so a node that only follows the chain from peers (non-validator)
        // loads its persisted head after a restart instead of rewinding and re-importing the
        // chain. Go leaves the head state in memory until a periodic flush or a clean stop.
        persist_head_state: true,
        ..CacheConfig::default()
    }
}

impl Ethereum {
    /// Go `eth.New`. `genesis` is the `--config` genesis (none when the database has one).
    pub fn new(node: &Arc<Node>, config: &EthConfig, genesis: Option<Genesis>) -> Result<Arc<Ethereum>, String> {
        Self::new_inner(node, config, genesis, false)
    }

    /// Go `eth.New` of the `geth` command: with the protocol manager, whose protocols are
    /// registered with the node's p2p server.
    pub fn new_with_network(node: &Arc<Node>, config: &EthConfig, genesis: Option<Genesis>) -> Result<Arc<Ethereum>, String> {
        Self::new_inner(node, config, genesis, true)
    }

    fn new_inner(node: &Arc<Node>, config: &EthConfig, genesis: Option<Genesis>, network: bool) -> Result<Arc<Ethereum>, String> {
        let mut config = config.clone();
        if !matches!(config.sync_mode.as_str(), "full" | "fast" | "snap") {
            return Err(format!("invalid sync mode {}", config.sync_mode));
        }
        // Go `eth.New`: a miner gas price of zero (or below) is "sanitized" to the default (0 in Quorum)
        if config.miner_gas_price.is_zero() {
            log::warn!("Sanitizing invalid miner gas price provided={} updated={}", config.miner_gas_price, 0);
        }
        if config.no_pruning && config.trie_dirty_cache > 0 {
            if config.snapshot_cache > 0 {
                config.trie_clean_cache += config.trie_dirty_cache * 3 / 5;
                config.snapshot_cache += config.trie_dirty_cache * 2 / 5;
            } else {
                config.trie_clean_cache += config.trie_dirty_cache;
            }
            config.trie_dirty_cache = 0;
        }
        log::info!("Allocated trie memory caches clean={}MiB dirty={}MiB", config.trie_clean_cache, config.trie_dirty_cache);

        // Assemble the Ethereum object
        let chain_db = node
            .open_database_with_freezer("chaindata", config.database_cache, config.database_handles as usize, &config.database_freezer, "eth/db/chaindata/", false)
            .map_err(|e| e.to_string())?;
        let mut genesis = genesis;
        let res = setup_genesis_block_with_override(&chain_db, genesis.as_mut(), None);
        let mut compat = None;
        match res.err {
            None => {}
            Some(SetupError::Compat(c)) => compat = Some(c),
            Some(e) => return Err(format!("{e}")),
        }
        let mut chain_config = res.config;
        let genesis_hash = res.hash;
        log::info!("Initialised chain configuration config={:?}", chain_config.chain_id);

        if chain_config.is_quorum {
            if chain_config.chain_id.map_or(false, |c| c == quorum_common::U256::from(1u64)) || config.network_id == 1 {
                return Err("Cannot have chain id or network id as 1.".into());
            }
            if config.privacy_marker && chain_config.privacy_precompile_block.is_none() {
                return Err("Privacy marker transactions require privacyPrecompileBlock to be set in genesis.json".into());
            }
            if chain_config.istanbul.is_some() && (chain_config.ibft.is_some() || chain_config.qbft.is_some()) {
                return Err("the attributes config.Istanbul and config.[IBFT|QBFT] are mutually exclusive on the genesis file".into());
            }
            if chain_config.ibft.is_some() && chain_config.qbft.is_some() {
                return Err("the attributes config.IBFT and config.QBFT are mutually exclusive on the genesis file".into());
            }
        }
        if !rawdb::get_is_quorum_eip155_activated(&*chain_db) && chain_config.chain_id.is_some() {
            rawdb::write_quorum_eip155_activation(&*chain_db).map_err(|e| e.to_string())?;
        }

        let self_client = Arc::new(SelfClient::default());
        let consensus = create_consensus_engine(node, &mut chain_config, &config, chain_db.clone(), self_client.clone());
        let chain_config = Arc::new(chain_config);

        let bc_version = rawdb::read_database_version(&*chain_db);
        let db_ver = bc_version.map_or("<nil>".to_string(), |v| v.to_string());
        log::info!("Initialising Ethereum protocol network={} dbversion={}", config.network_id, db_ver);
        match bc_version {
            Some(v) if v > quorum_core::blockchain::BLOCK_CHAIN_VERSION => {
                return Err(format!("database version is v{}, Geth {} only supports v{}", v, quorum_params::VERSION_WITH_META, quorum_core::blockchain::BLOCK_CHAIN_VERSION));
            }
            Some(v) if v == quorum_core::blockchain::BLOCK_CHAIN_VERSION => {}
            other => {
                if other.is_some() {
                    log::warn!("Upgrade blockchain database version from={} to={}", db_ver, quorum_core::blockchain::BLOCK_CHAIN_VERSION);
                }
                rawdb::write_database_version(&*chain_db, quorum_core::blockchain::BLOCK_CHAIN_VERSION);
            }
        }

        // `isLocalBlock` and `shouldPreserve`
        // Quorum: force to set the istanbul etherbase to the node key address
        let etherbase = Arc::new(Mutex::new(initial_etherbase(&chain_config, config.etherbase, || quorum_crypto::pubkey_to_address(&node.get_node_key().public_key()))));
        let is_local_block: IsLocalBlock = {
            let engine = consensus.engine.clone();
            let etherbase = etherbase.clone();
            let locals = config.tx_pool.locals.clone();
            Arc::new(move |block: &quorum_types::Block| {
                let author = match engine.author(&block.header()) {
                    Ok(a) => a,
                    Err(e) => {
                        log::warn!("Failed to retrieve block author number={} hash={} err={}", block.number(), block.hash().hex(), e);
                        return false;
                    }
                };
                // Check whether the given address is etherbase.
                if author == *etherbase.lock().unwrap() {
                    return true;
                }
                // Check whether the given address is specified by `txpool.local` CLI flag.
                locals.contains(&author)
            })
        };
        // The reason the self-reorg preserving is disabled for clique is that it can be probable
        // to introduce a deadlock (see `Ethereum.shouldPreserve`).
        let should_preserve: quorum_core::blockchain::ShouldPreserve = {
            let is_local = is_local_block.clone();
            let clique = consensus.clique.is_some();
            Arc::new(move |b: &quorum_types::Block| !clique && is_local(b))
        };
        let cache_config = cache_config_from_eth(&config, node.resolve_path(&config.trie_clean_cache_journal));
        let qcfg = QuorumChainConfig::new(config.multitenancy, config.revert_reason, config.privacy_marker, config.private_trie_cache);
        let blockchain = BlockChain::new(
            chain_db.clone(),
            Some(cache_config),
            chain_config.clone(),
            consensus.engine.clone(),
            quorum_vm::Config::default(),
            Some(should_preserve),
            Some(config.tx_lookup_limit),
            Some(qcfg),
        )
        .map_err(|e| e.to_string())?;
        if let Some(c) = compat {
            log::warn!("Rewinding chain to upgrade configuration err={:?}", c);
            blockchain.set_head(c.rewind_to).map_err(|e| e.to_string())?;
            rawdb::write_chain_config(&*chain_db, &genesis_hash, Some(&chain_config));
        }

        // Go `eth.New`: `eth.bloomIndexer = core.NewBloomIndexer(...)` (backend.go:191) and `Start(eth.blockchain)`
        // (:280), after the rewind of an incompatible config and before the transaction pool. `geth import` and
        // `export` do not go through `eth.New` in Go (`utils.MakeChain`), so they do not start it.
        let bloom_indexer = if network { Some(quorum_core::bloom_indexer::start_bloom_indexer(chain_db.clone(), &*blockchain)) } else { None };

        let mut tx_pool_cfg = config.tx_pool.clone();
        if !tx_pool_cfg.journal.is_empty() {
            tx_pool_cfg.journal = node.resolve_path(&tx_pool_cfg.journal);
        }
        let tx_pool = TxPool::new(tx_pool_cfg, chain_config.clone(), blockchain.clone());

        let backend_cfg = ChainBackendConfig {
            ext_rpc_enabled: node.config().ext_rpc_enabled(),
            allow_unprotected_txs: node.config().allow_unprotected_txs,
            rpc_gas_cap: config.rpc_gas_cap,
            rpc_tx_fee_cap: config.rpc_tx_fee_cap,
            evm_call_timeout: config.evm_call_timeout,
            multi_tenant_enabled: config.multitenancy,
            privacy_marker_enabled: config.privacy_marker,
            raft_mode: config.raft_mode,
            gpo: config.gpo.clone(),
            miner_gas_price: config.miner_gas_price,
        };
        // the miner
        let engines = EngineSet {
            engine: consensus.engine.clone(),
            istanbul: consensus.istanbul.clone().map(|b| b as Arc<dyn quorum_consensus::Istanbul>),
            handler: consensus.istanbul.clone().map(|b| b as Arc<dyn quorum_consensus::Handler>),
        };
        let miner_cfg = quorum_miner::Config {
            etherbase: config.etherbase.unwrap_or_default(),
            notify: Vec::new(),
            notify_full: false,
            extra_data: make_extra_data(&config.miner_extra_data, blockchain.config().is_quorum),
            gas_floor: config.miner_gas_floor,
            gas_ceil: config.miner_gas_ceil,
            gas_price: config.miner_gas_price,
            recommit: config.miner_recommit,
            noverify: config.miner_noverify,
            allowed_future_block_time: config.allowed_future_block_time,
        };
        let miner = Arc::new(Miner::new(&MinerBackend { chain: blockchain.clone(), pool: tx_pool.clone(), db: chain_db.clone() }, miner_cfg, chain_config.clone(), engines, Some(is_local_block)));
        if let Err(e) = miner.set_extra(&make_extra_data(&config.miner_extra_data, blockchain.config().is_quorum)) {
            log::error!("Failed to set the miner extra data err={}", e);
        }
        // Quorum: the feed of the logs of the pending block of a consensus service that does not
        // use the miner (raft)
        let consensus_service_pending_logs_feed = Arc::new(quorum_core::feed::Feed::new());
        let mut backend = ChainBackend::new(blockchain.clone(), chain_db.clone(), node.account_manager_arc(), backend_cfg)
            .with_tx_pool(Arc::new(CoreTxPool(tx_pool.clone())))
            .with_pending(Arc::new(MinerPending {
                miner: miner.clone(),
                consensus_feed: if config.raft_mode { Some(consensus_service_pending_logs_feed.clone()) } else { None },
            }))
            // Quorum `EthAPIBackend.SendTx`: `pcore.ValidateNodeForTxn(b.nodeId, signedTx.From())`
            .with_send_tx_check({
                let node_id = quorum_p2p::enode::pubkey_to_id_v4(&node.get_node_key().public_key());
                Arc::new(move |from: &Address| crate::permission_service::core().validate_node_for_txn(&node_id, from))
            });
        if let Some(b) = &bloom_indexer {
            backend = backend.with_bloom_indexer(b.clone());
        }

        // the protocol manager (Go `newHandler`) and its protocols
        let mut handler = None;
        let mut downloader_sub = None;
        let mut qlight_server_handler: Option<Arc<Handler>> = None;
        let mut qlight_rpc_client: Option<quorum_rpc::Client> = None;
        if network {
            let rt = node.runtime_handle();
            let _guard = rt.enter();
            let sync = SyncMode::unmarshal_text(&config.sync_mode).map_err(|e| format!("invalid sync mode {}: {e}", config.sync_mode))?;
            // Go `newHandler`: fast (and snap) sync only run on an empty chain, otherwise the
            // handler switches to full sync. Snap sync needs the snapshot tree, which `SetEthConfig`
            // keeps enabled for it (`--snapshot=false` is overridden when snap is requested, see
            // `set_eth_config`).
            let algo = if consensus.istanbul.is_some() {
                ConsensusAlgorithm::Istanbul
            } else if consensus.clique.is_some() {
                ConsensusAlgorithm::Clique
            } else if consensus.ethash.is_some() {
                ConsensusAlgorithm::Ethash
            } else {
                ConsensusAlgorithm::Unknown
            };
            // Go `handlerConfig`; `with_mined` is the main handler's subscription to the blocks the miner seals
            let hcfg = |with_mined: bool| HandlerConfig {
                database: chain_db.clone(),
                chain: blockchain.clone(),
                tx_pool: tx_pool.clone() as Arc<dyn quorum_eth::handler::TxPool>,
                network: config.network_id,
                sync,
                checkpoint: None,
                authorization_list: Default::default(),
                raft_mode: config.raft_mode,
                consensus_handler: consensus.istanbul.clone().map(|b| b as Arc<dyn quorum_consensus::Handler>),
                consensus_algorithm: algo,
                quorum_protocol: Some(consensus.engine.protocol()),
                mined_blocks: if with_mined { Some(miner.subscribe_mined_blocks()) } else { None },
                // Quorum `core.SetSyncStatus()` of the downloader (permission)
                sync_status_hook: Some(Arc::new(|| crate::permission_service::core().set_sync_status())),
            };
            let qc = &config.quorum_light_client;
            let h = if qc.enabled() {
                // Quorum qlight client (Go `eth.New`)
                let caching = quorum_private::qlight_caching_proxy().ok_or_else(|| "the qlight client needs the caching private transaction manager".to_string())?;
                let cache = quorum_qlight::ClientCache::new(chain_db.clone(), caching.clone());
                let token_holder = if qc.token_enabled {
                    match qc.token_management.as_str() {
                        // the token manager plugin is not ported: the holder is the plugin-less one
                        "client-security-plugin" => {
                            log::info!("Starting qlight client with auth token enabled without external API and token from argument, plugin has to be provided");
                            let t = quorum_qlight::TokenHolder::new(&qc.psi);
                            t.set_current_token(&qc.token_value);
                            Some(t)
                        }
                        "none" => {
                            log::warn!("Starting qlight client with auth token enabled but without a token management strategy. This is for development purposes only.");
                            let t = quorum_qlight::TokenHolder::new(&qc.psi);
                            t.set_current_token(&qc.token_value);
                            Some(t)
                        }
                        "external" => {
                            log::info!("Starting qlight client with auth token enabled and `external` token management strategy.");
                            Some(quorum_qlight::TokenHolder::new(&qc.psi))
                        }
                        other => return Err(format!("Invalid value {other} for `qlight.client.token.management`")),
                    }
                } else {
                    None
                };
                let h = Handler::new_qlight_client(hcfg(false), quorum_eth::handler_qlight::QLightClientConfig { psi: qc.psi.clone(), private_client_cache: cache.clone(), token_holder: token_holder.clone() })
                    .map_err(|e| format!("Failed to create the protocol manager: {e}"))?;
                blockchain.set_private_state_root_hash_validator(Some(cache));
                // the RPC client of the server node: the API backend proxies the signing and sending calls to it
                let client = rt
                    .block_on(async {
                        let c = if qc.rpc_tls {
                            let tls = quorum_qlight::new_tls_config(&quorum_qlight::TlsConfig {
                                insecure_skip_verify: qc.rpc_tls_insecure_skip_verify,
                                ca_cert_file_name: qc.rpc_tls_ca_cert.clone(),
                                cert_file_name: qc.rpc_tls_cert.clone(),
                                key_file_name: qc.rpc_tls_key.clone(),
                                ..Default::default()
                            })?;
                            let hc = quorum_rpc::http::HttpClient::with_tls_config((*tls.client).clone());
                            quorum_rpc::http::dial_http_with_client(&qc.server_node_rpc, hc).await.map_err(|e| e.to_string())?
                        } else {
                            quorum_rpc::client::dial(&qc.server_node_rpc).await.map_err(|e| e.to_string())?
                        };
                        Ok::<_, String>(c)
                    })?;
                let client = match &token_holder {
                    Some(t) if qc.token_enabled => {
                        let t = t.clone();
                        client.with_http_credentials(Arc::new(move |_| Ok(t.http_credentials_provider())))
                    }
                    _ => client,
                };
                let client = if !qc.psi.is_empty() { client.with_psi(quorum_types::PrivateStateIdentifier(qc.psi.clone())) } else { client };
                let proxy = Arc::new(RpcProxy { client: client.clone(), handle: rt.clone() });
                // Go: `private.P.(HasRPCClient).SetRPCClient(proxyClient)`
                caching.set_rpc_client_caller(proxy.clone());
                backend = backend.with_proxy_client(proxy);
                qlight_rpc_client = Some(client);
                h
            } else {
                let h = Handler::new(hcfg(true)).map_err(|e| format!("Failed to create the protocol manager: {e}"))?;
                if config.quorum_light_server {
                    let node2 = node.clone();
                    let auth_provider = quorum_qlight::new_auth_provider(
                        blockchain.private_state_manager(),
                        Some(Arc::new(move || node2.get_security_supports().ok().and_then(|(_, a)| a)) as quorum_qlight::AuthManagerProvider),
                    );
                    let ptm = quorum_private::p().ok_or_else(|| "private transaction manager is not initialised".to_string())?;
                    let qh = Handler::new_qlight_server(
                        hcfg(false),
                        quorum_eth::handler_qlight::QLightServerConfig {
                            auth_provider,
                            private_block_data_resolver: quorum_qlight::new_private_block_data_resolver(blockchain.private_state_manager(), ptm),
                        },
                    )
                    .map_err(|e| format!("Failed to create the protocol manager: {e}"))?;
                    qlight_server_handler = Some(qh);
                }
                h
            };
            // Go `Ethereum.Protocols`: a qlight client speaks the qlight protocol only; snap is served when the snapshot cache is on
            let protocols = if qc.enabled() { h.qlight_client_protocols(None) } else { h.protocols(None, None, config.snapshot_cache > 0).map_err(|e| format!("Failed to create the protocols: {e}"))? };
            node.register_protocols(protocols);
            // Go `stack.RegisterQProtocols(eth.QProtocols())`
            if let Some(qh) = &qlight_server_handler {
                node.register_q_protocols(qh.qlight_server_protocols(None));
            }
            backend = backend.with_downloader(Arc::new(DownloaderProgress(h.downloader.clone())));
            // the miner follows the downloader's events (Go: the event mux)
            let (rx, sub) = h.downloader.events.subscribe();
            let m = miner.clone();
            std::thread::spawn(move || {
                while let Ok(ev) = rx.recv() {
                    m.post_downloader_event(match ev {
                        DownloaderEvent::Start => quorum_miner::DownloaderEvent::Start,
                        DownloaderEvent::Done { .. } => quorum_miner::DownloaderEvent::Done,
                        DownloaderEvent::Failed { .. } => quorum_miner::DownloaderEvent::Failed,
                    });
                }
            });
            downloader_sub = Some(sub);
            handler = Some(h);
        }
        let gas_price = Mutex::new(config.miner_gas_price);
        let backend = Arc::new(backend);
        self_client.set_backend(backend.clone());
        Ok(Arc::new(Ethereum {
            config,
            chain_db,
            chain_config,
            consensus,
            blockchain,
            tx_pool,
            bloom_indexer,
            backend,
            node: node.clone(),
            miner,
            etherbase,
            gas_price,
            closed: Mutex::new(false),
            handler,
            consensus_service_pending_logs_feed,
            downloader_sub: Mutex::new(downloader_sub),
            qlight_server_handler,
            qlight_rpc_client,
        }))
    }

    /// Go `Ethereum.APIs`: the RPC APIs of the service.
    pub fn apis(self: &Arc<Self>) -> Vec<quorum_rpc::Api> {
        let backend: Arc<dyn quorum_ethapi::backend::Backend> = self.backend.clone();
        let mut apis = quorum_ethapi::get_apis(backend, std::time::Duration::from_secs(5 * 60));
        // Append any APIs exposed explicitly by the consensus engine
        apis.extend(self.consensus.engine.apis(self.blockchain.clone()));
        apis.extend(quorum_ethapi::miner_api::miner_apis(self.clone()));
        // Go: `{Namespace: "eth", Service: downloader.NewPublicDownloaderAPI(s.handler.downloader, ..), Public: true}`,
        // the `eth_subscribe("syncing")` subscription (the commands that do not network have no handler)
        if let Some(h) = &self.handler {
            apis.push(quorum_rpc::Api {
                namespace: "eth".to_string(),
                version: "1.0".to_string(),
                service: quorum_eth::downloader::api::PublicDownloaderApi::new(h.downloader.clone()).service(),
                public: true,
            });
        }
        // Go `QLightClientAPIs`: only with the token enabled and managed `external`
        let qc = &self.config.quorum_light_client;
        if let (true, true, Some(h)) = (qc.enabled() && qc.token_enabled && qc.token_management == "external", true, &self.handler) {
            apis.push(quorum_rpc::Api {
                namespace: "qlight".to_string(),
                version: "1.0".to_string(),
                service: quorum_qlight::PrivateQLightApi::new(h.qlight_peer_updater(), self.qlight_rpc_client.clone()).service(),
                public: false,
            });
        }
        let node = self.node.clone();
        apis.push(quorum_ethapi::net_api(
            Arc::new(move || {
                // `stack.Server()` is read on every call: `Node::register_protocols` (raft, the
                // BFT protocol) rebuilds the server after this closure is created, and a server
                // captured here would be the unstarted one, with no peers
                let server = node.server();
                Box::pin(async move { server.peer_count().await })
            }),
            self.config.network_id,
        ));
        apis
    }
}

impl Ethereum {
    /// Go `ConsensusServicePendingLogsFeed`.
    pub fn consensus_service_pending_logs_feed(&self) -> Arc<quorum_core::feed::Feed<Vec<quorum_types::Log>>> {
        self.consensus_service_pending_logs_feed.clone()
    }

    /// Go `Ethereum.CalcGasLimit`: the gas limit of the block after `block`. `s.config.Genesis` is
    /// only set for the dev and test networks, so the default minimum applies.
    pub fn calc_gas_limit(&self) -> quorum_raft::minter::CalcGasLimitFn {
        let (floor, ceil) = (self.config.miner_gas_floor, self.config.miner_gas_ceil);
        Arc::new(move |block: &quorum_types::Block| quorum_core::block_validator::calc_gas_limit(block, quorum_params::DEFAULT_MIN_GAS_LIMIT, floor, ceil))
    }

    /// Go `Ethereum.Etherbase`.
    pub fn etherbase(&self) -> Result<Address, String> {
        let eb = *self.etherbase.lock().unwrap();
        if eb != Address::default() {
            return Ok(eb);
        }
        if let Some(w) = self.node.account_manager().wallets().first() {
            if let Some(a) = w.accounts().first() {
                *self.etherbase.lock().unwrap() = a.address;
                log::info!("Etherbase automatically configured address={:x}", a.address);
                return Ok(a.address);
            }
        }
        Err("etherbase must be explicitly specified".into())
    }

    /// Go `Ethereum.StartMining`.
    pub fn start_mining(&self, threads: i64) -> Result<(), String> {
        // Update the thread count within the consensus engine
        if let Some(e) = &self.consensus.ethash {
            log::info!("Updated mining threads threads={}", threads);
            e.set_threads(if threads == 0 { -1 } else { threads }); // Disable the miner from within
        }
        // If the miner was not running, initialize it
        if !self.miner.mining() {
            // Propagate the initial price point to the transaction pool
            let price = *self.gas_price.lock().unwrap();
            self.tx_pool.set_gas_price(price);

            // Configure the local mining address
            let eb = self.etherbase().map_err(|e| {
                log::error!("Cannot start mining without etherbase err={}", e);
                format!("etherbase missing: {e}")
            })?;
            if let Some(clique) = &self.consensus.clique {
                let account = quorum_accounts::Account { address: eb, url: Default::default() };
                let wallet = self.node.account_manager().find(&account).map_err(|e| {
                    log::error!("Etherbase account unavailable locally err={}", e);
                    format!("signer missing: {e}")
                })?;
                let sign: quorum_clique::SignerFn = Arc::new(move |addr, mime, data| {
                    let account = quorum_accounts::Account { address: *addr, url: Default::default() };
                    wallet.sign_data(&account, mime, data).map_err(|e| quorum_consensus::Error::msg(e.to_string()))
                });
                clique.authorize(eb, sign);
            }
            // If mining is started, we can disable the transaction rejection mechanism
            // introduced to speed sync times.
            if let Some(h) = &self.handler {
                h.set_accept_txs();
            }
            self.miner.start(eb);
        }
        Ok(())
    }

    /// Go `Ethereum.StopMining`.
    pub fn stop_mining(&self) {
        // Update the thread count within the consensus engine
        if let Some(e) = &self.consensus.ethash {
            e.set_threads(-1);
        }
        // Stop the block creating itself
        self.miner.stop();
    }
}

impl quorum_ethapi::miner_api::MinerControl for Ethereum {
    fn etherbase(&self) -> Result<Address, String> {
        Ethereum::etherbase(self)
    }
    fn hashrate(&self) -> u64 {
        self.consensus.ethash.as_ref().map_or(0, |e| e.hashrate() as u64)
    }
    fn is_mining(&self) -> bool {
        self.miner.mining()
    }
    fn start_mining(&self, threads: i64) -> Result<(), String> {
        Ethereum::start_mining(self, threads)
    }
    fn stop_mining(&self) {
        Ethereum::stop_mining(self)
    }
    fn set_extra(&self, extra: &[u8]) -> Result<(), String> {
        self.miner.set_extra(extra)
    }
    fn set_gas_price(&self, price: U256) {
        *self.gas_price.lock().unwrap() = price;
        self.tx_pool.set_gas_price(price);
    }
    fn set_etherbase(&self, addr: Address) -> bool {
        // Quorum: istanbul, clique and raft do not allow it
        if self.consensus.istanbul.is_some() || self.consensus.clique.is_some() || self.config.raft_mode {
            log::error!("Cannot set etherbase with selected consensus mechanism");
            return false;
        }
        *self.etherbase.lock().unwrap() = addr;
        self.miner.set_etherbase(addr);
        true
    }
    fn set_recommit_interval_ms(&self, ms: i64) {
        self.miner.set_recommit_interval(std::time::Duration::from_millis(ms.max(0) as u64));
    }
}

impl Lifecycle for Ethereum {
    /// Go `Ethereum.Start`: starts the networking layer.
    fn start(&self) -> Result<(), NodeError> {
        if let Some(h) = &self.handler {
            // Figure out a max peers count based on the server limits
            let max_peers = self.node.config().p2p.max_peers;
            let _guard = self.node.runtime_handle().enter();
            if self.config.quorum_light_client.enabled() {
                h.start_qlight_client();
            } else {
                h.start(max_peers);
                if let Some(qh) = &self.qlight_server_handler {
                    let qmax = self.node.config().qp2p.as_ref().map_or(0, |q| q.max_peers);
                    let qh = qh.clone();
                    self.node.runtime_handle().block_on(async move { qh.start_qlight_server(qmax).await });
                }
            }
        }
        Ok(())
    }

    /// Go `Ethereum.Stop`.
    fn stop(&self) -> Result<(), NodeError> {
        let mut closed = self.closed.lock().unwrap();
        if *closed {
            return Ok(());
        }
        *closed = true;
        // Stop all the peer-related stuff first.
        if let Some(h) = &self.handler {
            if let Some(sub) = self.downloader_sub.lock().unwrap().take() {
                sub.unsubscribe();
            }
            let h = h.clone();
            let qh = self.qlight_server_handler.clone();
            self.node.runtime_handle().block_on(async move {
                // Go: the qlight server handler is stopped before the main handler
                if let Some(qh) = qh {
                    qh.stop().await;
                }
                h.stop().await
            });
        }
        // Then stop everything else. Go closes the bloom indexer first (`eth/backend.go:842`).
        if let Some(b) = &self.bloom_indexer {
            let _ = b.close();
        }
        self.tx_pool.stop();
        // Go `s.miner.Stop()` (which also stops the istanbul engine); the worker threads are
        // joined before the chain is stopped, as the process does not outlive them in Go
        self.miner.stop();
        self.miner.close();
        self.blockchain.stop();
        let _ = self.consensus.engine.close();
        self.node.close_database(&self.chain_db)?;
        Ok(())
    }

    fn type_name(&self) -> String {
        "*eth.Ethereum".to_string()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

#[allow(dead_code)]
fn unused(_: &dyn Fn(String) -> NodeError) {
    let _ = err::<String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use quorum_istanbul::ContractCaller;

    /// The BFT engine reaches the validator contract through the node's own `eth_call` (Go: the
    /// attached ethclient); the engine exists before the API backend does, so a call before the
    /// backend is set is an error, not a panic (the `I-QBFT-CONTRACT` interop row covers a call
    /// that succeeds).
    #[test]
    fn self_client_without_backend_is_an_error() {
        let c = SelfClient::default();
        let e = c.call_contract(&Address::default(), &[0xb7, 0xab, 0x4d, 0xb5], None).unwrap_err();
        assert!(e.contains("not available yet"), "{e}");
    }

    #[test]
    fn istanbul_etherbase_is_the_node_key_address() {
        let (a, b) = (Address::from_slice(&[1u8; 20]), Address::from_slice(&[2u8; 20]));
        let mut c = ChainConfig::default();
        // no istanbul: the configured address (or the zero address)
        assert_eq!(initial_etherbase(&c, Some(a), || b), a);
        assert_eq!(initial_etherbase(&c, None, || b), Address::default());
        // istanbul, ibft, qbft: the node key address, also when the flag is given
        c.istanbul = Some(Default::default());
        assert_eq!(initial_etherbase(&c, None, || b), b);
        assert_eq!(initial_etherbase(&c, Some(a), || b), b);
        c.istanbul = None;
        c.ibft = Some(Default::default());
        assert_eq!(initial_etherbase(&c, Some(a), || b), b);
        c.ibft = None;
        c.qbft = Some(Default::default());
        assert_eq!(initial_etherbase(&c, Some(a), || b), b);
    }
}
