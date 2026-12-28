//! A [`Backend`] over a [`BlockChain`] (Go `eth/api_backend.go`: `EthAPIBackend`).
//!
//! The pieces of a full node that are not ported yet are optional hooks: the transaction pool
//! ([`TxPool`]) and the miner's pending block ([`PendingProvider`]). Without a pool the pool is
//! empty (its nonce is the nonce of the head state) and `send_tx` fails; without a pending
//! provider the `pending` block tag is an error (except in raft mode, where Go answers with the
//! latest block).

use crate::backend::*;
use crate::gasprice::{Config as GpoConfig, Oracle, OracleBackend};
use quorum_accounts::manager::Manager;
use quorum_common::{Address, Hash, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::evm::ChainContext;
use quorum_core::gaspool::GasPool;
use quorum_core::mps::PrivateStateRepository;
use quorum_core::state_processor::{apply_inner_transaction, private_state_db_for_txn};
use quorum_core::state_transition::{apply_message, ExecutionResult};
use quorum_common::EncryptedPayloadHash;
use quorum_state::StateDatabase;
use quorum_types::make_signer;
use quorum_vm::evm::{BlockContext, InnerApplyFunc};
use quorum_vm::logger::SharedTracer;
use std::cell::Cell;
use quorum_core::evm::{new_evm_block_context, new_evm_tx_context};
use quorum_core::events::{ChainEvent, ChainHeadEvent, ChainSideEvent, NewTxsEvent, RemovedLogsEvent};
use quorum_core::feed::Subscription;
use quorum_core::mps::PrivateStateMetadataResolver;
use quorum_ethdb::{rawdb, Database};
use quorum_params::ChainConfig;
use quorum_rpc::security::PreAuthenticatedToken;
use quorum_rpc::types::{LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER};
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Error};
use quorum_state::StateDb;
use quorum_types::{Block, Header, Log, Message, Receipt, Transaction};
use quorum_vm::evm::Evm;
use quorum_vm::Config as VmConfig;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

fn err(s: impl Into<String>) -> ApiError {
    Error::Other(s.into())
}

/// The transaction pool as the API sees it (Go `*core.TxPool`).
pub trait TxPool: Send + Sync {
    /// `AddLocal`
    fn add_local(&self, tx: Arc<Transaction>) -> Result<(), String>;
    /// `Pending`
    fn pending(&self) -> Result<PoolContent, String>;
    /// `Get`
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>>;
    /// `Nonce`; `None` when the pool has no transaction of the account (the head state nonce
    /// is used then).
    fn nonce(&self, addr: &Address) -> Option<u64>;
    /// `Stats`: (pending, queued)
    fn stats(&self) -> (usize, usize);
    /// `Content`: (pending, queued)
    fn content(&self) -> (PoolContent, PoolContent);
    fn subscribe_new_txs_event(&self) -> Option<Sub<NewTxsEvent>>;
    fn subscribe_new_txs_event_fn(&self, cb: Box<dyn Fn(NewTxsEvent) + Send + Sync>) -> Option<Subscription<NewTxsEvent>>;
}

/// The miner's pending block and state (Go `Miner.PendingBlock` / `Miner.Pending`).
pub trait PendingProvider: Send + Sync {
    fn pending_block(&self) -> Option<Arc<Block>>;
    fn pending(&self, psi: &quorum_types::PrivateStateIdentifier) -> Option<(Arc<Block>, Rc<StateDb>, Rc<StateDb>)>;
    fn subscribe_pending_logs_event(&self) -> Option<Sub<Vec<Log>>>;
}

/// The settings of `EthAPIBackend` that come from the node and the eth configuration.
#[derive(Clone, Debug)]
pub struct ChainBackendConfig {
    pub ext_rpc_enabled: bool,
    pub allow_unprotected_txs: bool,
    /// `config.RPCGasCap`
    pub rpc_gas_cap: u64,
    /// `config.RPCTxFeeCap` (ether)
    pub rpc_tx_fee_cap: f64,
    /// `config.EVMCallTimeOut`
    pub evm_call_timeout: Duration,
    /// `config.MultiTenantEnabled()`
    pub multi_tenant_enabled: bool,
    /// `config.QuorumChainConfig.PrivacyMarkerEnabled()`
    pub privacy_marker_enabled: bool,
    /// The raft handler: `pending` is `latest`.
    pub raft_mode: bool,
    pub gpo: GpoConfig,
    /// `config.Miner.GasPrice`: the default of the gas price oracle
    pub miner_gas_price: U256,
}

impl Default for ChainBackendConfig {
    fn default() -> Self {
        ChainBackendConfig {
            ext_rpc_enabled: false,
            allow_unprotected_txs: false,
            rpc_gas_cap: 25_000_000,
            rpc_tx_fee_cap: 1.0,
            evm_call_timeout: Duration::from_secs(5),
            multi_tenant_enabled: false,
            privacy_marker_enabled: false,
            raft_mode: false,
            gpo: GpoConfig::default(),
            miner_gas_price: U256::from(1_000_000_000u64),
        }
    }
}

struct OracleAdapter(Arc<BlockChain>);

impl OracleBackend for OracleAdapter {
    fn header_by_number(&self, number: BlockNumber) -> Option<Arc<Header>> {
        if number == LATEST_BLOCK_NUMBER {
            return Some(Arc::new(self.0.current_block().header()));
        }
        self.0.get_header_by_number(number.0 as u64)
    }
    fn block_by_number(&self, number: BlockNumber) -> Result<Option<Arc<Block>>, String> {
        if number == LATEST_BLOCK_NUMBER {
            return Ok(Some(self.0.current_block()));
        }
        Ok(self.0.get_block_by_number(number.0 as u64))
    }
    fn chain_config(&self) -> Arc<ChainConfig> {
        self.0.config().clone()
    }
}

/// Go `EthAPIBackend`.
pub struct ChainBackend {
    chain: Arc<BlockChain>,
    db: Arc<dyn Database>,
    am: Arc<Manager>,
    cfg: ChainBackendConfig,
    pool: Option<Arc<dyn TxPool>>,
    pending: Option<Arc<dyn PendingProvider>>,
    downloader: Arc<dyn Downloader>,
    gpo: Oracle,
    /// Quorum `pcore.ValidateNodeForTxn(b.nodeId, signedTx.From())` of `SendTx` (permissioned networks)
    send_tx_check: Option<SendTxCheck>,
    /// Quorum QLight client: the RPC client of the server node (`EthAPIBackend.proxyClient`)
    proxy: Option<Arc<dyn crate::tx_api::ProxyClient>>,
    /// `eth.bloomIndexer`: the number of sections it has indexed is `BloomStatus`
    bloom_indexer: Option<Arc<quorum_core::chain_indexer::ChainIndexer>>,
}

/// The check of `SendTx`: whether the sender of a transaction may send from this node.
pub type SendTxCheck = Arc<dyn Fn(&Address) -> bool + Send + Sync>;

impl ChainBackend {
    pub fn new(chain: Arc<BlockChain>, db: Arc<dyn Database>, am: Arc<Manager>, cfg: ChainBackendConfig) -> ChainBackend {
        let mut gpo = cfg.gpo.clone();
        if gpo.default.is_none() {
            gpo.default = Some(cfg.miner_gas_price);
        }
        let gpo = Oracle::new(Arc::new(OracleAdapter(chain.clone())), gpo);
        ChainBackend { chain, db, am, cfg, pool: None, pending: None, downloader: Arc::new(NoDownloader), gpo, send_tx_check: None, proxy: None, bloom_indexer: None }
    }

    pub fn with_tx_pool(mut self, pool: Arc<dyn TxPool>) -> Self {
        self.pool = Some(pool);
        self
    }

    /// The bloom indexer behind `BloomStatus` (Go `eth.bloomIndexer`, created at
    /// `eth/backend.go:191` and started at `:280`; see `quorum_core::bloom_indexer::start_bloom_indexer`).
    /// Without it no section is reported as indexed and the logs filter scans the headers.
    pub fn with_bloom_indexer(mut self, indexer: Arc<quorum_core::chain_indexer::ChainIndexer>) -> Self {
        self.bloom_indexer = Some(indexer);
        self
    }

    pub fn with_pending(mut self, p: Arc<dyn PendingProvider>) -> Self {
        self.pending = Some(p);
        self
    }

    /// Quorum: validation for the node has to happen in `SendTx` and cannot be done as a part of
    /// the pool's validation, as that happens on every node.
    pub fn with_send_tx_check(mut self, f: SendTxCheck) -> Self {
        self.send_tx_check = Some(f);
        self
    }

    /// Quorum QLight client: `EthAPIBackend.proxyClient`.
    pub fn with_proxy_client(mut self, c: Arc<dyn crate::tx_api::ProxyClient>) -> Self {
        self.proxy = Some(c);
        self
    }

    pub fn with_downloader(mut self, d: Arc<dyn Downloader>) -> Self {
        self.downloader = d;
        self
    }

    pub fn blockchain(&self) -> &Arc<BlockChain> {
        &self.chain
    }

    fn psm(&self, ctx: &CallContext) -> Result<Arc<quorum_core::mps::PrivateStateMetadata>, ApiError> {
        self.chain.private_state_manager().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)
    }

    fn pending_unavailable() -> ApiError {
        err("Unable to retrieve the pending state from the miner.")
    }

    fn state_at(&self, header: &Header, ctx: &CallContext) -> Result<ApiState, ApiError> {
        let psm = self.psm(ctx)?;
        let (state, private_state) = self.chain.state_at_psi(&header.root, &psm.id).map_err(|e| err(e.to_string()))?;
        Ok(ApiState { state, private_state })
    }
}

impl Backend for ChainBackend {
    fn downloader(&self) -> Arc<dyn Downloader> {
        self.downloader.clone()
    }

    /// `SuggestPrice`
    fn suggest_price(&self, _ctx: &CallContext) -> Result<U256, ApiError> {
        let cc = self.chain.config();
        if !cc.is_quorum || cc.is_gas_price_enabled(&self.chain.current_block().number()) {
            return self.gpo.suggest_price().map_err(err);
        }
        Ok(U256::ZERO)
    }

    fn trie_db(&self) -> Arc<quorum_trie::Database> {
        self.chain.state_cache().trie_db().clone()
    }

    fn storage_trie_at_transaction(&self, ctx: &CallContext, block: &Block, tx_index: i64, addr: &Address) -> Result<Option<quorum_trie::SecureTrie>, ApiError> {
        // Go passes the `int` straight to `stateAtTransaction`; a negative index never matches
        let idx = if tx_index < 0 { usize::MAX } else { tx_index as usize };
        // Go `stateAtTransaction` returns the parent state for index 0 of a block without transactions
        if idx == 0 && block.transactions().is_empty() && block.number_u64() != 0 {
            let parent = self.chain.get_block(&block.parent_hash(), block.number_u64() - 1).ok_or_else(|| err(format!("parent {} not found", block.parent_hash().hex())))?;
            let (statedb, repo) = self.state_at_block(&parent, 0, true)?;
            let psm = self.chain.private_state_manager().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
            repo.state_psi(&psm.id).map_err(err)?;
            return Ok(statedb.storage_trie(addr));
        }
        let (_, _, statedb, _, _) = self.state_at_transaction(ctx, block, idx, 0)?;
        Ok(statedb.storage_trie(addr))
    }

    fn chain_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }

    fn account_manager(&self) -> Arc<Manager> {
        self.am.clone()
    }

    fn ext_rpc_enabled(&self) -> bool {
        self.cfg.ext_rpc_enabled
    }

    fn rpc_gas_cap(&self) -> u64 {
        self.cfg.rpc_gas_cap
    }

    fn rpc_tx_fee_cap(&self) -> f64 {
        self.cfg.rpc_tx_fee_cap
    }

    fn unprotected_allowed(&self) -> bool {
        self.cfg.allow_unprotected_txs
    }

    fn set_head(&self, number: u64) {
        self.chain.set_head(number).ok();
    }

    /// `HeaderByNumber`
    fn header_by_number(&self, _ctx: &CallContext, number: BlockNumber) -> Result<Option<Arc<Header>>, ApiError> {
        if number == PENDING_BLOCK_NUMBER {
            // Go: `b.eth.miner.PendingBlock().Header()` (a nil block panics)
            let block = self.pending.as_ref().and_then(|p| p.pending_block()).ok_or_else(Self::pending_unavailable)?;
            return Ok(Some(Arc::new(block.header())));
        }
        if number == LATEST_BLOCK_NUMBER {
            return Ok(Some(Arc::new(self.chain.current_block().header())));
        }
        Ok(self.chain.get_header_by_number(number.0 as u64))
    }

    fn header_by_hash(&self, _ctx: &CallContext, hash: &Hash) -> Result<Option<Arc<Header>>, ApiError> {
        Ok(self.chain.get_header_by_hash(hash))
    }

    /// `HeaderByNumberOrHash`
    fn header_by_number_or_hash(&self, ctx: &CallContext, b: &BlockNumberOrHash) -> Result<Option<Arc<Header>>, ApiError> {
        if let (n, true) = b.number() {
            return self.header_by_number(ctx, n);
        }
        if let (hash, true) = b.hash() {
            let header = self.chain.get_header_by_hash(&hash).ok_or_else(|| err("header for hash not found"))?;
            if b.require_canonical && self.chain.get_canonical_hash(header.number.as_limbs()[0]) != hash {
                return Err(err("hash is not currently canonical"));
            }
            return Ok(Some(header));
        }
        Err(err("invalid arguments; neither block nor hash specified"))
    }

    fn current_header(&self) -> Arc<Header> {
        self.chain.current_header()
    }

    fn current_block(&self) -> Arc<Block> {
        self.chain.current_block()
    }

    /// `BlockByNumber`
    fn block_by_number(&self, _ctx: &CallContext, number: BlockNumber) -> Result<Option<Arc<Block>>, ApiError> {
        if number == PENDING_BLOCK_NUMBER {
            if self.cfg.raft_mode {
                return Ok(Some(self.chain.current_block()));
            }
            return Ok(Some(self.pending.as_ref().and_then(|p| p.pending_block()).ok_or_else(Self::pending_unavailable)?));
        }
        if number == LATEST_BLOCK_NUMBER {
            return Ok(Some(self.chain.current_block()));
        }
        Ok(self.chain.get_block_by_number(number.0 as u64))
    }

    fn block_by_hash(&self, _ctx: &CallContext, hash: &Hash) -> Result<Option<Arc<Block>>, ApiError> {
        Ok(self.chain.get_block_by_hash(hash))
    }

    /// `BlockByNumberOrHash`
    fn block_by_number_or_hash(&self, ctx: &CallContext, b: &BlockNumberOrHash) -> Result<Option<Arc<Block>>, ApiError> {
        if let (n, true) = b.number() {
            return self.block_by_number(ctx, n);
        }
        if let (hash, true) = b.hash() {
            let header = self.chain.get_header_by_hash(&hash).ok_or_else(|| err("header for hash not found"))?;
            let number = header.number.as_limbs()[0];
            if b.require_canonical && self.chain.get_canonical_hash(number) != hash {
                return Err(err("hash is not currently canonical"));
            }
            let block = self.chain.get_block(&hash, number).ok_or_else(|| err("header found, but block body is missing"))?;
            return Ok(Some(block));
        }
        Err(err("invalid arguments; neither block nor hash specified"))
    }

    /// `StateAndHeaderByNumber`
    fn state_and_header_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<Option<(ApiState, Arc<Header>)>, ApiError> {
        let psm = self.psm(ctx)?;
        if number == PENDING_BLOCK_NUMBER {
            if self.cfg.raft_mode {
                let header = match self.header_by_number(ctx, LATEST_BLOCK_NUMBER)? {
                    Some(h) => h,
                    None => return Ok(None),
                };
                let (state, private_state) = self.chain.state_at_psi(&header.root, &psm.id).map_err(|e| err(e.to_string()))?;
                return Ok(Some((ApiState { state, private_state }, header)));
            }
            let (block, state, private_state) = self.pending.as_ref().and_then(|p| p.pending(&psm.id)).ok_or_else(Self::pending_unavailable)?;
            return Ok(Some((ApiState { state, private_state }, Arc::new(block.header()))));
        }
        let header = self.header_by_number(ctx, number)?.ok_or_else(|| err("header not found"))?;
        let st = self.state_at(&header, ctx)?;
        Ok(Some((st, header)))
    }

    /// `StateAndHeaderByNumberOrHash`
    fn state_and_header_by_number_or_hash(&self, ctx: &CallContext, b: &BlockNumberOrHash) -> Result<Option<(ApiState, Arc<Header>)>, ApiError> {
        if let (n, true) = b.number() {
            return self.state_and_header_by_number(ctx, n);
        }
        if let (hash, true) = b.hash() {
            let header = self.chain.get_header_by_hash(&hash).ok_or_else(|| err("header for hash not found"))?;
            if b.require_canonical && self.chain.get_canonical_hash(header.number.as_limbs()[0]) != hash {
                return Err(err("hash is not currently canonical"));
            }
            let st = self.state_at(&header, ctx)?;
            return Ok(Some((st, header)));
        }
        Err(err("invalid arguments; neither block nor hash specified"))
    }

    /// `GetReceipts`: the receipts of the block as seen by the PSI of the request.
    fn get_receipts(&self, ctx: &CallContext, hash: &Hash) -> Result<Vec<Receipt>, ApiError> {
        let receipts = self.chain.get_receipts_by_hash(hash);
        let psm = self.psm(ctx)?;
        let receipts = match receipts {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };
        let mut out = Vec::with_capacity(receipts.len());
        for r in receipts.iter() {
            let mut chosen = r.clone();
            if let Some(ps) = &r.ps_receipts {
                if let Some(psr) = ps.get(&psm.id) {
                    if r.tx_hash == psr.tx_hash {
                        chosen = psr.clone();
                    }
                }
            }
            out.push(chosen);
        }
        Ok(out)
    }

    fn get_td(&self, _ctx: &CallContext, hash: &Hash) -> Option<U256> {
        self.chain.get_td_by_hash(hash)
    }

    /// `GetEVM`
    fn get_evm(&self, _ctx: &CallContext, msg: &Message, state: &ApiState, header: &Header, vm_config: Option<&VmConfig>) -> Result<Evm, ApiError> {
        let vm_config = vm_config.cloned().unwrap_or_else(|| self.chain.vm_config().clone());
        let tx_context = new_evm_tx_context(msg);
        let context = new_evm_block_context(header, Some(self.chain.clone() as Arc<dyn quorum_core::evm::ChainContext>), None);

        let to = msg.to().unwrap_or_default();
        let private_state = if state.private_state.exist(&to) { state.private_state.clone() } else { state.state.clone() };
        Ok(Evm::new(context, tx_context, state.state.clone(), private_state, self.chain.config().clone(), vm_config))
    }

    fn subscribe_chain_event(&self) -> Option<Sub<ChainEvent>> {
        self.chain.subscribe_chain_event()
    }

    fn subscribe_chain_head_event(&self) -> Option<Sub<ChainHeadEvent>> {
        self.chain.subscribe_chain_head_event()
    }

    fn subscribe_chain_side_event(&self) -> Option<Sub<ChainSideEvent>> {
        self.chain.subscribe_chain_side_event()
    }

    /// `SendTx`
    fn send_tx(&self, _ctx: &CallContext, signed_tx: &Arc<Transaction>) -> Result<(), ApiError> {
        // Quorum: validation for the node has to happen here
        if let Some(check) = &self.send_tx_check {
            if !check(&signed_tx.from()) {
                return Err(err("cannot send transaction from this node"));
            }
        }
        match &self.pool {
            Some(p) => p.add_local(signed_tx.clone()).map_err(err),
            None => Err(err("transaction pool is not available")),
        }
    }

    /// `GetTransaction`
    fn get_transaction(&self, _ctx: &CallContext, tx_hash: &Hash) -> Result<Option<(Arc<Transaction>, Hash, u64, u64)>, ApiError> {
        Ok(rawdb::read_transaction(&*self.db, tx_hash))
    }

    fn get_pool_transactions(&self) -> Result<Vec<Arc<Transaction>>, ApiError> {
        match &self.pool {
            Some(p) => Ok(p.pending().map_err(err)?.into_values().flatten().collect()),
            None => Ok(Vec::new()),
        }
    }

    fn get_pool_transaction(&self, tx_hash: &Hash) -> Option<Arc<Transaction>> {
        self.pool.as_ref().and_then(|p| p.get(tx_hash))
    }

    /// `GetPoolNonce`
    fn get_pool_nonce(&self, _ctx: &CallContext, addr: &Address) -> Result<u64, ApiError> {
        if let Some(n) = self.pool.as_ref().and_then(|p| p.nonce(addr)) {
            return Ok(n);
        }
        // the nonce of the pool is the nonce of the head state when the pool has nothing
        // of the account
        let (state, _) = self.chain.state().map_err(|e| err(e.to_string()))?;
        Ok(state.get_nonce(addr))
    }

    fn stats(&self) -> (usize, usize) {
        self.pool.as_ref().map_or((0, 0), |p| p.stats())
    }

    fn tx_pool_content(&self) -> (PoolContent, PoolContent) {
        self.pool.as_ref().map_or_else(Default::default, |p| p.content())
    }

    fn subscribe_new_txs_event(&self) -> Option<Sub<NewTxsEvent>> {
        self.pool.as_ref().and_then(|p| p.subscribe_new_txs_event())
    }

    fn subscribe_new_txs_event_fn(&self, cb: Box<dyn Fn(NewTxsEvent) + Send + Sync>) -> Option<Subscription<NewTxsEvent>> {
        self.pool.as_ref().and_then(|p| p.subscribe_new_txs_event_fn(cb))
    }

    /// `BloomStatus`: (`params.BloomBitsBlocks`, sections indexed by the bloom indexer; none
    /// without one).
    fn bloom_status(&self) -> (u64, u64) {
        let sections = self.bloom_indexer.as_ref().map_or(0, |i| i.sections().0);
        (quorum_params::BLOOM_BITS_BLOCKS, sections)
    }

    /// `GetLogs`
    fn get_logs(&self, ctx: &CallContext, block_hash: &Hash) -> Result<Option<Vec<Vec<Log>>>, ApiError> {
        let receipts = self.get_receipts(ctx, block_hash)?;
        let private_receipts = self.chain.get_pmt_private_receipts_by_hash(ctx.private_state_identifier(), block_hash).map_err(|e| err(e.to_string()))?;
        let mut logs: Vec<Vec<Log>> = Vec::with_capacity(receipts.len() + private_receipts.len());
        for r in &receipts {
            logs.push(r.logs.clone());
        }
        for r in &private_receipts {
            logs.push(r.logs.clone());
        }
        Ok(Some(logs))
    }

    fn subscribe_logs_event(&self) -> Option<Sub<Vec<Log>>> {
        self.chain.subscribe_logs_event()
    }

    fn subscribe_pending_logs_event(&self) -> Option<Sub<Vec<Log>>> {
        self.pending.as_ref().and_then(|p| p.subscribe_pending_logs_event())
    }

    fn subscribe_removed_logs_event(&self) -> Option<Sub<RemovedLogsEvent>> {
        self.chain.subscribe_removed_logs_event()
    }

    fn chain_config(&self) -> Arc<ChainConfig> {
        self.chain.config().clone()
    }

    fn engine(&self) -> Arc<dyn quorum_consensus::Engine> {
        self.chain.engine().clone()
    }

    fn call_time_out(&self) -> Duration {
        self.cfg.evm_call_timeout
    }

    /// `AccountExtraDataStateGetterByNumber`
    fn account_extra_data_state_getter_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<ApiState, ApiError> {
        match self.state_and_header_by_number(ctx, number)? {
            Some((s, _)) => Ok(s),
            None => Err(err("state not available")),
        }
    }

    fn psmr(&self) -> Arc<dyn PrivateStateMetadataResolver> {
        self.chain.private_state_manager()
    }

    fn default_private_state(&self, number: BlockNumber) -> Result<Rc<StateDb>, ApiError> {
        let psr = self.chain.private_state_manager().state_repository(&self.chain.current_block().hash()).map_err(err)?;
        let psm = psr.default_state_metadata();
        if number == PENDING_BLOCK_NUMBER {
            // this is a copy of the private state of the miner
            let (_, _, private_state) = self.pending.as_ref().and_then(|p| p.pending(&psm.id)).ok_or_else(Self::pending_unavailable)?;
            return Ok(private_state);
        }
        let block = if number == LATEST_BLOCK_NUMBER { Some(self.chain.current_block()) } else { self.chain.get_block_by_number(number.0 as u64) };
        let block = block.ok_or_else(|| err(format!("block #{} not found", number.0)))?;
        let (_, private_state) = self.chain.state_at_psi(&block.root(), &psm.id).map_err(|e| err(e.to_string()))?;
        Ok(private_state)
    }

    /// `SupportsMultitenancy`
    fn supports_multitenancy(&self, ctx: &CallContext) -> (Option<Arc<PreAuthenticatedToken>>, bool) {
        match ctx.preauthenticated_token() {
            Some(t) if self.cfg.multi_tenant_enabled => (Some(t.clone()), true),
            _ => (None, false),
        }
    }

    /// `IsPrivacyMarkerTransactionCreationEnabled`
    fn is_privacy_marker_transaction_creation_enabled(&self) -> bool {
        self.cfg.privacy_marker_enabled && self.chain.config().is_privacy_precompile_enabled(&self.chain.current_block().number())
    }

    fn proxy_client(&self) -> Option<Arc<dyn crate::tx_api::ProxyClient>> {
        self.proxy.clone()
    }

    /// Go `StateAtTransaction` + `API.traceTx` (eth/tracers/api.go).
    fn trace_tx(&self, ctx: &CallContext, block: &Block, tx_index: usize, tx: &Arc<Transaction>, reexec: u64, tracer: SharedTracer) -> Result<ExecutionResult, ApiError> {
        let (msg, vmctx, statedb, private_state_db, repo) = self.state_at_transaction(ctx, block, tx_index, reexec)?;
        let config = self.chain.config().clone();
        // Quorum: set the private state to public state if it is not a private tx
        let private_state_db_to_use = private_state_db_for_txn(config.is_quorum, tx, &statedb, &private_state_db);
        let psm = self.chain.private_state_manager().resolve_for_user_context(ctx.private_state_identifier()).map_err(|e| err(format!("tracing failed: {}", e)))?;

        // Run the transaction with tracing enabled.
        let mut vmconf = VmConfig::default();
        vmconf.debug = true;
        vmconf.tracer = Some(tracer);
        vmconf.apply_on_party_override = Some(psm.id.0.clone());
        let tx_context = new_evm_tx_context(&msg);
        let mut vmenv = Evm::new(vmctx, tx_context, statedb.clone(), private_state_db_to_use.clone(), config, vmconf.clone());
        vmenv.set_current_tx(Some(tx.clone()));
        vmenv.inner_apply = Some(self.inner_apply(&statedb, &private_state_db, block.header(), tx.clone(), &vmconf, &repo, tx_index));

        // Call Prepare to clear out the statedb access list
        statedb.prepare(tx.hash(), block.hash(), tx_index);
        if self.chain.config().is_quorum && (tx.is_private() || tx.is_privacy_marker()) {
            private_state_db.prepare(tx.hash(), block.hash(), tx_index);
        }

        let mut gp = GasPool(msg.gas());
        apply_message(&mut vmenv, &msg, &mut gp).map_err(|e| err(format!("tracing failed: {}", e)))
    }
}

impl ChainBackend {
    /// Go `vmenv.InnerApply = func(innerTx) { ... applyInnerTransaction(...) }`.
    fn inner_apply(&self, statedb: &Rc<StateDb>, private_state_db: &Rc<StateDb>, header: Header, outer_tx: Arc<Transaction>, vmconf: &VmConfig, repo: &Rc<dyn PrivateStateRepository>, tx_index: usize) -> InnerApplyFunc {
        let bc: Arc<dyn ChainContext> = self.chain.clone();
        let (statedb, private_state_db, vmconf, repo) = (statedb.clone(), private_state_db.clone(), vmconf.clone(), repo.clone());
        Rc::new(move |evm: &mut Evm, inner_tx: &Transaction| {
            let used_gas = Rc::new(Cell::new(0u64));
            apply_inner_transaction(Some(&bc), None, &statedb, &private_state_db, &header, &outer_tx, &used_gas, &vmconf, repo.is_mps(), Some(&repo), evm, inner_tx, tx_index).map_err(|e| e.to_string())
        })
    }

    /// Go `Ethereum.clearMessageDataIfNonParty`: the message data is set to the empty hash when
    /// the private state is not party to the transaction.
    fn clear_message_data_if_non_party(&self, msg: Message, psm: &quorum_core::mps::PrivateStateMetadata) -> Message {
        if msg.is_private() {
            // Go ignores the error of Receive
            let managed_parties = quorum_private::p().and_then(|p| p.receive(&EncryptedPayloadHash::from_bytes(msg.data())).ok()).map(|r| r.1).unwrap_or_default();
            if self.chain.private_state_manager().not_include_any(psm, &managed_parties) {
                return msg.with_empty_private_data(true);
            }
        }
        msg
    }

    /// Go `Ethereum.stateAtBlock`: returns the state of `block`, regenerating it from the
    /// closest ancestor with a state (at most `reexec` blocks back) when it is not available.
    fn state_at_block(&self, block: &Block, reexec: u64, check_live: bool) -> Result<(Rc<StateDb>, Rc<dyn PrivateStateRepository>), ApiError> {
        let origin = block.number_u64();
        let mut last_err: Option<String> = None;
        if check_live {
            match self.chain.state_at(&block.root()) {
                Ok(r) => return Ok(r),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        // The state is regenerated in a database of its own, so that the nodes of the replay do
        // not end up in the chain's trie cache.
        let database = StateDatabase::with_config(self.db.clone(), Some(&quorum_trie::Config { cache: 16, ..Default::default() }));
        let mut current: Arc<Block> = Arc::new(block.clone());
        let mut found: Option<(Rc<StateDb>, Rc<dyn PrivateStateRepository>)> = None;
        if !check_live {
            // Optimization: if the state is available, use it directly
            last_err = None;
            match StateDb::new(current.root(), database.clone()) {
                Ok(s) => match self.chain.state_at(&current.root()) {
                    Ok((_, repo)) => return Ok((Rc::new(s), repo)),
                    Err(e) => last_err = Some(e.to_string()),
                },
                Err(e) => last_err = Some(e),
            }
        }
        for _ in 0..reexec {
            if current.number_u64() == 0 {
                return Err(err("genesis state is missing"));
            }
            let parent = match self.chain.get_block(&current.parent_hash(), current.number_u64() - 1) {
                Some(p) => p,
                None => return Err(err(format!("missing block {} {}", current.parent_hash().hex(), current.number_u64() - 1))),
            };
            current = parent;
            match StateDb::new(current.root(), database.clone()) {
                Ok(s) => match self.chain.state_at(&current.root()) {
                    Ok((_, repo)) => {
                        last_err = None;
                        found = Some((Rc::new(s), repo));
                        break;
                    }
                    Err(e) => last_err = Some(e.to_string()),
                },
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            // Go: `case *trie.MissingNodeError`
            return Err(if e.starts_with("missing trie node") { err(format!("required historical state unavailable (reexec={})", reexec)) } else { err(e) });
        }
        let (mut statedb, repo) = found.ok_or_else(|| err("state regeneration found no state"))?;
        // Replay the blocks between the ancestor and the target
        let mut parent_root = Hash::default();
        while current.number_u64() < origin {
            let next = current.number_u64() + 1;
            current = self.chain.get_block_by_number(next).ok_or_else(|| err(format!("block #{} not found", next)))?;
            self.chain.processor().process(&current, &statedb, &repo, VmConfig::default()).map_err(|e| err(format!("processing block {} failed: {}", current.number_u64(), e)))?;
            // Finalize the state so any modification are written to the trie
            let root = statedb.commit(self.chain.config().is_eip158(&current.number())).map_err(err)?;
            statedb = Rc::new(StateDb::new(root, database.clone()).map_err(|e| err(format!("state reset after block {} failed: {}", current.number_u64(), e)))?);
            // (Go commits the private state with the target block, not the replayed one)
            repo.commit(self.chain.config().is_eip158(&block.number()), block).map_err(err)?;
            repo.reset().map_err(|e| err(format!("private state reset after block {} failed: {}", block.number_u64(), e)))?;

            database.trie_db().reference(root, Hash::default());
            if parent_root != Hash::default() {
                database.trie_db().dereference(parent_root);
            }
            parent_root = root;
        }
        Ok((statedb, repo))
    }

    /// Go `Ethereum.stateAtTransaction`: the state the transaction `tx_index` of `block` saw
    /// (the state of the parent plus the transactions before it), its message and block context.
    #[allow(clippy::type_complexity)]
    fn state_at_transaction(&self, ctx: &CallContext, block: &Block, tx_index: usize, reexec: u64) -> Result<(Message, BlockContext, Rc<StateDb>, Rc<StateDb>, Rc<dyn PrivateStateRepository>), ApiError> {
        if block.number_u64() == 0 {
            return Err(err("no transaction in genesis"));
        }
        let parent = self.chain.get_block(&block.parent_hash(), block.number_u64() - 1).ok_or_else(|| err(format!("parent {} not found", block.parent_hash().hex())))?;
        // Lookup the statedb of parent block from the live database, otherwise regenerate it on
        // the flight using the tracer-specific caching.
        let (statedb, repo) = self.state_at_block(&parent, reexec, true)?;
        // Quorum
        let psm = self.chain.private_state_manager().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let private_state_db = repo.state_psi(&psm.id).map_err(err)?;
        // Recompute transactions up to the target index.
        let config = self.chain.config().clone();
        let signer = make_signer(&config, &block.number());
        let bc: Arc<dyn ChainContext> = self.chain.clone();
        for (idx, tx) in block.transactions().iter().enumerate() {
            let private_state_db_to_use = private_state_db_for_txn(config.is_quorum, tx, &statedb, &private_state_db);
            let msg = tx.as_message(&*signer).map_err(|e| err(e.to_string()))?;
            let msg = self.clear_message_data_if_non_party(msg, &psm); // Quorum
            let tx_context = new_evm_tx_context(&msg);
            let context = new_evm_block_context(&block.header(), Some(bc.clone()), None);
            if idx == tx_index {
                return Ok((msg, context, statedb, private_state_db, repo));
            }
            // Not yet the searched for transaction, execute on top of the current state
            let mut vmenv = Evm::new(context, tx_context, statedb.clone(), private_state_db_to_use.clone(), config.clone(), VmConfig::default());
            vmenv.set_current_tx(Some(tx.clone()));
            vmenv.inner_apply = Some(self.inner_apply(&statedb, &private_state_db, block.header(), tx.clone(), &VmConfig::default(), &repo, idx));
            let mut gp = GasPool(tx.gas());
            apply_message(&mut vmenv, &msg, &mut gp).map_err(|e| err(format!("transaction {} failed: {}", tx.hash().hex(), e)))?;
            // Finalize the state so any modification are written to the trie
            statedb.finalise(config.is_eip158(&block.number()));
        }
        Err(err(format!("transaction index {} out of range for block {}", tx_index, block.hash().hex())))
    }
}

/// `quorum_core::TxPool` as the API's [`TxPool`].
pub struct CoreTxPool(pub Arc<quorum_core::tx_pool::TxPool>);

impl TxPool for CoreTxPool {
    fn add_local(&self, tx: Arc<Transaction>) -> Result<(), String> {
        self.0.add_local(tx).map_err(|e| e.to_string())
    }
    fn pending(&self) -> Result<PoolContent, String> {
        Ok(self.0.pending().map_err(|e| e.to_string())?.into_iter().collect())
    }
    fn get(&self, hash: &Hash) -> Option<Arc<Transaction>> {
        self.0.get(hash)
    }
    fn nonce(&self, addr: &Address) -> Option<u64> {
        Some(self.0.nonce(addr))
    }
    fn stats(&self) -> (usize, usize) {
        self.0.stats()
    }
    fn content(&self) -> (PoolContent, PoolContent) {
        let (p, q) = self.0.content();
        (p.into_iter().collect(), q.into_iter().collect())
    }
    fn subscribe_new_txs_event(&self) -> Option<Sub<NewTxsEvent>> {
        self.0.subscribe_new_txs_event()
    }
    fn subscribe_new_txs_event_fn(&self, cb: Box<dyn Fn(NewTxsEvent) + Send + Sync>) -> Option<Subscription<NewTxsEvent>> {
        self.0.subscribe_new_txs_event_fn(cb)
    }
}
