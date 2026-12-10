//! Port of `core/evm.go`: the glue between blocks/transactions and the EVM.

use quorum_common::{Address, Hash, U256};
use crate::config::QuorumChainConfig;
use crate::mps::PrivateStateManager;
use quorum_consensus::Engine;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{Header, Log, Message, PrivateStateIdentifier};
use quorum_vm::evm::{BlockContext, GetHashFunc, TxContext};
use quorum_vm::interface::StateDB;
use std::sync::{Arc, Mutex};

/// ChainContext supports retrieving headers and consensus parameters from the current
/// blockchain to be used during transaction processing.
pub trait ChainContext: Send + Sync {
    /// Engine retrieves the chain's consensus engine.
    fn engine(&self) -> Arc<dyn Engine>;

    /// GetHeader returns the header corresponding to the hash/number.
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>>;

    /// Config retrieves the chain's fork configuration
    fn config(&self) -> Arc<ChainConfig>;

    // Quorum

    /// QuorumConfig retrieves the Quorum chain's configuration
    fn quorum_config(&self) -> QuorumChainConfig;

    /// PrivateStateManager returns the private state manager
    fn private_state_manager(&self) -> Arc<dyn PrivateStateManager>;

    /// CheckAndSetPrivateState updates the private state as a part contract state extension
    fn check_and_set_private_state(&self, tx_logs: &[Log], private_state: &StateDb, psi: &PrivateStateIdentifier);
}

/// NewEVMBlockContext creates a new context for use in the EVM.
pub fn new_evm_block_context(header: &Header, chain: Option<Arc<dyn ChainContext>>, author: Option<&Address>) -> BlockContext {
    // If we don't have an explicit author (i.e. not mining), extract from the header
    let beneficiary = match author {
        None => chain.as_ref().expect("chain context").engine().author(header).unwrap_or_default(), // Ignore error, we're past header validation
        Some(a) => *a,
    };
    BlockContext {
        can_transfer: Arc::new(|db, addr, amount| can_transfer(db, addr, amount)),
        transfer: Arc::new(|db, s, r, a| transfer(db, s, r, a)),
        get_hash: get_hash_fn(header, chain),
        coinbase: beneficiary,
        block_number: header.number,
        time: U256::from(header.time),
        difficulty: header.difficulty,
        gas_limit: header.gas_limit,
    }
}

/// NewEVMTxContext creates a new transaction context for a single transaction.
pub fn new_evm_tx_context(msg: &Message) -> TxContext {
    TxContext { origin: msg.from(), gas_price: msg.gas_price() }
}

/// GetHashFn returns a GetHashFunc which retrieves header hashes by number
pub fn get_hash_fn(r#ref: &Header, chain: Option<Arc<dyn ChainContext>>) -> GetHashFunc {
    // Cache will initially contain [refHash.parent], then fill up with [refHash.p, refHash.pp, ...]
    let cache: Mutex<Vec<Hash>> = Mutex::new(Vec::new());
    let parent_hash = r#ref.parent_hash;
    let ref_number = r#ref.number.as_limbs()[0]; // Go: ref.Number.Uint64()
    Arc::new(move |n: u64| {
        let mut cache = cache.lock().unwrap();
        // If there's no hash cache yet, make one
        if cache.is_empty() {
            cache.push(parent_hash);
        }
        let idx = ref_number.wrapping_sub(n).wrapping_sub(1);
        if idx < cache.len() as u64 {
            return cache[idx as usize];
        }
        // No luck in the cache, but we can start iterating from the last element we already know
        let mut last_known_hash = *cache.last().unwrap();
        let mut last_known_number = ref_number.wrapping_sub(cache.len() as u64);
        let chain = match &chain {
            Some(c) => c,
            None => return Hash::ZERO,
        };
        loop {
            let header = match chain.get_header(&last_known_hash, last_known_number) {
                Some(h) => h,
                None => break,
            };
            cache.push(header.parent_hash);
            last_known_hash = header.parent_hash;
            last_known_number = header.number.as_limbs()[0].wrapping_sub(1);
            if n == last_known_number {
                return last_known_hash;
            }
        }
        Hash::ZERO
    })
}

/// CanTransfer checks whether there are enough funds in the address' account to make a
/// transfer. This does not take the necessary gas in to account to make the transfer valid.
pub fn can_transfer(db: &dyn StateDB, addr: &Address, amount: &U256) -> bool {
    db.get_balance(addr) >= *amount
}

/// Transfer subtracts amount from sender and adds amount to recipient using the given Db
pub fn transfer(db: &dyn StateDB, sender: &Address, recipient: &Address, amount: &U256) {
    db.sub_balance(sender, amount);
    db.add_balance(recipient, amount);
}
