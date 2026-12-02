//! `PublicDebugAPI` and `PrivateDebugAPI` of `eth/api.go` (the `debug` namespace of the `eth`
//! service, next to the ones of `internal/ethapi`): the state dumps, the private state roots
//! (Quorum) and the preimages.
//! `GetBadBlocks`, `StorageRangeAt` and `GetModifiedAccountsByNumber/Hash` of the private API.

use crate::backend::{ApiError, Backend};
use crate::eth_api::err;
use quorum_common::{Address, Hash};
use quorum_rpc::{BlockNumber, BlockNumberOrHash, CallContext, Service};
use serde_json::value::RawValue;

const PENDING_BLOCK_NUMBER: BlockNumber = BlockNumber(-2);
const LATEST_BLOCK_NUMBER: BlockNumber = BlockNumber(-1);

/// The JSON of a dump as the dump's own `Serialize` writes it (Go's field order and key sorting),
/// kept as it is.
fn raw<T: serde::Serialize>(v: &T) -> Result<Box<RawValue>, ApiError> {
    let s = serde_json::to_string(v).map_err(|e| err(e.to_string()))?;
    RawValue::from_string(s).map_err(|e| err(e.to_string()))
}
use std::sync::Arc;

/// `AccountRangeMaxResults` is the maximum number of results to be returned per call.
pub const ACCOUNT_RANGE_MAX_RESULTS: i64 = 256;

/// Go `eth.PublicDebugAPI`.
#[derive(Clone)]
pub struct EthPublicDebugApi {
    b: Arc<dyn Backend>,
}

impl EthPublicDebugApi {
    pub fn new(b: Arc<dyn Backend>) -> Self {
        EthPublicDebugApi { b }
    }

    /// Go `getStateDbsFromBlockNumber`: the public and the private state of the block (of the PSI
    /// of the request).
    fn state_dbs(&self, ctx: &CallContext, number: BlockNumber) -> Result<crate::backend::ApiState, ApiError> {
        // `ResolveForUserContext` comes first
        self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        if number == PENDING_BLOCK_NUMBER {
            // the pending block and the pending state from the miner
            return match self.b.state_and_header_by_number(ctx, number)? {
                Some((s, _)) => Ok(s),
                None => Err(err("state not available")),
            };
        }
        if self.b.block_by_number(ctx, number)?.is_none() {
            return Err(err(format!("block #{} not found", number.0)));
        }
        match self.b.state_and_header_by_number(ctx, number)? {
            Some((s, _)) => Ok(s),
            None => Err(err("state not available")),
        }
    }

    /// `DumpBlock` retrieves the entire state of the database at a given block. Quorum adds an
    /// additional parameter to support private state dump.
    pub fn dump_block(&self, ctx: &CallContext, number: BlockNumber, typ: Option<String>) -> Result<Box<RawValue>, ApiError> {
        let s = self.state_dbs(ctx, number)?;
        if typ.as_deref() == Some("private") {
            return raw(&s.private_state.raw_dump(false, false, true));
        }
        raw(&s.state.raw_dump(false, false, true))
    }

    /// `PrivateStateRoot`: the root of the private state (of the PSI of the request).
    pub fn private_state_root(&self, ctx: &CallContext, number: BlockNumber) -> Result<Hash, ApiError> {
        let s = self.state_dbs(ctx, number)?;
        Ok(s.private_state.intermediate_root(true))
    }

    /// `DefaultStateRoot`: the root of the private state of the default PSI, whatever the PSI of
    /// the request is.
    pub fn default_state_root(&self, number: BlockNumber) -> Result<Hash, ApiError> {
        Ok(self.b.default_private_state(number)?.intermediate_root(true))
    }

    /// `AccountRange` enumerates all accounts in the given block and start point in paging request.
    #[allow(clippy::too_many_arguments)]
    pub fn account_range(&self, ctx: &CallContext, b: BlockNumberOrHash, start: Option<String>, max_results: i64, nocode: bool, nostorage: bool, incompletes: bool) -> Result<Box<RawValue>, ApiError> {
        self.b.psmr().resolve_for_user_context(ctx.private_state_identifier()).map_err(err)?;
        let start = match start {
            None => Vec::new(),
            Some(s) => quorum_common::base64::decode_std(s.as_bytes()).map_err(|e| err(format!("invalid argument 1: {e}")))?,
        };
        let s = if let (number, true) = b.number() {
            self.state_dbs(ctx, number)?
        } else if let (hash, true) = b.hash() {
            if self.b.block_by_hash(ctx, &hash)?.is_none() {
                return Err(err(format!("block {} not found", hash.hex())));
            }
            match self.b.state_and_header_by_number_or_hash(ctx, &BlockNumberOrHash { block_number: None, block_hash: Some(hash), require_canonical: false })? {
                Some((s, _)) => s,
                None => return Err(err("state not available")),
            }
        } else {
            return Err(err("either block number or block hash must be specified"));
        };
        let max = if max_results > ACCOUNT_RANGE_MAX_RESULTS || max_results <= 0 { ACCOUNT_RANGE_MAX_RESULTS } else { max_results };
        raw(&s.state.iterator_dump(nocode, nostorage, incompletes, &start, max as usize))
    }

    /// `DumpAddress` retrieves the state of an address at a given block (private state first).
    pub fn dump_address(&self, ctx: &CallContext, address: Address, number: BlockNumber) -> Result<Box<RawValue>, ApiError> {
        let s = self.state_dbs(ctx, number)?;
        if let (d, true) = s.private_state.dump_address(&address) {
            return raw(&d);
        }
        if let (d, true) = s.state.dump_address(&address) {
            return raw(&d);
        }
        Err(err("error retrieving state"))
    }

    pub fn service(self) -> Service {
        let (a1, a2, a3, a4, a5) = (self.clone(), self.clone(), self.clone(), self.clone(), self);
        Service::named("*eth.PublicDebugAPI")
            .method_ctx("dumpBlock", move |c: CallContext, n: BlockNumber, t: Option<String>| a1.dump_block(&c, n, t))
            .method_ctx("privateStateRoot", move |c: CallContext, n: BlockNumber| a2.private_state_root(&c, n))
            .method("defaultStateRoot", move |n: BlockNumber| a3.default_state_root(n))
            .method_ctx("accountRange", move |c: CallContext, b: BlockNumberOrHash, s: Option<String>, m: i64, nc: bool, ns: bool, inc: bool| a4.account_range(&c, b, s, m, nc, ns, inc))
            .method_ctx("dumpAddress", move |c: CallContext, a: Address, n: BlockNumber| a5.dump_address(&c, a, n))
    }
}

/// Go `eth.PrivateDebugAPI`.
#[derive(Clone)]
pub struct EthPrivateDebugApi {
    b: Arc<dyn Backend>,
}

/// Go `StorageRangeResult`.
#[derive(serde::Serialize)]
pub struct StorageRangeResult {
    pub storage: std::collections::BTreeMap<Hash, StorageEntry>,
    #[serde(rename = "nextKey")]
    pub next_key: Option<Hash>,
}

/// Go `storageEntry`.
#[derive(serde::Serialize)]
pub struct StorageEntry {
    pub key: Option<Hash>,
    pub value: Hash,
}

/// Go `BadBlockArgs`.
#[derive(serde::Serialize)]
pub struct BadBlockArgs {
    pub hash: Hash,
    pub block: serde_json::Value,
    pub rlp: String,
}

/// Go `AccountRangeMaxResults`-style helper: `storageRangeAt`.
fn storage_range_at(st: &mut quorum_trie::SecureTrie, start: &[u8], max_result: i64) -> Result<StorageRangeResult, ApiError> {
    let mut it = quorum_trie::Iterator::new(st.node_iterator(start));
    let mut result = StorageRangeResult { storage: Default::default(), next_key: None };
    let mut i = 0;
    while i < max_result && it.next() {
        let (content, _) = quorum_rlp::split_string(&it.value).map_err(|e| err(e.to_string()))?;
        let mut e = StorageEntry { key: None, value: Hash::from_slice(content) };
        if let Some(preimage) = st.get_key(&it.key) {
            e.key = Some(Hash::from_slice(&preimage));
        }
        result.storage.insert(Hash::from_slice(&it.key), e);
        i += 1;
    }
    // Add the 'next key' so clients can continue downloading.
    if it.next() {
        result.next_key = Some(Hash::from_slice(&it.key));
    }
    Ok(result)
}

impl EthPrivateDebugApi {
    pub fn new(b: Arc<dyn Backend>) -> Self {
        EthPrivateDebugApi { b }
    }

    /// `Preimage` is a debug API function that returns the preimage for a sha3 hash, if known.
    pub fn preimage(&self, hash: Hash) -> Result<quorum_common::Bytes, ApiError> {
        let p = quorum_ethdb::rawdb::read_preimage(&*self.b.chain_db(), &hash);
        if !p.is_empty() {
            return Ok(quorum_common::Bytes(p));
        }
        Err(err("unknown preimage"))
    }

    /// `GetBadBlocks` returns a list of the last 'bad blocks' that the client has seen on the
    /// network and returns them as a JSON list of block-hashes.
    pub fn get_bad_blocks(&self) -> Result<Vec<BadBlockArgs>, ApiError> {
        let blocks = quorum_ethdb::rawdb::read_all_bad_blocks(&*self.b.chain_db());
        let mut results = Vec::with_capacity(blocks.len());
        for block in &blocks {
            let rlp = format!("0x{}", hex::encode(quorum_rlp::encode(block)));
            let fields = crate::marshal::rpc_marshal_block(block, true, true);
            results.push(BadBlockArgs { hash: block.hash(), block: serde_json::Value::Object(fields), rlp });
        }
        Ok(results)
    }

    /// `StorageRangeAt` returns the storage at the given block height and transaction index.
    pub fn storage_range_at(&self, ctx: &CallContext, block_hash: Hash, tx_index: i64, contract_address: Address, key_start: quorum_common::Bytes, max_result: i64) -> Result<StorageRangeResult, ApiError> {
        // Retrieve the block
        let block = self.b.block_by_hash(ctx, &block_hash)?.ok_or_else(|| err(format!("block {} not found", block_hash.hex())))?;
        let st = self.b.storage_trie_at_transaction(ctx, &block, tx_index, &contract_address)?;
        let mut st = st.ok_or_else(|| err(format!("account {} doesn't exist", hex::encode(contract_address.as_ref()))))?;
        storage_range_at(&mut st, &key_start.0, max_result)
    }

    /// `GetModifiedAccountsByNumber` returns all accounts that have changed between the two
    /// blocks specified. With one parameter, returns the list of accounts modified in the
    /// specified block.
    pub fn get_modified_accounts_by_number(&self, ctx: &CallContext, start_num: u64, end_num: Option<u64>) -> Result<Option<Vec<Address>>, ApiError> {
        let mut start_block = self.b.block_by_number(ctx, BlockNumber(start_num as i64))?.ok_or_else(|| err(format!("start block {:x} not found", start_num)))?;
        let end_block;
        match end_num {
            None => {
                end_block = start_block.clone();
                start_block = self.b.block_by_hash(ctx, &end_block.parent_hash())?.ok_or_else(|| err(format!("block {:x} has no parent", end_block.number())))?;
            }
            Some(n) => {
                end_block = self.b.block_by_number(ctx, BlockNumber(n as i64))?.ok_or_else(|| err(format!("end block {} not found", n)))?;
            }
        }
        self.get_modified_accounts(&start_block, &end_block)
    }

    /// `GetModifiedAccountsByHash` returns all accounts that have changed between the two blocks
    /// specified. With one parameter, returns the list of accounts modified in the specified block.
    pub fn get_modified_accounts_by_hash(&self, ctx: &CallContext, start_hash: Hash, end_hash: Option<Hash>) -> Result<Option<Vec<Address>>, ApiError> {
        let mut start_block = self.b.block_by_hash(ctx, &start_hash)?.ok_or_else(|| err(format!("start block {} not found", hex::encode(start_hash.0))))?;
        let end_block;
        match end_hash {
            None => {
                end_block = start_block.clone();
                start_block = self.b.block_by_hash(ctx, &end_block.parent_hash())?.ok_or_else(|| err(format!("block {:x} has no parent", end_block.number())))?;
            }
            Some(h) => {
                end_block = self.b.block_by_hash(ctx, &h)?.ok_or_else(|| err(format!("end block {} not found", hex::encode(h.0))))?;
            }
        }
        self.get_modified_accounts(&start_block, &end_block)
    }

    fn get_modified_accounts(&self, start_block: &quorum_types::Block, end_block: &quorum_types::Block) -> Result<Option<Vec<Address>>, ApiError> {
        if start_block.number_u64() >= end_block.number_u64() {
            return Err(err(format!("start block height ({}) must be less than end block height ({})", start_block.number_u64(), end_block.number_u64())));
        }
        let triedb = self.b.trie_db();
        let mut old_trie = quorum_trie::SecureTrie::new(start_block.root(), triedb.clone()).map_err(|e| err(e.to_string()))?;
        let mut new_trie = quorum_trie::SecureTrie::new(end_block.root(), triedb).map_err(|e| err(e.to_string()))?;
        let (diff, _) = quorum_trie::new_difference_iterator(old_trie.node_iterator(&[]), new_trie.node_iterator(&[]));
        let mut iter = quorum_trie::Iterator::new(diff);
        let mut dirty = Vec::new();
        while iter.next() {
            match new_trie.get_key(&iter.key) {
                Some(key) => dirty.push(Address::from_slice(&key)),
                None => return Err(err(format!("no preimage found for hash {}", hex::encode(&iter.key)))),
            }
        }
        // Go's `var dirty []common.Address` stays nil (JSON null) when nothing changed
        Ok(if dirty.is_empty() { None } else { Some(dirty) })
    }

    pub fn service(self) -> Service {
        let (a1, a2, a3, a4) = (self.clone(), self.clone(), self.clone(), self.clone());
        Service::named("*eth.PrivateDebugAPI")
            .method("preimage", move |h: Hash| self.preimage(h))
            .method("getBadBlocks", move || a1.get_bad_blocks())
            .method_ctx("storageRangeAt", move |c: CallContext, h: Hash, i: i64, a: Address, k: quorum_common::Bytes, m: i64| a2.storage_range_at(&c, h, i, a, k, m))
            .method_ctx("getModifiedAccountsByNumber", move |c: CallContext, s: u64, e: Option<u64>| a3.get_modified_accounts_by_number(&c, s, e))
            .method_ctx("getModifiedAccountsByHash", move |c: CallContext, s: Hash, e: Option<Hash>| a4.get_modified_accounts_by_hash(&c, s, e))
    }
}
