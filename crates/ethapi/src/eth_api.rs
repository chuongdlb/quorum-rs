//! `PublicEthereumAPI` and `PublicBlockChainAPI` of `internal/ethapi/api.go` (the `eth`
//! namespace: chain, state, call and Quorum payload methods).

use crate::args::{big_to_u256, CallArgs, SendTxArgs, StateOverride};
use crate::backend::{ApiError, ApiState, Backend};
use crate::marshal::*;
use crate::tx_api::new_revert_error;
use quorum_common::hexutil::{self, Big, Uint, Uint64};
use quorum_common::{Address, Bytes, Hash, U256};
use quorum_core::state_transition::{apply_message, intrinsic_gas};
use quorum_core::gaspool::GasPool;
use quorum_rpc::types::{LATEST_BLOCK_NUMBER, PENDING_BLOCK_NUMBER};
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Error, Service};
use quorum_types::Message;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn err(s: impl Into<String>) -> ApiError {
    Error::Other(s.into())
}

/// `params.TxGas`
pub const TX_GAS: u64 = 21000;

/// Go `hex.DecodeString`.
pub fn go_hex_decode(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    fn invalid(c: u8) -> String {
        let r = c as char;
        let printable = (0x20..=0x7e).contains(&c) || ((0xa1..=0xff).contains(&c) && c != 0xad);
        if printable {
            format!("encoding/hex: invalid byte: U+{:04X} '{}'", c as u32, r)
        } else {
            format!("encoding/hex: invalid byte: U+{:04X}", c as u32)
        }
    }
    let src = s.as_bytes();
    let mut out = Vec::with_capacity(src.len() / 2);
    let mut j = 1;
    while j < src.len() {
        let (p, q) = (src[j - 1], src[j]);
        let a = val(p).ok_or_else(|| invalid(p))?;
        let b = val(q).ok_or_else(|| invalid(q))?;
        out.push(a << 4 | b);
        j += 2;
    }
    if src.len() % 2 == 1 {
        if val(src[j - 1]).is_none() {
            return Err(invalid(src[j - 1]));
        }
        return Err("encoding/hex: odd length hex string".into());
    }
    Ok(out)
}

/// `PublicEthereumAPI` provides an API to access Ethereum related information.
#[derive(Clone)]
pub struct PublicEthereumApi {
    b: Arc<dyn Backend>,
}

impl PublicEthereumApi {
    pub fn new(b: Arc<dyn Backend>) -> PublicEthereumApi {
        PublicEthereumApi { b }
    }

    /// `GasPrice` returns a suggestion for a gas price.
    pub fn gas_price(&self, ctx: &CallContext) -> Result<Big, ApiError> {
        self.b.suggest_price(ctx).map(Big::from)
    }

    /// `Syncing` returns false in case the node is currently not syncing with the network.
    pub fn syncing(&self) -> Result<Value, ApiError> {
        let progress = self.b.downloader().progress();
        // Return not syncing if the synchronisation already completed
        if progress.current_block >= progress.highest_block {
            return Ok(Value::Bool(false));
        }
        let mut m = Fields::new();
        m.insert("startingBlock".into(), hex_u64(progress.starting_block));
        m.insert("currentBlock".into(), hex_u64(progress.current_block));
        m.insert("highestBlock".into(), hex_u64(progress.highest_block));
        m.insert("pulledStates".into(), hex_u64(progress.pulled_states));
        m.insert("knownStates".into(), hex_u64(progress.known_states));
        Ok(Value::Object(m))
    }

    pub fn get_privacy_precompile_address(&self) -> Result<Address, ApiError> {
        Ok(quorum_common::quorum::quorum_privacy_precompile_contract_address())
    }

    pub fn service(self) -> Service {
        let mut s = Service::named("*ethapi.PublicEthereumAPI");
        let a = self.clone();
        s = s.method_ctx("gasPrice", move |c: CallContext| a.gas_price(&c));
        let a = self.clone();
        s = s.method("syncing", move || a.syncing());
        let a = self;
        s.method("getPrivacyPrecompileAddress", move || a.get_privacy_precompile_address())
    }
}

/// `AccountResult` of `eth_getProof`
#[derive(Serialize)]
pub struct AccountResult {
    pub address: Address,
    #[serde(rename = "accountProof")]
    pub account_proof: Vec<String>,
    pub balance: Big,
    #[serde(rename = "codeHash")]
    pub code_hash: Hash,
    #[serde(serialize_with = "ser_u64")]
    pub nonce: u64,
    #[serde(rename = "storageHash")]
    pub storage_hash: Hash,
    #[serde(rename = "storageProof")]
    pub storage_proof: Vec<StorageResult>,
}

#[derive(Serialize)]
pub struct StorageResult {
    pub key: String,
    pub value: Big,
    pub proof: Vec<String>,
}

fn ser_u64<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hexutil::encode_u64(*v))
}

fn to_hex_slice(b: &[Vec<u8>]) -> Vec<String> {
    b.iter().map(|x| hexutil::encode(x)).collect()
}

/// `accessListResult`
#[derive(Serialize)]
pub struct AccessListResult {
    #[serde(rename = "accessList")]
    pub access_list: quorum_types::AccessList,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(rename = "gasUsed", serialize_with = "ser_u64")]
    pub gas_used: u64,
}

fn hash_to_big(h: &Hash) -> Big {
    Big::from(U256::from_be_bytes(h.0))
}

/// `PublicBlockChainAPI` provides an API to access the Ethereum blockchain. It offers only
/// methods that operate on public data that is freely available to anyone.
#[derive(Clone)]
pub struct PublicBlockChainApi {
    b: Arc<dyn Backend>,
}

impl PublicBlockChainApi {
    pub fn new(b: Arc<dyn Backend>) -> PublicBlockChainApi {
        PublicBlockChainApi { b }
    }

    /// `ChainId` is the EIP-155 replay-protection chain id for the current ethereum chain
    /// config.
    pub fn chain_id(&self) -> Result<Big, ApiError> {
        let config = self.b.chain_config();
        // if current block is at or past the EIP-155 replay-protection fork block, return
        // chainID from config
        if config.is_eip155(&self.b.current_block().number()) {
            // `(*hexutil.Big)(config.ChainID)`: a nil chain id marshals as null; a chain
            // with EIP-155 active always has one
            return Ok(Big::from(config.chain_id.unwrap_or_default()));
        }
        Err(err("chain not synced beyond EIP-155 replay-protection fork block"))
    }

    /// `GetPSI` returns the PSI that was resolved based on the client request
    pub fn get_psi(&self, ctx: &CallContext) -> Result<String, ApiError> {
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        Ok(psm.id.to_string())
    }

    /// `eth.PublicEthereumAPI.StorageRoot` (Quorum): the storage root of an account on the given
    /// (optional) block height; the latest block when none is given.
    pub fn storage_root(&self, ctx: &CallContext, addr: Address, block_nr: Option<BlockNumber>) -> Result<Hash, ApiError> {
        self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let bn = match block_nr {
            None => LATEST_BLOCK_NUMBER,
            Some(b) if b.0 == LATEST_BLOCK_NUMBER.0 => LATEST_BLOCK_NUMBER,
            // Go converts the number to uint64: pending (-2) is a header that does not exist
            Some(b) if b.0 < 0 => return Err(err("invalid block number")),
            Some(b) => b,
        };
        let Some((state, _)) = self.b.state_and_header_by_number(ctx, bn)? else { return Err(err("invalid block number")) };
        let root = if state.private_state.exist(&addr) { state.private_state.get_storage_root(&addr) } else { state.state.get_storage_root(&addr) };
        root.map_err(err)
    }

    /// `BlockNumber` returns the block number of the chain head.
    pub fn block_number(&self) -> Result<Uint64, ApiError> {
        // latest header should always be available
        let header = self.b.header_by_number(&CallContext::background(), LATEST_BLOCK_NUMBER)?.expect("latest header");
        Ok(Uint64(header.number.as_limbs()[0]))
    }

    fn state(&self, ctx: &CallContext, b: &BlockNumberOrHash) -> Result<Option<(ApiState, Arc<quorum_types::Header>)>, ApiError> {
        self.b.state_and_header_by_number_or_hash(ctx, b)
    }

    /// `GetBalance` returns the amount of wei for the given address in the state of the given
    /// block number.
    pub fn get_balance(&self, ctx: &CallContext, address: Address, b: BlockNumberOrHash) -> Result<Option<Big>, ApiError> {
        let Some((state, _)) = self.state(ctx, &b)? else { return Ok(None) };
        let r = Big::from(state.get_balance(&address));
        match state.error() {
            Some(e) => Err(err(e)),
            None => Ok(Some(r)),
        }
    }

    /// `GetProof` returns the Merkle-proof for a given account and optionally some storage
    /// keys.
    pub fn get_proof(&self, ctx: &CallContext, address: Address, storage_keys: Vec<String>, b: BlockNumberOrHash) -> Result<Option<AccountResult>, ApiError> {
        let Some((state, _)) = self.state(ctx, &b)? else { return Ok(None) };

        let mut storage_trie = state.storage_trie(&address);
        let mut storage_hash = quorum_common::EMPTY_ROOT_HASH;
        let mut code_hash = state.get_code_hash(&address);
        let mut storage_proof = Vec::with_capacity(storage_keys.len());

        // if we have a storageTrie, (which means the account exists), we can update the
        // storagehash
        if let Some(t) = storage_trie.as_mut() {
            storage_hash = t.hash();
        } else {
            // no storageTrie means the account does not exist, so the codeHash is the hash of
            // an empty bytearray.
            code_hash = quorum_common::keccak256(&[]);
        }

        // create the proof for the storageKeys
        for key in &storage_keys {
            if storage_trie.is_some() {
                let k = Hash::from_hex(key);
                let proof = state.get_storage_proof(&address, &k).map_err(err)?;
                storage_proof.push(StorageResult { key: key.clone(), value: hash_to_big(&state.get_state(&address, &k)), proof: to_hex_slice(&proof) });
            } else {
                storage_proof.push(StorageResult { key: key.clone(), value: Big::from(U256::ZERO), proof: Vec::new() });
            }
        }

        // create the accountProof
        let account_proof = state.get_proof(&address).map_err(err)?;

        let r = AccountResult {
            address,
            account_proof: to_hex_slice(&account_proof),
            balance: Big::from(state.get_balance(&address)),
            code_hash,
            nonce: state.get_nonce(&address),
            storage_hash,
            storage_proof,
        };
        match state.error() {
            Some(e) => Err(err(e)),
            None => Ok(Some(r)),
        }
    }

    fn total_difficulty(&self, ctx: &CallContext, hash: &Hash) -> Value {
        match self.b.get_td(ctx, hash) {
            Some(td) => hex_big(&td),
            None => Value::Null,
        }
    }

    /// `rpcMarshalHeader` uses the generalized output filler, then adds the total difficulty
    /// field.
    fn rpc_marshal_header(&self, ctx: &CallContext, header: &quorum_types::Header) -> Fields {
        let mut fields = rpc_marshal_header(header);
        fields.insert("totalDifficulty".into(), self.total_difficulty(ctx, &header.hash()));
        fields
    }

    fn rpc_marshal_block(&self, ctx: &CallContext, b: &quorum_types::Block, incl_tx: bool, full_tx: bool) -> Fields {
        let mut fields = rpc_marshal_block(b, incl_tx, full_tx);
        if incl_tx {
            fields.insert("totalDifficulty".into(), self.total_difficulty(ctx, &b.hash()));
        }
        fields
    }

    /// `GetHeaderByNumber` returns the requested canonical block header.
    pub fn get_header_by_number(&self, ctx: &CallContext, number: BlockNumber) -> Result<Option<Fields>, ApiError> {
        match self.b.header_by_number(ctx, number)? {
            Some(header) => {
                let mut response = self.rpc_marshal_header(ctx, &header);
                if number == PENDING_BLOCK_NUMBER {
                    // Pending header need to nil out a few fields
                    for f in ["hash", "nonce", "miner"] {
                        response.insert(f.into(), Value::Null);
                    }
                }
                Ok(Some(response))
            }
            None => Ok(None),
        }
    }

    /// `GetHeaderByHash` returns the requested header by hash.
    pub fn get_header_by_hash(&self, ctx: &CallContext, hash: Hash) -> Result<Option<Fields>, ApiError> {
        Ok(self.b.header_by_hash(ctx, &hash).ok().flatten().map(|h| self.rpc_marshal_header(ctx, &h)))
    }

    /// `GetBlockByNumber` returns the requested canonical block.
    pub fn get_block_by_number(&self, ctx: &CallContext, number: BlockNumber, full_tx: bool) -> Result<Option<Fields>, ApiError> {
        match self.b.block_by_number(ctx, number)? {
            Some(block) => {
                let mut response = self.rpc_marshal_block(ctx, &block, true, full_tx);
                if number == PENDING_BLOCK_NUMBER {
                    // Pending blocks need to nil out a few fields
                    for f in ["hash", "nonce", "miner"] {
                        response.insert(f.into(), Value::Null);
                    }
                }
                Ok(Some(response))
            }
            None => Ok(None),
        }
    }

    /// `GetBlockByHash` returns the requested block.
    pub fn get_block_by_hash(&self, ctx: &CallContext, hash: Hash, full_tx: bool) -> Result<Option<Fields>, ApiError> {
        match self.b.block_by_hash(ctx, &hash)? {
            Some(block) => Ok(Some(self.rpc_marshal_block(ctx, &block, true, full_tx))),
            None => Ok(None),
        }
    }

    fn uncle(&self, ctx: &CallContext, block: &quorum_types::Block, index: Uint) -> Option<Fields> {
        let uncles = block.uncles();
        if index.0 >= uncles.len() {
            log::debug!("Requested uncle not found number={} hash={} index={}", block.number_u64(), block.hash(), index.0);
            return None;
        }
        let b = quorum_types::Block::new_with_header(&uncles[index.0]);
        Some(self.rpc_marshal_block(ctx, &b, false, false))
    }

    /// `GetUncleByBlockNumberAndIndex` returns the uncle block for the given block number
    /// and index.
    pub fn get_uncle_by_block_number_and_index(&self, ctx: &CallContext, block_nr: BlockNumber, index: Uint) -> Result<Option<Fields>, ApiError> {
        match self.b.block_by_number(ctx, block_nr)? {
            Some(block) => Ok(self.uncle(ctx, &block, index)),
            None => Ok(None),
        }
    }

    pub fn get_uncle_by_block_hash_and_index(&self, ctx: &CallContext, hash: Hash, index: Uint) -> Result<Option<Fields>, ApiError> {
        match self.b.block_by_hash(ctx, &hash)? {
            Some(block) => Ok(self.uncle(ctx, &block, index)),
            None => Ok(None),
        }
    }

    pub fn get_uncle_count_by_block_number(&self, ctx: &CallContext, block_nr: BlockNumber) -> Option<Uint> {
        self.b.block_by_number(ctx, block_nr).ok().flatten().map(|b| Uint(b.uncles().len()))
    }

    pub fn get_uncle_count_by_block_hash(&self, ctx: &CallContext, hash: Hash) -> Option<Uint> {
        self.b.block_by_hash(ctx, &hash).ok().flatten().map(|b| Uint(b.uncles().len()))
    }

    /// `GetCode` returns the code stored at the given address in the state for the given
    /// block number.
    pub fn get_code(&self, ctx: &CallContext, address: Address, b: BlockNumberOrHash) -> Result<Option<Bytes>, ApiError> {
        let Some((state, _)) = self.state(ctx, &b)? else { return Ok(None) };
        let code = state.get_code(&address);
        match state.error() {
            Some(e) => Err(err(e)),
            None => Ok(Some(Bytes(code))),
        }
    }

    /// `GetStorageAt` returns the storage from the state at the given address, key and block
    /// number.
    pub fn get_storage_at(&self, ctx: &CallContext, address: Address, key: String, b: BlockNumberOrHash) -> Result<Option<Bytes>, ApiError> {
        let Some((state, _)) = self.state(ctx, &b)? else { return Ok(None) };
        let res = state.get_state(&address, &Hash::from_hex(&key));
        match state.error() {
            Some(e) => Err(err(e)),
            None => Ok(Some(Bytes(res.0.to_vec()))),
        }
    }

    /// `ToMessage` converts CallArgs to the Message type used by the core evm
    pub fn call_args_to_message(args: &CallArgs, global_gas_cap: u64) -> Message {
        // Set sender address or use zero address if none specified.
        let addr = args.from.unwrap_or_default();

        // Set default gas & gas price if none were set
        let mut gas = global_gas_cap;
        if gas == 0 {
            gas = u64::MAX / 2;
        }
        if let Some(g) = &args.gas {
            gas = g.0;
        }
        if global_gas_cap != 0 && global_gas_cap < gas {
            log::warn!("Caller gas above allowance, capping requested={} cap={}", gas, global_gas_cap);
            gas = global_gas_cap;
        }
        let gas_price = args.gas_price.as_ref().map(big_to_u256).unwrap_or_default();
        let value = args.value.as_ref().map(big_to_u256).unwrap_or_default();
        let data = args.data.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        let access_list = args.access_list.as_ref().map(|a| a.0.clone()).unwrap_or_default();

        Message::new(addr, args.to, 0, value, gas, gas_price, data, access_list, false)
    }

    /// `DoCall`
    pub fn do_call(
        ctx: &CallContext,
        b: &dyn Backend,
        args: &CallArgs,
        block_nr_or_hash: &BlockNumberOrHash,
        timeout: Duration,
        global_gas_cap: u64,
    ) -> Result<quorum_core::state_transition::ExecutionResult, ApiError> {
        let start = Instant::now();
        let res = Self::do_call_inner(ctx, b, args, block_nr_or_hash, timeout, global_gas_cap);
        log::debug!("Executing EVM call finished runtime={:?}", start.elapsed());
        res
    }

    fn do_call_inner(
        ctx: &CallContext,
        b: &dyn Backend,
        args: &CallArgs,
        block_nr_or_hash: &BlockNumberOrHash,
        timeout: Duration,
        global_gas_cap: u64,
    ) -> Result<quorum_core::state_transition::ExecutionResult, ApiError> {
        // Go: `if state == nil || err != nil { return nil, err }` (a nil result with a nil
        // error is unreachable, the callers would dereference nil)
        let (state, header) = b.state_and_header_by_number_or_hash(ctx, block_nr_or_hash)?.expect("state and header");

        // Get a new instance of the EVM.
        let msg = Self::call_args_to_message(args, global_gas_cap);
        let mut evm = b.get_evm(ctx, &msg, &state, &header, None)?;

        // Wait for the timeout and cancel the evm. Even if the EVM has finished, cancelling
        // may be done (repeatedly)
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let timer = if timeout > Duration::ZERO {
            let handle = evm.cancel_handle();
            let done2 = done.clone();
            Some(std::thread::spawn(move || {
                let deadline = Instant::now() + timeout;
                while Instant::now() < deadline {
                    if done2.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1).min(deadline - Instant::now()));
                }
                handle.store(true, std::sync::atomic::Ordering::SeqCst);
            }))
        } else {
            None
        };

        // Execute the message.
        let mut gp = GasPool(u64::MAX);
        let result = apply_message(&mut evm, &msg, &mut gp);
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(t) = timer {
            let _ = t.join();
        }

        // If the timer caused an abort, return an appropriate error message
        if evm.cancelled() {
            return Err(err(format!("execution aborted (timeout = {})", go_duration(timeout))));
        }
        match result {
            Err(apply_err) => Err(err(format!("err: {} (supplied gas {})", apply_err, msg.gas()))),
            Ok(r) => Ok(r),
        }
    }

    /// `Call` executes the given transaction on the state for the given block number.
    ///
    /// Note, this function doesn't make and changes in the state/blockchain and is useful to
    /// execute and retrieve values. (Quorum: the state overrides are parsed but not applied,
    /// as in Go, where the application is commented out.)
    pub fn call(&self, ctx: &CallContext, args: CallArgs, b: BlockNumberOrHash, _overrides: Option<StateOverride>) -> Result<Bytes, ApiError> {
        let result = Self::do_call(ctx, &*self.b, &args, &b, self.b.call_time_out(), self.b.rpc_gas_cap())?;
        // If the result contains a revert reason, try to unpack and return it.
        if result.revert().map_or(false, |r| !r.is_empty()) {
            return Err(new_revert_error(&result));
        }
        match &result.err {
            Some(e) => Err(err(e.to_string())),
            None => Ok(Bytes(result.return_())),
        }
    }

    /// `DoEstimateGas`
    pub fn do_estimate_gas(ctx: &CallContext, b: &dyn Backend, mut args: CallArgs, block_nr_or_hash: &BlockNumberOrHash, gas_cap: u64) -> Result<u64, ApiError> {
        // Binary search the gas requirement, as it may be higher than the amount used
        let mut lo: u64 = TX_GAS - 1;
        let mut hi: u64;

        // Use zero address if sender unspecified.
        if args.from.is_none() {
            args.from = Some(Address::default());
        }
        // Determine the highest gas limit can be used during the estimation.
        match &args.gas {
            Some(g) if g.0 >= TX_GAS => hi = g.0,
            _ => {
                // Retrieve the block to act as the gas ceiling
                let block = b.block_by_number_or_hash(ctx, block_nr_or_hash)?;
                match block {
                    None => return Err(err("block not found")),
                    Some(block) => hi = block.gas_limit(),
                }
            }
        }
        // Recap the highest gas limit with account's available balance.
        if let Some(gp) = &args.gas_price {
            if gp.to_int().bits() != 0 {
                let state = b.state_and_header_by_number_or_hash(ctx, block_nr_or_hash)?;
                let (state, _) = state.expect("state");
                let balance = state.get_balance(&args.from.unwrap());
                let mut available = balance;
                if let Some(v) = &args.value {
                    let v = big_to_u256(v);
                    if v >= available {
                        return Err(err("insufficient funds for transfer"));
                    }
                    available -= v;
                }
                let allowance = available / big_to_u256(gp);

                // If the allowance is larger than maximum uint64, skip checking
                if allowance <= U256::from(u64::MAX) && hi > allowance.as_limbs()[0] {
                    let transfer = args.value.as_ref().map(big_to_u256).unwrap_or_default();
                    log::warn!(
                        "Gas estimation capped by limited funds original={} balance={} sent={} gasprice={} fundable={}",
                        hi,
                        balance,
                        transfer,
                        big_to_u256(gp),
                        allowance
                    );
                    hi = allowance.as_limbs()[0];
                }
            }
        }
        // Recap the highest gas allowance with specified gascap.
        if gas_cap != 0 && hi > gas_cap {
            log::warn!("Caller gas above allowance, capping requested={} cap={}", hi, gas_cap);
            hi = gas_cap;
        }
        let cap = hi;

        // Create a helper to check if a gas allowance results in an executable transaction
        let executable = |gas: u64, args: &mut CallArgs| -> Result<(bool, Option<quorum_core::state_transition::ExecutionResult>), ApiError> {
            args.gas = Some(Uint64(gas));
            match Self::do_call(ctx, b, args, block_nr_or_hash, Duration::ZERO, gas_cap) {
                Err(e) => {
                    // errors.Is(err, core.ErrIntrinsicGas): the wrapped apply error
                    if e.to_string().starts_with("err: intrinsic gas too low") {
                        return Ok((true, None)); // Special case, raise gas limit
                    }
                    Err(e) // Bail out
                }
                Ok(r) => Ok((r.failed(), Some(r))),
            }
        };
        // Execute the binary search and hone in on an executable gas limit
        while lo + 1 < hi {
            let mid = (hi + lo) / 2;
            // If the error is not nil(consensus error), it means the provided message call or
            // transaction will never be accepted no matter how much gas it is assigned.
            // Return the error directly, don't struggle any more.
            let (failed, _) = executable(mid, &mut args)?;
            if failed {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        // Reject the transaction as invalid if it still fails at the highest allowance
        if hi == cap {
            let (failed, result) = executable(hi, &mut args)?;
            if failed {
                if let Some(result) = &result {
                    if result.err != Some(quorum_core::error::Error::Vm(quorum_vm::VmError::OutOfGas)) {
                        if result.revert().map_or(false, |r| !r.is_empty()) {
                            return Err(new_revert_error(result));
                        }
                        return Err(err(result.err.as_ref().map(|e| e.to_string()).unwrap_or_default()));
                    }
                }
                // Otherwise, the specified gas cap is too low
                return Err(err(format!("gas required exceeds allowance ({})", cap)));
            }
        }

        // QUORUM
        //
        // We don't know if this is going to be a private or public transaction. It is
        // possible to have a data field that has a lower intrinsic value than the PTM hash so
        // this checks that if we were to place a PTM hash (with all non-zero values) here then
        // the transaction would still run. This makes the return value a potential
        // over-estimate of gas, rather than the exact cost to run right now.
        //
        // if the transaction has a value then it cannot be private, so we can skip this check
        if let Some(v) = &args.value {
            if v.to_int().bits() == 0 {
                let current = b.current_header().number;
                let config = b.chain_config();
                let homestead = config.is_homestead(&current);
                let istanbul = config.is_istanbul(&current);

                let data = args.data.as_ref().map(|d| d.0.clone()).unwrap_or_default();
                let access_list = args.access_list.as_ref().map(|a| a.0.clone()).unwrap_or_default();
                let public = intrinsic_gas(&data, &access_list, args.to.is_none(), homestead, istanbul).map_err(|e| err(e.to_string()))?;
                let private = intrinsic_gas(&hexutil::from_hex_lossy(quorum_common::quorum::MAX_PRIVATE_INTRINSIC_DATA_HEX), &access_list, args.to.is_none(), homestead, istanbul)
                    .map_err(|e| err(e.to_string()))?;

                if private > public {
                    if u64::MAX - hi < private - public {
                        return Err(err("private intrinsic gas addition exceeds allowance"));
                    }
                    return Ok(hi + (private - public));
                }
            }
        }
        // END QUORUM

        Ok(hi)
    }

    /// `EstimateGas` returns an estimate of the amount of gas needed to execute the given
    /// transaction against the current pending block.
    pub fn estimate_gas(&self, ctx: &CallContext, args: CallArgs, b: Option<BlockNumberOrHash>) -> Result<Uint64, ApiError> {
        let b = b.unwrap_or_else(|| BlockNumberOrHash::with_number(PENDING_BLOCK_NUMBER));
        Self::do_estimate_gas(ctx, &*self.b, args, &b, self.b.rpc_gas_cap()).map(Uint64)
    }

    /// `CreateAccessList` creates a EIP-2930 type AccessList for the given transaction.
    ///
    /// In GoQuorum the state handed out by the backend (`EthAPIState`) is converted with
    /// `db.(*state.StateDB)`, which panics once the arguments are valid (the RPC server turns the
    /// panic into "method handler crashed"); the same happens here.
    pub fn create_access_list(&self, ctx: &CallContext, args: SendTxArgs, b: Option<BlockNumberOrHash>) -> Result<AccessListResult, ApiError> {
        let b = b.unwrap_or_else(|| BlockNumberOrHash::with_number(PENDING_BLOCK_NUMBER));
        let (_db, _header) = self.b.state_and_header_by_number_or_hash(ctx, &b)?.expect("state");
        let mut args = args;
        crate::tx_api::set_defaults(ctx, &*self.b, &mut args)?;
        panic!("interface conversion: vm.MinimalApiState is eth.EthAPIState, not *state.StateDB")
    }

    /// `GetQuorumPayload` returns the contents of a private transaction
    pub fn get_quorum_payload(&self, ctx: &CallContext, digest_hex: String) -> Result<String, ApiError> {
        let ptm = quorum_private::p().filter(|_| quorum_private::is_quorum_privacy_enabled()).ok_or_else(|| err("PrivateTransactionManager is not enabled"))?;
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let digest = parse_digest(&digest_hex)?;
        let (_, managed_parties, data, _) = ptm.receive(&digest).map_err(|e| err(e.to_string()))?;
        if self.b.psmr().not_include_any(&psm, &managed_parties) {
            return Ok("0x".into());
        }
        Ok(format!("0x{}", hex::encode(data.unwrap_or_default())))
    }

    /// `GetQuorumPayloadExtra`
    pub fn get_quorum_payload_extra(&self, ctx: &CallContext, digest_hex: String) -> Result<Option<Value>, ApiError> {
        let ptm = quorum_private::p().filter(|_| quorum_private::is_quorum_privacy_enabled()).ok_or_else(|| err("PrivateTransactionManager is not enabled"))?;
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let digest = parse_digest(&digest_hex)?;
        let (_, managed_parties, data, extra) = ptm.receive(&digest).map_err(|e| err(e.to_string()))?;
        if self.b.psmr().not_include_any(&psm, &managed_parties) {
            return Ok(None);
        }
        let is_sender = if psm.addresses.is_empty() {
            ptm.is_sender(&digest).unwrap_or(false)
        } else {
            // Go dereferences `extraMetaData` (a nil one panics)
            let extra = extra.as_ref().expect("extra metadata");
            !self.b.psmr().not_include_any(&psm, std::slice::from_ref(&extra.sender))
        };
        Ok(Some(quorum_payload_extra_json(&format!("0x{}", hex::encode(data.unwrap_or_default())), extra.as_ref(), is_sender)))
    }

    /// `DecryptQuorumPayload` returns the decrypted version of the input transaction
    pub fn decrypt_quorum_payload(&self, ctx: &CallContext, payload_hex: String) -> Result<Option<Value>, ApiError> {
        let ptm = quorum_private::p().filter(|_| quorum_private::is_quorum_privacy_enabled()).ok_or_else(|| err("PrivateTransactionManager is not enabled"))?;
        let psm = self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        if payload_hex.len() < 3 {
            return Err(err("Invalid payload hex"));
        }
        let hexs = payload_hex.strip_prefix("0x").unwrap_or(&payload_hex);
        let b = go_hex_decode(hexs).map_err(err)?;
        let payload: quorum_common::DecryptRequest = serde_json::from_slice(&b).map_err(|e| err(e.to_string()))?;
        // if we are MPS and the sender is not part of the resolved PSM - return empty
        if !psm.addresses.is_empty() {
            let sender = quorum_common::base64::encode_std(&payload.sender_key);
            if self.b.psmr().not_include_any(&psm, &[sender]) {
                return Ok(None);
            }
        }
        let (data, extra) = ptm.decrypt_payload(&payload).map_err(|e| err(e.to_string()))?;
        Ok(Some(quorum_payload_extra_json(&format!("0x{}", hex::encode(data)), Some(&extra), true)))
    }

    pub fn service(self) -> Service {
        let mut s = Service::named("*ethapi.PublicBlockChainAPI");
        macro_rules! reg {
            ($name:expr, $a:ident, $f:expr) => {{
                let $a = self.clone();
                s = s.method_ctx($name, $f);
            }};
        }
        reg!("chainId", a, move |_c: CallContext| a.chain_id());
        reg!("getPSI", a, move |c: CallContext| a.get_psi(&c));
        reg!("storageRoot", a, move |c: CallContext, ad: Address, b: Option<BlockNumber>| a.storage_root(&c, ad, b));
        reg!("blockNumber", a, move |_c: CallContext| a.block_number());
        reg!("getBalance", a, move |c: CallContext, ad: Address, b: BlockNumberOrHash| a.get_balance(&c, ad, b));
        reg!("getProof", a, move |c: CallContext, ad: Address, k: Vec<String>, b: BlockNumberOrHash| a.get_proof(&c, ad, k, b));
        reg!("getHeaderByNumber", a, move |c: CallContext, n: BlockNumber| a.get_header_by_number(&c, n));
        reg!("getHeaderByHash", a, move |c: CallContext, h: Hash| a.get_header_by_hash(&c, h));
        reg!("getBlockByNumber", a, move |c: CallContext, n: BlockNumber, f: bool| a.get_block_by_number(&c, n, f));
        reg!("getBlockByHash", a, move |c: CallContext, h: Hash, f: bool| a.get_block_by_hash(&c, h, f));
        reg!("getUncleByBlockNumberAndIndex", a, move |c: CallContext, n: BlockNumber, i: Uint| a.get_uncle_by_block_number_and_index(&c, n, i));
        reg!("getUncleByBlockHashAndIndex", a, move |c: CallContext, h: Hash, i: Uint| a.get_uncle_by_block_hash_and_index(&c, h, i));
        reg!("getUncleCountByBlockNumber", a, move |c: CallContext, n: BlockNumber| Ok::<_, ApiError>(a.get_uncle_count_by_block_number(&c, n)));
        reg!("getUncleCountByBlockHash", a, move |c: CallContext, h: Hash| Ok::<_, ApiError>(a.get_uncle_count_by_block_hash(&c, h)));
        reg!("getCode", a, move |c: CallContext, ad: Address, b: BlockNumberOrHash| a.get_code(&c, ad, b));
        reg!("getStorageAt", a, move |c: CallContext, ad: Address, k: String, b: BlockNumberOrHash| a.get_storage_at(&c, ad, k, b));
        reg!("call", a, move |c: CallContext, args: CallArgs, b: BlockNumberOrHash, o: Option<StateOverride>| a.call(&c, args, b, o));
        reg!("estimateGas", a, move |c: CallContext, args: CallArgs, b: Option<BlockNumberOrHash>| a.estimate_gas(&c, args, b));
        reg!("createAccessList", a, move |c: CallContext, args: SendTxArgs, b: Option<BlockNumberOrHash>| a.create_access_list(&c, args, b));
        reg!("getQuorumPayload", a, move |c: CallContext, d: String| a.get_quorum_payload(&c, d));
        reg!("getQuorumPayloadExtra", a, move |c: CallContext, d: String| a.get_quorum_payload_extra(&c, d));
        reg!("decryptQuorumPayload", a, move |c: CallContext, d: String| a.decrypt_quorum_payload(&c, d));
        s
    }
}

fn parse_digest(digest_hex: &str) -> Result<quorum_common::EncryptedPayloadHash, ApiError> {
    if digest_hex.len() < 3 {
        return Err(err("Invalid digest hex"));
    }
    let h = digest_hex.strip_prefix("0x").unwrap_or(digest_hex);
    let b = go_hex_decode(h).map_err(err)?;
    if b.len() != quorum_common::ENCRYPTED_PAYLOAD_HASH_LENGTH {
        return Err(err(format!("Expected a Quorum digest of length 64, but got {}", b.len())));
    }
    Ok(quorum_common::bytes_to_encrypted_payload_hash(&b))
}

/// `json.Marshal` of an `engine.QuorumPayloadExtra` (no JSON tags: the field names are the
/// keys).
pub fn quorum_payload_extra_json(payload: &str, extra: Option<&quorum_private::engine::ExtraMetadata>, is_sender: bool) -> Value {
    let mut m = Fields::new();
    m.insert("Payload".into(), Value::String(payload.to_string()));
    m.insert(
        "ExtraMetaData".into(),
        match extra {
            None => Value::Null,
            Some(e) => {
                let mut x = Fields::new();
                let mut hashes = e.ac_hashes.to_base64s();
                hashes.sort();
                x.insert("ACHashes".into(), to_value(&hashes));
                x.insert("ACMerkleRoot".into(), to_value(&e.ac_merkle_root));
                x.insert("PrivacyFlag".into(), Value::from(e.privacy_flag.0));
                let nil_if_empty = |v: &Vec<String>| if v.is_empty() { Value::Null } else { to_value(v) };
                x.insert("ManagedParties".into(), nil_if_empty(&e.managed_parties));
                x.insert("Sender".into(), Value::String(e.sender.clone()));
                x.insert("MandatoryRecipients".into(), nil_if_empty(&e.mandatory_recipients));
                Value::Object(x)
            }
        },
    );
    m.insert("IsSender".into(), Value::Bool(is_sender));
    Value::Object(m)
}

/// Go `time.Duration.String()` for the durations the API prints.
pub fn go_duration(d: Duration) -> String {
    let ns = d.as_nanos();
    if ns == 0 {
        return "0s".into();
    }
    if ns < 1_000 {
        return format!("{}ns", ns);
    }
    if ns < 1_000_000 {
        return format!("{}µs", trim_float(ns as f64 / 1e3));
    }
    if ns < 1_000_000_000 {
        return format!("{}ms", trim_float(ns as f64 / 1e6));
    }
    let secs = ns as f64 / 1e9;
    let total_s = ns / 1_000_000_000;
    let (h, m) = (total_s / 3600, (total_s % 3600) / 60);
    let s = secs - (h * 3600 + m * 60) as f64;
    let mut out = String::new();
    if h > 0 {
        out.push_str(&format!("{}h", h));
    }
    if h > 0 || m > 0 {
        out.push_str(&format!("{}m", m));
    }
    out.push_str(&format!("{}s", trim_float(s)));
    out
}

fn trim_float(f: f64) -> String {
    let s = format!("{:.9}", f);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}
