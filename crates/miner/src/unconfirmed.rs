//! Port of `miner/unconfirmed.go`: the set of locally mined blocks that have not yet reached
//! enough maturity to guarantee chain inclusion. Used by the miner to log when a previously
//! mined block is part of the canonical chain, became an uncle or was lost.

use quorum_common::Hash;
use quorum_types::{Block, Header};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// `chainRetriever`: used by the unconfirmed block set to verify whether a previously mined
/// block is part of the canonical chain or not.
pub trait ChainRetriever: Send + Sync {
    /// GetHeaderByNumber retrieves the canonical header associated with a block number.
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>>;
    /// GetBlockByNumber retrieves the canonical block associated with a block number.
    fn get_block_by_number(&self, number: u64) -> Option<Arc<Block>>;
}

/// `unconfirmedBlock`: a small collection of metadata about a locally mined block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnconfirmedBlock {
    pub index: u64,
    pub hash: Hash,
}

/// `unconfirmedBlocks`: maintains locally mined blocks that have not yet reached enough
/// maturity to guarantee chain inclusion.
pub struct UnconfirmedBlocks {
    chain: Arc<dyn ChainRetriever>,
    depth: u64,
    blocks: Mutex<VecDeque<UnconfirmedBlock>>,
}

impl UnconfirmedBlocks {
    /// `newUnconfirmedBlocks`: returns new data structure to track currently unconfirmed blocks.
    pub fn new(chain: Arc<dyn ChainRetriever>, depth: u64) -> UnconfirmedBlocks {
        UnconfirmedBlocks { chain, depth, blocks: Mutex::new(VecDeque::new()) }
    }

    /// Insert adds a new block to the set of unconfirmed ones.
    pub fn insert(&self, index: u64, hash: Hash) {
        // If a new block was mined locally, shift out any old enough blocks
        self.shift(index);

        self.blocks.lock().unwrap().push_back(UnconfirmedBlock { index, hash });
        // Display a log for the user to notify of a new mined block unconfirmed
        log::info!("🔨 mined potential block number={} hash={}", index, short(&hash));
    }

    /// Shift drops all unconfirmed blocks from the set which exceed the unconfirmed sets depth
    /// allowance, checking them against the canonical chain for inclusion or staleness report.
    pub fn shift(&self, height: u64) {
        let mut blocks = self.blocks.lock().unwrap();
        while let Some(next) = blocks.front().copied() {
            // Retrieve the next unconfirmed block and abort if too fresh
            if next.index + self.depth > height {
                break;
            }
            // Block seems to exceed depth allowance, check for canonical status
            match self.chain.get_header_by_number(next.index) {
                None => log::warn!("Failed to retrieve header of mined block number={} hash={}", next.index, short(&next.hash)),
                Some(h) if h.hash() == next.hash => log::info!("🔗 block reached canonical chain number={} hash={}", next.index, short(&next.hash)),
                Some(_) => {
                    // Block is not canonical, check whether we have an uncle or a lost block
                    let mut included = false;
                    let mut number = next.index;
                    while !included && number < next.index + self.depth && number <= height {
                        if let Some(block) = self.chain.get_block_by_number(number) {
                            if block.uncles().iter().any(|u| u.hash() == next.hash) {
                                included = true;
                            }
                        }
                        number += 1;
                    }
                    if included {
                        log::info!("⑂ block became an uncle number={} hash={}", next.index, short(&next.hash));
                    } else {
                        log::info!("😱 block lost number={} hash={}", next.index, short(&next.hash));
                    }
                }
            }
            // Drop the block out of the set
            blocks.pop_front();
        }
    }

    /// The tracked blocks, oldest first (for tests).
    pub fn snapshot(&self) -> Vec<UnconfirmedBlock> {
        self.blocks.lock().unwrap().iter().copied().collect()
    }
}

/// Go's `common.Hash.TerminalString`: `abcdef..123456`.
pub fn short(h: &Hash) -> String {
    let x = hex_of(h);
    format!("{}..{}", &x[..6], &x[58..])
}

fn hex_of(h: &Hash) -> String {
    h.0.iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// noopChainRetriever is an implementation of headerRetriever that always returns nil for
    /// any requested headers.
    struct NoopChainRetriever;

    impl ChainRetriever for NoopChainRetriever {
        fn get_header_by_number(&self, _number: u64) -> Option<Arc<Header>> {
            None
        }
        fn get_block_by_number(&self, _number: u64) -> Option<Arc<Block>> {
            None
        }
    }

    fn hash2(a: u8, b: u8) -> Hash {
        let mut h = [0u8; 32];
        h[0] = a;
        h[1] = b;
        Hash::from_slice(&h)
    }

    /// Tests that inserting blocks into the unconfirmed set accumulates them until the desired
    /// depth is reached, after which they begin to be dropped.
    #[test]
    fn unconfirmed_insert_bounds() {
        let limit = 10u64;

        let pool = UnconfirmedBlocks::new(Arc::new(NoopChainRetriever), limit);
        for depth in 0..2 * limit {
            // Insert multiple blocks for the same level just to stress it
            for i in 0..depth {
                pool.insert(depth, hash2(depth as u8, i as u8));
            }
            // Validate that no blocks below the depth allowance are left in
            for block in pool.snapshot() {
                assert!(block.index + limit > depth, "depth {}: block {:x} not dropped", depth, block.hash);
            }
        }
    }

    /// Tests that shifting blocks out of the unconfirmed set works both for normal cases as
    /// well as for corner cases such as empty sets, empty shifts or full shifts.
    #[test]
    fn unconfirmed_shifts() {
        // Create a pool with a few blocks on various depths
        let (limit, start) = (10u64, 25u64);

        let pool = UnconfirmedBlocks::new(Arc::new(NoopChainRetriever), limit);
        for depth in start..start + limit {
            pool.insert(depth, hash2(depth as u8, 0));
        }
        // Try to shift below the limit and ensure no blocks are dropped
        pool.shift(start + limit - 1);
        assert_eq!(pool.snapshot().len() as u64, limit, "unconfirmed count mismatch");
        // Try to shift half the blocks out and verify remainder
        pool.shift(start + limit - 1 + limit / 2);
        assert_eq!(pool.snapshot().len() as u64, limit / 2, "unconfirmed count mismatch");
        // Try to shift all the remaining blocks out and verify emptyness
        pool.shift(start + 2 * limit);
        assert_eq!(pool.snapshot().len(), 0, "unconfirmed count mismatch");
        // Try to shift out from the empty set and make sure it doesn't break
        pool.shift(start + 3 * limit);
        assert_eq!(pool.snapshot().len(), 0, "unconfirmed count mismatch");
    }
}
