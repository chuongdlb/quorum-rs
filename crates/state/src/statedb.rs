//! Port of `core/state/statedb.go`: the caching layer atop the state trie.

use crate::access_list::AccessList;
use crate::account::Account;
use crate::database::StateDatabase;
use crate::extra_data::PrivacyMetadata;
use crate::journal::{Entry, Journal};
use crate::SnapState;
use crate::state_object::{Ctx, ExtraDataError, StateObject};
use quorum_common::{keccak256, Address, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_trie::SecureTrie;
use quorum_types::Log;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// emptyRoot is the known root hash of an empty trie.
pub const EMPTY_ROOT: Hash = quorum_common::EMPTY_ROOT_HASH;

struct Revision {
    id: i32,
    journal_index: usize,
}

/// StateDB structs within the ethereum protocol are used to store anything within the merkle
/// trie. StateDBs take care of caching and storing nested states. It's the general query
/// interface to retrieve accounts and contracts.
///
/// All methods take `&self` (interior mutability): the EVM keeps two handles (public and
/// private state, which may be the same object) behind `Rc<dyn StateDB>`.
pub struct StateDb {
    pub(crate) inner: RefCell<Inner>,
}

pub(crate) struct Inner {
    pub(crate) db: Arc<StateDatabase>,
    /// Snapshot tree state (Go `snaps`, `snap`, `snapDestructs`, `snapAccounts`, `snapStorage`).
    pub(crate) snap: SnapState,
    pub(crate) original_root: Hash,
    pub(crate) trie: SecureTrie,

    /// Quorum - a trie to hold extra account information that cannot be stored in the
    /// accounts trie
    pub(crate) account_extra_data_trie: SecureTrie,

    /// This map holds 'live' objects, which will get modified while processing a state
    /// transition.
    pub(crate) state_objects: crate::FastMap<Address, StateObject>,
    /// State objects finalized but not yet written to the trie
    pub(crate) state_objects_pending: crate::FastSet<Address>,
    /// State objects modified in the current execution
    pub(crate) state_objects_dirty: crate::FastSet<Address>,

    /// DB error: remembered and returned by `commit`.
    pub(crate) db_err: Option<String>,

    /// The refund counter, also used by state transitioning.
    pub(crate) refund: u64,

    pub(crate) thash: Hash,
    pub(crate) bhash: Hash,
    pub(crate) tx_index: usize,
    pub(crate) logs: HashMap<Hash, Vec<Log>>,
    pub(crate) log_size: u64,

    pub(crate) preimages: HashMap<Hash, Vec<u8>>,

    /// Per-transaction access list
    pub(crate) access_list: AccessList,

    /// Journal of state modifications. This is the backbone of Snapshot and RevertToSnapshot.
    pub(crate) journal: Journal,
    valid_revisions: Vec<Revision>,
    next_revision_id: i32,
}

impl StateDb {
    /// New creates a new state from a given trie.
    pub fn new(root: Hash, db: Arc<StateDatabase>) -> Result<StateDb, String> {
        Self::new_with_snaps(root, db, None)
    }

    /// Go `state.New(root, db, snaps)`.
    pub fn new_with_snaps(root: Hash, db: Arc<StateDatabase>, snaps: Option<Arc<quorum_snapshot::Tree>>) -> Result<StateDb, String> {
        let tr = db.open_trie(root).map_err(|e| e.to_string())?;
        // Quorum - Privacy Enhancements - retrieve the privacy metadata root corresponding to
        // the account state root
        let extra_data_root = db.account_extra_data_linker().get_account_extra_data_root(&root);
        let extra_trie = db
            .open_trie(extra_data_root)
            .map_err(|e| format!("Unable to open privacy metadata trie: {}", e))?;
        Ok(StateDb {
            inner: RefCell::new(Inner {
                db,
                snap: crate::SnapState::new(snaps, &root),
                original_root: root,
                trie: tr,
                account_extra_data_trie: extra_trie,
                state_objects: Default::default(),
                state_objects_pending: Default::default(),
                state_objects_dirty: Default::default(),
                db_err: None,
                refund: 0,
                thash: Hash::ZERO,
                bhash: Hash::ZERO,
                tx_index: 0,
                logs: HashMap::new(),
                log_size: 0,
                preimages: HashMap::new(),
                access_list: AccessList::new(),
                journal: Journal::new(),
                valid_revisions: Vec::new(),
                next_revision_id: 0,
            }),
        })
    }

    /// Database retrieves the low level database supporting the lower level trie ops.
    pub fn database(&self) -> Arc<StateDatabase> {
        self.inner.borrow().db.clone()
    }

    /// Go `Error()`: the first database error encountered.
    pub fn error(&self) -> Option<String> {
        self.inner.borrow().db_err.clone()
    }

    pub fn add_log(&self, mut log: Log) {
        let mut s = self.inner.borrow_mut();
        let thash = s.thash;
        s.journal.append(Entry::AddLog { txhash: thash });
        log.tx_hash = thash;
        log.block_hash = s.bhash;
        log.tx_index = s.tx_index as u64;
        log.index = s.log_size;
        s.logs.entry(thash).or_default().push(log);
        s.log_size += 1;
    }

    pub fn get_logs(&self, hash: &Hash) -> Vec<Log> {
        self.inner.borrow().logs.get(hash).cloned().unwrap_or_default()
    }

    pub fn logs(&self) -> Vec<Log> {
        self.inner.borrow().logs.values().flatten().cloned().collect()
    }

    /// AddPreimage records a SHA3 preimage seen by the VM.
    pub fn add_preimage(&self, hash: &Hash, preimage: &[u8]) {
        let mut s = self.inner.borrow_mut();
        if !s.preimages.contains_key(hash) {
            s.journal.append(Entry::AddPreimage { hash: *hash });
            s.preimages.insert(*hash, preimage.to_vec());
        }
    }

    /// Preimages returns a list of SHA3 preimages that have been submitted.
    pub fn preimages(&self) -> HashMap<Hash, Vec<u8>> {
        self.inner.borrow().preimages.clone()
    }

    /// AddRefund adds gas to the refund counter
    pub fn add_refund(&self, gas: u64) {
        let mut s = self.inner.borrow_mut();
        let prev = s.refund;
        s.journal.append(Entry::Refund { prev });
        s.refund += gas;
    }

    /// SubRefund removes gas from the refund counter. Panics if the refund counter goes below
    /// zero.
    pub fn sub_refund(&self, gas: u64) {
        let mut s = self.inner.borrow_mut();
        let prev = s.refund;
        s.journal.append(Entry::Refund { prev });
        if gas > s.refund {
            panic!("Refund counter below zero (gas: {} > refund: {})", gas, s.refund);
        }
        s.refund -= gas;
    }

    /// Exist reports whether the given account address exists in the state. Notably this also
    /// returns true for suicided accounts.
    pub fn exist(&self, addr: &Address) -> bool {
        let mut s = self.inner.borrow_mut();
        if let Some(o) = s.state_objects.get(addr) {
            return !o.deleted;
        }
        s.load(addr)
    }

    /// Empty returns whether the state object is either non-existent or empty according to
    /// the EIP161 specification (balance = nonce = code = 0)
    pub fn empty(&self, addr: &Address) -> bool {
        let mut s = self.inner.borrow_mut();
        !s.load(addr) || s.state_objects[addr].empty()
    }

    /// GetBalance retrieves the balance from the given address or 0 if object not found
    pub fn get_balance(&self, addr: &Address) -> U256 {
        let mut s = self.inner.borrow_mut();
        if s.load(addr) {
            s.state_objects[addr].data.balance
        } else {
            U256::ZERO
        }
    }

    pub fn get_nonce(&self, addr: &Address) -> u64 {
        let mut s = self.inner.borrow_mut();
        if s.load(addr) {
            s.state_objects[addr].data.nonce
        } else {
            0
        }
    }

    /// Quorum: `Ok(None)` for a missing state object.
    pub fn get_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Ok(None);
        }
        s.with_obj_ctx(addr, |o, ctx| o.privacy_metadata(ctx)).map(Some).map_err(|e| e.to_string())
    }

    /// Quorum
    pub fn get_committed_state_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Ok(None);
        }
        s.with_obj_ctx(addr, |o, ctx| o.get_committed_privacy_metadata(ctx)).map(Some).map_err(|e| e.to_string())
    }

    /// Quorum
    pub fn get_managed_parties(&self, addr: &Address) -> Result<Vec<String>, String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Ok(Vec::new());
        }
        s.with_obj_ctx(addr, |o, ctx| o.managed_parties(ctx)).map_err(|e: ExtraDataError| e.to_string())
    }

    pub fn get_rlp_encoded_state_object(&self, addr: &Address) -> Result<Vec<u8>, String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Err(format!("no state found for {}", addr.hex()));
        }
        // When calculating the execution hash or simulating the transaction the stateObject
        // state is not committed/updated. In order to reflect the updated state invoke
        // updateRoot on a copy of the state object.
        let db = s.db.clone();
        let so = &s.state_objects[addr];
        if !so.pending_storage.is_empty() || !so.dirty_storage.is_empty() || so.dirty_code {
            let mut cpy = so.deep_copy(&db);
            cpy.update_root(&db, &mut s.snap);
            return Ok(quorum_rlp::encode(&cpy.data));
        }
        Ok(quorum_rlp::encode(&so.data))
    }

    /// Reset clears out all ephemeral state objects from the state db, but keeps the
    /// underlying state trie to avoid reloading data for the next operations.
    pub fn reset(&self, root: Hash) -> Result<(), String> {
        let mut s = self.inner.borrow_mut();
        let tr = s.db.open_trie(root).map_err(|e| e.to_string())?;
        s.trie = tr;
        s.state_objects = Default::default();
        s.state_objects_pending = Default::default();
        s.state_objects_dirty = Default::default();
        s.thash = Hash::ZERO;
        s.bhash = Hash::ZERO;
        s.tx_index = 0;
        s.logs = HashMap::new();
        s.log_size = 0;
        s.preimages = HashMap::new();
        s.clear_journal_and_refund();
        s.snap.acquire(&root);
        s.access_list = AccessList::new();
        Ok(())
    }

    /// TxIndex returns the current transaction index set by Prepare.
    pub fn tx_index(&self) -> usize {
        self.inner.borrow().tx_index
    }

    /// BlockHash returns the current block hash set by Prepare.
    pub fn block_hash(&self) -> Hash {
        self.inner.borrow().bhash
    }

    pub fn get_code(&self, addr: &Address) -> Arc<Vec<u8>> {
        let mut s = self.inner.borrow_mut();
        if s.load(addr) {
            let db = s.db.clone();
            s.state_objects.get_mut(addr).unwrap().code(&db)
        } else {
            quorum_vm::interface::empty_code()
        }
    }

    pub fn get_code_size(&self, addr: &Address) -> usize {
        let mut s = self.inner.borrow_mut();
        if s.load(addr) {
            let db = s.db.clone();
            s.state_objects.get_mut(addr).unwrap().code_size(&db)
        } else {
            0
        }
    }

    pub fn get_code_hash(&self, addr: &Address) -> Hash {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Hash::ZERO;
        }
        Hash::from_slice(&s.state_objects[addr].data.code_hash)
    }

    /// GetState retrieves a value from the given account's storage trie.
    pub fn get_state(&self, addr: &Address, hash: &Hash) -> Hash {
        let mut s = self.inner.borrow_mut();
        if !s.state_objects.contains_key(addr) && !s.load(addr) {
            return Hash::ZERO;
        }
        let Inner { db, state_objects, snap, .. } = &mut *s;
        let obj = state_objects.get_mut(addr).unwrap();
        if obj.deleted {
            return Hash::ZERO;
        }
        obj.get_state(db, snap, hash)
    }

    /// GetProof returns the Merkle proof for a given account.
    pub fn get_proof(&self, addr: &Address) -> Result<Vec<Vec<u8>>, String> {
        self.get_proof_by_hash(&keccak256(&addr.0))
    }

    /// GetProofByHash returns the Merkle proof for a given account.
    pub fn get_proof_by_hash(&self, addr_hash: &Hash) -> Result<Vec<Vec<u8>>, String> {
        let proof = ProofList::default();
        let mut s = self.inner.borrow_mut();
        s.trie.prove(&addr_hash.0, 0, &proof).map_err(|e| e.to_string())?;
        Ok(proof.into_inner())
    }

    /// GetStorageProof returns the Merkle proof for given storage slot.
    pub fn get_storage_proof(&self, a: &Address, key: &Hash) -> Result<Vec<Vec<u8>>, String> {
        let proof = ProofList::default();
        let mut trie = self
            .storage_trie(a)
            .ok_or_else(|| "storage trie for requested address does not exist".to_string())?;
        trie.prove(&keccak256(&key.0).0, 0, &proof).map_err(|e| e.to_string())?;
        Ok(proof.into_inner())
    }

    /// GetStorageProofByHash returns the Merkle proof for given storage slot.
    pub fn get_storage_proof_by_hash(&self, a: &Address, key: &Hash) -> Result<Vec<Vec<u8>>, String> {
        self.get_storage_proof(a, key)
    }

    /// GetCommittedState retrieves a value from the given account's committed storage trie.
    pub fn get_committed_state(&self, addr: &Address, hash: &Hash) -> Hash {
        let mut s = self.inner.borrow_mut();
        if !s.state_objects.contains_key(addr) && !s.load(addr) {
            return Hash::ZERO;
        }
        let Inner { db, state_objects, snap, .. } = &mut *s;
        let obj = state_objects.get_mut(addr).unwrap();
        if obj.deleted {
            return Hash::ZERO;
        }
        obj.get_committed_state(db, snap, hash)
    }

    /// StorageTrie returns the storage trie of an account. The return value is a copy and is
    /// None for non-existent accounts.
    pub fn storage_trie(&self, addr: &Address) -> Option<SecureTrie> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return None;
        }
        let db = s.db.clone();
        let mut cpy = s.state_objects[addr].deep_copy(&db);
        cpy.update_trie(&db, &mut s.snap);
        Some(cpy.get_trie(&db).clone())
    }

    pub fn has_suicided(&self, addr: &Address) -> bool {
        let mut s = self.inner.borrow_mut();
        s.load(addr) && s.state_objects[addr].suicided
    }

    /// Quorum: GetStorageRoot returns the root of the storage associated with the given
    /// address.
    pub fn get_storage_root(&self, addr: &Address) -> Result<Hash, String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Err("can't find state object".into());
        }
        let db = s.db.clone();
        Ok(s.state_objects.get_mut(addr).unwrap().storage_root(&db))
    }

    // ---- SETTERS

    /// AddBalance adds amount to the account associated with addr.
    pub fn add_balance(&self, addr: &Address, amount: &U256) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        let Inner { state_objects, journal, .. } = &mut *s;
        state_objects.get_mut(addr).unwrap().add_balance(journal, amount);
    }

    /// SubBalance subtracts amount from the account associated with addr.
    pub fn sub_balance(&self, addr: &Address, amount: &U256) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        let Inner { state_objects, journal, .. } = &mut *s;
        state_objects.get_mut(addr).unwrap().sub_balance(journal, amount);
    }

    pub fn set_balance(&self, addr: &Address, amount: &U256) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        let Inner { state_objects, journal, .. } = &mut *s;
        state_objects.get_mut(addr).unwrap().set_balance(journal, *amount);
    }

    pub fn set_nonce(&self, addr: &Address, nonce: u64) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        let Inner { state_objects, journal, .. } = &mut *s;
        state_objects.get_mut(addr).unwrap().set_nonce(journal, nonce);
    }

    pub fn set_privacy_metadata(&self, addr: &Address, metadata: Option<PrivacyMetadata>) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        s.with_obj_ctx(addr, |o, ctx| o.set_state_privacy_metadata(ctx, metadata));
    }

    pub fn set_managed_parties(&self, addr: &Address, managed_parties: Vec<String>) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        if !managed_parties.is_empty() {
            s.with_obj_ctx(addr, |o, ctx| o.set_managed_parties(ctx, managed_parties));
        }
    }

    pub fn set_code(&self, addr: &Address, code: Vec<u8>) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        let db = s.db.clone();
        let Inner { state_objects, journal, .. } = &mut *s;
        let h = keccak256(&code);
        state_objects.get_mut(addr).unwrap().set_code_journaled(&db, journal, h, code);
    }

    pub fn set_state(&self, addr: &Address, key: &Hash, value: &Hash) {
        let mut s = self.inner.borrow_mut();
        if s.state_objects.get(addr).map_or(true, |o| o.deleted) {
            s.get_or_new(addr);
        }
        let Inner { db, state_objects, journal, snap, .. } = &mut *s;
        state_objects.get_mut(addr).unwrap().set_state(db, snap, journal, *key, *value);
    }

    /// SetStorage replaces the entire storage for the specified account with given storage.
    /// This function should only be used for debugging.
    pub fn set_storage(&self, addr: &Address, storage: HashMap<Hash, Hash>) {
        let mut s = self.inner.borrow_mut();
        s.get_or_new(addr);
        s.state_objects.get_mut(addr).unwrap().set_storage(storage);
    }

    /// Suicide marks the given account as suicided. This clears the account balance.
    ///
    /// The account's state object is still available until the state is committed,
    /// getStateObject will return a non-nil account after Suicide.
    pub fn suicide(&self, addr: &Address) -> bool {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return false;
        }
        let Inner { state_objects, journal, .. } = &mut *s;
        let o = state_objects.get_mut(addr).unwrap();
        journal.append(Entry::Suicide { account: *addr, prev: o.suicided, prevbalance: o.data.balance });
        o.mark_suicided();
        o.data.balance = U256::ZERO;
        true
    }

    /// CreateAccount explicitly creates a state object. If a state object with the address
    /// already exists the balance is carried over to the new account.
    ///
    /// CreateAccount is called during the EVM CREATE operation. The situation might arise that
    /// a contract sends funds to the future address of a contract creation; carrying over the
    /// balance ensures that Ether doesn't disappear.
    pub fn create_account(&self, addr: &Address) {
        let mut s = self.inner.borrow_mut();
        let prev = s.create_object(addr);
        if let Some(bal) = prev {
            s.state_objects.get_mut(addr).unwrap().set_balance_raw(bal);
        }
    }

    pub fn for_each_storage(&self, addr: &Address, cb: &mut dyn FnMut(Hash, Hash) -> bool) -> Result<(), String> {
        let mut s = self.inner.borrow_mut();
        if !s.load(addr) {
            return Ok(());
        }
        let db = s.db.clone();
        let it = s.state_objects.get_mut(addr).unwrap().get_trie(&db).node_iterator(&[]);
        let mut it = quorum_trie::Iterator::new(it);
        while it.next() {
            let key = Hash::from_slice(&s.trie.get_key(&it.key).unwrap_or_default());
            if let Some(value) = s.state_objects[addr].dirty_storage.get(&key) {
                if !cb(key, *value) {
                    return Ok(());
                }
                continue;
            }
            if !it.value.is_empty() {
                let (_, content, _) = quorum_rlp::split(&it.value).map_err(|e| e.to_string())?;
                if !cb(key, Hash::from_slice(content)) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Copy creates a deep, independent copy of the state. Snapshots of the copied state
    /// cannot be applied to the copy.
    pub fn copy(&self) -> StateDb {
        let s = self.inner.borrow();
        let dirties: Vec<Address> = s.journal.dirties.keys().copied().collect();
        let mut state_objects: crate::FastMap<Address, StateObject> = crate::FastMap::with_capacity_and_hasher(dirties.len(), Default::default());
        let mut pending: crate::FastSet<Address> = crate::FastSet::with_capacity_and_hasher(s.state_objects_pending.len(), Default::default());
        let mut dirty: crate::FastSet<Address> = crate::FastSet::with_capacity_and_hasher(dirties.len(), Default::default());
        // Copy the dirty states, logs, and preimages
        for addr in &dirties {
            // As documented in the Go code, there is a case where an object is in the journal
            // but not in the stateObjects: OOG after touch on ripeMD prior to Byzantium.
            if let Some(obj) = s.state_objects.get(addr) {
                // Even though the original object is dirty, we are not copying the journal, so
                // we need to make sure that anyside effect the journal would have caused
                // during a commit (or similar op) is already applied to the copy.
                state_objects.insert(*addr, obj.deep_copy(&s.db));
                dirty.insert(*addr); // Mark the copy dirty to force internal (code/state) commits
                pending.insert(*addr); // Mark the copy pending to force external (account) commits
            }
        }
        // Above, we don't copy the actual journal. This means that if the copy is copied, the
        // loop above will be a no-op, since the copy's journal is empty. Thus, here we iterate
        // over stateObjects, to enable copies of copies
        for addr in &s.state_objects_pending {
            if !state_objects.contains_key(addr) {
                state_objects.insert(*addr, s.state_objects[addr].deep_copy(&s.db));
            }
            pending.insert(*addr);
        }
        for addr in &s.state_objects_dirty {
            if !state_objects.contains_key(addr) {
                state_objects.insert(*addr, s.state_objects[addr].deep_copy(&s.db));
            }
            dirty.insert(*addr);
        }
        StateDb {
            inner: RefCell::new(Inner {
                db: s.db.clone(),
                snap: s.snap.copy(),
                original_root: s.original_root,
                trie: s.trie.clone(),
                account_extra_data_trie: s.account_extra_data_trie.clone(),
                state_objects,
                state_objects_pending: pending,
                state_objects_dirty: dirty,
                db_err: None,
                refund: s.refund,
                thash: Hash::ZERO,
                bhash: Hash::ZERO,
                tx_index: 0,
                logs: s.logs.clone(),
                log_size: s.log_size,
                preimages: s.preimages.clone(),
                // Do we need to copy the access list? In practice: No, but it is cheap.
                access_list: s.access_list.clone(),
                journal: Journal::new(),
                valid_revisions: Vec::new(),
                next_revision_id: 0,
            }),
        }
    }

    /// Snapshot returns an identifier for the current revision of the state.
    pub fn snapshot(&self) -> i32 {
        let mut s = self.inner.borrow_mut();
        let id = s.next_revision_id;
        s.next_revision_id += 1;
        let ji = s.journal.length();
        s.journal.set_barrier(ji);
        s.valid_revisions.push(Revision { id, journal_index: ji });
        id
    }

    /// RevertToSnapshot reverts all state changes made since the given revision.
    pub fn revert_to_snapshot(&self, revid: i32) {
        let mut s = self.inner.borrow_mut();
        // Find the snapshot in the stack of valid snapshots.
        let idx = s.valid_revisions.partition_point(|r| r.id < revid);
        if idx == s.valid_revisions.len() || s.valid_revisions[idx].id != revid {
            panic!("revision id {} cannot be reverted", revid);
        }
        let snapshot = s.valid_revisions[idx].journal_index;
        // Replay the journal to undo changes and remove invalidated snapshots
        let entries = s.journal.drain_for_revert(snapshot);
        for e in entries.into_iter().rev() {
            s.revert_entry(e);
        }
        s.valid_revisions.truncate(idx);
        let barrier = s.valid_revisions.last().map_or(0, |r| r.journal_index);
        s.journal.set_barrier(barrier);
    }

    /// GetRefund returns the current value of the refund counter.
    pub fn get_refund(&self) -> u64 {
        self.inner.borrow().refund
    }

    /// Finalise finalises the state by removing the s destructed objects and clears the journal
    /// as well as the refunds. Finalise, however, will not push any updates into the tries
    /// just yet. Only IntermediateRoot or Commit will do that.
    pub fn finalise(&self, delete_empty_objects: bool) {
        self.inner.borrow_mut().finalise(delete_empty_objects);
    }

    /// IntermediateRoot computes the current root hash of the state trie. It is called in
    /// between transactions to get the root hash that goes into transaction receipts.
    pub fn intermediate_root(&self, delete_empty_objects: bool) -> Hash {
        self.inner.borrow_mut().intermediate_root(delete_empty_objects)
    }

    /// Prepare sets the current transaction hash and index and block hash which is used when
    /// the EVM emits new state logs.
    pub fn prepare(&self, thash: Hash, bhash: Hash, ti: usize) {
        let mut s = self.inner.borrow_mut();
        s.thash = thash;
        s.bhash = bhash;
        s.tx_index = ti;
        s.access_list = AccessList::new();
    }

    /// Commit writes the state to the underlying in-memory trie database.
    /// Quorum: links the state root and the AccountExtraData root.
    pub fn commit(&self, delete_empty_objects: bool) -> Result<Hash, String> {
        let mut s = self.inner.borrow_mut();
        if let Some(e) = &s.db_err {
            return Err(format!("commit aborted due to earlier error: {}", e));
        }
        // Finalize any pending changes and merge everything into the tries
        s.intermediate_root(delete_empty_objects);

        // Commit objects to the trie
        let db = s.db.clone();
        let code_writer = db.trie_db().disk_db().new_batch();
        let dirty: Vec<Address> = s.state_objects_dirty.iter().copied().collect();
        for addr in dirty {
            let Inner { state_objects, snap, .. } = &mut *s;
            if let Some(obj) = state_objects.get_mut(&addr) {
                if !obj.deleted {
                    // Write any contract code associated with the state object. (Go writes
                    // when `obj.code != nil && obj.dirtyCode`; an empty slice is treated as nil.)
                    if let Some(code) = &obj.code {
                        if obj.dirty_code && !code.is_empty() {
                            rawdb::write_code(&*code_writer, &Hash::from_slice(&obj.data.code_hash), code);
                            obj.dirty_code = false;
                        }
                    }
                    // Write any storage changes in the state object to its storage trie
                    obj.commit_trie(&db, snap)?;
                }
            }
        }
        if !s.state_objects_dirty.is_empty() {
            s.state_objects_dirty = Default::default();
        }
        if code_writer.value_size() > 0 {
            if let Err(e) = code_writer.write() {
                panic!("Failed to commit dirty codes: {}", e);
            }
        }
        // Write the account trie changes. The onleaf func is called serially.
        let tdb = db.trie_db().clone();
        let mut cb = |_paths: &[Vec<u8>], _hexpath: &[u8], leaf: &[u8], parent: Hash| -> Result<(), quorum_trie::LeafError> {
            if let Ok(account) = quorum_rlp::decode::<Account>(leaf) {
                if account.root != EMPTY_ROOT {
                    tdb.reference(account.root, parent);
                }
            }
            Ok(())
        };
        let root = s.trie.commit(Some(&mut cb));
        // If snapshotting is enabled, update the snapshot tree with this new version
        if let Some(snap) = s.snap.snap.take() {
            // Only update if there's a state transition (skip empty Clique blocks)
            let parent = snap.root();
            if parent != root {
                let snaps = s.snap.snaps.clone().expect("snap implies snaps");
                let destructs = std::mem::take(&mut s.snap.destructs);
                let accounts = std::mem::take(&mut s.snap.accounts);
                let storage = std::mem::take(&mut s.snap.storage);
                if let Err(e) = snaps.update(root, parent, destructs.into_iter().collect(), accounts.into_iter().collect(), storage.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()) {
                    log::warn!("Failed to update snapshot tree from={:?} to={:?} err={}", parent, root, e);
                }
                // Keep 128 diff layers in the memory, persistent layer is 129th.
                // - head layer is paired with HEAD state
                // - head-1 layer is paired with HEAD-1 state
                // - head-127 layer(bottom-most diff layer) is paired with HEAD-127 state
                if let Err(e) = snaps.cap(&root, 128) {
                    log::warn!("Failed to cap snapshot tree root={:?} layers=128 err={}", root, e);
                }
            }
            s.snap.destructs = Default::default();
            s.snap.accounts = Default::default();
            s.snap.storage = Default::default();
        }

        // Quorum: linking the state root and the AccountExtraData root. Commit the
        // AccountExtraData trie
        let extra_data_root = s.account_extra_data_trie.commit(None);
        // link the new state root to the AccountExtraData root
        db.account_extra_data_linker()
            .link(&root, &extra_data_root)
            .map_err(|e| format!("Unable to link the state root to the privacy metadata root: {}", e))?;
        // add a reference from the AccountExtraData root to the state root so that when the
        // state root is written to the DB the the AccountExtraData root is also written
        db.trie_db().reference(extra_data_root, root);
        Ok(root)
    }

    /// PrepareAccessList handles the preparatory steps for executing a state transition with
    /// regards to both EIP-2929 and EIP-2930. Only call if Berlin/2929+2930 is applicable.
    pub fn prepare_access_list(
        &self,
        sender: &Address,
        dst: Option<&Address>,
        precompiles: &[Address],
        list: &[(Address, Vec<Hash>)],
    ) {
        self.add_address_to_access_list(sender);
        if let Some(d) = dst {
            self.add_address_to_access_list(d);
            // If it's a create-tx, the destination will be added inside evm.create
        }
        for addr in precompiles {
            self.add_address_to_access_list(addr);
        }
        for (addr, keys) in list {
            self.add_address_to_access_list(addr);
            for key in keys {
                self.add_slot_to_access_list(addr, key);
            }
        }
    }

    /// AddAddressToAccessList adds the given address to the access list
    pub fn add_address_to_access_list(&self, addr: &Address) {
        let mut s = self.inner.borrow_mut();
        if s.access_list.add_address(*addr) {
            s.journal.append(Entry::AccessListAddAccount { address: *addr });
        }
    }

    /// AddSlotToAccessList adds the given (address, slot)-tuple to the access list
    pub fn add_slot_to_access_list(&self, addr: &Address, slot: &Hash) {
        let mut s = self.inner.borrow_mut();
        let (addr_mod, slot_mod) = s.access_list.add_slot(*addr, *slot);
        if addr_mod {
            // In practice, this should not happen, since there is no way to enter the scope of
            // 'address' without having the 'address' become already added to the access list.
            s.journal.append(Entry::AccessListAddAccount { address: *addr });
        }
        if slot_mod {
            s.journal.append(Entry::AccessListAddSlot { address: *addr, slot: *slot });
        }
    }

    /// AddressInAccessList returns true if the given address is in the access list.
    pub fn address_in_access_list(&self, addr: &Address) -> bool {
        self.inner.borrow().access_list.contains_address(addr)
    }

    /// SlotInAccessList returns (address present, slot present).
    pub fn slot_in_access_list(&self, addr: &Address, slot: &Hash) -> (bool, bool) {
        self.inner.borrow().access_list.contains(addr, slot)
    }
}

/// `proofList`: a `KeyValueWriter` collecting the proof values in order.
#[derive(Default)]
pub(crate) struct ProofList(RefCell<Vec<Vec<u8>>>);

impl ProofList {
    pub(crate) fn into_inner(self) -> Vec<Vec<u8>> {
        self.0.into_inner()
    }
}

impl quorum_ethdb::KeyValueWriter for ProofList {
    fn put(&self, _key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.borrow_mut().push(value.to_vec());
        Ok(())
    }
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("not supported")
    }
}

impl Inner {
    /// setError remembers the first non-nil error it is called with.
    pub(crate) fn set_error(&mut self, err: String) {
        if self.db_err.is_none() {
            self.db_err = Some(err);
        }
    }

    /// Runs `f` on the object with the split-borrowed context.
    pub(crate) fn with_obj_ctx<R>(&mut self, addr: &Address, f: impl FnOnce(&mut StateObject, &mut Ctx<'_>) -> R) -> R {
        let Inner { state_objects, db, journal, account_extra_data_trie, snap, .. } = self;
        let mut ctx = Ctx { db, journal, extra_trie: account_extra_data_trie, snap };
        f(state_objects.get_mut(addr).expect("state object present"), &mut ctx)
    }

    /// getDeletedStateObject is similar to getStateObject, but also finds objects with the
    /// deleted flag set. Returns whether an object is now in `state_objects`.
    pub(crate) fn load_deleted(&mut self, addr: &Address) -> bool {
        // Prefer live objects if any is available
        if self.state_objects.contains_key(addr) {
            return true;
        }
        // If no live objects are available, attempt to use snapshots
        let mut data: Option<Account> = None;
        let mut snap_failed = false;
        if let Some(sn) = &self.snap.snap {
            match sn.account(&keccak256(&addr.0)) {
                Ok(None) => return false,
                Ok(Some(acc)) => {
                    let mut d = Account {
                        nonce: acc.nonce,
                        balance: acc.balance,
                        code_hash: acc.code_hash,
                        root: Hash::from_slice(&acc.root),
                    };
                    if d.code_hash.is_empty() {
                        d.code_hash = quorum_common::EMPTY_CODE_HASH.0.to_vec();
                    }
                    if d.root == Hash::ZERO {
                        d.root = EMPTY_ROOT;
                    }
                    data = Some(d);
                }
                Err(_) => snap_failed = true,
            }
        }
        // If snapshot unavailable or reading from it failed, load from the database
        if self.snap.snap.is_none() || snap_failed {
            let enc = match self.trie.try_get(&addr.0) {
                Ok(v) => v.unwrap_or_default(),
                Err(e) => {
                    self.set_error(format!("getDeleteStateObject ({}) error: {}", hex::encode(addr.0), e));
                    return false;
                }
            };
            if enc.is_empty() {
                return false;
            }
            match quorum_rlp::decode::<Account>(&enc) {
                Ok(d) => data = Some(d),
                Err(e) => {
                    eprintln!("ERROR Failed to decode state object addr={} err={}", addr.hex(), e);
                    return false;
                }
            }
        }
        // Insert into the live set
        self.state_objects.insert(*addr, StateObject::new(*addr, data.expect("account data")));
        true
    }

    /// getStateObject: loads the object and reports whether it exists and was not deleted.
    pub(crate) fn load(&mut self, addr: &Address) -> bool {
        self.load_deleted(addr) && !self.state_objects[addr].deleted
    }

    /// GetOrNewStateObject retrieves a state object or create a new state object if nil.
    pub(crate) fn get_or_new(&mut self, addr: &Address) {
        if !self.load(addr) {
            self.create_object(addr);
        }
    }

    /// createObject creates a new state object. If there is an existing (non deleted) account
    /// with the given address, it is overwritten and its balance returned.
    pub(crate) fn create_object(&mut self, addr: &Address) -> Option<U256> {
        // Note, prev might have been deleted, we need that!
        let had = self.load_deleted(addr);
        let prev = if had { self.state_objects.remove(addr) } else { None };
        let mut prevdestruct = false;
        if self.snap.snap.is_some() {
            if let Some(p) = &prev {
                prevdestruct = self.snap.destructs.contains(&p.addr_hash);
                if !prevdestruct {
                    self.snap.destructs.insert(p.addr_hash);
                }
            }
        }
        let mut newobj = StateObject::new(*addr, Account::default());
        newobj.data.nonce = 0; // sets the object to dirty
        let carried = prev.as_ref().and_then(|p| if p.deleted { None } else { Some(p.data.balance) });
        match prev {
            None => self.journal.append(Entry::CreateObject(*addr)),
            Some(p) => self.journal.append(Entry::ResetObject { prev: Box::new(p), prevdestruct }),
        }
        self.state_objects.insert(*addr, newobj);
        carried
    }

    /// Undoes one journal entry (Go `journalEntry.revert`).
    pub(crate) fn revert_entry(&mut self, e: Entry) {
        match e {
            Entry::CreateObject(a) => {
                self.state_objects.remove(&a);
                self.state_objects_dirty.remove(&a);
            }
            Entry::ResetObject { prev, prevdestruct } => {
                if self.snap.snap.is_some() && !prevdestruct {
                    self.snap.destructs.remove(&prev.addr_hash);
                }
                self.state_objects.insert(prev.address, *prev);
            }
            Entry::Suicide { account, prev, prevbalance } => {
                if self.load(&account) {
                    let o = self.state_objects.get_mut(&account).unwrap();
                    o.suicided = prev;
                    o.set_balance_raw(prevbalance);
                }
            }
            Entry::Touch { .. } => {}
            Entry::Balance { account, prev } => {
                self.obj_mut(&account).set_balance_raw(prev);
            }
            Entry::Nonce { account, prev } => {
                self.obj_mut(&account).data.nonce = prev;
            }
            Entry::Code { account, prevcode, prevhash } => {
                self.obj_mut(&account).set_code_raw(prevhash, prevcode);
            }
            Entry::AccountExtraData { account, prev } => {
                self.obj_mut(&account).set_account_extra_data_raw(prev);
            }
            Entry::Storage { account, key, prevalue } => {
                self.obj_mut(&account).set_state_raw(key, prevalue);
            }
            Entry::Refund { prev } => self.refund = prev,
            Entry::AddLog { txhash } => {
                let remove = match self.logs.get_mut(&txhash) {
                    Some(l) if l.len() == 1 => true,
                    Some(l) => {
                        l.pop();
                        false
                    }
                    None => false,
                };
                if remove {
                    self.logs.remove(&txhash);
                }
                self.log_size -= 1;
            }
            Entry::AddPreimage { hash } => {
                self.preimages.remove(&hash);
            }
            Entry::AccessListAddAccount { address } => {
                // One important invariant here, is that whenever a (addr, slot) is added, if
                // the addr is not already present, the add causes two journal entries.
                self.access_list.delete_address(&address);
            }
            Entry::AccessListAddSlot { address, slot } => {
                self.access_list.delete_slot(&address, &slot);
            }
        }
    }

    fn obj_mut(&mut self, addr: &Address) -> &mut StateObject {
        if !self.load(addr) {
            panic!("runtime error: invalid memory address or nil pointer dereference");
        }
        self.state_objects.get_mut(addr).unwrap()
    }

    pub(crate) fn clear_journal_and_refund(&mut self) {
        if !self.journal.entries.is_empty() {
            self.journal = Journal::new();
            self.refund = 0;
        }
        self.valid_revisions.clear(); // Snapshots can be created without journal entires
        self.journal.set_barrier(0);
    }

    pub(crate) fn finalise(&mut self, delete_empty_objects: bool) {
        let dirties: Vec<Address> = self.journal.dirties.keys().copied().collect();
        for addr in dirties {
            let obj = match self.state_objects.get_mut(&addr) {
                Some(o) => o,
                // ripeMD is 'touched' at block 1714175, in tx 0x1237f737...: that tx goes out
                // of gas, and although the notion of 'touched' does not exist there, the
                // touch-event will still be recorded in the journal. In this special
                // circumstance, it may exist in `journal.dirties` but not in `stateObjects`.
                None => continue,
            };
            if obj.suicided || (delete_empty_objects && obj.empty()) {
                obj.deleted = true;
                // If state snapshotting is active, also mark the destruction there. Note, we
                // can't do this only at the end of a block because multiple transactions
                // within the same block might self destruct and then ressurrect an account;
                // but the snapshotter needs both events.
                if self.snap.snap.is_some() {
                    self.snap.destructs.insert(obj.addr_hash); // We need to maintain account deletions explicitly (will remain set indefinitely)
                    self.snap.accounts.remove(&obj.addr_hash); // Clear out any previously updated account data (may be recreated via a ressurrect)
                    self.snap.storage.remove(&obj.addr_hash); // Clear out any previously updated storage data (may be recreated via a ressurrect)
                }
            } else {
                obj.finalise(true); // Prefetch slots in the background
            }
            self.state_objects_pending.insert(addr);
            self.state_objects_dirty.insert(addr);
            // SNAPSHOT HOOK: ship the address off to the precacher
        }
        // Invalidate journal because reverting across transactions is not allowed.
        self.clear_journal_and_refund();
    }

    pub(crate) fn intermediate_root(&mut self, delete_empty_objects: bool) -> Hash {
        // Finalise all the dirty storage states and write them into the tries
        self.finalise(delete_empty_objects);

        // SNAPSHOT HOOK: prefetcher handling
        // Process all the storage updates first.
        let db = self.db.clone();
        let pending: Vec<Address> = self.state_objects_pending.iter().copied().collect();
        for addr in &pending {
            if let Some(obj) = self.state_objects.get_mut(addr) {
                if !obj.deleted {
                    obj.update_root(&db, &mut self.snap);
                }
            }
        }
        for addr in &pending {
            let deleted = match self.state_objects.get(addr) {
                Some(o) => o.deleted,
                None => continue,
            };
            if deleted {
                self.delete_state_object(addr);
            } else {
                self.update_state_object(addr);
            }
        }
        if !self.state_objects_pending.is_empty() {
            self.state_objects_pending = Default::default();
        }
        self.trie.hash()
    }

    /// updateStateObject writes the given object to the trie.
    /// Quorum: update AccountExtraData trie
    pub(crate) fn update_state_object(&mut self, addr: &Address) {
        let obj = &self.state_objects[addr];
        // Encode the account and update the account trie
        let data = quorum_rlp::encode(&obj.data);
        let upd_err = self.trie.try_update(&addr.0, &data).err();
        if let Some(e) = &upd_err {
            self.set_error(format!("updateStateObject ({}) error: {}", hex::encode(addr.0), e));
        }
        // If state snapshotting is active, cache the data til commit. Note, this update
        // mechanism is not symmetric to the deletion, because whereas it is enough to track
        // account updates at commit time, deletions need tracking at transaction boundary
        // level to ensure we capture state clearing.
        if self.snap.snap.is_some() {
            let d = &self.state_objects[addr].data;
            let slim = quorum_snapshot::slim_account_rlp(d.nonce, d.balance, &d.root, &d.code_hash);
            self.snap.accounts.insert(self.state_objects[addr].addr_hash, slim);
        }
        if upd_err.is_some() {
            return;
        }

        // Quorum - Privacy Enhancements - update the privacy metadata trie in case the privacy
        // metadata is dirty
        let obj = &self.state_objects[addr];
        if obj.dirty_account_extra_data {
            if let Some(ed) = &obj.account_extra_data {
                let bytes = quorum_rlp::encode(ed);
                if let Err(e) = self.account_extra_data_trie.try_update(&addr.0, &bytes) {
                    self.set_error(e.to_string());
                }
            }
        }
    }

    /// deleteStateObject removes the given object from the state trie.
    /// Quorum: delete the data from the extra data trie corresponding to the account address
    fn delete_state_object(&mut self, addr: &Address) {
        if let Err(e) = self.trie.try_delete(&addr.0) {
            self.set_error(format!("deleteStateObject ({}) error: {}", hex::encode(addr.0), e));
            return;
        }
        if let Err(e) = self.account_extra_data_trie.try_delete(&addr.0) {
            self.set_error(e.to_string());
        }
    }
}
