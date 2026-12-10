//! `PublicTxPoolAPI`, `PublicDebugAPI`, `PrivateDebugAPI` and `PublicNetAPI` of
//! `internal/ethapi/api.go`.

use crate::backend::{ApiError, Backend};
use crate::eth_api::err;
use crate::marshal::*;
use quorum_common::hexutil::Uint;
use quorum_common::Address;
use quorum_rpc::{BlockNumber, CallContext, Service};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// `PublicTxPoolAPI` offers an API for the transaction pool. It only operates on data that is
/// non confidential.
#[derive(Clone)]
pub struct PublicTxPoolApi {
    b: Arc<dyn Backend>,
}

impl PublicTxPoolApi {
    pub fn new(b: Arc<dyn Backend>) -> PublicTxPoolApi {
        PublicTxPoolApi { b }
    }

    fn flatten<T: serde::Serialize>(&self, f: impl Fn(&quorum_types::Transaction) -> T) -> BTreeMap<&'static str, BTreeMap<String, BTreeMap<String, T>>> {
        let mut content = BTreeMap::new();
        content.insert("pending", BTreeMap::new());
        content.insert("queued", BTreeMap::new());
        let (pending, queue) = self.b.tx_pool_content();
        for (name, set) in [("pending", pending), ("queued", queue)] {
            for (account, txs) in set {
                let mut dump = BTreeMap::new();
                for tx in &txs {
                    dump.insert(tx.nonce().to_string(), f(tx));
                }
                content.get_mut(name).unwrap().insert(account.hex(), dump);
            }
        }
        content
    }

    /// `Content` returns the transactions contained within the transaction pool.
    pub fn content(&self) -> Result<Value, ApiError> {
        Ok(to_value(&self.flatten(|tx| new_rpc_pending_transaction(tx))))
    }

    /// `Status` returns the number of pending and queued transaction in the pool.
    pub fn status(&self) -> Result<BTreeMap<&'static str, Uint>, ApiError> {
        let (pending, queue) = self.b.stats();
        Ok(BTreeMap::from([("pending", Uint(pending)), ("queued", Uint(queue))]))
    }

    /// `Inspect` retrieves the content of the transaction pool and flattens it into an easily
    /// inspectable list.
    pub fn inspect(&self) -> Result<Value, ApiError> {
        let format = |tx: &quorum_types::Transaction| match tx.to() {
            Some(to) => format!("{}: {} wei + {} gas × {} wei", to.hex(), tx.value(), tx.gas(), tx.gas_price()),
            None => format!("contract creation: {} wei + {} gas × {} wei", tx.value(), tx.gas(), tx.gas_price()),
        };
        Ok(to_value(&self.flatten(format)))
    }

    pub fn service(self) -> Service {
        let a = self.clone();
        let b = self.clone();
        Service::named("*ethapi.PublicTxPoolAPI").method("content", move || a.content()).method("status", move || b.status()).method("inspect", move || self.inspect())
    }
}

/// `PublicDebugAPI` is the collection of Ethereum APIs exposed over the public debugging
/// endpoint. (`printBlock` is a Go `spew` dump and `testSignCliqueBlock` a clique test helper;
/// neither is ported.)
#[derive(Clone)]
pub struct PublicDebugApi {
    b: Arc<dyn Backend>,
}

impl PublicDebugApi {
    pub fn new(b: Arc<dyn Backend>) -> PublicDebugApi {
        PublicDebugApi { b }
    }

    /// `GetBlockRlp` retrieves the RLP encoded for of a single block.
    pub fn get_block_rlp(&self, ctx: &CallContext, number: u64) -> Result<String, ApiError> {
        let block = self.b.block_by_number(ctx, BlockNumber(number as i64)).ok().flatten().ok_or_else(|| err(format!("block #{} not found", number)))?;
        Ok(hex::encode(quorum_rlp::encode(&*block)))
    }

    /// `SeedHash` retrieves the seed hash of a block.
    pub fn seed_hash(&self, ctx: &CallContext, number: u64) -> Result<String, ApiError> {
        self.b.block_by_number(ctx, BlockNumber(number as i64)).ok().flatten().ok_or_else(|| err(format!("block #{} not found", number)))?;
        Ok(format!("0x{}", hex::encode(quorum_consensus::ethash::seed_hash(number))))
    }

    /// `TestSignCliqueBlock` fetches the given block number, and attempts to sign it as a clique
    /// header with the given address, returning the address of the recovered signature.
    pub fn test_sign_clique_block(&self, ctx: &CallContext, address: Address, number: u64) -> Result<Address, ApiError> {
        let block = self.b.block_by_number(ctx, BlockNumber(number as i64)).ok().flatten().ok_or_else(|| err(format!("block #{} not found", number)))?;
        let mut header = block.header();
        header.extra = vec![0u8; 32 + 65];
        let encoded = quorum_clique::clique_rlp(&header);
        // Look up the wallet containing the requested signer
        let account = quorum_accounts::Account { address, url: Default::default() };
        let wallet = self.b.account_manager().find(&account).map_err(|e| err(e.to_string()))?;
        let signature = wallet.sign_data(&account, quorum_accounts::MIMETYPE_CLIQUE, &encoded).map_err(|e| err(e.to_string()))?;
        let seal_hash = quorum_clique::seal_hash(&header);
        log::info!("test signing of clique block Sealhash={} signature={}", hex::encode(seal_hash.0), hex::encode(&signature));
        let pubkey = quorum_crypto::ecrecover(&seal_hash.0, &signature).map_err(|e| err(e.to_string()))?;
        Ok(Address::from_slice(&quorum_common::keccak256(&pubkey[1..]).0[12..]))
    }

    pub fn service(self) -> Service {
        let a = self.clone();
        let b = self.clone();
        Service::named("*ethapi.PublicDebugAPI")
            .method_ctx("testSignCliqueBlock", move |c: CallContext, a2: Address, n: u64| b.test_sign_clique_block(&c, a2, n))
            .method_ctx("getBlockRlp", move |c: CallContext, n: u64| a.get_block_rlp(&c, n))
            .method_ctx("seedHash", move |c: CallContext, n: u64| self.seed_hash(&c, n))
    }
}

/// `PrivateDebugAPI` is the collection of Ethereum APIs exposed over the private debugging
/// endpoint.
#[derive(Clone)]
pub struct PrivateDebugApi {
    b: Arc<dyn Backend>,
}

impl PrivateDebugApi {
    pub fn new(b: Arc<dyn Backend>) -> PrivateDebugApi {
        PrivateDebugApi { b }
    }

    /// `ChaindbProperty` returns leveldb properties of the chain database.
    pub fn chaindb_property(&self, property: String) -> Result<String, ApiError> {
        let property = if property.is_empty() {
            "leveldb.stats".to_string()
        } else if !property.starts_with("leveldb.") {
            format!("leveldb.{}", property)
        } else {
            property
        };
        self.b.chain_db().stat(&property).map_err(|e| err(e.to_string()))
    }

    /// `ChaindbCompact` flattens the entire key-value database into a single level, removing
    /// all unused slots and merging all keys.
    pub fn chaindb_compact(&self) -> Result<(), ApiError> {
        for b in 0u8..255 {
            log::info!("Compacting chain database range=0x{:02X}-0x{:02X}", b, b + 1);
            if let Err(e) = self.b.chain_db().compact(&[b], &[b + 1]) {
                log::error!("Database compaction failed err={}", e);
                return Err(err(e.to_string()));
            }
        }
        Ok(())
    }

    /// `SetHead` rewinds the head of the blockchain to a previous block.
    pub fn set_head(&self, number: quorum_common::hexutil::Uint64) -> Result<(), ApiError> {
        self.b.set_head(number.0);
        Ok(())
    }

    pub fn service(self) -> Service {
        let a = self.clone();
        let b = self.clone();
        Service::named("*ethapi.PrivateDebugAPI")
            .method("chaindbProperty", move |p: String| a.chaindb_property(p))
            .method("chaindbCompact", move || b.chaindb_compact())
            .method("setHead", move |n: quorum_common::hexutil::Uint64| self.set_head(n))
    }
}

/// `p2pServer.PeerCount()`: asynchronous, because the p2p server answers on its own run loop.
pub type PeerCountFn = Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send>> + Send + Sync>;

/// `PublicNetAPI` offers network related RPC methods.
#[derive(Clone)]
pub struct PublicNetApi {
    peer_count: PeerCountFn,
    network_version: u64,
}

impl PublicNetApi {
    /// `NewPublicNetAPI`: `peer_count` is `p2pServer.PeerCount()`.
    pub fn new(peer_count: PeerCountFn, network_version: u64) -> PublicNetApi {
        PublicNetApi { peer_count, network_version }
    }

    pub fn listening(&self) -> Result<bool, ApiError> {
        Ok(true) // always listening
    }

    pub async fn peer_count(&self) -> Result<Uint, ApiError> {
        Ok(Uint((self.peer_count)().await))
    }

    pub fn version(&self) -> Result<String, ApiError> {
        Ok(self.network_version.to_string())
    }

    pub fn service(self) -> Service {
        let a = self.clone();
        let b = self.clone();
        Service::named("*ethapi.PublicNetAPI")
            .method("listening", move || a.listening())
            .async_method("peerCount", move |_c: quorum_rpc::CallContext| {
                let b = b.clone();
                async move { b.peer_count().await }
            })
            .method("version", move || self.version())
    }
}

#[allow(dead_code)]
fn _a(_: Address) {}
