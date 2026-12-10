//! `PublicTransactionPoolAPI` of `internal/ethapi/api.go` (the transaction methods of the
//! `eth` namespace, including the Quorum private transaction methods), the helpers
//! `SubmitTransaction`, `checkAndHandlePrivateTransaction`, `createPrivacyMarkerTransaction` and
//! `proxy_api.go`.

use crate::addrlock::AddrLocker;
use crate::args::*;
use crate::backend::{ApiError, ApiState, Backend};
use crate::eth_api::{err, go_hex_decode, PublicBlockChainApi};
use crate::marshal::*;
use quorum_accounts::Account;
use quorum_common::hexutil::{self, Big, Uint, Uint64};
use quorum_common::{Address, Bytes, EncryptedPayloadHash, EncryptedPayloadHashes, Hash, U256};
use quorum_core::state_transition::ExecutionResult;
use quorum_private::engine::ExtraMetadata;
use quorum_rpc::types::LATEST_BLOCK_NUMBER;
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Error, Service};
use quorum_types::{Signer, Transaction};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;

/// `TransactionType`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionType {
    FillTransaction = 1,
    RawTransaction,
    NormalTransaction,
}

/// `newRevertError`
pub fn new_revert_error(result: &ExecutionResult) -> ApiError {
    let revert = result.revert().unwrap_or_default();
    let message = match quorum_accounts::abi::unpack_revert(&revert) {
        Ok(reason) => format!("execution reverted: {}", reason),
        Err(_) => "execution reverted".to_string(),
    };
    revert_error(message, &revert)
}

/// `revertError`: an API error that encompasses an EVM revertal with JSON error code 3 and a
/// binary data blob (the hex encoded revert reason).
pub fn revert_error(message: String, revert: &[u8]) -> ApiError {
    Error::Rpc(quorum_rpc::JsonError { code: 3, message, data: Some(Value::String(hexutil::encode(revert))) })
}

/// `checkTxFee` is an internal function used to check whether the fee of the given transaction
/// is _reasonable_(under the cap).
pub fn check_tx_fee(gas_price: &U256, gas: u64, cap: f64) -> Result<(), ApiError> {
    // Short circuit if there is no cap for transaction fee at all.
    if cap == 0.0 {
        return Ok(());
    }
    // gasPrice * gas / 1e18 as a big.Float (precision 64 mantissa bits for SetInt of a big
    // integer is the bit length, quotient has the max of the operands' precision)
    let fee = num_bigint::BigUint::from_bytes_be(&gas_price.to_be_bytes::<32>()) * num_bigint::BigUint::from(gas);
    let fee_f = big_ratio_to_f64(&fee, &num_bigint::BigUint::from(1_000_000_000_000_000_000u64));
    if fee_f > cap {
        return Err(err(format!("tx fee ({} ether) exceeds the configured cap ({} ether)", go_f2(fee_f), go_f2(cap))));
    }
    Ok(())
}

fn big_ratio_to_f64(n: &num_bigint::BigUint, d: &num_bigint::BigUint) -> f64 {
    use num_traits::ToPrimitive;
    // exact integer part plus the fraction, adequate for the 2-decimal text and the cap compare
    let q = n / d;
    let r = n % d;
    q.to_f64().unwrap_or(f64::INFINITY) + r.to_f64().unwrap_or(0.0) / d.to_f64().unwrap_or(1.0)
}

/// `%.2f`
fn go_f2(f: f64) -> String {
    format!("{:.2}", f)
}

/// `setDefaults` fills in default values for unspecified tx fields.
pub fn set_defaults(ctx: &CallContext, b: &dyn Backend, args: &mut SendTxArgs) -> Result<(), ApiError> {
    if args.gas_price.is_none() {
        let price = b.suggest_price(ctx)?;
        args.gas_price = Some(Big::from(price));
    }
    if args.value.is_none() {
        args.value = Some(Big::from(U256::ZERO));
    }
    if args.nonce.is_none() {
        let nonce = b.get_pool_nonce(ctx, &args.from)?;
        args.nonce = Some(Uint64(nonce));
    }
    if let (Some(d), Some(i)) = (&args.data, &args.input) {
        if d.0 != i.0 {
            return Err(err(r#"both "data" and "input" are set and not equal. Please use "input" to pass transaction call data"#));
        }
    }
    if args.to.is_none() {
        // Contract creation
        let input: &[u8] = match (&args.data, &args.input) {
            (Some(d), _) => &d.0,
            (None, Some(i)) => &i.0,
            _ => &[],
        };
        if input.is_empty() {
            return Err(err("contract creation without any data provided"));
        }
    }
    // Estimate the gas usage if necessary.
    if args.gas.is_none() {
        // For backwards-compatibility reason, we try both input and data but input is
        // preferred.
        let input = args.input.clone().or_else(|| args.data.clone());
        let call_args = CallArgs {
            from: Some(args.from),
            to: args.to,
            gas: None,
            gas_price: args.gas_price.clone(),
            value: args.value.clone(),
            data: input,
            access_list: args.access_list.clone(),
        };
        let pending = BlockNumberOrHash::with_number(quorum_rpc::types::PENDING_BLOCK_NUMBER);
        let estimated = PublicBlockChainApi::do_estimate_gas(ctx, b, call_args, &pending, b.rpc_gas_cap())?;
        args.gas = Some(Uint64(estimated));
        log::trace!("Estimate gas usage automatically gas={}", estimated);
    }
    if args.chain_id.is_none() {
        // `(*hexutil.Big)(b.ChainConfig().ChainID)`: nil stays nil
        args.chain_id = b.chain_config().chain_id.map(Big::from);
    }

    // Quorum
    if args.private.private_tx_type.is_empty() {
        args.private.private_tx_type = "restricted".into();
    }
    set_default_private_from(ctx, b, &mut args.private)
    // End Quorum
}

/// `SetDefaultPrivateFrom`
pub fn set_default_private_from(ctx: &CallContext, b: &dyn Backend, args: &mut PrivateTxArgs) -> Result<(), ApiError> {
    if args.private_for.is_some() && args.private_from.is_empty() && b.chain_config().is_mps {
        let psm = b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        // Go indexes `psm.Addresses[0]` (an empty list panics)
        args.private_from = psm.addresses[0].clone();
    }
    Ok(())
}

/// `SetRawTransactionPrivateFrom`
pub fn set_raw_transaction_private_from(ctx: &CallContext, b: &dyn Backend, args: &mut PrivateTxArgs, tx: &Transaction) -> Result<(), ApiError> {
    if args.private_for.is_some() && b.chain_config().is_mps {
        let hash = quorum_common::bytes_to_encrypted_payload_hash(tx.data());
        let ptm = ptm()?;
        let (_, retrieved_private_from, _) = ptm.receive_raw(&hash).map_err(|e| err(e.to_string()))?;
        if args.private_from.is_empty() {
            args.private_from = retrieved_private_from.clone();
        }
        if args.private_from != retrieved_private_from {
            return Err(err(format!(
                "The PrivateFrom address retrieved from the privacy manager does not match private PrivateFrom ({}) specified in transaction arguments.",
                args.private_from
            )));
        }
        let psm = b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        if psm.not_include_any(std::slice::from_ref(&args.private_from)) {
            return Err(err(format!("The PrivateFrom address does not match the specified private state ({})", psm.id)));
        }
    }
    Ok(())
}

/// Go dereferences the global `private.P` (a nil manager panics).
fn ptm() -> Result<Arc<dyn quorum_private::PrivateTransactionManager>, ApiError> {
    Ok(quorum_private::p().expect("private.P is nil"))
}

/// `toTransaction` converts the arguments to a transaction. This assumes that `setDefaults`
/// has been called.
pub fn to_transaction(args: &SendTxArgs) -> Transaction {
    let input = args.input.as_ref().or(args.data.as_ref()).map(|b| b.0.clone()).unwrap_or_default();
    let nonce = args.nonce.expect("nonce").0;
    let gas = args.gas.expect("gas").0;
    let gas_price = big_to_u256(args.gas_price.as_ref().expect("gas price"));
    let value = big_to_u256(args.value.as_ref().expect("value"));
    match &args.access_list {
        None => Transaction::new(quorum_types::LegacyTx { nonce, gas_price, gas, to: args.to, value, data: input, ..Default::default() }),
        Some(al) => Transaction::new(quorum_types::AccessListTx {
            chain_id: args.chain_id.as_ref().map(big_to_u256).unwrap_or_default(),
            nonce,
            gas_price,
            gas,
            to: args.to,
            value,
            data: input,
            access_list: al.0.clone(),
            ..Default::default()
        }),
    }
}

/// `PrivacyMetadataWithMandatoryRecipients`
#[derive(Serialize)]
pub struct PrivacyMetadataWithMandatoryRecipients {
    #[serde(rename = "creationTxHash")]
    pub creation_tx_hash: quorum_common::EncryptedPayloadHash,
    #[serde(rename = "privacyFlag", serialize_with = "crate::args::ser_flag")]
    pub privacy_flag: quorum_types::PrivacyFlagType,
    #[serde(rename = "mandatoryFor", skip_serializing_if = "Vec::is_empty")]
    pub mandatory_recipients: Vec<String>,
}

/// `PublicTransactionPoolAPI` exposes methods for the RPC interface
#[derive(Clone)]
pub struct PublicTransactionPoolApi {
    b: Arc<dyn Backend>,
    nonce_lock: Arc<AddrLocker>,
    signer: Arc<dyn Signer>,
    /// `PublicTransactionPoolProxyAPI`: the QLight client the signing calls are forwarded to
    proxy: Option<Arc<dyn ProxyClient>>,
}

/// The result of a proxied `eth_fillTransaction` / `eth_signTransaction`: Go decodes the JSON into a
/// `SignTransactionResult`; here the transaction is read from the `raw` field.
pub fn sign_result_of(v: Value) -> Result<SignTransactionResult, ApiError> {
    let raw = v.get("raw").and_then(|r| r.as_str()).ok_or_else(|| err("proxy: missing raw transaction in the result"))?;
    let raw = hexutil::decode(raw).map_err(|e| err(e.to_string()))?;
    let tx = Transaction::unmarshal_binary(&raw).map_err(|e| err(e.to_string()))?;
    Ok(SignTransactionResult { raw: Bytes(raw), tx })
}

/// The `rpc.Client` of `ProxyAPISupport.ProxyClient()`.
pub trait ProxyClient: Send + Sync {
    /// `CallContext(ctx, &result, method, args)`; the result is the raw JSON answer.
    fn call(&self, method: &str, args: Vec<Value>) -> Result<Value, ApiError>;
}

impl PublicTransactionPoolApi {
    pub fn new(b: Arc<dyn Backend>, nonce_lock: Arc<AddrLocker>) -> PublicTransactionPoolApi {
        // The signer used by the API should always be the 'latest' known one because we
        // expect signers to be backwards-compatible with old transactions.
        let signer: Arc<dyn Signer> = Arc::from(quorum_types::latest_signer(&b.chain_config()));
        PublicTransactionPoolApi { b, nonce_lock, signer, proxy: None }
    }

    /// `NewPublicTransactionPoolProxyAPI`: with a proxy client (`ProxyEnabled()`), the
    /// transaction sending methods are forwarded to it.
    pub fn new_proxy(b: Arc<dyn Backend>, nonce_lock: Arc<AddrLocker>, proxy: Option<Arc<dyn ProxyClient>>) -> PublicTransactionPoolApi {
        let mut a = PublicTransactionPoolApi::new(b, nonce_lock);
        a.proxy = proxy;
        a
    }

    fn block_by_number(&self, ctx: &CallContext, n: BlockNumber) -> Option<Arc<quorum_types::Block>> {
        self.b.block_by_number(ctx, n).ok().flatten()
    }

    fn block_by_hash(&self, ctx: &CallContext, h: &Hash) -> Option<Arc<quorum_types::Block>> {
        self.b.block_by_hash(ctx, h).ok().flatten()
    }

    pub fn get_block_transaction_count_by_number(&self, ctx: &CallContext, n: BlockNumber) -> Option<Uint> {
        self.block_by_number(ctx, n).map(|b| Uint(b.transactions().len()))
    }

    pub fn get_block_transaction_count_by_hash(&self, ctx: &CallContext, h: Hash) -> Option<Uint> {
        self.block_by_hash(ctx, &h).map(|b| Uint(b.transactions().len()))
    }

    pub fn get_transaction_by_block_number_and_index(&self, ctx: &CallContext, n: BlockNumber, i: Uint) -> Option<RpcTransaction> {
        self.block_by_number(ctx, n).and_then(|b| new_rpc_transaction_from_block_index(&b, i.0 as u64))
    }

    pub fn get_transaction_by_block_hash_and_index(&self, ctx: &CallContext, h: Hash, i: Uint) -> Option<RpcTransaction> {
        self.block_by_hash(ctx, &h).and_then(|b| new_rpc_transaction_from_block_index(&b, i.0 as u64))
    }

    pub fn get_raw_transaction_by_block_number_and_index(&self, ctx: &CallContext, n: BlockNumber, i: Uint) -> Option<Bytes> {
        self.block_by_number(ctx, n).and_then(|b| new_rpc_raw_transaction_from_block_index(&b, i.0 as u64)).map(Bytes)
    }

    pub fn get_raw_transaction_by_block_hash_and_index(&self, ctx: &CallContext, h: Hash, i: Uint) -> Option<Bytes> {
        self.block_by_hash(ctx, &h).and_then(|b| new_rpc_raw_transaction_from_block_index(&b, i.0 as u64)).map(Bytes)
    }

    /// `GetTransactionCount` returns the number of transactions the given address has sent for
    /// the given block number
    pub fn get_transaction_count(&self, ctx: &CallContext, address: Address, b: BlockNumberOrHash) -> Result<Option<Uint64>, ApiError> {
        // Ask transaction pool for the nonce which includes pending transactions
        if let (n, true) = b.number() {
            if n == quorum_rpc::types::PENDING_BLOCK_NUMBER {
                return self.b.get_pool_nonce(ctx, &address).map(|n| Some(Uint64(n)));
            }
        }
        // Resolve block number and use its state to ask for the nonce
        let Some((state, _)) = self.b.state_and_header_by_number_or_hash(ctx, &b)? else { return Ok(None) };
        let nonce = state.get_nonce(&address);
        match state.error() {
            Some(e) => Err(err(e)),
            None => Ok(Some(Uint64(nonce))),
        }
    }

    /// `GetContractPrivacyMetadata` (Quorum)
    pub fn get_contract_privacy_metadata(&self, ctx: &CallContext, address: Address) -> Result<Option<PrivacyMetadataWithMandatoryRecipients>, ApiError> {
        let Some((state, _)) = self.b.state_and_header_by_number(ctx, LATEST_BLOCK_NUMBER)? else { return Ok(None) };
        let pm = match state.get_privacy_metadata(&address) {
            Ok(Some(pm)) => pm,
            Ok(None) => return Ok(None),
            Err(e) => return Err(err(e)),
        };
        let mut mandatory = Vec::new();
        if pm.privacy_flag == quorum_types::PRIVACY_FLAG_MANDATORY_RECIPIENTS {
            let m = ptm()?.get_mandatory(&pm.creation_tx_hash).map_err(|e| err(e.to_string()))?;
            if m.is_empty() {
                return Ok(None);
            }
            mandatory = m;
        }
        Ok(Some(PrivacyMetadataWithMandatoryRecipients { creation_tx_hash: pm.creation_tx_hash.clone(), privacy_flag: pm.privacy_flag, mandatory_recipients: mandatory }))
    }

    /// `GetTransactionByHash` returns the transaction for the given hash
    pub fn get_transaction_by_hash(&self, ctx: &CallContext, hash: Hash) -> Result<Option<RpcTransaction>, ApiError> {
        // Try to return an already finalized transaction
        if let Some((tx, block_hash, block_number, index)) = self.b.get_transaction(ctx, &hash)? {
            return Ok(Some(new_rpc_transaction(&tx, block_hash, block_number, index)));
        }
        // No finalized transaction, try to retrieve it from the pool
        if let Some(tx) = self.b.get_pool_transaction(&hash) {
            return Ok(Some(new_rpc_pending_transaction(&tx)));
        }
        // Transaction unknown, return as such
        Ok(None)
    }

    /// `GetRawTransactionByHash` returns the bytes of the transaction for the given hash.
    pub fn get_raw_transaction_by_hash(&self, ctx: &CallContext, hash: Hash) -> Result<Option<Bytes>, ApiError> {
        // Retrieve a finalized transaction, or a pooled otherwise
        let tx = match self.b.get_transaction(ctx, &hash)? {
            Some((tx, ..)) => tx,
            None => match self.b.get_pool_transaction(&hash) {
                Some(tx) => tx,
                // Transaction not found anywhere, abort
                None => return Ok(None),
            },
        };
        // Serialize to RLP and return
        Ok(Some(Bytes(tx.marshal_binary())))
    }

    /// `GetTransactionReceipt` returns the transaction receipt for the given transaction hash.
    pub fn get_transaction_receipt(&self, ctx: &CallContext, hash: Hash) -> Result<Option<Fields>, ApiError> {
        let (tx, block_hash, block_number, index) = match self.b.get_transaction(ctx, &hash) {
            Err(_) => return Ok(None),
            // Go carries on with nil values (and panics in `GetReceipts` consumers); an unknown
            // transaction has no receipts
            Ok(None) => return Ok(None),
            Ok(Some(t)) => t,
        };
        let receipts = self.b.get_receipts(ctx, &block_hash)?;
        if receipts.len() <= index as usize {
            return Ok(None);
        }
        let receipt = &receipts[index as usize];

        // Quorum: note that upstream code has been refactored into this method
        Ok(Some(transaction_receipt_fields(&tx, &block_hash, block_number, &hash, index, receipt)))
    }

    /// `GetPrivateTransactionByHash` accepts the hash for a privacy marker transaction, but
    /// returns the associated private transaction
    pub fn get_private_transaction_by_hash(&self, ctx: &CallContext, hash: Hash) -> Result<Option<RpcTransaction>, ApiError> {
        if !quorum_private::is_quorum_privacy_enabled() {
            return Err(err("PrivateTransactionManager is not enabled"));
        }
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;

        // first need the privacy marker transaction
        let pmt = self.b.get_transaction(ctx, &hash)?;

        // now retrieve the private transaction
        if let Some((pmt, block_hash, block_number, index)) = pmt {
            let fetched = quorum_private::fetch_private_transaction(pmt.data()).map_err(err)?;
            if let Some((tx, managed_parties, _)) = fetched {
                if !self.b.psmr().not_include_any(&psm, &managed_parties) {
                    return Ok(Some(new_rpc_transaction(&tx, block_hash, block_number, index)));
                }
            }
        }

        // Transaction unknown or not a participant in the private transaction, return as such
        Ok(None)
    }

    /// `GetPrivateTransactionReceipt` accepts the hash for a privacy marker transaction, but
    /// returns the receipt of the associated private transaction
    pub fn get_private_transaction_receipt(&self, ctx: &CallContext, hash: Hash) -> Result<Fields, ApiError> {
        // first need the privacy marker transaction
        let Some((pmt, block_hash, block_number, index)) = self.b.get_transaction(ctx, &hash)? else {
            // Transaction unknown, return as such
            return Err(err("privacy marker transaction not found"));
        };

        // now retrieve the private transaction
        let fetched = quorum_private::fetch_private_transaction(pmt.data()).map_err(err)?;
        // Transaction not found, or not a participant in the private transaction, return as such
        let Some((tx, _, _)) = fetched else {
            return Err(err("private transaction not found for this participant"));
        };

        // get receipt for the privacy marker transaction
        let receipts = self.b.get_receipts(ctx, &block_hash)?;
        if receipts.len() <= index as usize {
            return Err(err("could not find receipt for private transaction"));
        }
        let pmt_receipt = &receipts[index as usize];

        // now extract the receipt for the private transaction
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let receipt = pmt_receipt.ps_receipts.as_ref().and_then(|m| m.get(&psm.id)).ok_or_else(|| err("could not find receipt for private transaction"))?;

        Ok(transaction_receipt_fields(&tx, &block_hash, block_number, &hash, index, receipt))
    }

    /// `sign` is a helper function that signs a transaction with the private key of the given
    /// address. Quorum: if signing a private TX, set with `tx.set_private()` before calling.
    fn sign(&self, addr: Address, tx: &Transaction) -> Result<Transaction, ApiError> {
        // Look up the wallet containing the requested signer
        let account = Account { address: addr, url: Default::default() };
        let wallet = self.b.account_manager().find(&account).map_err(|e| err(e.to_string()))?;

        // Quorum
        let config = self.b.chain_config();
        let chain_id = if config.is_eip155(&self.b.current_block().number()) && !tx.is_private() { config.chain_id } else { None };
        // /Quorum

        // Request the wallet to sign the transaction
        wallet.sign_tx(&account, tx, chain_id.as_ref()).map_err(|e| err(e.to_string()))
    }

    /// `SendTransaction` creates a transaction for the given argument, sign it and submit it to
    /// the transaction pool.
    pub fn send_transaction(&self, ctx: &CallContext, mut args: SendTxArgs) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("eth_sendTransaction", vec![serde_json::to_value(&args).expect("args")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        // Look up the wallet containing the requested signer
        let account = Account { address: args.from, url: Default::default() };
        let wallet = self.b.account_manager().find(&account).map_err(|e| err(e.to_string()))?;

        let locked = args.nonce.is_none();
        if locked {
            // Hold the addresse's mutex around signing to prevent concurrent assignment of the
            // same nonce to multiple accounts.
            self.nonce_lock.lock_addr(&args.from);
        }
        let r = self.send_transaction_locked(ctx, &mut args, &wallet, &account);
        if locked {
            self.nonce_lock.unlock_addr(&args.from);
        }
        r
    }

    fn send_transaction_locked(&self, ctx: &CallContext, args: &mut SendTxArgs, wallet: &Arc<dyn quorum_accounts::Wallet>, account: &Account) -> Result<Hash, ApiError> {
        // Set some sanity defaults and terminate on failure
        set_defaults(ctx, &*self.b, args)?;

        let (_, replace_data_with_hash, data) = check_and_handle_private_transaction(ctx, &*self.b, &to_transaction(args), &mut args.private, args.from, TransactionType::NormalTransaction)?;
        if replace_data_with_hash {
            // replace the original payload with encrypted payload hash
            args.data = Some(Bytes(data.as_ref().to_vec()));
        }
        // /Quorum

        // Assemble the transaction and sign with the wallet
        let mut tx = to_transaction(args);

        // Quorum
        if args.is_private() {
            tx.set_private();
        }

        let config = self.b.chain_config();
        let chain_id = if config.is_eip155(&self.b.current_block().number()) && !tx.is_private() { config.chain_id } else { None };
        // /Quorum

        let mut signed = wallet.sign_tx(account, &tx, chain_id.as_ref()).map_err(|e| err(e.to_string()))?;
        // Quorum
        if signed.is_private() && self.b.is_privacy_marker_transaction_creation_enabled() {
            let pmt = match create_privacy_marker_transaction(&*self.b, &signed, &args.private) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("Failed to create privacy marker transaction for private transaction from={} err={}", args.from, e);
                    return Err(e);
                }
            };
            // PMT is public so will have different chainID used in signing compared to the
            // internal tx
            let pmt_chain_id = if config.is_eip155(&self.b.current_block().number()) { config.chain_id } else { None };
            signed = match wallet.sign_tx(account, &pmt, pmt_chain_id.as_ref()) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("Failed to sign privacy marker transaction for private transaction from={} err={}", args.from, e);
                    return Err(err(e.to_string()));
                }
            };
        }

        submit_transaction(ctx, &*self.b, &Arc::new(signed), &args.private.private_from, false)
    }

    /// `FillTransaction` fills the defaults (nonce, gas, gasPrice) on a given unsigned
    /// transaction, and returns it to the caller for further processing (signing + broadcast)
    pub fn fill_transaction(&self, ctx: &CallContext, mut args: SendTxArgs) -> Result<SignTransactionResult, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            return sign_result_of(p.call("eth_fillTransaction", vec![serde_json::to_value(&args).expect("args")])?);
        }
        // Set some sanity defaults and terminate on failure
        set_defaults(ctx, &*self.b, &mut args)?;
        // Assemble the transaction and obtain rlp
        // Quorum
        let (is_private, replace_data_with_hash, hash) =
            check_and_handle_private_transaction(ctx, &*self.b, &to_transaction(&args), &mut args.private, args.from, TransactionType::FillTransaction)?;
        if replace_data_with_hash {
            // replace the original payload with encrypted payload hash
            args.data = Some(Bytes(hash.as_ref().to_vec()));
        }
        // /Quorum

        let mut tx = to_transaction(&args);

        // Quorum
        if is_private {
            tx.set_private();
        }
        // /Quorum
        let data = tx.marshal_binary();
        Ok(SignTransactionResult { raw: Bytes(data), tx })
    }

    /// `SendRawTransaction` will add the signed transaction to the transaction pool. The
    /// sender is responsible for signing the transaction and using the correct nonce.
    pub fn send_raw_transaction(&self, ctx: &CallContext, input: Bytes) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            let v = p.call("eth_sendRawTransaction", vec![serde_json::to_value(&input).expect("bytes")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        let tx = Transaction::unmarshal_binary(&input.0).map_err(|e| err(e.to_string()))?;
        submit_transaction(ctx, &*self.b, &Arc::new(tx), "", true)
    }

    /// `SendRawPrivateTransaction` (Quorum) will add the signed transaction to the transaction
    /// pool. The sender is responsible for signing the transaction and using the correct nonce.
    pub fn send_raw_private_transaction(&self, ctx: &CallContext, encoded_tx: Bytes, mut args: SendRawTxArgs) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            let v = p.call("eth_sendRawPrivateTransaction", vec![serde_json::to_value(&encoded_tx).expect("bytes"), serde_json::to_value(&args).expect("args")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        let tx = Transaction::unmarshal_binary(&encoded_tx.0).map_err(|e| err(e.to_string()))?;

        // Quorum
        set_raw_transaction_private_from(ctx, &*self.b, &mut args.private, &tx)?;
        let (is_private, _, _) = check_and_handle_private_transaction(ctx, &*self.b, &tx, &mut args.private, tx.from(), TransactionType::RawTransaction)?;
        if !is_private {
            return Err(err("transaction is not private"));
        }

        submit_transaction(ctx, &*self.b, &Arc::new(tx), &args.private.private_from, true)
    }

    /// `DistributePrivateTransaction` will perform the simulation checks and send the private
    /// transactions data to the other private participants. It then submits the entire private
    /// transaction to the attached PTM and sends it to other private participants, return the
    /// PTM generated hash, intended to be used in the Input field of a Privacy Marker
    /// Transaction
    pub fn distribute_private_transaction(&self, ctx: &CallContext, encoded_tx: Bytes, mut args: SendRawTxArgs) -> Result<String, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("eth_distributePrivateTransaction", vec![serde_json::to_value(&encoded_tx).expect("bytes"), serde_json::to_value(&args).expect("args")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        log::info!("distributing raw private tx");

        let tx = Transaction::decode_rlp(&mut &encoded_tx.0[..]).map_err(|e| err(e.to_string()))?;

        log::debug!("deserialised raw private tx hash={}", tx.hash());

        // Quorum
        set_raw_transaction_private_from(ctx, &*self.b, &mut args.private, &tx)?;
        let (is_private, _, _) = check_and_handle_private_transaction(ctx, &*self.b, &tx, &mut args.private, tx.from(), TransactionType::RawTransaction)?;
        if !is_private {
            return Err(err("transaction is not private"));
        }

        let serialised_tx = serde_json::to_vec(&tx).map_err(|e| err(e.to_string()))?;

        let (_, _, txn_hash) = ptm()?
            .send(&serialised_tx, &args.private.private_from, args.private.private_for.as_deref().unwrap_or(&[]), &ExtraMetadata::default())
            .map_err(|e| err(e.to_string()))?;
        log::debug!("private transaction sent to PTM generated ptm-hash={}", txn_hash.hex());
        Ok(txn_hash.hex())
    }

    /// `Sign` calculates an ECDSA signature for:
    /// keccack256("\x19Ethereum Signed Message:\n" + len(message) + message).
    ///
    /// The produced signature conforms to the secp256k1 curve R, S and V values, where the V
    /// value will be 27 or 28 for legacy reasons. The account associated with addr must be
    /// unlocked.
    pub fn sign_data(&self, addr: Address, data: Bytes) -> Result<Bytes, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("eth_sign", vec![serde_json::to_value(addr).expect("addr"), serde_json::to_value(&data).expect("bytes")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        // Look up the wallet containing the requested signer
        let account = Account { address: addr, url: Default::default() };
        let wallet = self.b.account_manager().find(&account).map_err(|e| err(e.to_string()))?;
        // Sign the requested hash with the wallet
        let mut signature = wallet.sign_text(&account, &data.0).map_err(|e| err(e.to_string()))?;
        // Transform V from 0/1 to 27/28 according to the yellow paper (Go indexes
        // `signature[64]`, a short signature panics)
        signature[64] += 27;
        Ok(Bytes(signature))
    }

    /// `SignTransaction` will sign the given transaction with the from account. The node
    /// needs to have the private key of the account corresponding with the given from address
    /// and it needs to be unlocked.
    pub fn sign_transaction(&self, ctx: &CallContext, mut args: SendTxArgs) -> Result<SignTransactionResult, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            return sign_result_of(p.call("eth_signTransaction", vec![serde_json::to_value(&args).expect("args")])?);
        }
        if args.gas.is_none() {
            return Err(err("gas not specified"));
        }
        if args.gas_price.is_none() {
            return Err(err("gasPrice not specified"));
        }
        if args.nonce.is_none() {
            return Err(err("nonce not specified"));
        }
        // Quorum
        // setDefaults calls DoEstimateGas in ethereum1.9.0, private transaction is not
        // supported for that feature set gas to constant if nil
        if args.is_private() && args.gas.is_none() {
            args.gas = Some(Uint64(90000));
        }
        // End Quorum
        set_defaults(ctx, &*self.b, &mut args)?;
        // Before actually sign the transaction, ensure the transaction fee is reasonable.
        check_tx_fee(&big_to_u256(args.gas_price.as_ref().unwrap()), args.gas.unwrap().0, self.b.rpc_tx_fee_cap())?;
        // Quorum
        let mut to_sign = to_transaction(&args);
        if args.is_private() {
            to_sign.set_private();
        }
        // End Quorum

        let tx = self.sign(args.from, &to_sign)?;
        let data = tx.marshal_binary();
        Ok(SignTransactionResult { raw: Bytes(data), tx })
    }

    /// `PendingTransactions` returns the transactions that are in the transaction pool and
    /// have a from address that is one of the accounts this node manages.
    pub fn pending_transactions(&self) -> Result<Vec<RpcTransaction>, ApiError> {
        let pending = self.b.get_pool_transactions()?;
        let mut accounts = std::collections::HashSet::new();
        for wallet in self.b.account_manager().wallets() {
            for account in wallet.accounts() {
                accounts.insert(account.address);
            }
        }
        let mut transactions = Vec::with_capacity(pending.len());
        for tx in &pending {
            let from = quorum_types::sender(&*self.signer, tx).unwrap_or_default();
            if accounts.contains(&from) {
                transactions.push(new_rpc_pending_transaction(tx));
            }
        }
        Ok(transactions)
    }

    /// `Resend` accepts an existing transaction and a new gas price and limit. It will remove
    /// the given transaction from the pool and reinsert it with the new gas price and limit.
    pub fn resend(&self, ctx: &CallContext, mut send_args: SendTxArgs, gas_price: Option<Big>, gas_limit: Option<Uint64>) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("eth_resend", vec![serde_json::to_value(&send_args).expect("args"), serde_json::to_value(&gas_price).expect("price"), serde_json::to_value(&gas_limit).expect("limit")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        if send_args.nonce.is_none() {
            return Err(err("missing transaction nonce in transaction spec"));
        }
        // setDefaults calls DoEstimateGas in ethereum1.9.0, private transaction is not
        // supported for that feature set gas to constant if nil
        if send_args.is_private() && send_args.gas.is_none() {
            send_args.gas = Some(Uint64(90000));
        }
        set_defaults(ctx, &*self.b, &mut send_args)?;
        let match_tx = to_transaction(&send_args);

        // Before replacing the old transaction, ensure the _new_ transaction fee is
        // reasonable.
        let price = gas_price.as_ref().map(big_to_u256).unwrap_or_else(|| match_tx.gas_price());
        let gas = gas_limit.map(|g| g.0).unwrap_or_else(|| match_tx.gas());
        check_tx_fee(&price, gas, self.b.rpc_tx_fee_cap())?;
        // Iterate the pending list for replacement
        let pending = self.b.get_pool_transactions()?;
        for p in &pending {
            let want_sig_hash = self.signer.hash(&match_tx);
            if let Ok(p_from) = quorum_types::sender(&*self.signer, p) {
                if p_from == send_args.from && self.signer.hash(p) == want_sig_hash {
                    // Match. Re-sign and send the transaction.
                    if let Some(gp) = &gas_price {
                        if gp.to_int().sign() != num_bigint::Sign::NoSign {
                            send_args.gas_price = Some(gp.clone());
                        }
                    }
                    if let Some(gl) = &gas_limit {
                        if gl.0 != 0 {
                            send_args.gas = Some(*gl);
                        }
                    }
                    let mut new_tx = to_transaction(&send_args);
                    // set v param to 37 to indicate private tx before submitting to the signer.
                    if send_args.is_private() {
                        new_tx.set_private();
                    }
                    let signed = self.sign(send_args.from, &new_tx)?;
                    let signed = Arc::new(signed);
                    self.b.send_tx(ctx, &signed)?;
                    return Ok(signed.hash());
                }
            }
        }
        Err(err(format!("transaction {} not found", match_tx.hash())))
    }

    /// `SendTransactionAsync` creates a transaction for the given argument, signs it, and
    /// submits it to the transaction pool. This call returns immediately to allow sending many
    /// private transactions/bursts of transactions without waiting for the recipient parties to
    /// confirm receipt of the encrypted payloads. An optional callbackUrl may be specified:
    /// when a transaction is submitted to the transaction pool, it will be called with a POST
    /// request containing either `{"error": "error message"}` or `{"txHash": "0x..."}`.
    pub fn send_transaction_async(&self, ctx: &CallContext, args: AsyncSendTxArgs) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("eth_sendTransactionAsync", vec![serde_json::to_value(&args).expect("args")])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        // at most 100 concurrent requests
        static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 100 {
            IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(err("too many concurrent requests"));
        }
        let this = self.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            this.send_async(&ctx, args);
            IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
        Ok(Hash::default())
    }

    fn send_async(&self, ctx: &CallContext, args: AsyncSendTxArgs) {
        let r = self.send_transaction(ctx, args.args);
        if !args.callback_url.is_empty() {
            // don't need to nil check this since id is required for every geth rpc call even
            // though this is stated in the specification as an "optional" parameter
            let id = ctx.request_id().map(|b| unquote_id(b)).unwrap_or_default();
            // `AsyncResultSuccess{Id (omitempty), TxHash}` / `AsyncResultFailure{Id (omitempty), Error}`
            // encoded by `json.NewEncoder` (struct field order, HTML characters escaped)
            let jstr = |s: &str| go_html_escape(&serde_json::to_string(s).expect("json"));
            let mut text = String::from("{");
            if !id.is_empty() {
                text += &format!("\"id\":{},", jstr(&id));
            }
            match r {
                Err(e) => text += &format!("\"error\":{}", jstr(&e.to_string())),
                Ok(h) => text += &format!("\"txHash\":{}", serde_json::to_string(&to_value(&h)).expect("json")),
            }
            text += "}\n";
            if let Err(e) = crate::http_post(&args.callback_url, text.as_bytes()) {
                log::info!("Error sending callback err={}", e);
            }
        }
    }

    pub fn service(self) -> Service {
        let mut s = Service::named("*ethapi.PublicTransactionPoolAPI");
        macro_rules! reg {
            ($name:expr, $a:ident, $f:expr) => {{
                let $a = self.clone();
                s = s.method_ctx($name, $f);
            }};
        }
        reg!("getBlockTransactionCountByNumber", a, move |c: CallContext, n: BlockNumber| Ok::<_, ApiError>(a.get_block_transaction_count_by_number(&c, n)));
        reg!("getBlockTransactionCountByHash", a, move |c: CallContext, h: Hash| Ok::<_, ApiError>(a.get_block_transaction_count_by_hash(&c, h)));
        reg!("getTransactionByBlockNumberAndIndex", a, move |c: CallContext, n: BlockNumber, i: Uint| Ok::<_, ApiError>(a.get_transaction_by_block_number_and_index(&c, n, i)));
        reg!("getTransactionByBlockHashAndIndex", a, move |c: CallContext, h: Hash, i: Uint| Ok::<_, ApiError>(a.get_transaction_by_block_hash_and_index(&c, h, i)));
        reg!("getRawTransactionByBlockNumberAndIndex", a, move |c: CallContext, n: BlockNumber, i: Uint| Ok::<_, ApiError>(a.get_raw_transaction_by_block_number_and_index(&c, n, i)));
        reg!("getRawTransactionByBlockHashAndIndex", a, move |c: CallContext, h: Hash, i: Uint| Ok::<_, ApiError>(a.get_raw_transaction_by_block_hash_and_index(&c, h, i)));
        reg!("getTransactionCount", a, move |c: CallContext, ad: Address, b: BlockNumberOrHash| a.get_transaction_count(&c, ad, b));
        reg!("getContractPrivacyMetadata", a, move |c: CallContext, ad: Address| a.get_contract_privacy_metadata(&c, ad));
        reg!("getTransactionByHash", a, move |c: CallContext, h: Hash| a.get_transaction_by_hash(&c, h));
        reg!("getRawTransactionByHash", a, move |c: CallContext, h: Hash| a.get_raw_transaction_by_hash(&c, h));
        reg!("getTransactionReceipt", a, move |c: CallContext, h: Hash| a.get_transaction_receipt(&c, h));
        reg!("getPrivateTransactionByHash", a, move |c: CallContext, h: Hash| a.get_private_transaction_by_hash(&c, h));
        reg!("getPrivateTransactionReceipt", a, move |c: CallContext, h: Hash| a.get_private_transaction_receipt(&c, h));
        reg!("sendTransaction", a, move |c: CallContext, args: SendTxArgs| a.send_transaction(&c, args));
        reg!("fillTransaction", a, move |c: CallContext, args: SendTxArgs| a.fill_transaction(&c, args));
        reg!("sendRawTransaction", a, move |c: CallContext, b: Bytes| a.send_raw_transaction(&c, b));
        reg!("sendRawPrivateTransaction", a, move |c: CallContext, b: Bytes, args: SendRawTxArgs| a.send_raw_private_transaction(&c, b, args));
        reg!("distributePrivateTransaction", a, move |c: CallContext, b: Bytes, args: SendRawTxArgs| a.distribute_private_transaction(&c, b, args));
        reg!("sign", a, move |_c: CallContext, ad: Address, d: Bytes| a.sign_data(ad, d));
        reg!("signTransaction", a, move |c: CallContext, args: SendTxArgs| a.sign_transaction(&c, args));
        reg!("pendingTransactions", a, move |_c: CallContext| a.pending_transactions());
        reg!("resend", a, move |c: CallContext, args: SendTxArgs, gp: Option<Big>, gl: Option<Uint64>| a.resend(&c, args, gp, gl));
        reg!("sendTransactionAsync", a, move |c: CallContext, args: AsyncSendTxArgs| a.send_transaction_async(&c, args));
        s
    }
}

/// `SubmitTransaction` is a helper function that submits tx to txPool and logs a message.
pub fn submit_transaction(ctx: &CallContext, b: &dyn Backend, tx: &Arc<Transaction>, private_from: &str, is_raw: bool) -> Result<Hash, ApiError> {
    // If the transaction fee cap is already specified, ensure the fee of the given
    // transaction is _reasonable_.
    check_tx_fee(&tx.gas_price(), tx.gas(), b.rpc_tx_fee_cap())?;
    if !b.unprotected_allowed() && !tx.protected() {
        // Ensure only eip155 signed transactions are submitted if EIP155Required is set.
        return Err(err("only replay-protected (EIP-155) transactions allowed over RPC"));
    }
    // Print a log with full tx details for manual investigations and interventions
    // Quorum
    let signer: Box<dyn Signer> = if tx.is_private() {
        Box::new(quorum_types::QuorumPrivateTxSigner)
    } else {
        quorum_types::make_signer(&b.chain_config(), &b.current_block().number())
    };
    let from = quorum_types::sender(&*signer, tx).map_err(|e| err(e.to_string()))?;
    // Quorum
    // Need to do authorization check for Ethereum Account being used in signing. We only care
    // about private transactions (or the private transaction relating to a privacy marker)
    let (token, ok) = b.supports_multitenancy(ctx);
    if ok {
        let token = token.expect("token");
        let mut tx = tx.clone();
        // If we are sending a Privacy Marker Transaction, then get the private txn details
        if tx.is_privacy_marker() {
            let fetched = quorum_private::fetch_private_transaction(tx.data()).map_err(err)?;
            // Go dereferences the (possibly nil) private transaction
            tx = Arc::new(fetched.expect("private transaction").0);
        }
        let inner_from = quorum_types::sender(&*signer, &tx).map_err(|e| err(e.to_string()))?;

        if tx.is_private() {
            let psm = b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
            let eoa_sec_attr = quorum_multitenancy::PrivateStateSecurityAttribute::default().with_psi(psm.id.clone()).with_self_eoa_if(is_raw, inner_from);
            let psm = b.psmr().resolve_for_managed_party(private_from).map_err(err)?;
            let private_from_sec_attr = quorum_multitenancy::PrivateStateSecurityAttribute::default().with_psi(psm.id.clone()).with_self_eoa_if(is_raw, inner_from);
            if !quorum_multitenancy::is_authorized(&token, &[&eoa_sec_attr, &private_from_sec_attr]).unwrap_or(false) {
                return Err(err(quorum_multitenancy::ERR_NOT_AUTHORIZED));
            }
        }
    }
    if !b.unprotected_allowed() && !tx.protected() {
        // Ensure only eip155 signed transactions are submitted if EIP155Required is set.
        return Err(err("only replay-protected (EIP-155) transactions allowed over RPC"));
    }
    b.send_tx(ctx, tx)?;

    if tx.to().is_none() {
        let addr = quorum_crypto::create_address(from, tx.nonce());
        log::info!("Submitted contract creation hash={} from={} nonce={} contract={} value={}", tx.hash(), from, tx.nonce(), addr, tx.value());
        quorum_log::emit_checkpoint(quorum_log::TX_CREATED, vec![quorum_log::Value::Str("tx".into()), quorum_log::Value::Str(tx.hash().hex()), quorum_log::Value::Str("to".into()), quorum_log::Value::Str(addr.hex())]);
    } else {
        log::info!("Submitted transaction hash={} from={} nonce={} recipient={} value={}", tx.hash(), from, tx.nonce(), tx.to().map(|a| a.hex()).unwrap_or_else(|| "<nil>".into()), tx.value());
        if let Some(to) = tx.to() {
            quorum_log::emit_checkpoint(quorum_log::TX_CREATED, vec![quorum_log::Value::Str("tx".into()), quorum_log::Value::Str(tx.hash().hex()), quorum_log::Value::Str("to".into()), quorum_log::Value::Str(to.hex())]);
        }
    }
    Ok(tx.hash())
}

/// `checkAndHandlePrivateTransaction` (Quorum). For a raw transaction `privateTxArgs.privateFrom`
/// will be updated with the value from Tessera when the payload is retrieved. Returns
/// `(isPrivate, replaceDataWithHash, hash)`.
pub fn check_and_handle_private_transaction(
    ctx: &CallContext,
    b: &dyn Backend,
    tx: &Transaction,
    private_tx_args: &mut PrivateTxArgs,
    from: Address,
    txn_type: TransactionType,
) -> Result<(bool, bool, EncryptedPayloadHash), ApiError> {
    let mut replace_data_with_hash = false;
    let hash = EncryptedPayloadHash::default();
    let is_private = private_tx_args.private_for.is_some();
    if !is_private {
        return Ok((false, false, hash));
    }
    let wrap = |e: ApiError| e;

    private_tx_args.privacy_flag.validate().map_err(|e| err(e.to_string()))?;

    if !b.chain_config().is_privacy_enhancements_enabled(&b.current_block().number()) && private_tx_args.privacy_flag.is_not_standard_private() {
        return Err(err("PrivacyEnhancements are disabled. Can only accept transactions with PrivacyFlag=0(StandardPrivate)."));
    }

    if quorum_types::PRIVACY_FLAG_MANDATORY_RECIPIENTS == private_tx_args.privacy_flag && private_tx_args.mandatory_recipients.is_empty() {
        return Err(err("missing mandatory recipients data. if no mandatory recipients required consider using PrivacyFlag=1(PartyProtection)"));
    }

    if quorum_types::PRIVACY_FLAG_MANDATORY_RECIPIENTS != private_tx_args.privacy_flag && !private_tx_args.mandatory_recipients.is_empty() {
        return Err(err("privacy metadata invalid. mandatory recipients are only applicable for PrivacyFlag=2(MandatoryRecipients)"));
    }

    // validate that PrivateFrom is one of the addresses of the private state resolved from the
    // user context
    if b.chain_config().is_mps {
        let psm = b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        if psm.not_include_any(std::slice::from_ref(&private_tx_args.private_from)) {
            return Err(err(format!("The PrivateFrom ({}) address does not match the specified private state ({}) ", private_tx_args.private_from, psm.id)));
        }
    }

    let mut hash = hash;
    if !tx.data().is_empty() {
        // check private contract exists on the node initiating the transaction
        if let Some(to) = tx.to() {
            if private_tx_args.privacy_flag.is_not_standard_private() {
                let number = b.current_block().number().as_limbs()[0];
                let st = b.state_and_header_by_number(ctx, BlockNumber(number as i64));
                let state = match st {
                    Err(_) => return Err(err("state not found")),
                    Ok(None) => return Err(err("state not found")),
                    Ok(Some((s, _))) => s,
                };
                // `state.GetCode(*tx.To()) == nil`
                if state.get_code(&to).is_empty() {
                    return Err(err("contract not found. cannot transact"));
                }
            }
        }

        replace_data_with_hash = true;
        hash = handle_private_transaction(ctx, b, tx, private_tx_args, from, txn_type).map_err(wrap)?;
    }

    Ok((is_private, replace_data_with_hash, hash))
}

/// `handlePrivateTransaction` (Quorum)
fn handle_private_transaction(ctx: &CallContext, b: &dyn Backend, tx: &Transaction, args: &mut PrivateTxArgs, from: Address, txn_type: TransactionType) -> Result<EncryptedPayloadHash, ApiError> {
    let start = Instant::now();
    let data = tx.data();
    log::debug!("sending private tx txnType={:?} privatefrom={} privatefor={:?} privacyFlag={}", txn_type, args.private_from, args.private_for, args.privacy_flag.0);
    let r = match txn_type {
        TransactionType::FillTransaction => ptm()?.store_raw(data, &args.private_from).map_err(|e| err(e.to_string())),
        TransactionType::RawTransaction => handle_raw_private_transaction(ctx, b, tx, args, from),
        TransactionType::NormalTransaction => handle_normal_private_transaction(ctx, b, tx, data, args, from),
    };
    log::debug!("Handle Private Transaction finished took={:?}", start.elapsed());
    r
}

fn metadata_for(args: &PrivateTxArgs, affected: EncryptedPayloadHashes, merkle_root: Hash) -> ExtraMetadata {
    ExtraMetadata { ac_hashes: affected, ac_merkle_root: merkle_root, privacy_flag: args.privacy_flag, mandatory_recipients: args.mandatory_recipients.clone(), ..Default::default() }
}

/// `handleRawPrivateTransaction` (Quorum)
fn handle_raw_private_transaction(ctx: &CallContext, b: &dyn Backend, tx: &Transaction, args: &mut PrivateTxArgs, from: Address) -> Result<EncryptedPayloadHash, ApiError> {
    let data = tx.data();
    let hash = quorum_common::bytes_to_encrypted_payload_hash(data);
    let ptm = ptm()?;
    let (private_payload, private_from, _) = ptm.receive_raw(&hash).map_err(|e| err(e.to_string()))?;
    let private_payload = private_payload.unwrap_or_default();

    args.private_from = private_from;
    let private_tx = match tx.to() {
        None => Transaction::new_contract_creation(tx.nonce(), tx.value(), tx.gas(), tx.gas_price(), private_payload),
        Some(to) => Transaction::new_transaction(tx.nonce(), to, tx.value(), tx.gas(), tx.gas_price(), private_payload),
    };

    let (affected, merkle_root) = simulate_execution_for_pe(ctx, b, from, &private_tx, args)?;
    let metadata = metadata_for(args, affected, merkle_root);
    let (_, _, data) = ptm.send_signed_tx(&hash, args.private_for.as_deref().unwrap_or(&[]), &metadata).map_err(|e| err(e.to_string()))?;
    log::info!("sent raw private signed tx hash={} privatefrom={}", hash.hex(), args.private_from);
    Ok(quorum_common::bytes_to_encrypted_payload_hash(&data))
}

/// `handleNormalPrivateTransaction` (Quorum)
fn handle_normal_private_transaction(ctx: &CallContext, b: &dyn Backend, tx: &Transaction, data: &[u8], args: &mut PrivateTxArgs, from: Address) -> Result<EncryptedPayloadHash, ApiError> {
    let (affected, merkle_root) = simulate_execution_for_pe(ctx, b, from, tx, args)?;
    let metadata = metadata_for(args, affected, merkle_root);
    let (_, _, hash) = ptm()?.send(data, &args.private_from, args.private_for.as_deref().unwrap_or(&[]), &metadata).map_err(|e| err(e.to_string()))?;
    log::info!("sent private signed tx hash={} privatefrom={}", hash.hex(), args.private_from);
    Ok(hash)
}

/// `createPrivacyMarkerTransaction` (Quorum) creates a new privacy marker transaction (PMT)
/// with the given signed privateTx. The private tx is sent only to the privateFor recipients.
/// The resulting PMT's 'to' is the privacy precompile address and its 'data' is the privacy
/// manager hash for the private tx.
pub fn create_privacy_marker_transaction(b: &dyn Backend, private_tx: &Transaction, args: &PrivateTxArgs) -> Result<Transaction, ApiError> {
    log::trace!("creating privacy marker transaction from={} to={:?}", private_tx.from(), private_tx.to());

    // `json.NewEncoder(data).Encode(privateTx)` appends a newline
    let mut data = serde_json::to_vec(private_tx).map_err(|e| err(e.to_string()))?;
    data.push(b'\n');

    let (_, _, ptm_hash) = ptm()?
        .send(&data, &args.private_from, args.private_for.as_deref().unwrap_or(&[]), &ExtraMetadata::default())
        .map_err(|e| err(e.to_string()))?;

    let current = b.current_header().number;
    let istanbul = b.chain_config().is_istanbul(&current);
    let intrinsic_gas = quorum_core::state_transition::intrinsic_gas(ptm_hash.as_ref(), &private_tx.access_list(), false, true, istanbul).map_err(|e| err(e.to_string()))?;

    Ok(Transaction::new_transaction(
        private_tx.nonce(),
        quorum_common::quorum::quorum_privacy_precompile_contract_address(),
        private_tx.value(),
        intrinsic_gas,
        private_tx.gas_price(),
        ptm_hash.as_ref().to_vec(),
    ))
}

/// `runSimulation` runs a simulation of the given transaction. It returns the EVM instance upon
/// completion, the returned data and the error of the execution.
fn run_simulation(
    ctx: &CallContext,
    b: &dyn Backend,
    from: Address,
    tx: &Transaction,
) -> Result<(quorum_vm::evm::Evm, Vec<u8>, Option<quorum_core::error::Error>), ApiError> {
    let start = Instant::now();
    // Set sender address or use a default if none specified
    let mut addr = from;
    if addr == Address::default() {
        if let Some(w) = b.account_manager().wallets().first() {
            if let Some(a) = w.accounts().first() {
                addr = a.address;
            }
        }
    }

    // Create new call message
    let msg = quorum_types::Message::new(addr, tx.to(), tx.nonce(), tx.value(), tx.gas(), tx.gas_price(), tx.data().to_vec(), tx.access_list(), false);

    // Get a new instance of the EVM.
    let block_number = b.current_block().number().as_limbs()[0];
    let (state_at_block, header) = match b.state_and_header_by_number(ctx, BlockNumber(block_number as i64))? {
        Some(x) => x,
        None => return Err(err("state not found")),
    };
    let mut evm = b.get_evm(ctx, &msg, &state_at_block, &header, Some(&quorum_vm::Config::default()))?;

    // cancel the evm after 5 seconds (the gas is un-metered)
    let cancel = evm.cancel_handle();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done2 = done.clone();
    let timer = std::thread::spawn(move || {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while Instant::now() < deadline {
            if done2.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let caller = quorum_vm::AccountRef(addr);
    let result = if let Some(to) = tx.to() {
        // removed contract availability checks as they are performed in
        // checkAndHandlePrivateTransaction
        let (data, _, e) = evm.call(&caller, to, tx.data(), tx.gas(), &tx.value());
        (data, e)
    } else {
        // even the creation of a contract (init code) can invoke other contracts
        let (_, contract_addr, _, e) = evm.create(&caller, tx.data().to_vec(), tx.gas(), &tx.value());
        // make sure that nonce is same in simulation as in actual block processing
        // simulation blockNumber will be behind block processing blockNumber by at least 1
        // only guaranteed to work for default config where EIP158=1
        let next = evm.context.block_number + U256::from(1u64);
        if evm.chain_config().is_eip158(&next) {
            evm.state_db.set_nonce(&contract_addr, 1);
        }
        (Vec::new(), e)
    };
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = timer.join();
    log::debug!("Simulated Execution EVM call finished runtime={:?}", start.elapsed());
    Ok((evm, result.0, result.1.map(quorum_core::error::Error::Vm)))
}

/// `simulateExecutionForPE` (Quorum) simulates execution of a private transaction for enhanced
/// privacy. Returns hashes of encrypted payload of creation transactions for all affected
/// contract accounts and the merkle root combining all affected contract accounts after the
/// simulation.
fn simulate_execution_for_pe(ctx: &CallContext, b: &dyn Backend, from: Address, private_tx: &Transaction, args: &PrivateTxArgs) -> Result<(EncryptedPayloadHashes, Hash), ApiError> {
    // skip simulation if privacy enhancements are disabled
    if !b.chain_config().is_privacy_enhancements_enabled(&b.current_block().number()) {
        return Ok((EncryptedPayloadHashes::default(), Hash::default()));
    }

    let (evm, data, sim_err) = run_simulation(ctx, b, from, private_tx)?;
    if let Some(e) = sim_err {
        if args.privacy_flag.is_standard_private() {
            log::debug!("An error occurred during StandardPrivate transaction simulation. Continuing to simulation checks. error={}", e);
        } else {
            log::trace!("Simulated execution error={}", e);
            if !data.is_empty() && e == quorum_core::error::Error::Vm(quorum_vm::VmError::ExecutionReverted) {
                let message = match quorum_accounts::abi::unpack_revert(&data) {
                    Ok(reason) => format!("execution reverted: {}", reason),
                    Err(_) => "execution reverted".to_string(),
                };
                return Err(revert_error(message, &data));
            }
            return Err(err(e.to_string()));
        }
    }
    let mut affected = EncryptedPayloadHashes::default();
    let mut merkle_root = Hash::default();
    let addresses = evm.affected_contracts();
    let flag = args.privacy_flag;
    log::trace!("after simulation run numberOfAffectedContracts={} privacyFlag={}", addresses.len(), flag.0);
    for addr in addresses {
        // GetPrivacyMetadata is invoked directly on the privateState (as the tx is private) and
        // it returns:
        // 1. public contacts: privacyMetadata = nil, err = nil
        // 2. private contracts of type:
        // 2.1. StandardPrivate:     privacyMetadata = nil, err = "The provided contract does not have privacy metadata"
        // 2.2. PartyProtection/PSV: privacyMetadata = <data>, err = nil
        let pm = evm.state_db.get_privacy_metadata(&addr);
        // privacyMetadata not found=non-party, or another db error
        if let Err(e) = &pm {
            if flag.is_not_standard_private() {
                return Err(err(format!("PrivacyMetadata not found: {}", e)));
            }
        }
        // when we run simulation, it's possible that affected contracts may contain public
        // ones public contract will not have any privacyMetadata attached standard private
        // will be nil
        let Some(pm) = pm.ok().flatten() else { continue };
        // if affecteds are not all the same return an error
        if flag != pm.privacy_flag {
            return Err(err("sent privacy flag doesn't match all affected contract flags"));
        }
        affected.add(pm.creation_tx_hash);
    }
    // only calculate the merkle root if all contracts are psv
    if flag.has(quorum_types::PRIVACY_FLAG_STATE_VALIDATION) {
        merkle_root = evm.calculate_merkle_root().map_err(|e| err(e.to_string()))?;
    }
    log::trace!("post-execution run merkleRoot={}", merkle_root);
    Ok((affected, merkle_root))
}

#[allow(dead_code)]
fn _unused(_: &ApiState, _: &ExecutionResult, _: fn(&str) -> Result<Vec<u8>, String>) {
    let _ = go_hex_decode;
}

/// Go's `json.Encoder` escapes `<`, `>`, `&`, U+2028 and U+2029 inside strings.
fn go_html_escape(s: &str) -> String {
    s.replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

/// Go `ctx.Value("id")` is a `json.RawMessage`; `string(id)` is the raw JSON text, which for a
/// string id includes the quotes (Go sends it as the `id` JSON string).
fn unquote_id(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
