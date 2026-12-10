//! Port of `raft/speculative_chain.go`.
//!
//! The speculative chain represents blocks that we have minted which haven't been accepted into
//! the chain yet, building on each other in a chain. It has three basic operations:
//! * add a new block to the end
//! * accept / remove the oldest block
//! * unwind / remove invalid blocks to the end
//!
//! Additionally: clear the state when we stop minting, and set the parent when we're not minting
//! (so it is always current).
//!
//! Go keeps the two sets in thread-safe sets and the minter's `mu` serialises every caller; here
//! the minter owns the chain behind its mutex.

use quorum_common::{Address, Hash};
use quorum_types::{Block, Transaction};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// `AddressTxes`
pub type AddressTxes = HashMap<Address, Vec<Arc<Transaction>>>;

#[derive(Default)]
pub struct SpeculativeChain {
    /// `head`: the last speculative block, or the head of the blockchain
    pub head: Option<Arc<Block>>,
    unapplied_blocks: VecDeque<Arc<Block>>,
    /// our "guard"
    expected_invalid_block_hashes: HashSet<Hash>,
    proposed_txes: HashSet<Hash>,
}

impl SpeculativeChain {
    pub fn new() -> SpeculativeChain {
        SpeculativeChain::default()
    }

    /// `clear`
    pub fn clear(&mut self, block: Arc<Block>) {
        self.head = Some(block);
        self.unapplied_blocks = VecDeque::new();
        self.expected_invalid_block_hashes.clear();
        self.proposed_txes.clear();
    }

    /// `extend`: append a new speculative block
    pub fn extend(&mut self, block: Arc<Block>) {
        self.head = Some(block.clone());
        self.record_proposed_transactions(block.transactions());
        self.unapplied_blocks.push_back(block);
    }

    /// `setHead`: set the parent of the speculative chain (only called when not minter)
    pub fn set_head(&mut self, block: Arc<Block>) {
        self.head = Some(block);
    }

    /// `accept`: this block, removing it from the speculative chain
    pub fn accept(&mut self, accepted_block: Arc<Block>) {
        let earliest_proposed = self.unapplied_blocks.pop_front();

        // There are three possible scenarios:
        // 1. We don't have a record of this block (or any proposed blocks), meaning someone else
        //    minted it and we should add it as the new head of our speculative chain. New blocks
        //    from the old leader are still coming in.
        // 2. This block was the first outstanding one we proposed.
        // 3. This block is different from the block we proposed, (also) meaning new blocks are
        //    still coming in from the old leader, but unlike the first scenario, we need to clear
        //    all of the speculative chain state because the `acceptedBlock` takes precedence over
        //    our speculative state.
        match earliest_proposed {
            None => self.head = Some(accepted_block),
            Some(e) if e.hash() == accepted_block.hash() => {
                // Remove the txes in this accepted block from our blacklist.
                self.remove_proposed_txes(&accepted_block);
            }
            Some(_) => {
                log::info!("Another node minted; Clearing speculative state block={:x}", accepted_block.hash());
                self.clear(accepted_block);
            }
        }
    }

    /// `unwindFrom`: remove all blocks in the chain from the specified one until the end
    pub fn unwind_from(&mut self, invalid_hash: Hash, head_block: Arc<Block>) {
        // check our "guard" to see if this is a (descendant) block we're expected to be ruled
        // invalid. if we find it, remove from the guard
        if self.expected_invalid_block_hashes.contains(&invalid_hash) {
            log::info!("Removing expected-invalid block from guard. block={:x}", invalid_hash);
            self.expected_invalid_block_hashes.remove(&invalid_hash);
            return;
        }

        // pop from the RHS repeatedly, updating minter.parent each time. if not our block, add to
        // guard. in all cases, call removeProposedTxes
        loop {
            let curr_block = match self.unapplied_blocks.pop_back() {
                Some(b) => b,
                None => {
                    log::info!("(Popped all blocks from queue.)");
                    break;
                }
            };
            log::info!("Popped block from queue RHS. block={:x}", curr_block.hash());

            // Maintain invariant: the parent always points the last speculative block or the head
            // of the blockchain if there are not speculative blocks.
            self.head = Some(match self.unapplied_blocks.back() {
                Some(b) => b.clone(),
                None => head_block.clone(),
            });

            self.remove_proposed_txes(&curr_block);

            if curr_block.hash() != invalid_hash {
                log::info!("Haven't yet found block; adding descendent to guard.\n invalid block={:x} descendant={:x}", invalid_hash, curr_block.hash());
                self.expected_invalid_block_hashes.insert(curr_block.hash());
            } else {
                break;
            }
        }
    }

    /// `recordProposedTransactions`: we keep track of txes we've put in all newly-mined blocks
    /// since the last ChainHeadEvent, and filter them out so that we don't try to create blocks
    /// with the same transactions. This is necessary because the TX pool will keep supplying us
    /// these transactions until they are in the chain (after having flown through raft).
    fn record_proposed_transactions(&mut self, txes: &[Arc<Transaction>]) {
        for tx in txes {
            self.proposed_txes.insert(tx.hash());
        }
    }

    /// `removeProposedTxes`: removes txes in block from our "blacklist" of "proposed tx" hashes.
    /// When we create a new block and use txes from the tx pool, we ignore those that we have
    /// already used ("proposed"), but that haven't yet officially made it into the chain yet.
    ///
    /// It's important to remove hashes from this blacklist (once we know we don't need them in
    /// there anymore) so that it doesn't grow endlessly.
    fn remove_proposed_txes(&mut self, block: &Block) {
        for tx in block.transactions() {
            self.proposed_txes.remove(&tx.hash());
        }
    }

    /// `withoutProposedTxes`
    pub fn without_proposed_txes(&self, addr_txes: AddressTxes) -> AddressTxes {
        let mut new_map = AddressTxes::new();
        for (addr, txes) in addr_txes {
            let filtered: Vec<Arc<Transaction>> = txes.into_iter().filter(|tx| !self.proposed_txes.contains(&tx.hash())).collect();
            if !filtered.is_empty() {
                new_map.insert(addr, filtered);
            }
        }
        new_map
    }

    // test accessors
    pub fn unapplied_len(&self) -> usize {
        self.unapplied_blocks.len()
    }
    pub fn guard_contains(&self, h: &Hash) -> bool {
        self.expected_invalid_block_hashes.contains(h)
    }
    pub fn proposed_contains(&self, h: &Hash) -> bool {
        self.proposed_txes.contains(h)
    }
}
