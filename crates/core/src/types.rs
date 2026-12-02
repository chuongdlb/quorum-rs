//! Port of `core/types.go`: the block validation/processing/prefetching interfaces.

use crate::error::Error;
use crate::mps::PrivateStateRepository;
use quorum_state::StateDb;
use quorum_types::{Block, Log, Receipt};
use quorum_vm::Config as VmConfig;
use std::rc::Rc;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

/// Validator is an interface which defines the standard for block validation. It is only
/// responsible for validating block contents, as the header validation is done by the
/// specific consensus engines.
pub trait Validator: Send + Sync {
    /// ValidateBody validates the given block's content.
    fn validate_body(&self, block: &Block) -> Result<(), Error>;

    /// ValidateState validates the given statedb and optionally the receipts and gas used.
    fn validate_state(&self, block: &Block, state: &StateDb, receipts: &[Receipt], used_gas: u64) -> Result<(), Error>;
}

/// Prefetcher is an interface for pre-caching transaction signatures and state.
pub trait Prefetcher: Send + Sync {
    /// Prefetch processes the state changes according to the Ethereum rules by running the
    /// transaction messages using the statedb, but any changes are discarded. The only goal
    /// is to pre-cache transaction signatures and state trie nodes.
    /// Quorum: added defaultPrivateStateDb to do prefetching in the private state
    fn prefetch(&self, block: &Block, statedb: &Rc<StateDb>, private_state_repo: &Rc<dyn PrivateStateRepository>, cfg: VmConfig, interrupt: &Arc<AtomicU32>);
}

/// The result of `Processor::process`: (receipts, private receipts, logs, used gas).
pub type ProcessResult = (Vec<Receipt>, Vec<Receipt>, Vec<Log>, u64);

/// Processor is an interface for processing blocks using a given initial state.
pub trait Processor: Send + Sync {
    /// Process processes the state changes according to the Ethereum rules by running the
    /// transaction messages using the statedb and applying any rewards to both the processor
    /// (coinbase) and any included uncles.
    fn process(&self, block: &Block, statedb: &Rc<StateDb>, private_state_repo: &Rc<dyn PrivateStateRepository>, cfg: VmConfig) -> Result<ProcessResult, Error>;
}
