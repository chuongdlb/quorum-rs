//! Port of `internal/ethapi/backend.go`: the `Backend` interface provides the common API
//! services with access to the node's chain, pool and account data.
//!
//! Every Go method is a method here, in the same order. Go's `context.Context` is the
//! [`CallContext`] of the RPC call (it carries the PSI and the pre-authenticated token that the
//! Quorum code reads from the context). Go's `(nil, nil)` answers are `Ok(None)`.
//!
//! The state handed out by the backend is single-threaded (`Rc<StateDb>`), so every API method
//! that touches state is synchronous and does not hold the state across an await point.

use quorum_accounts::manager::Manager;
use quorum_common::{Address, Hash, U256};
use quorum_core::events::{ChainEvent, ChainHeadEvent, ChainSideEvent, NewTxsEvent, RemovedLogsEvent};
use quorum_core::feed::Subscription;
use quorum_core::mps::PrivateStateMetadataResolver;
use quorum_ethdb::Database;
use quorum_params::ChainConfig;
use quorum_rpc::security::PreAuthenticatedToken;
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Error};
use quorum_state::{PrivacyMetadata, StateDb};
use quorum_types::{Block, Header, Log, Message, Receipt, Transaction};
use quorum_vm::evm::Evm;
use quorum_vm::Config as VmConfig;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

/// The error type of the API: an RPC error (code, message, data).
pub type ApiError = Error;

pub type Sub<T> = (Receiver<T>, Subscription<T>);

/// Go `ethereum.SyncProgress`.
#[derive(Clone, Debug, Default)]
pub struct SyncProgress {
    pub starting_block: u64,
    pub current_block: u64,
    pub highest_block: u64,
    pub pulled_states: u64,
    pub known_states: u64,
}

/// Go `*downloader.Downloader` as far as the API uses it.
pub trait Downloader: Send + Sync {
    fn progress(&self) -> SyncProgress;
}

/// A downloader of a node that never syncs.
pub struct NoDownloader;

impl Downloader for NoDownloader {
    fn progress(&self) -> SyncProgress {
        SyncProgress::default()
    }
}

/// Go `eth.EthAPIState`: the public state and the private state (of the PSI of the request).
/// It is the `vm.MinimalApiState` of the API: every read goes to the private state if the
/// account exists there, otherwise to the public state.
#[derive(Clone)]
pub struct ApiState {
    pub state: Rc<StateDb>,
    pub private_state: Rc<StateDb>,
}

impl ApiState {
    fn pick(&self, addr: &Address) -> &Rc<StateDb> {
        if self.private_state.exist(addr) {
            &self.private_state
        } else {
            &self.state
        }
    }
    pub fn get_balance(&self, addr: &Address) -> U256 {
        self.pick(addr).get_balance(addr)
    }
    pub fn get_code(&self, addr: &Address) -> Vec<u8> {
        self.pick(addr).get_code(addr).as_ref().clone()
    }
    pub fn get_state(&self, a: &Address, b: &Hash) -> Hash {
        self.pick(a).get_state(a, b)
    }
    pub fn get_nonce(&self, addr: &Address) -> u64 {
        self.pick(addr).get_nonce(addr)
    }
    pub fn get_code_hash(&self, addr: &Address) -> Hash {
        self.pick(addr).get_code_hash(addr)
    }
    pub fn set_nonce(&self, addr: &Address, nonce: u64) {
        self.pick(addr).set_nonce(addr, nonce)
    }
    pub fn set_code(&self, addr: &Address, code: Vec<u8>) {
        self.pick(addr).set_code(addr, code)
    }
    pub fn set_balance(&self, addr: &Address, balance: &U256) {
        self.pick(addr).set_balance(addr, balance)
    }
    pub fn set_state(&self, a: &Address, key: &Hash, value: &Hash) {
        self.pick(a).set_state(a, key, value)
    }
    pub fn set_storage(&self, addr: &Address, storage: std::collections::HashMap<Hash, Hash>) {
        self.pick(addr).set_storage(addr, storage)
    }
    /// Go `GetPrivacyMetadata`: an error wrapping `ErrNotPrivateContract` when the account is
    /// not in the private state.
    pub fn get_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, String> {
        if self.private_state.exist(addr) {
            return self.private_state.get_privacy_metadata(addr);
        }
        Err(format!("{}: {}", hex::encode(addr.as_ref()), quorum_common::ERR_NOT_PRIVATE_CONTRACT))
    }
    pub fn get_managed_parties(&self, addr: &Address) -> Result<Vec<String>, String> {
        if self.private_state.exist(addr) {
            return self.private_state.get_managed_parties(addr);
        }
        Err(format!("{}: {}", hex::encode(addr.as_ref()), quorum_common::ERR_NOT_PRIVATE_CONTRACT))
    }
    pub fn get_rlp_encoded_state_object(&self, addr: &Address) -> Result<Vec<u8>, String> {
        self.pick(addr).get_rlp_encoded_state_object(addr)
    }
    pub fn get_proof(&self, addr: &Address) -> Result<Vec<Vec<u8>>, String> {
        self.pick(addr).get_proof(addr)
    }
    pub fn get_storage_proof(&self, addr: &Address, h: &Hash) -> Result<Vec<Vec<u8>>, String> {
        self.pick(addr).get_storage_proof(addr, h)
    }
    pub fn storage_trie(&self, addr: &Address) -> Option<quorum_trie::SecureTrie> {
        self.pick(addr).storage_trie(addr)
    }
    /// Go `Error`: the private state's error wins.
    pub fn error(&self) -> Option<String> {
        self.private_state.error().or_else(|| self.state.error())
    }
}

/// Go `core.RemovedLogsEvent`-like pool content: pending and queued transactions by account.
pub type PoolContent = BTreeMap<Address, Vec<Arc<Transaction>>>;

/// Go `ethapi.Backend`.
pub trait Backend: Send + Sync {
    // General Ethereum API
    fn downloader(&self) -> Arc<dyn Downloader>;
    fn suggest_price(&self, ctx: &CallContext) -> Result<U256, ApiError>;
    fn chain_db(&self) -> Arc<dyn Database>;
    /// Go `StateCache().TrieDB()` of the blockchain.
    fn trie_db(&self) -> Arc<quorum_trie::Database>;
    /// Go `stateAtTransaction(ctx, block, txIndex, 0)` followed by `statedb.StorageTrie(addr)`: the
    /// storage trie of `addr` in the public state before transaction `tx_index` of `block`
    /// (`None` when the account does not exist).
    fn storage_trie_at_transaction(&self, ctx: &CallContext, block: &Block, tx_index: i64, addr: &Address) -> Result<Option<quorum_trie::SecureTrie>, ApiError>;
    fn account_manager(&self) -> Arc<Manager>;
    fn ext_rpc_enabled(&self) -> bool;
    /// Global gas cap for eth_call over rpc: DoS protection
    fn rpc_gas_cap(&self) -> u64;
    /// Global tx fee cap for all transaction related APIs
    fn rpc_tx_fee_cap(&self) -> f64;
    /// Allows only for EIP155 transactions.
    fn unprotected_allowed(&self) -> bool;

    // Blockchain API
    fn set_head(&self, number: u64);
    fn header_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<Option<Arc<Header>>, ApiError>;
    fn header_by_hash(&self, ctx: &CallContext, hash: &Hash) -> Result<Option<Arc<Header>>, ApiError>;
    fn header_by_number_or_hash(&self, ctx: &CallContext, block_nr_or_hash: &BlockNumberOrHash) -> Result<Option<Arc<Header>>, ApiError>;
    fn current_header(&self) -> Arc<Header>;
    fn current_block(&self) -> Arc<Block>;
    fn block_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<Option<Arc<Block>>, ApiError>;
    fn block_by_hash(&self, ctx: &CallContext, hash: &Hash) -> Result<Option<Arc<Block>>, ApiError>;
    fn block_by_number_or_hash(&self, ctx: &CallContext, block_nr_or_hash: &BlockNumberOrHash) -> Result<Option<Arc<Block>>, ApiError>;
    fn state_and_header_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<Option<(ApiState, Arc<Header>)>, ApiError>;
    fn state_and_header_by_number_or_hash(&self, ctx: &CallContext, block_nr_or_hash: &BlockNumberOrHash) -> Result<Option<(ApiState, Arc<Header>)>, ApiError>;
    fn get_receipts(&self, ctx: &CallContext, hash: &Hash) -> Result<Vec<Receipt>, ApiError>;
    fn get_td(&self, ctx: &CallContext, hash: &Hash) -> Option<U256>;
    /// Go `GetEVM`: the EVM for `msg` on `state` at `header`. `vm_config` of `None` is the
    /// chain's configuration.
    fn get_evm(&self, ctx: &CallContext, msg: &Message, state: &ApiState, header: &Header, vm_config: Option<&VmConfig>) -> Result<Evm, ApiError>;
    fn subscribe_chain_event(&self) -> Option<Sub<ChainEvent>>;
    fn subscribe_chain_head_event(&self) -> Option<Sub<ChainHeadEvent>>;
    fn subscribe_chain_side_event(&self) -> Option<Sub<ChainSideEvent>>;

    // Transaction pool API
    fn send_tx(&self, ctx: &CallContext, signed_tx: &Arc<Transaction>) -> Result<(), ApiError>;
    /// Go `GetTransaction`: the transaction with its block hash, block number and index
    /// (`None` when unknown).
    fn get_transaction(&self, ctx: &CallContext, tx_hash: &Hash) -> Result<Option<(Arc<Transaction>, Hash, u64, u64)>, ApiError>;
    fn get_pool_transactions(&self) -> Result<Vec<Arc<Transaction>>, ApiError>;
    fn get_pool_transaction(&self, tx_hash: &Hash) -> Option<Arc<Transaction>>;
    fn get_pool_nonce(&self, ctx: &CallContext, addr: &Address) -> Result<u64, ApiError>;
    /// Go `Stats`: (pending, queued).
    fn stats(&self) -> (usize, usize);
    /// Go `TxPoolContent`: (pending, queued).
    fn tx_pool_content(&self) -> (PoolContent, PoolContent);
    fn subscribe_new_txs_event(&self) -> Option<Sub<NewTxsEvent>>;
    /// Go `SubscribeNewTxsEvent`: the event handler runs in the sender's thread before
    /// `SendTx` returns (used by the event system of the filters).
    fn subscribe_new_txs_event_fn(&self, cb: Box<dyn Fn(NewTxsEvent) + Send + Sync>) -> Option<Subscription<NewTxsEvent>>;

    // Filter API
    /// Go `BloomStatus`: (section size, number of sections indexed).
    fn bloom_status(&self) -> (u64, u64);
    /// Go `GetLogs`: the logs of the receipts of a block, per receipt.
    fn get_logs(&self, ctx: &CallContext, block_hash: &Hash) -> Result<Option<Vec<Vec<Log>>>, ApiError>;
    fn subscribe_logs_event(&self) -> Option<Sub<Vec<Log>>>;
    fn subscribe_pending_logs_event(&self) -> Option<Sub<Vec<Log>>>;
    fn subscribe_removed_logs_event(&self) -> Option<Sub<RemovedLogsEvent>>;

    fn chain_config(&self) -> Arc<ChainConfig>;
    fn engine(&self) -> Arc<dyn quorum_consensus::Engine>;

    // Quorum
    fn call_time_out(&self) -> Duration;
    /// Go `AccountExtraDataStateGetterByNumber`: the state at a block height, for reading
    /// account extra data (privacy metadata).
    fn account_extra_data_state_getter_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<ApiState, ApiError>;
    fn psmr(&self) -> Arc<dyn PrivateStateMetadataResolver>;
    /// The private state of the default private state (`PrivateStateRepository.DefaultStateMetadata`
    /// of the current block) at the block (`debug_defaultStateRoot`).
    fn default_private_state(&self, number: BlockNumber) -> Result<Rc<StateDb>, ApiError>;
    /// Go `SupportsMultitenancy`: the token of the request and whether multitenancy is enabled.
    fn supports_multitenancy(&self, ctx: &CallContext) -> (Option<Arc<PreAuthenticatedToken>>, bool);
    /// Go `IsPrivacyMarkerTransactionCreationEnabled`.
    fn is_privacy_marker_transaction_creation_enabled(&self) -> bool;
    /// Go `ProxyAPISupport`: `ProxyClient()`, the RPC client of the server node of a QLight
    /// client; `ProxyEnabled()` is `proxy_client().is_some()`.
    fn proxy_client(&self) -> Option<Arc<dyn crate::tx_api::ProxyClient>> {
        None
    }

    /// Go tracers `Backend.StateAtTransaction` followed by `API.traceTx`: re-executes the
    /// transaction `tx_index` of `block` on the state it saw (regenerating up to `reexec`
    /// blocks of history when that state is not available) with `tracer` attached to the EVM,
    /// and returns the execution result.
    fn trace_tx(&self, _ctx: &CallContext, _block: &Block, _tx_index: usize, _tx: &Arc<Transaction>, _reexec: u64, _tracer: quorum_vm::logger::SharedTracer) -> Result<quorum_core::state_transition::ExecutionResult, ApiError> {
        Err(Error::Other("transaction tracing is not available".into()))
    }
}
