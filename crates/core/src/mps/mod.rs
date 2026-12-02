//! Port of `core/mps`: multiple private states (MPS) and the single private state repository.

mod default_psr;
mod multiple_psr;
mod types;
mod upgrade_db;

pub use default_psr::DefaultPrivateStateRepository;
pub use multiple_psr::MultiplePrivateStateRepository;
pub use types::*;
pub use upgrade_db::{upgrade_db, ChainReader};

use quorum_common::Hash;
use quorum_state::StateDb;
use quorum_types::{Block, PrivateStateIdentifier, Receipt};
use std::rc::Rc;
use std::sync::Arc;

/// `mps.PrivateStateManager`: the manager of the private state repositories, which are
/// instantiated per block hash.
pub trait PrivateStateManager: PrivateStateMetadataResolver {
    /// StateRepository returns repository corresponding to a block hash
    fn state_repository(&self, block_hash: &Hash) -> Result<Box<dyn PrivateStateRepository>, String>;
    /// CheckAt verifies if there's a state being managed at a block hash
    fn check_at(&self, block_hash: &Hash) -> Result<(), String>;
    /// TrieDB returns the trie database
    fn trie_db(&self) -> Arc<quorum_trie::Database>;
}

/// `mps.PrivateStateMetadataResolver`
pub trait PrivateStateMetadataResolver: Send + Sync {
    fn resolve_for_managed_party(&self, managed_party: &str) -> Result<Arc<PrivateStateMetadata>, String>;
    /// `ResolveForUserContext(ctx)`: the PSI of the request context (None when the context
    /// carries none).
    fn resolve_for_user_context(&self, psi: Option<&PrivateStateIdentifier>) -> Result<Arc<PrivateStateMetadata>, String>;
    /// PSIs returns list of types.PrivateStateIdentifier being managed
    fn psis(&self) -> Vec<PrivateStateIdentifier>;
    /// NotIncludeAny returns true if NONE of the managedParties is a member of the given psm,
    /// otherwise returns false
    fn not_include_any(&self, psm: &PrivateStateMetadata, managed_parties: &[String]) -> bool;
}

/// `mps.PrivateStateRepository`. The repositories hand out `Rc<StateDb>` handles (the EVM works
/// with shared single-threaded state handles), so a repository lives on one thread.
pub trait PrivateStateRepository {
    fn private_state_root(&self, psi: &PrivateStateIdentifier) -> Result<Hash, String>;
    fn state_psi(&self, psi: &PrivateStateIdentifier) -> Result<Rc<StateDb>, String>;
    fn commit_and_write(&self, is_eip158: bool, block: &Block) -> Result<(), String>;
    fn commit(&self, is_eip158: bool, block: &Block) -> Result<(), String>;
    fn copy(&self) -> Box<dyn PrivateStateRepository>;
    fn reset(&self) -> Result<(), String>;
    fn default_state(&self) -> Result<Rc<StateDb>, String>;
    fn default_state_metadata(&self) -> Arc<PrivateStateMetadata>;
    fn is_mps(&self) -> bool;
    /// Given a slice of public receipts and an overlapping (smaller) slice of private receipts,
    /// return a new slice where the default for each location is the public receipt but we
    /// take the private receipt in each place we have one.
    fn merge_receipts(&self, pub_: &[Receipt], priv_: &[Receipt]) -> Vec<Receipt>;
}
