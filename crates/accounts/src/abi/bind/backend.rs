//! Port of `accounts/abi/bind/backend.go`. The Go `context.Context` argument is kept as
//! [`Context`] (the rpc crate's cancellation/deadline context); calls block.

use super::base::PrivateTxArgs;
use super::BindError;
use crate::ethereum::{CallMsg, FilterQuery};
use crate::event::Subscription;
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_rpc::Context;
use quorum_types::{Log, Receipt, Transaction};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// Go `ContractCaller`: the read interface a bound contract needs. Go discovers
/// [`PendingContractCaller`] with a type assertion; here a caller opts in by overriding
/// [`ContractCaller::as_pending`].
pub trait ContractCaller: Send + Sync {
    /// Go `CodeAt`: `block_number` of `None` means the latest block.
    fn code_at(&self, ctx: &Context, contract: &Address, block_number: Option<&U256>) -> Result<Vec<u8>, BindError>;
    /// Go `CallContract`.
    fn call_contract(&self, ctx: &Context, call: &CallMsg, block_number: Option<&U256>) -> Result<Vec<u8>, BindError>;
    /// Go `c.caller.(PendingContractCaller)`.
    fn as_pending(&self) -> Option<&dyn PendingContractCaller> {
        None
    }
}

/// Go `PendingContractCaller`: reads against the pending state.
pub trait PendingContractCaller {
    fn pending_code_at(&self, ctx: &Context, contract: &Address) -> Result<Vec<u8>, BindError>;
    fn pending_call_contract(&self, ctx: &Context, call: &CallMsg) -> Result<Vec<u8>, BindError>;
}

/// Go `ContractTransactor` (with the Quorum private transaction methods).
pub trait ContractTransactor: Send + Sync {
    fn pending_code_at(&self, ctx: &Context, account: &Address) -> Result<Vec<u8>, BindError>;
    fn pending_nonce_at(&self, ctx: &Context, account: &Address) -> Result<u64, BindError>;
    fn suggest_gas_price(&self, ctx: &Context) -> Result<U256, BindError>;
    fn estimate_gas(&self, ctx: &Context, call: &CallMsg) -> Result<u64, BindError>;
    fn send_transaction(&self, ctx: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<(), BindError>;
    /// Quorum.
    fn prepare_private_transaction(&self, data: &[u8], private_from: &str) -> Result<EncryptedPayloadHash, BindError>;
    /// Quorum.
    fn distribute_transaction(&self, ctx: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<String, BindError>;
}

/// Go `ContractFilterer`.
pub trait ContractFilterer: Send + Sync {
    fn filter_logs(&self, ctx: &Context, query: &FilterQuery) -> Result<Vec<Log>, BindError>;
    fn subscribe_filter_logs(&self, ctx: &Context, query: &FilterQuery, ch: SyncSender<Log>) -> Result<Arc<dyn Subscription>, BindError>;
}

/// Go `DeployBackend`: the methods needed to wait for and check a contract deployment.
pub trait DeployBackend: Send + Sync {
    /// Go `TransactionReceipt`: `Ok(None)` is Go's `(nil, nil)`; Go's `(nil, err)` is `Err`.
    fn transaction_receipt(&self, ctx: &Context, tx_hash: &Hash) -> Result<Option<Receipt>, BindError>;
    fn code_at(&self, ctx: &Context, account: &Address, block_number: Option<&U256>) -> Result<Vec<u8>, BindError>;
}

/// Go `ContractBackend`: the caller, transactor and filterer combined.
pub trait ContractBackend: ContractCaller + ContractTransactor + ContractFilterer {}

impl<T: ContractCaller + ContractTransactor + ContractFilterer> ContractBackend for T {}
