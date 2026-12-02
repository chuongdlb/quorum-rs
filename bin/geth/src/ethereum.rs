//! Port of `eth/backend.go` `eth.New` (the part a node without a network handler needs):
//! the chain database, the genesis, the consensus engine, the block chain, the transaction pool
//! and the RPC APIs. The p2p protocol handler is the network layer's.

use crate::config::EthConfig;
use quorum_consensus::{ethash::Ethash, Engine};
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::config::QuorumChainConfig;
use quorum_core::genesis::{setup_genesis_block_with_override, Genesis, SetupError};
use quorum_core::tx_pool::TxPool;
use quorum_ethapi::chain_backend::{ChainBackend, ChainBackendConfig, CoreTxPool};
use quorum_ethdb::{rawdb, Database};
use quorum_node::{Error as NodeError, Lifecycle, Node};
use quorum_params::ChainConfig;
use std::any::Any;
use std::sync::{Arc, Mutex};

/// The consensus engine of the chain with the handles the node needs later.
pub struct Consensus {
    pub engine: Arc<dyn Engine>,
    pub istanbul: Option<Arc<quorum_istanbul::istanbul_backend::IstanbulBackend>>,
    pub clique: Option<quorum_clique::Clique>,
}

/// Go `ethconfig.CreateConsensusEngine`.
pub fn create_consensus_engine(node: &Node, chain_config: &mut ChainConfig, cfg: &EthConfig, db: Arc<dyn Database>) -> Consensus {
    use quorum_istanbul::{Config as IstanbulConfig, ProposerPolicy};
    // If proof-of-authority is requested, set it up
    if let Some(c) = &mut chain_config.clique {
        c.allowed_future_block_time = cfg.allowed_future_block_time;
        let clique = quorum_clique::Clique::new(c, db);
        return Consensus { engine: Arc::new(clique.clone()), istanbul: None, clique: Some(clique) };
    }
    let mut icfg = IstanbulConfig::default();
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
        Consensus { engine: b.clone(), istanbul: Some(b), clique: None }
    };
    let set_bft = |icfg: &mut IstanbulConfig, b: &quorum_params::BFTConfig| {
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
    };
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
    Consensus { engine, istanbul: None, clique: None }
}

/// Go `Ethereum`.
pub struct Ethereum {
    pub config: EthConfig,
    pub chain_db: Arc<dyn Database>,
    pub chain_config: Arc<ChainConfig>,
    pub consensus: Consensus,
    pub blockchain: Arc<BlockChain>,
    pub tx_pool: Arc<TxPool>,
    pub backend: Arc<ChainBackend>,
    pub node: Arc<Node>,
    closed: Mutex<bool>,
}

fn err<E: std::fmt::Display>(e: E) -> NodeError {
    NodeError::Other(e.to_string())
}

impl Ethereum {
    /// Go `eth.New`. `genesis` is the `--config` genesis (none when the database has one).
    pub fn new(node: &Arc<Node>, config: &EthConfig, genesis: Option<Genesis>) -> Result<Arc<Ethereum>, String> {
        let mut config = config.clone();
        if !matches!(config.sync_mode.as_str(), "full" | "fast" | "snap") {
            return Err(format!("invalid sync mode {}", config.sync_mode));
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
            Some(e) => return Err(format!("{e:?}")),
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

        let consensus = create_consensus_engine(node, &mut chain_config, &config, chain_db.clone());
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

        let cache_config = CacheConfig {
            trie_clean_limit: config.trie_clean_cache,
            trie_clean_journal: node.resolve_path(&config.trie_clean_cache_journal),
            trie_clean_rejournal: config.trie_clean_cache_rejournal,
            trie_clean_no_prefetch: config.no_prefetch,
            trie_dirty_limit: config.trie_dirty_cache,
            trie_dirty_disabled: config.no_pruning,
            trie_time_limit: config.trie_timeout,
            snapshot_limit: config.snapshot_cache,
            preimages: config.preimages,
            ..CacheConfig::default()
        };
        let qcfg = QuorumChainConfig::new(config.multitenancy, config.revert_reason, config.privacy_marker, config.private_trie_cache);
        let blockchain = BlockChain::new(
            chain_db.clone(),
            Some(cache_config),
            chain_config.clone(),
            consensus.engine.clone(),
            quorum_vm::Config::default(),
            None,
            Some(config.tx_lookup_limit),
            Some(qcfg),
        )
        .map_err(|e| e.to_string())?;
        if let Some(c) = compat {
            log::warn!("Rewinding chain to upgrade configuration err={:?}", c);
            blockchain.set_head(c.rewind_to).map_err(|e| e.to_string())?;
            rawdb::write_chain_config(&*chain_db, &genesis_hash, Some(&chain_config));
        }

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
        let backend = ChainBackend::new(blockchain.clone(), chain_db.clone(), node.account_manager_arc(), backend_cfg).with_tx_pool(Arc::new(CoreTxPool(tx_pool.clone())));
        Ok(Arc::new(Ethereum { config, chain_db, chain_config, consensus, blockchain, tx_pool, backend: Arc::new(backend), node: node.clone(), closed: Mutex::new(false) }))
    }

    /// Go `Ethereum.APIs`: the RPC APIs of the service.
    pub fn apis(&self) -> Vec<quorum_rpc::Api> {
        let backend: Arc<dyn quorum_ethapi::backend::Backend> = self.backend.clone();
        let mut apis = quorum_ethapi::get_apis(backend, std::time::Duration::from_secs(5 * 60));
        // Append any APIs exposed explicitly by the consensus engine
        apis.extend(self.consensus.engine.apis(self.blockchain.clone()));
        let server = self.node.server();
        let handle = self.node.runtime_handle();
        apis.push(quorum_ethapi::net_api(
            Arc::new(move || {
                let (tx, rx) = std::sync::mpsc::channel();
                let server = server.clone();
                handle.spawn(async move {
                    let _ = tx.send(server.peer_count().await);
                });
                rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0)
            }),
            self.config.network_id,
        ));
        apis
    }
}

impl Lifecycle for Ethereum {
    fn start(&self) -> Result<(), NodeError> {
        Ok(())
    }

    /// Go `Ethereum.Stop`.
    fn stop(&self) -> Result<(), NodeError> {
        let mut closed = self.closed.lock().unwrap();
        if *closed {
            return Ok(());
        }
        *closed = true;
        self.tx_pool.stop();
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
