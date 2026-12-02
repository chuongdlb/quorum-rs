//! Port of `core/mps/multiple_psr.go`.

use super::{empty_private_state_metadata, PrivateStateMetadata, PrivateStateRepository};
use crate::privatecache::Provider;
use quorum_common::Hash;
use quorum_ethdb::{rawdb, Database};
use quorum_state::{StateDatabase, StateDb};
use quorum_trie::{SecureTrie, EMPTY_ROOT};
use quorum_types::{Block, PrivateStateIdentifier, Receipt};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

/// `StateRootProviderFunc`
pub(super) type StateRootProviderFunc = Rc<dyn Fn(bool) -> Result<Hash, String>>;

/// A managed state is a pair of stateDb and it's corresponding stateCache objects. Although
/// right now we may not need a separate stateCache it may be useful if we'll do multiple
/// managed state commits in parallel.
pub(super) struct ManagedState {
    /// None only for the placeholder of the database upgrade
    pub(super) state_db: Option<Rc<StateDb>>,
    pub(super) state_cache: Option<Arc<StateDatabase>>,
    pub(super) private_cache_provider: Option<Arc<dyn Provider>>,
    /// `stateRootProviderFunc`: overridden by the database upgrade, otherwise the commit of the
    /// state (`calPrivateStateRoot`)
    pub(super) state_root_provider: Option<StateRootProviderFunc>,
}

impl ManagedState {
    fn copy(&self) -> ManagedState {
        ManagedState {
            state_db: self.state_db.as_ref().map(|s| Rc::new(s.copy())),
            state_cache: self.state_cache.clone(),
            private_cache_provider: self.private_cache_provider.clone(),
            state_root_provider: None,
        }
    }

    /// calPrivateStateRoot is to return state root hash from the commit of a managedState
    fn cal_private_state_root(&self, is_eip158: bool) -> Result<Hash, String> {
        let state_db = self.state_db.as_ref().expect("managed state without a state db");
        let private_root = state_db.commit(is_eip158)?;
        self.private_cache_provider.as_ref().unwrap().commit(self.state_cache.as_ref().unwrap(), private_root)?;
        Ok(private_root)
    }

    fn state_root(&self, is_eip158: bool) -> Result<Hash, String> {
        match &self.state_root_provider {
            Some(f) => f(is_eip158),
            None => self.cal_private_state_root(is_eip158),
        }
    }
}

/// MultiplePrivateStateRepository manages a number of state DB objects identified by their
/// types.PrivateStateIdentifier. It also maintains a trie of private states whose root hash
/// is mapped with a block hash.
pub struct MultiplePrivateStateRepository {
    db: Arc<dyn Database>,
    /// trie of private states cache
    repo_cache: Arc<StateDatabase>,
    private_cache_provider: Arc<dyn Provider>,

    /// the trie of private states: key - the private state identifier, value - the root hash
    /// of the private state
    trie: RefCell<SecureTrie>,

    /// managed states map
    managed_states: RefCell<HashMap<PrivateStateIdentifier, ManagedState>>,
}

impl MultiplePrivateStateRepository {
    /// `NewMultiplePrivateStateRepository`
    pub fn new(db: Arc<dyn Database>, cache: Arc<StateDatabase>, private_states_trie_root: Hash, private_cache_provider: Arc<dyn Provider>) -> Result<MultiplePrivateStateRepository, String> {
        let tr = cache.open_trie(private_states_trie_root).map_err(|e| e.to_string())?;
        Ok(MultiplePrivateStateRepository { db, repo_cache: cache, private_cache_provider, trie: RefCell::new(tr), managed_states: RefCell::new(HashMap::new()) })
    }

    /// Database upgrade support (`mpsRepo.managedStates[psi] = &managedState{...}`).
    pub(super) fn set_managed_state(&self, psi: PrivateStateIdentifier, ms: ManagedState) {
        self.managed_states.borrow_mut().insert(psi, ms);
    }

    pub(super) fn set_state_root_provider(&self, psi: &PrivateStateIdentifier, f: StateRootProviderFunc) {
        if let Some(ms) = self.managed_states.borrow_mut().get_mut(psi) {
            ms.state_root_provider = Some(f);
        }
    }

    fn trie_get(&self, psi: &PrivateStateIdentifier) -> Result<Option<Vec<u8>>, String> {
        self.trie.borrow_mut().try_get(psi.0.as_bytes()).map_err(|e| e.to_string())
    }

    fn commit_trie(&self) -> Result<Hash, String> {
        let provider = self.private_cache_provider.clone();
        let mut cb = |_paths: &[Vec<u8>], _hexpath: &[u8], leaf: &[u8], parent: Hash| -> Result<(), quorum_trie::LeafError> {
            let private_root = Hash::from_slice(leaf);
            if private_root != EMPTY_ROOT {
                provider.reference(private_root, parent);
            }
            Ok(())
        };
        Ok(self.trie.borrow_mut().commit(Some(&mut cb)))
    }
}

impl PrivateStateRepository for MultiplePrivateStateRepository {
    fn default_state(&self) -> Result<Rc<StateDb>, String> {
        self.state_psi(&empty_private_state_metadata().id)
    }

    fn default_state_metadata(&self) -> Arc<PrivateStateMetadata> {
        empty_private_state_metadata()
    }

    fn is_mps(&self) -> bool {
        true
    }

    fn private_state_root(&self, psi: &PrivateStateIdentifier) -> Result<Hash, String> {
        let root = self.trie_get(psi)?;
        Ok(root.map(|r| Hash::from_slice(&r)).unwrap_or(Hash::ZERO))
    }

    fn state_psi(&self, psi: &PrivateStateIdentifier) -> Result<Rc<StateDb>, String> {
        if let Some(ms) = self.managed_states.borrow().get(psi) {
            return Ok(ms.state_db.clone().expect("managed state without a state db"));
        }
        let private_state_root = self.trie_get(psi)?;
        let (state_cache, state_db);
        if private_state_root.is_none() && *psi != empty_private_state_metadata().id {
            // this is the first time we are trying to use this private state so branch from
            // the empty state
            let empty_state = self.default_state()?;
            let cache = self.managed_states.borrow()[&empty_private_state_metadata().id].state_cache.clone();
            state_db = Rc::new(empty_state.copy());
            state_cache = cache.unwrap();
        } else {
            state_cache = self.private_cache_provider.get_cache();
            let root = private_state_root.map(|r| Hash::from_slice(&r)).unwrap_or(Hash::ZERO);
            state_db = Rc::new(StateDb::new(root, state_cache.clone())?);
        }
        self.managed_states.borrow_mut().insert(
            psi.clone(),
            ManagedState { state_db: Some(state_db.clone()), state_cache: Some(state_cache), private_cache_provider: Some(self.private_cache_provider.clone()), state_root_provider: None },
        );
        Ok(state_db)
    }

    fn reset(&self) -> Result<(), String> {
        let psis: Vec<PrivateStateIdentifier> = self.managed_states.borrow().keys().cloned().collect();
        for psi in psis {
            let root = self.trie_get(&psi)?;
            // if this was a newly created private state (branched from the empty state) -
            // remove it from the managedStates map
            let root = match root {
                None => {
                    self.managed_states.borrow_mut().remove(&psi);
                    continue;
                }
                Some(r) => r,
            };
            let sdb = self.managed_states.borrow()[&psi].state_db.clone();
            if let Some(sdb) = sdb {
                sdb.reset(Hash::from_slice(&root))?;
            }
        }
        Ok(())
    }

    /// CommitAndWrite commits all private states, updates the trie of private states, writes
    /// to disk
    fn commit_and_write(&self, is_eip158: bool, block: &Block) -> Result<(), String> {
        // commit each managed state
        let psis: Vec<PrivateStateIdentifier> = self.managed_states.borrow().keys().cloned().collect();
        for psi in psis {
            // calculate and commit state root if required
            let private_root = {
                let ms = self.managed_states.borrow();
                ms[&psi].state_root(is_eip158)?
            };
            // update the managed state root in the trie of state roots
            self.trie.borrow_mut().try_update(psi.0.as_bytes(), &private_root.0).map_err(|e| e.to_string())?;
        }
        // commit the trie of states
        let mt_root = self.commit_trie()?;
        rawdb::write_private_states_trie_root(&*self.db, &block.root(), &mt_root).map_err(|e| e.to_string())?;
        let _ = self.private_cache_provider.commit(&self.repo_cache, mt_root);
        self.private_cache_provider.reference(mt_root, block.root());
        Ok(())
    }

    /// Commit commits all private states, updates the trie of private states only
    fn commit(&self, is_eip158: bool, _block: &Block) -> Result<(), String> {
        let items: Vec<(PrivateStateIdentifier, Rc<StateDb>)> =
            self.managed_states.borrow().iter().map(|(k, v)| (k.clone(), v.state_db.clone().expect("managed state without a state db"))).collect();
        for (psi, sdb) in items {
            // commit each managed state
            let private_root = sdb.commit(is_eip158)?;
            // update the managed state root in the trie of states
            self.trie.borrow_mut().try_update(psi.0.as_bytes(), &private_root.0).map_err(|e| e.to_string())?;
        }
        // commit the trie of states
        self.commit_trie()?;
        Ok(())
    }

    fn copy(&self) -> Box<dyn PrivateStateRepository> {
        let managed_states_copy: HashMap<PrivateStateIdentifier, ManagedState> = self.managed_states.borrow().iter().map(|(k, v)| (k.clone(), v.copy())).collect();
        Box::new(MultiplePrivateStateRepository {
            db: self.db.clone(),
            repo_cache: self.repo_cache.clone(),
            private_cache_provider: self.private_cache_provider.clone(),
            trie: RefCell::new(self.trie.borrow().clone()),
            managed_states: RefCell::new(managed_states_copy),
        })
    }

    /// Given a slice of public receipts and an overlapping (smaller) slice of private
    /// receipts, return a new slice where the default for each location is the public receipt
    /// but we take the private receipt in each place we have one. Each entry for a private
    /// receipt will actually consist of a copy of a dummy auxiliary receipt, which holds the
    /// real private receipts for each PSI under PSReceipts[]. Note that we also add a private
    /// receipt for the "empty" PSI.
    fn merge_receipts(&self, pub_: &[Receipt], priv_: &[Receipt]) -> Vec<Receipt> {
        let mut m: HashMap<Hash, Receipt> = HashMap::new();
        for r in pub_ {
            m.insert(r.tx_hash, r.clone());
        }
        for receipt in priv_ {
            let public_receipt = match m.get_mut(&receipt.tx_hash) {
                Some(p) => p,
                // this is a PMT receipt - no merging required as it already has the relevant
                // PSReceipts set
                None => continue,
            };
            let mut ps: BTreeMap<PrivateStateIdentifier, Receipt> = BTreeMap::new();
            ps.insert(empty_private_state_metadata().id.clone(), receipt.clone());
            if let Some(src) = &receipt.ps_receipts {
                for (psi, r) in src {
                    ps.insert(psi.clone(), r.clone());
                }
            }
            public_receipt.ps_receipts = Some(ps);
        }
        pub_.iter().map(|r| m[&r.tx_hash].clone()).collect()
    }
}
