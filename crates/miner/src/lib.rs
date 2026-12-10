//! Port of GoQuorum `miner`: block creation (`worker.go`), the miner control loop (`miner.go`)
//! and the set of unconfirmed local blocks (`unconfirmed.go`).

pub mod miner;
pub mod unconfirmed;
pub mod worker;

pub use miner::{DownloaderEvent, Miner};
pub use worker::{EngineSet, Hooks, IsLocalBlock, Task, Worker};

use quorum_common::{Address, U256};
use quorum_core::blockchain::BlockChain;
use quorum_core::tx_pool::TxPool;
use quorum_ethdb::Database;
use std::sync::Arc;
use std::time::Duration;

/// Backend wraps all methods required for mining.
pub trait Backend: Send + Sync {
    fn blockchain(&self) -> Arc<BlockChain>;
    fn tx_pool(&self) -> Arc<TxPool>;
    fn chain_db(&self) -> Arc<dyn Database>;
}

/// Config is the configuration parameters of mining.
#[derive(Clone, Debug)]
pub struct Config {
    /// Public address for block mining rewards (default = first account)
    pub etherbase: Address,
    /// HTTP URL list to be notified of new work packages (only useful in ethash).
    pub notify: Vec<String>,
    /// Notify with pending block headers instead of work packages
    pub notify_full: bool,
    /// Block extra data set by the miner
    pub extra_data: Vec<u8>,
    /// Target gas floor for mined blocks.
    pub gas_floor: u64,
    /// Target gas ceiling for mined blocks.
    pub gas_ceil: u64,
    /// Minimum gas price for mining a transaction
    pub gas_price: U256,
    /// The time interval for miner to re-create mining work.
    pub recommit: Duration,
    /// Disable remote mining solution verification (only useful in ethash).
    pub noverify: bool,

    // Quorum
    /// Max time (in seconds) from current time allowed for blocks, before they're considered
    /// future blocks
    pub allowed_future_block_time: u64,
}

impl Default for Config {
    /// `ethconfig.Defaults.Miner`
    fn default() -> Config {
        Config {
            etherbase: Address::default(),
            notify: Vec::new(),
            notify_full: false,
            extra_data: Vec::new(),
            gas_floor: 700_000_000,
            gas_ceil: 800_000_000,
            gas_price: U256::from(1_000_000_000u64),
            recommit: Duration::from_secs(3),
            noverify: false,
            allowed_future_block_time: 0,
        }
    }
}
