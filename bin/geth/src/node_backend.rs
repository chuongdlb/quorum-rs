//! The node's own client: what Go builds with `ethclient.NewClient(stack.Attach())` /
//! `node.AttachWithPSI(psi)` for the extension and permission services.
//!
//! The client calls the node's API callbacks directly (`quorum_ethapi`), in the calling thread,
//! with a call context that carries the private state identifier. It does not go through an RPC
//! connection and does not wait on the node's async runtime, the pool lock or the chain insert
//! lock: the permission model calls it from transaction pool validation, block import and the
//! p2p handshake (see `quorum_permission::PermissionNode::contract_backend`).
//!
//! The mapping of each method to the JSON-RPC method Go's `ethclient` calls:
//!
//! | `ContractBackend`            | `ethclient`                                                   |
//! |------------------------------|---------------------------------------------------------------|
//! | `code_at`                    | `eth_getCode` at the block (latest for `None`)                 |
//! | `call_contract`              | `eth_call` at the block                                        |
//! | `pending_code_at`/`pending_call_contract` | `eth_getCode`/`eth_call` at `pending`             |
//! | `pending_nonce_at`           | `eth_getTransactionCount` at `pending`                         |
//! | `suggest_gas_price`          | `eth_gasPrice`                                                 |
//! | `estimate_gas`               | `eth_estimateGas`                                              |
//! | `send_transaction`           | `eth_sendRawPrivateTransaction` when `PrivateFor` is set, else `eth_sendRawTransaction` |
//! | `distribute_transaction`     | `eth_distributePrivateTransaction`                             |
//! | `prepare_private_transaction`| the private transaction manager's `StoreRaw`                   |
//! | `filter_logs`                | `eth_getLogs`                                                  |
//! | `subscribe_filter_logs`      | `eth_subscribe("logs")`                                        |
//!
//! A `pending` read on a node that has no pending block (not mining yet, raft) is answered from
//! the latest state, as the permission service requires.

use std::sync::Arc;

use quorum_accounts::abi::bind::{BindError, ContractCaller, ContractFilterer, ContractTransactor, PendingContractCaller, PrivateTxArgs};
use quorum_accounts::ethereum::{CallMsg, FilterQuery};
use quorum_accounts::event::Subscription;
use quorum_common::hexutil::{Big, Uint64};
use quorum_common::{Address, Bytes, EncryptedPayloadHash, Hash, U256};
use quorum_ethapi::addrlock::AddrLocker;
use quorum_ethapi::args::{CallArgs, SendRawTxArgs};
use quorum_ethapi::backend::Backend;
use quorum_ethapi::eth_api::{PublicBlockChainApi, PublicEthereumApi};
use quorum_ethapi::filters::{EventSystem, Filter, FilterCriteria, FilterSubscription};
use quorum_ethapi::tx_api::PublicTransactionPoolApi;
use quorum_private::PrivateTransactionManager;
use quorum_rpc::types::{LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER};
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Context};
use quorum_types::{Log, PrivateStateIdentifier, Transaction};

/// The parts shared by all the clients of one node.
pub struct NodeClientShared {
    backend: Arc<dyn Backend>,
    chain_api: PublicBlockChainApi,
    eth_api: PublicEthereumApi,
    tx_api: PublicTransactionPoolApi,
    events: EventSystem,
}

impl NodeClientShared {
    pub fn new(backend: Arc<dyn Backend>) -> Arc<NodeClientShared> {
        Arc::new(NodeClientShared {
            chain_api: PublicBlockChainApi::new(backend.clone()),
            eth_api: PublicEthereumApi::new(backend.clone()),
            tx_api: PublicTransactionPoolApi::new(backend.clone(), Arc::new(AddrLocker::default())),
            events: EventSystem::new(backend.clone()),
            backend,
        })
    }
}

/// `ethclient.Client` attached to the node for one private state (or none).
pub struct NodeBackend {
    shared: Arc<NodeClientShared>,
    psi: Option<PrivateStateIdentifier>,
}

impl NodeBackend {
    /// `ethclient.NewClient(stack.Attach())` is `psi` of `None`; `node.AttachWithPSI(psi)` is `Some`.
    pub fn new(shared: Arc<NodeClientShared>, psi: Option<PrivateStateIdentifier>) -> NodeBackend {
        NodeBackend { shared, psi }
    }

    fn call_ctx(&self, ctx: &Context) -> CallContext {
        CallContext::in_process(ctx.clone(), self.psi.clone())
    }

    fn block_arg(n: Option<&U256>) -> BlockNumberOrHash {
        BlockNumberOrHash::with_number(match n {
            None => LATEST_BLOCK_NUMBER,
            Some(n) => BlockNumber(u64::try_from(*n).map_or(i64::MAX, |v| v as i64)),
        })
    }

    /// Go `toCallArg`.
    fn call_args(msg: &CallMsg) -> CallArgs {
        CallArgs {
            from: Some(msg.from),
            to: msg.to,
            data: if msg.data.is_empty() { None } else { Some(Bytes(msg.data.clone())) },
            value: msg.value.map(Big::from),
            gas: if msg.gas != 0 { Some(Uint64(msg.gas)) } else { None },
            gas_price: msg.gas_price.map(Big::from),
            access_list: None,
        }
    }

    /// Runs `f` against `pending`; a node with no pending block answers from the latest state.
    fn pending_or_latest<T>(&self, f: impl Fn(BlockNumberOrHash) -> Result<T, quorum_rpc::Error>) -> Result<T, BindError> {
        match f(BlockNumberOrHash::with_number(PENDING_BLOCK_NUMBER)) {
            Err(e) if e.to_string().contains("Unable to retrieve the pending state") => f(BlockNumberOrHash::with_number(LATEST_BLOCK_NUMBER)),
            r => r,
        }
        .map_err(|e| BindError::new(e.to_string()))
    }

    fn code(&self, ctx: &Context, addr: &Address, block: BlockNumberOrHash) -> Result<Vec<u8>, quorum_rpc::Error> {
        let cc = self.call_ctx(ctx);
        Ok(self.shared.chain_api.get_code(&cc, *addr, block)?.map(|b| b.0).unwrap_or_default())
    }

    fn call(&self, ctx: &Context, msg: &CallMsg, block: BlockNumberOrHash) -> Result<Vec<u8>, quorum_rpc::Error> {
        let cc = self.call_ctx(ctx);
        self.shared.chain_api.call(&cc, Self::call_args(msg), block, None).map(|b| b.0)
    }

    fn raw(tx: &Transaction) -> Bytes {
        Bytes(tx.marshal_binary())
    }

    fn raw_args(args: &PrivateTxArgs) -> SendRawTxArgs {
        let mut a = SendRawTxArgs::default();
        a.private.private_for = args.private_for.clone();
        a
    }

    /// `ethclient.Client.TransactionInBlock` as the extension service uses it: the transaction at
    /// `index` of the block; for a privacy marker transaction the private transaction it carries
    /// (`GetPrivateTransaction`).
    pub fn transaction_in_block(&self, block_hash: &Hash, index: u64) -> Result<Transaction, String> {
        let cc = self.call_ctx(&Context::background());
        let block = self.shared.backend.block_by_hash(&cc, block_hash).map_err(|e| e.to_string())?.ok_or_else(|| "not found".to_string())?;
        let tx = block.transactions().get(index as usize).ok_or_else(|| "not found".to_string())?.clone();
        if !tx.is_privacy_marker() {
            return Ok((*tx).clone());
        }
        // eth_getPrivateTransactionByHash
        if !quorum_private::is_quorum_privacy_enabled() {
            return Err("PrivateTransactionManager is not enabled".into());
        }
        let psm = self.shared.backend.psmr().resolve_for_user_context(cc.private_state_identifier()).map_err(|e| e.to_string())?;
        match quorum_private::fetch_private_transaction(tx.data())? {
            Some((private, parties, _)) if !self.shared.backend.psmr().not_include_any(&psm, &parties) => Ok(private),
            _ => Err("not found".into()),
        }
    }

    /// `Client.TransactionByHash` is not used by the services here.
    pub fn private_transaction_manager(&self) -> Option<Arc<dyn PrivateTransactionManager>> {
        quorum_private::p()
    }
}

impl ContractCaller for NodeBackend {
    fn code_at(&self, ctx: &Context, contract: &Address, block_number: Option<&U256>) -> Result<Vec<u8>, BindError> {
        self.code(ctx, contract, Self::block_arg(block_number)).map_err(|e| BindError::new(e.to_string()))
    }

    fn call_contract(&self, ctx: &Context, call: &CallMsg, block_number: Option<&U256>) -> Result<Vec<u8>, BindError> {
        self.call(ctx, call, Self::block_arg(block_number)).map_err(|e| BindError::new(e.to_string()))
    }

    fn as_pending(&self) -> Option<&dyn PendingContractCaller> {
        Some(self)
    }
}

impl PendingContractCaller for NodeBackend {
    fn pending_code_at(&self, ctx: &Context, contract: &Address) -> Result<Vec<u8>, BindError> {
        self.pending_or_latest(|b| self.code(ctx, contract, b))
    }

    fn pending_call_contract(&self, ctx: &Context, call: &CallMsg) -> Result<Vec<u8>, BindError> {
        self.pending_or_latest(|b| self.call(ctx, call, b))
    }
}

impl ContractTransactor for NodeBackend {
    fn pending_code_at(&self, ctx: &Context, account: &Address) -> Result<Vec<u8>, BindError> {
        PendingContractCaller::pending_code_at(self, ctx, account)
    }

    fn pending_nonce_at(&self, ctx: &Context, account: &Address) -> Result<u64, BindError> {
        let cc = self.call_ctx(ctx);
        self.pending_or_latest(|b| self.shared.tx_api.get_transaction_count(&cc, *account, b)).map(|n| n.map_or(0, |n| n.0))
    }

    fn suggest_gas_price(&self, ctx: &Context) -> Result<U256, BindError> {
        let cc = self.call_ctx(ctx);
        let price = self.shared.eth_api.gas_price(&cc).map_err(|e| BindError::new(e.to_string()))?;
        Ok(quorum_ethapi::args::big_to_u256(&price))
    }

    fn estimate_gas(&self, ctx: &Context, call: &CallMsg) -> Result<u64, BindError> {
        let cc = self.call_ctx(ctx);
        // the client sends no block: the server's default is the pending block
        self.shared.chain_api.estimate_gas(&cc, Self::call_args(call), None).map(|g| g.0).map_err(|e| BindError::new(e.to_string()))
    }

    fn send_transaction(&self, ctx: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<(), BindError> {
        let cc = self.call_ctx(ctx);
        let raw = Self::raw(tx);
        let r = if args.private_for.is_some() {
            self.shared.tx_api.send_raw_private_transaction(&cc, raw, Self::raw_args(args))
        } else {
            self.shared.tx_api.send_raw_transaction(&cc, raw)
        };
        r.map(|_| ()).map_err(|e| BindError::new(e.to_string()))
    }

    fn prepare_private_transaction(&self, data: &[u8], private_from: &str) -> Result<EncryptedPayloadHash, BindError> {
        let ptm = self.private_transaction_manager().ok_or_else(|| BindError::new("missing private transaction manager client configuration"))?;
        ptm.store_raw(data, private_from).map_err(|e| BindError::new(e.0))
    }

    fn distribute_transaction(&self, ctx: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<String, BindError> {
        let cc = self.call_ctx(ctx);
        self.shared.tx_api.distribute_private_transaction(&cc, Self::raw(tx), Self::raw_args(args)).map_err(|e| BindError::new(e.to_string()))
    }
}

/// `ethclient.toFilterArg`: a missing from block is `0x0`, a missing to block `latest`.
fn criteria(q: &FilterQuery, psi: PrivateStateIdentifier) -> FilterCriteria {
    let n = |v: &U256| u64::try_from(*v).map_or(i64::MAX, |v| v as i64);
    FilterCriteria {
        block_hash: q.block_hash,
        from_block: Some(q.from_block.as_ref().map_or(0, n)),
        to_block: q.to_block.as_ref().map(n),
        addresses: q.addresses.clone(),
        topics: q.topics.clone(),
        psi,
    }
}

struct LogSubscription(FilterSubscription);

impl Subscription for LogSubscription {
    fn unsubscribe(&self) {
        self.0.unsubscribe();
    }
}

impl ContractFilterer for NodeBackend {
    fn filter_logs(&self, ctx: &Context, query: &FilterQuery) -> Result<Vec<Log>, BindError> {
        let cc = self.call_ctx(ctx);
        let b = &*self.shared.backend;
        let psm = b.psmr().resolve_for_user_context(cc.private_state_identifier()).map_err(|e| BindError::new(e.to_string()))?;
        let crit = criteria(query, psm.id.clone());
        let mut filter = match crit.block_hash {
            Some(h) => Filter::new_block(b, h, crit.addresses.clone(), crit.topics.clone(), psm.id.clone()),
            None => {
                let begin = crit.from_block.unwrap_or(0);
                let end = crit.to_block.unwrap_or(LATEST_BLOCK_NUMBER.0);
                Filter::new_range(b, begin, end, crit.addresses.clone(), crit.topics.clone(), psm.id.clone())
            }
        };
        filter.logs(&cc).map_err(|e| BindError::new(e.to_string()))
    }

    fn subscribe_filter_logs(&self, ctx: &Context, query: &FilterQuery, ch: std::sync::mpsc::SyncSender<Log>) -> Result<Arc<dyn Subscription>, BindError> {
        let cc = self.call_ctx(ctx);
        let psm = self.shared.backend.psmr().resolve_for_user_context(cc.private_state_identifier()).map_err(|e| BindError::new(e.to_string()))?;
        let crit = criteria(query, psm.id.clone());
        let sub = self
            .shared
            .events
            .subscribe_logs(
                crit,
                Box::new(move |logs| {
                    for l in logs {
                        // a receiver that is gone ends the delivery
                        if ch.send(l).is_err() {
                            return;
                        }
                    }
                }),
            )
            .map_err(|e| BindError::new(e.to_string()))?;
        Ok(Arc::new(LogSubscription(sub)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_criteria_defaults_like_to_filter_arg() {
        let q = FilterQuery { addresses: vec![Address::default()], ..Default::default() };
        let c = criteria(&q, PrivateStateIdentifier::default_psi());
        assert_eq!(c.from_block, Some(0), "a missing from block is 0x0");
        assert_eq!(c.to_block, None, "a missing to block is latest");
        let q = FilterQuery { from_block: Some(U256::from(7u64)), to_block: Some(U256::from(9u64)), ..Default::default() };
        let c = criteria(&q, PrivateStateIdentifier::default_psi());
        assert_eq!((c.from_block, c.to_block), (Some(7), Some(9)));
    }

    #[test]
    fn call_msg_is_sent_like_to_call_arg() {
        let msg = CallMsg { from: Address::default(), to: None, gas: 0, gas_price: None, value: None, data: vec![], access_list: vec![] };
        let a = NodeBackend::call_args(&msg);
        assert!(a.data.is_none() && a.gas.is_none() && a.gas_price.is_none() && a.value.is_none());
        assert!(a.from.is_some(), "from is always sent");
        let msg = CallMsg { gas: 5, data: vec![1], value: Some(U256::from(3u64)), gas_price: Some(U256::ZERO), ..msg };
        let a = NodeBackend::call_args(&msg);
        assert_eq!(a.gas.map(|g| g.0), Some(5));
        assert!(a.data.is_some() && a.value.is_some() && a.gas_price.is_some());
    }
}
