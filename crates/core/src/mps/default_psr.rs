//! Port of `core/mps/default_psr.go`.

use super::{default_private_state_metadata, PrivateStateMetadata, PrivateStateRepository};
use crate::privatecache::Provider;
use quorum_common::Hash;
use quorum_ethdb::{rawdb, Database};
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{Block, PrivateStateIdentifier, Receipt};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// `DefaultPrivateStateRepository`: the single private state of a non-MPS chain.
pub struct DefaultPrivateStateRepository {
    db: Arc<dyn Database>,
    /// cache of stateDB
    state_cache: Arc<StateDatabase>,
    private_cache_provider: Arc<dyn Provider>,
    /// stateDB gives access to the underlying state
    state_db: Rc<StateDb>,
    root: Cell<Hash>,
}

impl DefaultPrivateStateRepository {
    /// `NewDefaultPrivateStateRepository`
    pub fn new(db: Arc<dyn Database>, cache: Arc<StateDatabase>, private_cache_provider: Arc<dyn Provider>, previous_block_hash: &Hash) -> Result<DefaultPrivateStateRepository, String> {
        let root = rawdb::get_private_state_root(&*db, previous_block_hash);
        let statedb = StateDb::new(root, cache.clone())?;
        Ok(DefaultPrivateStateRepository { db, state_cache: cache, private_cache_provider, state_db: Rc::new(statedb), root: Cell::new(root) })
    }
}

impl PrivateStateRepository for DefaultPrivateStateRepository {
    fn default_state(&self) -> Result<Rc<StateDb>, String> {
        Ok(self.state_db.clone())
    }

    fn default_state_metadata(&self) -> Arc<PrivateStateMetadata> {
        default_private_state_metadata()
    }

    fn is_mps(&self) -> bool {
        false
    }

    fn private_state_root(&self, _psi: &PrivateStateIdentifier) -> Result<Hash, String> {
        Ok(self.root.get())
    }

    fn state_psi(&self, psi: &PrivateStateIdentifier) -> Result<Rc<StateDb>, String> {
        if *psi != PrivateStateIdentifier::default_psi() {
            return Err("only the 'private' psi is supported by the default private state manager".to_string());
        }
        Ok(self.state_db.clone())
    }

    fn reset(&self) -> Result<(), String> {
        self.state_db.reset(self.root.get())
    }

    /// CommitAndWrite commits the private state and writes to disk
    fn commit_and_write(&self, is_eip158: bool, block: &Block) -> Result<(), String> {
        let private_root = self.state_db.commit(is_eip158)?;
        if let Err(e) = rawdb::write_private_state_root(&*self.db, &block.root(), &private_root) {
            log::error!("Failed writing private state root err={}", e);
            return Err(e.to_string());
        }
        let _ = self.private_cache_provider.commit(&self.state_cache, private_root);
        self.private_cache_provider.reference(private_root, block.root());
        Ok(())
    }

    /// Commit commits the private state only
    fn commit(&self, is_eip158: bool, _block: &Block) -> Result<(), String> {
        self.root.set(self.state_db.commit(is_eip158)?);
        Ok(())
    }

    fn copy(&self) -> Box<dyn PrivateStateRepository> {
        Box::new(DefaultPrivateStateRepository {
            db: self.db.clone(),
            state_cache: self.state_cache.clone(),
            private_cache_provider: self.private_cache_provider.clone(),
            state_db: Rc::new(self.state_db.copy()),
            root: Cell::new(self.root.get()),
        })
    }

    fn merge_receipts(&self, pub_: &[Receipt], priv_: &[Receipt]) -> Vec<Receipt> {
        let mut m: HashMap<Hash, &Receipt> = HashMap::new();
        for r in pub_ {
            m.insert(r.tx_hash, r);
        }
        for r in priv_ {
            m.insert(r.tx_hash, r);
        }
        pub_.iter().map(|r| m[&r.tx_hash].clone()).collect()
    }
}
