//! Port of `core/state/state_object.go`.

use crate::account::Account;
use crate::database::StateDatabase;
use crate::extra_data::{AccountExtraData, PrivacyMetadata};
use crate::journal::{Entry, Journal};
use quorum_common::bytes::trim_left_zeroes;
use quorum_common::{keccak256, Address, Hash, U256, EMPTY_CODE_HASH, ERR_NO_ACCOUNT_EXTRA_DATA};
use quorum_trie::SecureTrie;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) type Storage = crate::FastMap<Hash, Hash>;

/// Address 0x03, the RIPEMD precompile.
pub(crate) const RIPEMD: Address = {
    let mut a = [0u8; 20];
    a[19] = 3;
    Address(a)
};

pub(crate) fn emptied_code_hash() -> Vec<u8> {
    EMPTY_CODE_HASH.0.to_vec()
}

/// The error of `getCommittedAccountExtraData` / `AccountExtraData`; the sentinel case is
/// distinguishable (Go `errors.Is(err, common.ErrNoAccountExtraData)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExtraDataError {
    NoAccountExtraData(String),
    Other(String),
}

impl std::fmt::Display for ExtraDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExtraDataError::NoAccountExtraData(s) | ExtraDataError::Other(s) => f.write_str(s),
        }
    }
}

/// Everything a state object needs from its owning state besides itself.
pub(crate) struct Ctx<'a> {
    pub db: &'a StateDatabase,
    pub journal: &'a mut Journal,
    /// Quorum: the AccountExtraData trie
    pub extra_trie: &'a mut SecureTrie,
    pub snap: &'a mut crate::SnapState,
}

/// stateObject represents an Ethereum account which is being modified.
pub(crate) struct StateObject {
    pub(crate) address: Address,
    pub(crate) addr_hash: Hash,
    pub(crate) data: Account,

    /// DB error. Any error that occurs during a database read is memoized here and will
    /// eventually be returned by `StateDb::commit`.
    pub(crate) db_err: Option<String>,

    // Write caches.
    /// storage trie, which becomes non-nil on first access
    pub(crate) trie: Option<SecureTrie>,
    /// contract bytecode, which gets set when code is loaded
    pub(crate) code: Option<Arc<Vec<u8>>>,

    /// Quorum: contains extra data that is linked to the account
    pub(crate) account_extra_data: Option<AccountExtraData>,

    /// Storage cache of original entries to dedup rewrites, reset for every transaction
    pub(crate) origin_storage: Storage,
    /// Storage entries that need to be flushed to disk, at the end of an entire block
    pub(crate) pending_storage: Storage,
    /// Storage entries that have been modified in the current transaction execution
    pub(crate) dirty_storage: Storage,
    /// Fake storage which constructed by caller for debugging purpose.
    pub(crate) fake_storage: Option<Storage>,

    // Cache flags.
    pub(crate) dirty_code: bool,
    pub(crate) suicided: bool,
    pub(crate) deleted: bool,
    /// Quorum: flag to track changes in AccountExtraData
    pub(crate) dirty_account_extra_data: bool,
}

impl StateObject {
    /// newObject creates a state object.
    pub(crate) fn new(address: Address, data: Account) -> StateObject {
        let data = data.with_defaults();
        StateObject {
            address,
            addr_hash: keccak256(&address.0),
            data,
            db_err: None,
            trie: None,
            code: None,
            account_extra_data: None,
            origin_storage: Storage::default(),
            pending_storage: Storage::default(),
            dirty_storage: Storage::default(),
            fake_storage: None,
            dirty_code: false,
            suicided: false,
            deleted: false,
            dirty_account_extra_data: false,
        }
    }

    /// empty returns whether the account is considered empty.
    pub(crate) fn empty(&self) -> bool {
        self.data.nonce == 0 && self.data.balance.is_zero() && self.data.code_hash == EMPTY_CODE_HASH.0
    }

    /// setError remembers the first non-nil error it is called with.
    pub(crate) fn set_error(&mut self, err: String) {
        if self.db_err.is_none() {
            self.db_err = Some(err);
        }
    }

    pub(crate) fn mark_suicided(&mut self) {
        self.suicided = true;
    }

    pub(crate) fn touch(&self, journal: &mut Journal) {
        journal.append(Entry::Touch { account: self.address });
        if self.address == RIPEMD {
            // Explicitly put it in the dirty-cache, which is otherwise generated from
            // flattened journals.
            journal.dirty(self.address);
        }
    }

    pub(crate) fn get_trie(&mut self, db: &StateDatabase) -> &mut SecureTrie {
        if self.trie.is_none() {
            // SNAPSHOT HOOK: Go first tries the trie prefetcher (`s.db.prefetcher.trie(root)`).
            let tr = match db.open_storage_trie(&self.addr_hash, self.data.root) {
                Ok(t) => t,
                Err(e) => {
                    let t = db.open_storage_trie(&self.addr_hash, Hash::ZERO).expect("empty trie opens");
                    self.set_error(format!("can't create storage trie: {}", e));
                    t
                }
            };
            self.trie = Some(tr);
        }
        self.trie.as_mut().unwrap()
    }

    pub(crate) fn storage_root(&mut self, db: &StateDatabase) -> Hash {
        self.get_trie(db).hash()
    }

    /// GetState retrieves a value from the account storage trie.
    pub(crate) fn get_state(&mut self, db: &StateDatabase, snap: &mut crate::SnapState, key: &Hash) -> Hash {
        // If the fake storage is set, only lookup the state here(in the debugging mode)
        if let Some(fs) = &self.fake_storage {
            return fs.get(key).copied().unwrap_or(Hash::ZERO);
        }
        // If we have a dirty value for this state entry, return it
        if let Some(v) = self.dirty_storage.get(key) {
            return *v;
        }
        // Otherwise return the entry's original value
        self.get_committed_state(db, snap, key)
    }

    /// GetCommittedState retrieves a value from the committed account storage trie.
    pub(crate) fn get_committed_state(&mut self, db: &StateDatabase, snap: &mut crate::SnapState, key: &Hash) -> Hash {
        if let Some(fs) = &self.fake_storage {
            return fs.get(key).copied().unwrap_or(Hash::ZERO);
        }
        // If we have a pending write or clean cached, return that
        if let Some(v) = self.pending_storage.get(key) {
            return *v;
        }
        if let Some(v) = self.origin_storage.get(key) {
            return *v;
        }
        // If no live objects are available, attempt to use snapshots
        let mut enc: Vec<u8> = Vec::new();
        let mut snap_err = false;
        if let Some(sn) = &snap.snap {
            // If the object was destructed in *this* block (and potentially resurrected),
            // the storage has been cleared out, and we should *not* consult the previous
            // snapshot about any storage values. The only possible alternatives are:
            //   1) resurrect happened, and new slot values were set -- those should
            //      have been handles via pendingStorage above.
            //   2) we don't have new values, and can deliver empty response back
            if snap.destructs.contains(&self.addr_hash) {
                return Hash::ZERO;
            }
            match sn.storage(&self.addr_hash, &keccak256(&key.0)) {
                Ok(v) => enc = v,
                Err(_) => snap_err = true,
            }
        }
        // If snapshot unavailable or reading from it failed, load from the database
        if snap.snap.is_none() || snap_err {
            enc = match self.get_trie(db).try_get(&key.0) {
                Ok(v) => v.unwrap_or_default(),
                Err(e) => {
                    self.set_error(e.to_string());
                    return Hash::ZERO;
                }
            };
        }
        let mut value = Hash::ZERO;
        if !enc.is_empty() {
            match quorum_rlp::split(&enc) {
                Ok((_, content, _)) => value = Hash::from_slice(content),
                Err(e) => self.set_error(e.to_string()),
            }
        }
        self.origin_storage.insert(*key, value);
        value
    }

    /// SetState updates a value in account storage.
    pub(crate) fn set_state(&mut self, db: &StateDatabase, snap: &mut crate::SnapState, journal: &mut Journal, key: Hash, value: Hash) {
        // If the fake storage is set, put the temporary state update here.
        if let Some(fs) = &mut self.fake_storage {
            fs.insert(key, value);
            return;
        }
        // If the new value is the same as old, don't set
        let prev = self.get_state(db, snap, &key);
        if prev == value {
            return;
        }
        // New value is different, update and journal the change
        journal.append_storage(self.address, key, prev);
        self.set_state_raw(key, value);
    }

    /// SetStorage replaces the entire state storage with the given one. Debugging only.
    pub(crate) fn set_storage(&mut self, storage: HashMap<Hash, Hash>) {
        let fs = self.fake_storage.get_or_insert_with(Storage::default);
        for (k, v) in storage {
            fs.insert(k, v);
        }
        // Don't bother journal since this function should only be used for debugging.
    }

    pub(crate) fn set_state_raw(&mut self, key: Hash, value: Hash) {
        self.dirty_storage.insert(key, value);
    }

    /// finalise moves all dirty storage slots into the pending area to be hashed or committed
    /// later. It is invoked at the end of every transaction.
    pub(crate) fn finalise(&mut self, _prefetch: bool) {
        // SNAPSHOT HOOK: Go hands the changed slots to the trie prefetcher here.
        for (key, value) in self.dirty_storage.drain() {
            self.pending_storage.insert(key, value);
        }
    }

    /// updateTrie writes cached storage modifications into the object's storage trie. Returns
    /// whether the trie is loaded (Go returns it or nil).
    pub(crate) fn update_trie(&mut self, db: &StateDatabase, snap: &mut crate::SnapState) -> bool {
        // Make sure all dirty slots are finalized into the pending storage area
        self.finalise(false); // Don't prefetch any more, pull directly if need be
        if self.pending_storage.is_empty() {
            return self.trie.is_some();
        }
        // Insert all the pending updates into the trie
        self.get_trie(db);
        let pending = std::mem::take(&mut self.pending_storage);
        for (key, value) in pending {
            // Skip noop changes, persist actual changes
            if value == self.origin_storage.get(&key).copied().unwrap_or(Hash::ZERO) {
                continue;
            }
            self.origin_storage.insert(key, value);

            let tr = self.trie.as_mut().unwrap();
            let v: Vec<u8>;
            let r = if value == Hash::ZERO {
                v = Vec::new();
                tr.try_delete(&key.0)
            } else {
                // Encoding []byte cannot fail, ok to ignore the error.
                v = quorum_rlp::encode(&trim_left_zeroes(&value.0).to_vec());
                tr.try_update(&key.0, &v)
            };
            if let Err(e) = r {
                self.set_error(e.to_string());
            }
            // If state snapshotting is active, cache the data til commit
            if snap.snap.is_some() {
                // Retrieve the old storage map, if available, create a new one otherwise
                let storage = snap.storage.entry(self.addr_hash).or_default();
                storage.insert(keccak256(&key.0), v); // v is empty if the value is 0x00
            }
        }
        true
    }

    /// updateRoot sets the trie root to the current root hash of the storage trie.
    pub(crate) fn update_root(&mut self, db: &StateDatabase, snap: &mut crate::SnapState) {
        // If nothing changed, don't bother with hashing anything
        if !self.update_trie(db, snap) {
            return;
        }
        self.data.root = self.trie.as_mut().unwrap().hash();
    }

    /// CommitTrie the storage trie of the object to db. This updates the trie root.
    pub(crate) fn commit_trie(&mut self, db: &StateDatabase, snap: &mut crate::SnapState) -> Result<(), String> {
        // If nothing changed, don't bother with hashing anything
        if !self.update_trie(db, snap) {
            return Ok(());
        }
        if let Some(e) = &self.db_err {
            return Err(e.clone());
        }
        let root = self.trie.as_mut().unwrap().commit(None);
        self.data.root = root;
        Ok(())
    }

    /// AddBalance adds amount to s's balance. It is used to add funds to the destination
    /// account of a transfer.
    pub(crate) fn add_balance(&mut self, journal: &mut Journal, amount: &U256) {
        // EIP161: We must check emptiness for the objects such that the account clearing
        // (0,0,0 objects) can take effect.
        if amount.is_zero() {
            if self.empty() {
                self.touch(journal);
            }
            return;
        }
        let nb = self.data.balance.wrapping_add(*amount);
        self.set_balance(journal, nb);
    }

    /// SubBalance removes amount from s's balance.
    pub(crate) fn sub_balance(&mut self, journal: &mut Journal, amount: &U256) {
        if amount.is_zero() {
            return;
        }
        let nb = self.data.balance.wrapping_sub(*amount);
        self.set_balance(journal, nb);
    }

    pub(crate) fn set_balance(&mut self, journal: &mut Journal, amount: U256) {
        journal.append(Entry::Balance { account: self.address, prev: self.data.balance });
        self.set_balance_raw(amount);
    }

    pub(crate) fn set_balance_raw(&mut self, amount: U256) {
        self.data.balance = amount;
    }

    pub(crate) fn deep_copy(&self, db: &StateDatabase) -> StateObject {
        let mut o = StateObject::new(self.address, self.data.clone());
        if let Some(t) = &self.trie {
            // db.CopyTrie
            o.trie = Some(t.clone());
        }
        let _ = db;
        o.code = self.code.clone();
        o.dirty_storage = self.dirty_storage.clone();
        o.origin_storage = self.origin_storage.clone();
        o.pending_storage = self.pending_storage.clone();
        o.suicided = self.suicided;
        o.dirty_code = self.dirty_code;
        o.deleted = self.deleted;
        // Quorum - copy AccountExtraData
        o.account_extra_data = self.account_extra_data.clone();
        o.dirty_account_extra_data = self.dirty_account_extra_data;
        o
    }

    // ---- Attribute accessors

    /// Code returns the contract code associated with this object, if any.
    pub(crate) fn code(&mut self, db: &StateDatabase) -> Arc<Vec<u8>> {
        if let Some(c) = &self.code {
            return c.clone();
        }
        if self.data.code_hash == EMPTY_CODE_HASH.0 {
            return quorum_vm::interface::empty_code();
        }
        let code = match db.contract_code(&self.addr_hash, &Hash::from_slice(&self.data.code_hash)) {
            Ok(c) => c,
            Err(e) => {
                self.set_error(format!("can't load code hash {}: {}", hex::encode(&self.data.code_hash), e));
                quorum_vm::interface::empty_code()
            }
        };
        self.code = Some(code.clone());
        code
    }

    /// CodeSize returns the size of the contract code associated with this object, or zero if
    /// none.
    pub(crate) fn code_size(&mut self, db: &StateDatabase) -> usize {
        if let Some(c) = &self.code {
            return c.len();
        }
        if self.data.code_hash == EMPTY_CODE_HASH.0 {
            return 0;
        }
        match db.contract_code_size(&self.addr_hash, &Hash::from_slice(&self.data.code_hash)) {
            Ok(n) => n,
            Err(e) => {
                self.set_error(format!("can't load code size {}: {}", hex::encode(&self.data.code_hash), e));
                0
            }
        }
    }

    pub(crate) fn set_code_journaled(&mut self, db: &StateDatabase, journal: &mut Journal, code_hash: Hash, code: Vec<u8>) {
        let prevcode = self.code(db);
        journal.append(Entry::Code { account: self.address, prevcode: Some(prevcode), prevhash: self.data.code_hash.clone() });
        self.set_code_raw(code_hash.0.to_vec(), Some(Arc::new(code)));
    }

    pub(crate) fn set_code_raw(&mut self, code_hash: Vec<u8>, code: Option<Arc<Vec<u8>>>) {
        self.code = code;
        self.data.code_hash = code_hash;
        self.dirty_code = true;
    }

    pub(crate) fn set_nonce(&mut self, journal: &mut Journal, nonce: u64) {
        journal.append(Entry::Nonce { account: self.address, prev: self.data.nonce });
        self.data.nonce = nonce;
    }

    // ---- Quorum: account extra data

    /// SetAccountExtraData modifies the AccountExtraData reference and journals it.
    #[allow(dead_code)]
    pub(crate) fn set_account_extra_data_journaled(&mut self, ctx: &mut Ctx<'_>, extra: Option<AccountExtraData>) {
        let current = self.account_extra_data(ctx).ok();
        ctx.journal.append(Entry::AccountExtraData { account: self.address, prev: current });
        self.set_account_extra_data_raw(extra);
    }

    /// A new AccountExtraData will be created if not exists.
    fn journal_account_extra_data(&mut self, ctx: &mut Ctx<'_>) -> AccountExtraData {
        let current = self.account_extra_data(ctx).ok();
        ctx.journal.append(Entry::AccountExtraData { account: self.address, prev: current.clone() });
        current.unwrap_or_default()
    }

    /// SetStatePrivacyMetadata updates the PrivacyMetadata in AccountExtraData and journals it.
    pub(crate) fn set_state_privacy_metadata(&mut self, ctx: &mut Ctx<'_>, pm: Option<PrivacyMetadata>) {
        let mut ed = self.journal_account_extra_data(ctx);
        ed.privacy_metadata = pm;
        self.set_account_extra_data_raw(Some(ed));
    }

    /// SetManagedParties updates the ManagedParties in AccountExtraData and journals it.
    pub(crate) fn set_managed_parties(&mut self, ctx: &mut Ctx<'_>, managed_parties: Vec<String>) {
        let mut ed = self.journal_account_extra_data(ctx);
        ed.managed_parties = managed_parties;
        self.set_account_extra_data_raw(Some(ed));
    }

    /// setAccountExtraData modifies the AccountExtraData reference in this state object.
    pub(crate) fn set_account_extra_data_raw(&mut self, extra: Option<AccountExtraData>) {
        self.account_extra_data = extra;
        self.dirty_account_extra_data = true;
    }

    /// AccountExtraData returns the extra data in this state object. It will also update the
    /// reference by searching the accountExtraDataTrie. Never returns (nil, nil).
    pub(crate) fn account_extra_data(&mut self, ctx: &mut Ctx<'_>) -> Result<AccountExtraData, ExtraDataError> {
        if let Some(e) = &self.account_extra_data {
            return Ok(e.clone());
        }
        let val = self.get_committed_account_extra_data(ctx)?;
        self.account_extra_data = Some(val.clone());
        Ok(val)
    }

    /// getCommittedAccountExtraData looks for an entry in accountExtraDataTrie.
    pub(crate) fn get_committed_account_extra_data(&self, ctx: &mut Ctx<'_>) -> Result<AccountExtraData, ExtraDataError> {
        let val = ctx
            .extra_trie
            .try_get(&self.address.0)
            .map_err(|e| ExtraDataError::Other(format!("unable to retrieve data from the accountExtraDataTrie. Cause: {}", e)))?
            .unwrap_or_default();
        if val.is_empty() {
            return Err(ExtraDataError::NoAccountExtraData(format!("{}: {}", self.address.hex(), ERR_NO_ACCOUNT_EXTRA_DATA)));
        }
        quorum_rlp::decode::<AccountExtraData>(&val)
            .map_err(|e| ExtraDataError::Other(format!("unable to decode to AccountExtraData. Cause: {}", e)))
    }

    /// PrivacyMetadata returns the PrivacyMetadata; an error if none is in the AccountExtraData.
    pub(crate) fn privacy_metadata(&mut self, ctx: &mut Ctx<'_>) -> Result<PrivacyMetadata, ExtraDataError> {
        let ed = self.account_extra_data(ctx)?;
        match ed.privacy_metadata {
            Some(pm) => Ok(pm),
            None => Err(ExtraDataError::Other(format!("no privacy metadata data for contract {}", self.address.hex()))),
        }
    }

    pub(crate) fn get_committed_privacy_metadata(&self, ctx: &mut Ctx<'_>) -> Result<PrivacyMetadata, ExtraDataError> {
        let ed = self.get_committed_account_extra_data(ctx)?;
        match ed.privacy_metadata {
            Some(pm) => Ok(pm),
            None => Err(ExtraDataError::Other(format!(
                "The provided contract does not have privacy metadata: {}",
                hex::encode(self.address.0)
            ))),
        }
    }

    /// ManagedParties will return empty if no account extra data found
    pub(crate) fn managed_parties(&mut self, ctx: &mut Ctx<'_>) -> Result<Vec<String>, ExtraDataError> {
        match self.account_extra_data(ctx) {
            Err(ExtraDataError::NoAccountExtraData(_)) => Ok(Vec::new()),
            Err(e) => Err(e),
            Ok(ed) => Ok(ed.managed_parties),
        }
    }
}
