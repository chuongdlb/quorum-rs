//! The interfaces of go-ethereum's root package (`interfaces.go`) that the accounts packages
//! use. Context arguments are dropped: calls block like Go calls with a background context.

use quorum_common::{Address, Hash, U256};
use quorum_types::{Log, Receipt, Transaction};

/// Go `ethereum.ChainStateReader`.
pub trait ChainStateReader: Send + Sync {
    /// `block_number` of `None` means the latest block.
    fn balance_at(&self, account: Address, block_number: Option<&U256>) -> Result<U256, String>;
    fn storage_at(&self, account: Address, key: Hash, block_number: Option<&U256>) -> Result<Vec<u8>, String>;
    fn code_at(&self, account: Address, block_number: Option<&U256>) -> Result<Vec<u8>, String>;
    fn nonce_at(&self, account: Address, block_number: Option<&U256>) -> Result<u64, String>;
}

/// Go `ethereum.CallMsg`.
#[derive(Clone, Debug, Default)]
pub struct CallMsg {
    pub from: Address,
    pub to: Option<Address>,
    pub gas: u64,
    pub gas_price: Option<U256>,
    pub value: Option<U256>,
    pub data: Vec<u8>,
    pub access_list: Vec<quorum_types::AccessTuple>,
}

/// Go `ethereum.FilterQuery`.
#[derive(Clone, Debug, Default)]
pub struct FilterQuery {
    pub block_hash: Option<Hash>,
    pub from_block: Option<U256>,
    pub to_block: Option<U256>,
    pub addresses: Vec<Address>,
    pub topics: Vec<Vec<Hash>>,
}

pub type LogSink = std::sync::mpsc::SyncSender<Log>;

/// `ethereum.NotFound`.
pub const NOT_FOUND: &str = "not found";

#[allow(dead_code)]
type _Unused = (Receipt, Transaction);
