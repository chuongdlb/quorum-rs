//! Port of `eth/gasprice/gasprice.go`: the gas price oracle recommends gas prices based on
//! the content of recent blocks.
//!
//! Go fetches the sampled blocks concurrently and consumes the results in completion order;
//! here the blocks are fetched one after another in the order they were issued, which is one
//! of the schedules Go can produce (the result differs from Go only in the corner case where
//! Go's completion order changes which extra blocks it samples).

use quorum_common::{Address, U256};
use quorum_params::ChainConfig;
use quorum_rpc::BlockNumber;
use quorum_types::{make_signer, sender, Block, Header, Transaction};
use std::sync::{Arc, Mutex};

/// Number of transactions sampled in a block
const SAMPLE_NUMBER: usize = 3;

/// `DefaultMaxPrice` = 500 * params.GWei
pub fn default_max_price() -> U256 {
    U256::from(500u64 * 1_000_000_000)
}

#[derive(Clone, Debug)]
pub struct Config {
    pub blocks: isize,
    pub percentile: isize,
    pub default: Option<U256>,
    pub max_price: Option<U256>,
}

impl Default for Config {
    /// `ethconfig.FullNodeGPO`
    fn default() -> Config {
        Config { blocks: 20, percentile: 60, default: None, max_price: Some(default_max_price()) }
    }
}

/// `OracleBackend` includes all necessary background APIs for the oracle.
pub trait OracleBackend: Send + Sync {
    fn header_by_number(&self, number: BlockNumber) -> Option<Arc<Header>>;
    fn block_by_number(&self, number: BlockNumber) -> Result<Option<Arc<Block>>, String>;
    fn chain_config(&self) -> Arc<ChainConfig>;
}

struct Cache {
    last_head: quorum_common::Hash,
    last_price: U256,
}

/// `Oracle` recommends gas prices based on the content of recent blocks.
pub struct Oracle {
    backend: Arc<dyn OracleBackend>,
    cache: Mutex<Cache>,
    fetch_lock: Mutex<()>,
    max_price: U256,
    check_blocks: usize,
    percentile: usize,
}

impl Oracle {
    /// `NewOracle` returns a new gasprice oracle which can recommend suitable gasprice for
    /// newly created transactions.
    pub fn new(backend: Arc<dyn OracleBackend>, params: Config) -> Oracle {
        let mut blocks = params.blocks;
        if blocks < 1 {
            blocks = 1;
            log::warn!("Sanitizing invalid gasprice oracle sample blocks provided={} updated={}", params.blocks, blocks);
        }
        let mut percent = params.percentile;
        if percent < 0 {
            percent = 0;
            log::warn!("Sanitizing invalid gasprice oracle sample percentile provided={} updated={}", params.percentile, percent);
        }
        if percent > 100 {
            percent = 100;
            log::warn!("Sanitizing invalid gasprice oracle sample percentile provided={} updated={}", params.percentile, percent);
        }
        // `maxPrice.Int64() <= 0`
        let max_price = match params.max_price {
            Some(m) if (m.as_limbs()[0] as i64) > 0 => m,
            _ => {
                log::warn!("Sanitizing invalid gasprice oracle price cap");
                default_max_price()
            }
        };
        Oracle {
            backend,
            cache: Mutex::new(Cache { last_head: Default::default(), last_price: params.default.unwrap_or_default() }),
            fetch_lock: Mutex::new(()),
            max_price,
            check_blocks: blocks as usize,
            percentile: percent as usize,
        }
    }

    /// `SuggestPrice` returns a gasprice so that newly created transaction can have a very
    /// high chance to be included in the following blocks.
    pub fn suggest_price(&self) -> Result<U256, String> {
        // Go: `head, _ := HeaderByNumber(Latest); head.Hash()` (a nil head panics)
        let head = self.backend.header_by_number(quorum_rpc::types::LATEST_BLOCK_NUMBER).expect("latest header");
        let head_hash = head.hash();

        // If the latest gasprice is still available, return it.
        {
            let c = self.cache.lock().unwrap();
            if head_hash == c.last_head {
                return Ok(c.last_price);
            }
        }
        let _fetch = self.fetch_lock.lock().unwrap();

        // Try checking the cache again, maybe the last fetch fetched what we need
        let last_price = {
            let c = self.cache.lock().unwrap();
            if head_hash == c.last_head {
                return Ok(c.last_price);
            }
            c.last_price
        };
        let mut number = head.number.as_limbs()[0];
        let mut sent = 0usize;
        let mut exp = 0usize;
        let mut tx_prices: Vec<U256> = Vec::new();
        let mut queue: std::collections::VecDeque<(u64, Result<Vec<U256>, String>)> = Default::default();

        let fetch = |n: u64| -> (u64, Result<Vec<U256>, String>) {
            let signer = make_signer(&self.backend.chain_config(), &U256::from(n));
            (n, self.get_block_prices(&*signer, n, SAMPLE_NUMBER))
        };
        while sent < self.check_blocks && number > 0 {
            queue.push_back(fetch(number));
            sent += 1;
            exp += 1;
            number -= 1;
        }
        while exp > 0 {
            let (_, res) = queue.pop_front().expect("pending result");
            let mut prices = match res {
                Err(e) => return Err(e),
                Ok(p) => p,
            };
            exp -= 1;
            // Nothing returned. There are two special cases here:
            // - The block is empty
            // - All the transactions included are sent by the miner itself.
            // In these cases, use the latest calculated price for sampling.
            if prices.is_empty() {
                prices = vec![last_price];
            }
            // Besides, in order to collect enough data for sampling, if nothing meaningful
            // returned, try to query more blocks. But the maximum is 2*checkBlocks.
            if prices.len() == 1 && tx_prices.len() + 1 + exp < self.check_blocks * 2 && number > 0 {
                queue.push_back(fetch(number));
                sent += 1;
                exp += 1;
                number -= 1;
            }
            tx_prices.extend(prices);
        }
        let mut price = last_price;
        if !tx_prices.is_empty() {
            tx_prices.sort();
            price = tx_prices[(tx_prices.len() - 1) * self.percentile / 100];
        }
        if price > self.max_price {
            price = self.max_price;
        }
        let mut c = self.cache.lock().unwrap();
        c.last_head = head_hash;
        c.last_price = price;
        Ok(price)
    }

    /// `getBlockPrices` calculates the lowest transaction gas prices in a given block. If the
    /// block is empty or all transactions are sent by the miner itself (it doesn't make any
    /// sense to include this kind of transaction prices for sampling), no gas price is
    /// returned.
    fn get_block_prices(&self, signer: &dyn quorum_types::Signer, block_num: u64, limit: usize) -> Result<Vec<U256>, String> {
        let block = match self.backend.block_by_number(BlockNumber(block_num as i64))? {
            Some(b) => b,
            None => return Ok(Vec::new()),
        };
        let mut txs: Vec<Arc<Transaction>> = block.transactions().to_vec();
        // sort.Sort is not stable, but the prices taken are all that matters
        txs.sort_by(|a, b| a.gas_price_cmp(b));

        let mut prices = Vec::new();
        for tx in &txs {
            if tx.gas_price_int_cmp(&U256::from(1u64)) != std::cmp::Ordering::Greater {
                continue;
            }
            let coinbase: Address = block.coinbase();
            if let Ok(s) = sender(signer, tx) {
                if s != coinbase {
                    prices.push(tx.gas_price());
                    if prices.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(prices)
    }
}
