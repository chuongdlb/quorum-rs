//! `PublicDebugAPI` and `PrivateDebugAPI` of `eth/api.go` (the `debug` namespace of the `eth`
//! service, next to the ones of `internal/ethapi`): the state dumps, the private state roots
//! (Quorum) and the preimages.
//!
//! Not ported: `GetBadBlocks`, `StorageRangeAt`, `GetModifiedAccountsByNumber/Hash` (see the
//! gaps of the hand-back).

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

    pub fn service(self) -> Service {
        Service::named("*eth.PrivateDebugAPI").method("preimage", move |h: Hash| self.preimage(h))
    }
}
