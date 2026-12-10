//! Port of `accounts/abi/bind/base.go`: the base wrapper that reflects a contract on the
//! network, with Quorum's private transaction support.

use super::backend::*;
use super::BindError;
use crate::abi::{make_topics, parse_topics_into_map, Abi, Argument, Dest, TopicRule, Value};
use crate::ethereum::{CallMsg, FilterQuery};
use crate::event::Subscription;
use num_bigint::BigInt;
use quorum_common::quorum::quorum_privacy_precompile_contract_address;
use quorum_common::{Address, U256};
use quorum_rpc::Context;
use quorum_types::{Log, Transaction};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, TrySendError};
use std::sync::Arc;
use std::time::Duration;

/// Go `SignerFn`: a signer function callback when a contract requires a method to sign the
/// transaction before submission.
pub type SignerFn = Arc<dyn Fn(Address, &Transaction) -> Result<Transaction, BindError> + Send + Sync>;

/// Go `PrivateTxArgs` (Quorum): additional arguments in order to support transaction
/// privacy. `private_for` is `None` for Go's nil slice (JSON `null`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PrivateTxArgs {
    #[serde(rename = "privateFor")]
    pub private_for: Option<Vec<String>>,
}

/// Go `CallOpts`: the collection of options to fine tune a contract call request.
#[derive(Clone, Debug, Default)]
pub struct CallOpts {
    /// Whether to operate on the pending state or the last known one
    pub pending: bool,
    /// Optional the sender address, otherwise the first account is used
    pub from: Address,
    /// Optional the block number on which the call should be performed
    pub block_number: Option<U256>,
    /// Network context to support cancellation and timeouts (`None` = no timeout)
    pub context: Option<Context>,
}

/// Go `TransactOpts`: the collection of authorization data required to create a valid
/// Ethereum transaction.
#[derive(Clone, Default)]
pub struct TransactOpts {
    /// Ethereum account to send the transaction from
    pub from: Address,
    /// Nonce to use for the transaction execution (`None` = use pending state)
    pub nonce: Option<U256>,
    /// Method to use for signing the transaction (mandatory)
    pub signer: Option<SignerFn>,
    /// Funds to transfer along the transaction (`None` = 0 = no funds)
    pub value: Option<U256>,
    /// Gas price to use for the transaction execution (`None` = gas price oracle)
    pub gas_price: Option<U256>,
    /// Gas limit to set for the transaction execution (0 = estimate)
    pub gas_limit: u64,
    /// Network context to support cancellation and timeouts (`None` = no timeout)
    pub context: Option<Context>,
    /// Do all transact steps but do not send the transaction
    pub no_send: bool,

    // Quorum
    /// The public key of the Tessera/Constellation identity to send this tx from.
    pub private_from: String,
    /// The public keys of the Tessera/Constellation identities this tx is intended for
    /// (`None` = a public transaction).
    pub private_for: Option<Vec<String>>,
    pub is_using_privacy_precompile: bool,
}

/// Go `FilterOpts`: options to fine tune filtering for events within a bound contract.
#[derive(Clone, Debug, Default)]
pub struct FilterOpts {
    /// Start of the queried range
    pub start: u64,
    /// End of the range (`None` = latest)
    pub end: Option<u64>,
    pub context: Option<Context>,
}

/// Go `WatchOpts`: options to fine tune subscribing for events within a bound contract.
#[derive(Clone, Debug, Default)]
pub struct WatchOpts {
    /// Start of the queried range (`None` = latest)
    pub start: Option<u64>,
    pub context: Option<Context>,
}

/// Go `BoundContract`: the base wrapper object that reflects a contract on the Ethereum
/// network. The caller, transactor and filterer may each be absent (Go nil interfaces).
pub struct BoundContract {
    address: Address,
    abi: Abi,
    caller: Option<Arc<dyn ContractCaller>>,
    transactor: Option<Arc<dyn ContractTransactor>>,
    filterer: Option<Arc<dyn ContractFilterer>>,
}

/// Go `ensureContext`.
fn ensure_context(ctx: &Option<Context>) -> Context {
    ctx.clone().unwrap_or_else(Context::background)
}

fn abi_err(e: crate::abi::AbiError) -> BindError {
    BindError(e.0)
}

impl BoundContract {
    /// Go `NewBoundContract`.
    pub fn new(
        address: Address,
        abi: Abi,
        caller: Option<Arc<dyn ContractCaller>>,
        transactor: Option<Arc<dyn ContractTransactor>>,
        filterer: Option<Arc<dyn ContractFilterer>>,
    ) -> BoundContract {
        BoundContract { address, abi, caller, transactor, filterer }
    }

    pub fn address(&self) -> Address {
        self.address
    }

    pub fn abi(&self) -> &Abi {
        &self.abi
    }

    fn caller(&self) -> &Arc<dyn ContractCaller> {
        self.caller.as_ref().expect("bound contract has no caller (nil interface dereference in Go)")
    }

    fn transactor(&self) -> &Arc<dyn ContractTransactor> {
        self.transactor.as_ref().expect("bound contract has no transactor (nil interface dereference in Go)")
    }

    fn filterer(&self) -> &Arc<dyn ContractFilterer> {
        self.filterer.as_ref().expect("bound contract has no filterer (nil interface dereference in Go)")
    }

    /// The shared part of Go `Call`: pack, call, and the "no code" check; returns the output.
    fn call_output(&self, opts: Option<&CallOpts>, method: &str, params: &[Value]) -> Result<Vec<u8>, BindError> {
        let default_opts = CallOpts::default();
        // Don't crash on a lazy user
        let opts = opts.unwrap_or(&default_opts);
        // Pack the input, call and unpack the results
        let input = self.abi.pack(method, params).map_err(abi_err)?;
        let msg = CallMsg { from: opts.from, to: Some(self.address), data: input, ..Default::default() };
        let ctx = ensure_context(&opts.context);
        let output;
        if opts.pending {
            let pb = self.caller().as_pending().ok_or_else(|| BindError(super::ERR_NO_PENDING_STATE.into()))?;
            output = pb.pending_call_contract(&ctx, &msg)?;
            if output.is_empty() {
                // Make sure we have a contract to operate on, and bail out otherwise.
                let code = pb.pending_code_at(&ctx, &self.address)?;
                if code.is_empty() {
                    return Err(BindError(super::ERR_NO_CODE.into()));
                }
            }
        } else {
            output = self.caller().call_contract(&ctx, &msg, opts.block_number.as_ref())?;
            if output.is_empty() {
                // Make sure we have a contract to operate on, and bail out otherwise.
                let code = self.caller().code_at(&ctx, &self.address, opts.block_number.as_ref())?;
                if code.is_empty() {
                    return Err(BindError(super::ERR_NO_CODE.into()));
                }
            }
        }
        Ok(output)
    }

    /// Go `Call` with an empty `results`: invokes the (constant) contract method with params
    /// as input values and returns the unpacked outputs. Like Go, a failed unpack returns the
    /// error and leaves `results` as whatever `Unpack` produced.
    pub fn call(&self, opts: Option<&CallOpts>, method: &str, params: &[Value]) -> Result<Vec<Value>, BindError> {
        let output = self.call_output(opts, method, params)?;
        self.abi.unpack(method, &output).map_err(abi_err)
    }

    /// Go `Call` with a non-empty `results`: unpacks into `results[0]`
    /// (`UnpackIntoInterface`), which may be a struct or a single value.
    pub fn call_into(&self, opts: Option<&CallOpts>, out: &mut Dest, method: &str, params: &[Value]) -> Result<(), BindError> {
        let output = self.call_output(opts, method, params)?;
        self.abi.unpack_into_interface(out, method, &output).map_err(abi_err)
    }

    /// Go `Transact`: invokes the (paid) contract method with params as input values.
    pub fn transact_method(&self, opts: &mut TransactOpts, method: &str, params: &[Value]) -> Result<Transaction, BindError> {
        // Otherwise pack up the parameters and invoke the contract
        let input = self.abi.pack(method, params).map_err(abi_err)?;
        self.transact(opts, Some(&self.address), input)
    }

    /// Go `RawTransact`: initiates a transaction with the given raw calldata as the input.
    pub fn raw_transact(&self, opts: &mut TransactOpts, calldata: Vec<u8>) -> Result<Transaction, BindError> {
        self.transact(opts, Some(&self.address), calldata)
    }

    /// Go `Transfer`: initiates a plain transaction to move funds to the contract.
    pub fn transfer(&self, opts: &mut TransactOpts) -> Result<Transaction, BindError> {
        self.transact(opts, Some(&self.address), vec![])
    }

    /// Go `transact`: executes an actual transaction invocation, first deriving any missing
    /// authorization fields, and then scheduling the transaction for execution. `opts` is
    /// mutable because Go clears `opts.PrivateFor` when a privacy marker transaction is used.
    pub fn transact(&self, opts: &mut TransactOpts, contract: Option<&Address>, input: Vec<u8>) -> Result<Transaction, BindError> {
        // Ensure a valid value field and resolve the account nonce
        let value = opts.value.unwrap_or(U256::ZERO);
        let nonce: u64 = match &opts.nonce {
            None => self
                .transactor()
                .pending_nonce_at(&ensure_context(&opts.context), &opts.from)
                .map_err(|e| BindError(format!("failed to retrieve account nonce: {}", e)))?,
            // big.Int.Uint64: the low 64 bits
            Some(n) => n.as_limbs()[0],
        };
        // Figure out the gas allowance and gas price values
        let gas_price = match opts.gas_price {
            Some(p) => p,
            None => self
                .transactor()
                .suggest_gas_price(&ensure_context(&opts.context))
                .map_err(|e| BindError(format!("failed to suggest gas price: {}", e)))?,
        };
        let mut gas_limit = opts.gas_limit;
        if gas_limit == 0 {
            // Gas estimation cannot succeed without code for method invocations
            if contract.is_some() {
                let code = self.transactor().pending_code_at(&ensure_context(&opts.context), &self.address)?;
                if code.is_empty() {
                    return Err(BindError(super::ERR_NO_CODE.into()));
                }
            }
            // If the contract surely has code (or code is not needed), estimate the transaction
            let msg = CallMsg { from: opts.from, to: contract.copied(), gas_price: Some(gas_price), value: Some(value), data: input.clone(), ..Default::default() };
            gas_limit = self
                .transactor()
                .estimate_gas(&ensure_context(&opts.context), &msg)
                .map_err(|e| BindError(format!("failed to estimate gas needed: {}", e)))?;
        }
        // Create the transaction, sign it and schedule it for execution
        let mut raw_tx = match contract {
            None => Transaction::new_contract_creation(nonce, value, gas_limit, gas_price, input),
            Some(_) => Transaction::new_transaction(nonce, self.address, value, gas_limit, gas_price, input),
        };

        // Quorum
        // If this transaction is private, we need to substitute the data payload with the
        // hash of the transaction from tessera/constellation.
        if let Some(private_for) = opts.private_for.clone() {
            let hash = self.transactor().prepare_private_transaction(raw_tx.data(), &opts.private_from)?;
            let payload = hash.bytes().to_vec();
            raw_tx = self.create_private_transaction(&raw_tx, payload);

            if opts.is_using_privacy_precompile {
                // Go ignores the error here (`rawTx, _ = ...`) and then dereferences a nil
                // transaction; the error is returned instead.
                raw_tx = self.create_marker_tx(opts, &raw_tx, &PrivateTxArgs { private_for: Some(private_for) })?;
                opts.private_for = None;
            }
        }

        // Choose signer to sign transaction
        let signer = opts.signer.clone().ok_or_else(|| BindError::new("no signer to authorize the transaction with"))?;
        let signed_tx = signer(opts.from, &raw_tx)?;
        if opts.no_send {
            return Ok(signed_tx);
        }
        self.transactor().send_transaction(&ensure_context(&opts.context), &signed_tx, &PrivateTxArgs { private_for: opts.private_for.clone() })?;
        Ok(signed_tx)
    }

    /// Go `FilterLogs`: filters contract logs for past blocks, returning the channel and the
    /// subscription to construct a strongly typed bound iterator on top of them.
    pub fn filter_logs(&self, opts: Option<&FilterOpts>, name: &str, query: &[Vec<TopicRule>]) -> Result<(Receiver<Log>, Arc<dyn Subscription>), BindError> {
        let default_opts = FilterOpts::default();
        // Don't crash on a lazy user
        let opts = opts.unwrap_or(&default_opts);
        // Append the event selector to the query parameters and construct the topic set
        let topics = self.topic_query(name, query)?;
        // Start the background filtering
        let (tx, rx) = sync_channel::<Log>(128);
        let config = FilterQuery {
            addresses: vec![self.address],
            topics,
            from_block: Some(U256::from(opts.start)),
            to_block: opts.end.map(U256::from),
            ..Default::default()
        };
        let buff = self.filterer().filter_logs(&ensure_context(&opts.context), &config)?;
        let quit = Arc::new(AtomicBool::new(false));
        let quit2 = quit.clone();
        std::thread::spawn(move || {
            for log in buff {
                let mut log = Some(log);
                while let Some(l) = log.take() {
                    if quit2.load(Ordering::SeqCst) {
                        return;
                    }
                    match tx.try_send(l) {
                        Ok(()) => {}
                        Err(TrySendError::Full(l)) => {
                            log = Some(l);
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                }
            }
        });
        Ok((rx, Arc::new(QuitSubscription(quit))))
    }

    /// Go `WatchLogs`: subscribes to contract logs for future blocks.
    pub fn watch_logs(&self, opts: Option<&WatchOpts>, name: &str, query: &[Vec<TopicRule>]) -> Result<(Receiver<Log>, Arc<dyn Subscription>), BindError> {
        let default_opts = WatchOpts::default();
        let opts = opts.unwrap_or(&default_opts);
        let topics = self.topic_query(name, query)?;
        let (tx, rx) = sync_channel::<Log>(128);
        let config = FilterQuery { addresses: vec![self.address], topics, from_block: opts.start.map(U256::from), ..Default::default() };
        let sub = self.filterer().subscribe_filter_logs(&ensure_context(&opts.context), &config, tx)?;
        Ok((rx, sub))
    }

    fn topic_query(&self, name: &str, query: &[Vec<TopicRule>]) -> Result<Vec<Vec<quorum_common::Hash>>, BindError> {
        // `c.abi.Events[name].ID` is the zero hash for an unknown event
        let id = self.abi.events.get(name).map(|e| e.id).unwrap_or_default();
        let mut q = vec![vec![TopicRule::Hash(id)]];
        q.extend_from_slice(query);
        make_topics(&q).map_err(abi_err)
    }

    fn indexed_inputs(&self, event: &str) -> Vec<Argument> {
        self.abi.events.get(event).map(|e| e.inputs.iter().filter(|a| a.indexed).cloned().collect()).unwrap_or_default()
    }

    /// Go `UnpackLog`: unpacks a retrieved log into the provided output structure. Go's
    /// `ParseTopics` panics when the struct lacks a field for an indexed argument; that is an
    /// error here.
    pub fn unpack_log(&self, out: &mut Dest, event: &str, log: &Log) -> Result<(), BindError> {
        if !log.data.is_empty() {
            self.abi.unpack_into_interface(out, event, &log.data).map_err(abi_err)?;
        }
        let indexed = self.indexed_inputs(event);
        let parsed = crate::abi::parse_topics(&indexed, &log.topics[1..]).map_err(abi_err)?;
        match out {
            Dest::Struct(fields) => {
                for (name, v) in parsed {
                    match fields.iter_mut().find(|(f, _)| f.name == name) {
                        Some((_, slot)) => *slot = Some(v),
                        None => return Err(BindError(format!("abi: field {} can't be found in the given value", name))),
                    }
                }
                Ok(())
            }
            _ => Err(BindError::new("abi: ParseTopics needs a struct destination")),
        }
    }

    /// Go `UnpackLogIntoMap`: unpacks a retrieved log into the provided map.
    pub fn unpack_log_into_map(&self, out: &mut BTreeMap<String, Value>, event: &str, log: &Log) -> Result<(), BindError> {
        if !log.data.is_empty() {
            self.abi.unpack_into_map(out, event, &log.data).map_err(abi_err)?;
        }
        let indexed = self.indexed_inputs(event);
        parse_topics_into_map(out, &indexed, &log.topics[1..]).map_err(abi_err)
    }

    /// Quorum: `createPrivateTransaction` replaces the payload of private transaction to the
    /// hash from Tessera/Constellation.
    fn create_private_transaction(&self, tx: &Transaction, payload: Vec<u8>) -> Transaction {
        let mut private_tx = match tx.to() {
            None => Transaction::new_contract_creation(tx.nonce(), tx.value(), tx.gas(), tx.gas_price(), payload),
            Some(_) => Transaction::new_transaction(tx.nonce(), self.address, tx.value(), tx.gas(), tx.gas_price(), payload),
        };
        private_tx.set_private();
        private_tx
    }

    /// Quorum: `createMarkerTx` creates a new public privacy marker transaction for the given
    /// private tx, distributing tx to the specified privateFor recipients.
    fn create_marker_tx(&self, opts: &TransactOpts, tx: &Transaction, args: &PrivateTxArgs) -> Result<Transaction, BindError> {
        // Choose signer to sign transaction
        let signer = opts.signer.clone().ok_or_else(|| BindError::new("no signer to authorize the transaction with"))?;
        let signed_tx = signer(opts.from, tx)?;

        let hash = self.transactor().distribute_transaction(&ensure_context(&opts.context), &signed_tx, args)?;

        // Note: using isHomestead and isEIP2028 set to true, which may give a slightly higher
        // gas value (but avoids making an API call to get the block number)
        let data = quorum_common::bytes::from_hex(&hash);
        let intrinsic_gas = quorum_core::state_transition::intrinsic_gas(&data, &tx.access_list(), false, true, true).map_err(|e| BindError(e.to_string()))?;

        Ok(Transaction::new_transaction(signed_tx.nonce(), quorum_privacy_precompile_contract_address(), tx.value(), intrinsic_gas, tx.gas_price(), data))
    }
}

/// Go `DeployContract`: deploys a contract onto the Ethereum blockchain and binds the
/// deployment address with a wrapper.
pub fn deploy_contract(
    opts: &mut TransactOpts,
    abi: Abi,
    bytecode: &[u8],
    backend: Arc<dyn ContractBackend>,
    params: &[Value],
) -> Result<(Address, Transaction, BoundContract), BindError> {
    // Otherwise try to deploy the contract
    let mut c = BoundContract::new(Address::default(), abi, Some(backend.clone()), Some(backend.clone()), Some(backend));
    let input = c.abi.pack("", params).map_err(abi_err)?;
    let mut data = bytecode.to_vec();
    data.extend(input);
    let tx = c.transact(opts, None, data)?;
    c.address = quorum_crypto::create_address(opts.from, tx.nonce());
    Ok((c.address, tx, c))
}

struct QuitSubscription(Arc<AtomicBool>);

impl Subscription for QuitSubscription {
    fn unsubscribe(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[allow(dead_code)]
fn _unused(_: BigInt) {}
