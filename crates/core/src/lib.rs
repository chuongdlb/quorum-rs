//! Port of GoQuorum `core` (first slice: state transition, gas pool, EVM glue, errors).

pub mod error;
pub mod evm;
pub mod gaspool;
pub mod private;
pub mod state_transition;
pub mod genesis;
pub mod asm;
pub mod gojson;
pub mod call_helper;
pub mod headerchain;
pub mod blocks;
pub mod config;
pub mod events;
pub mod feed;
pub mod lru;
pub mod metrics;
pub mod mps;
pub mod privatecache;
pub mod private_state_manager;
pub mod types;
pub mod block_validator;
pub mod blockchain;
pub mod permission;
pub mod state_prefetcher;
pub mod state_processor;
pub mod tx_cacher;
pub mod chain_makers;
pub mod bloombits;
pub mod bloom_indexer;
pub mod chain_indexer;
pub mod forkid;
pub mod tx_journal;
pub mod tx_list;
pub mod tx_noncer;
pub mod tx_pool;

// Ports of the Go `core/*_test.go` files: blockchain_*_tests live in blockchain.rs and
// tx_pool_tests in tx_pool.rs (they need the private fields), the rest here.
#[cfg(test)]
mod misc_tests; // headerchain, block_validator, state_processor, dao, genesis, chain_makers, rlp, upgrade_db, state_transition tests
#[cfg(test)]
mod state_transition_tests;
#[cfg(test)]
mod private_tests; // private_state, dual_state, default_psm, multiple_psm, state_prefetcher_private, cache provider tests, state_transition_pmh
