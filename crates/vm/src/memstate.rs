//! An in-memory [`StateDB`] used by the runtime helpers and the tests.
//!
//! This is NOT the production state database (that is the `state` crate's job); it mirrors the
//! behaviour of Go's `state.StateDB` that the EVM observes (journaled snapshots, refund counter,
//! access lists, touch/suicide semantics, committed-vs-dirty storage) for single-process use.

use crate::ext::{AccessList, Log};
use crate::interface::*;
use crate::privacy::PrivacyMetadata;
use quorum_common::{keccak256, Address, Hash, U256, EMPTY_CODE_HASH};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

#[derive(Clone, Debug)]
struct Account {
    balance: U256,
    nonce: u64,
    code: Code,
    code_hash: Hash,
    storage: BTreeMap<Hash, Hash>,
    /// Storage as of the last commit (`GetCommittedState`).
    committed: BTreeMap<Hash, Hash>,
    suicided: bool,
    touched: bool,
    privacy: Option<PrivacyMetadata>,
    managed_parties: Vec<String>,
}

impl Account {
    fn new() -> Account {
        Account {
            balance: U256::ZERO,
            nonce: 0,
            code: empty_code(),
            code_hash: EMPTY_CODE_HASH,
            storage: BTreeMap::new(),
            committed: BTreeMap::new(),
            suicided: false,
            touched: false,
            privacy: None,
            managed_parties: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.nonce == 0 && self.balance.is_zero() && self.code_hash == EMPTY_CODE_HASH
    }
}

enum Journal {
    CreateObject(Address),
    ResetObject(Address, Box<Account>),
    Suicide { addr: Address, prev: bool, prev_balance: U256 },
    Balance(Address, U256),
    Nonce(Address, u64),
    Storage(Address, Hash, Option<Hash>),
    Code(Address, Code, Hash),
    Refund(u64),
    Touch(Address, bool),
    AddLog,
    AddPreimage(Hash),
    AccessAddress(Address),
    AccessSlot(Address, Hash),
    Privacy(Address, Option<PrivacyMetadata>),
    ManagedParties(Address, Vec<String>),
}

/// A small multiplicative hasher (FxHash) for the journal's slot index: the keys are addresses and
/// keccak hashes, so DoS-resistant SipHash would only cost time.
#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        for c in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(b)).wrapping_mul(K);
        }
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FxBuild = BuildHasherDefault<FxHasher>;

#[derive(Default)]
struct Inner {
    /// Index in `journal` of the most recent `Journal::Storage` entry of each slot. May be stale
    /// (entry reverted or journal cleared): it is only trusted after re-checking the entry.
    slot_idx: HashMap<(Address, Hash), usize, FxBuild>,
    accounts: HashMap<Address, Account, FxBuild>,
    journal: Vec<Journal>,
    revisions: Vec<(i32, usize)>,
    next_revision: i32,
    refund: u64,
    logs: Vec<Log>,
    preimages: HashMap<Hash, Vec<u8>>,
    access_addresses: HashSet<Address, FxBuild>,
    access_slots: HashMap<Address, HashSet<Hash, FxBuild>, FxBuild>,
}

/// A recorded `GetNonce`/`SetNonce` call (test instrumentation, see
/// [`MemoryStateDB::record_nonce_calls`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NonceCall {
    Get(Address),
    Set(Address, u64),
}

/// In-memory state database.
#[derive(Default)]
pub struct MemoryStateDB {
    inner: RefCell<Inner>,
    nonce_log: RefCell<Option<Vec<NonceCall>>>,
}

impl MemoryStateDB {
    pub fn new() -> MemoryStateDB {
        Self::default()
    }

    /// Starts recording every `get_nonce` / `set_nonce` call (the in-memory counterpart of the
    /// gomock expectations of `contracts_quorum_test.go`).
    pub fn record_nonce_calls(&self) {
        *self.nonce_log.borrow_mut() = Some(Vec::new());
    }

    /// Returns and clears the recorded nonce calls.
    pub fn take_nonce_calls(&self) -> Vec<NonceCall> {
        self.nonce_log.borrow_mut().as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Marks the current state as committed: clears the journal, the refund counter, the
    /// access list and the logs, and makes `GetCommittedState` return current values.
    pub fn commit(&self) {
        let mut s = self.inner.borrow_mut();
        s.journal.clear();
        s.slot_idx.clear();
        s.revisions.clear();
        s.refund = 0;
        s.access_addresses.clear();
        s.access_slots.clear();
        s.logs.clear();
        for a in s.accounts.values_mut() {
            a.committed = a.storage.clone();
            a.touched = false;
        }
    }

    /// `Finalise(deleteEmptyObjects)`: removes suicided accounts (and empty touched ones).
    pub fn finalise(&self, delete_empty: bool) {
        let mut s = self.inner.borrow_mut();
        let dead: Vec<Address> = s
            .accounts
            .iter()
            .filter(|(_, a)| a.suicided || (delete_empty && a.touched && a.is_empty()))
            .map(|(k, _)| *k)
            .collect();
        for k in dead {
            s.accounts.remove(&k);
        }
        s.journal.clear();
        s.slot_idx.clear();
        s.revisions.clear();
        s.refund = 0;
        s.access_addresses.clear();
        s.access_slots.clear();
        for a in s.accounts.values_mut() {
            a.committed = a.storage.clone();
            a.touched = false;
        }
    }

    /// The logs emitted so far.
    pub fn logs(&self) -> Vec<Log> {
        self.inner.borrow().logs.clone()
    }

    /// Storage of an account (for assertions).
    pub fn storage_of(&self, addr: &Address) -> BTreeMap<Hash, Hash> {
        self.inner.borrow().accounts.get(addr).map(|a| a.storage.clone()).unwrap_or_default()
    }

    pub fn preimages(&self) -> HashMap<Hash, Vec<u8>> {
        self.inner.borrow().preimages.clone()
    }

    fn get_or_new<'a>(s: &'a mut Inner, addr: &Address) -> &'a mut Account {
        if !s.accounts.contains_key(addr) {
            s.accounts.insert(*addr, Account::new());
            s.journal.push(Journal::CreateObject(*addr));
        }
        s.accounts.get_mut(addr).unwrap()
    }

    fn touch(s: &mut Inner, addr: &Address) {
        let a = s.accounts.get_mut(addr).unwrap();
        let prev = a.touched;
        a.touched = true;
        s.journal.push(Journal::Touch(*addr, prev));
    }
}

impl AccountExtraDataStateGetter for MemoryStateDB {
    fn get_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, StateError> {
        // state.StateDB.GetPrivacyMetadata: (nil, nil) for a missing state object, otherwise the
        // stateObject error when the account has no (privacy) extra data.
        match self.inner.borrow().accounts.get(addr) {
            None => Ok(None),
            Some(a) => match &a.privacy {
                Some(pm) => Ok(Some(pm.clone())),
                None if a.managed_parties.is_empty() => Err(StateError(format!("{}: no account extra data found", addr))),
                None => Err(StateError(format!("no privacy metadata data for contract {}", addr))),
            },
        }
    }

    fn get_managed_parties(&self, addr: &Address) -> Result<Vec<String>, StateError> {
        Ok(self.inner.borrow().accounts.get(addr).map(|a| a.managed_parties.clone()).unwrap_or_default())
    }
}

impl AccountExtraDataStateSetter for MemoryStateDB {
    fn set_privacy_metadata(&self, addr: &Address, pm: Option<PrivacyMetadata>) {
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let prev = std::mem::replace(&mut a.privacy, pm);
        s.journal.push(Journal::Privacy(*addr, prev));
    }

    fn set_managed_parties(&self, addr: &Address, managed_parties: Vec<String>) {
        if managed_parties.is_empty() {
            return;
        }
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let prev = std::mem::replace(&mut a.managed_parties, managed_parties);
        s.journal.push(Journal::ManagedParties(*addr, prev));
    }
}

impl MinimalApiState for MemoryStateDB {
    fn get_balance(&self, addr: &Address) -> U256 {
        self.inner.borrow().accounts.get(addr).map(|a| a.balance).unwrap_or(U256::ZERO)
    }

    fn set_balance(&self, addr: &Address, balance: &U256) {
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let prev = std::mem::replace(&mut a.balance, *balance);
        s.journal.push(Journal::Balance(*addr, prev));
    }

    fn get_code(&self, addr: &Address) -> Code {
        match self.inner.borrow().accounts.get(addr) {
            Some(a) => Arc::clone(&a.code),
            None => empty_code(),
        }
    }

    fn get_state(&self, a: &Address, b: &Hash) -> Hash {
        self.inner.borrow().accounts.get(a).and_then(|acc| acc.storage.get(b).copied()).unwrap_or(Hash::ZERO)
    }

    fn get_nonce(&self, addr: &Address) -> u64 {
        if let Some(l) = self.nonce_log.borrow_mut().as_mut() {
            l.push(NonceCall::Get(*addr));
        }
        self.inner.borrow().accounts.get(addr).map(|a| a.nonce).unwrap_or(0)
    }

    fn set_nonce(&self, addr: &Address, nonce: u64) {
        if let Some(l) = self.nonce_log.borrow_mut().as_mut() {
            l.push(NonceCall::Set(*addr, nonce));
        }
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let prev = std::mem::replace(&mut a.nonce, nonce);
        s.journal.push(Journal::Nonce(*addr, prev));
    }

    fn set_code(&self, addr: &Address, code: Vec<u8>) {
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let hash = keccak256(&code);
        let prev_code = std::mem::replace(&mut a.code, Arc::new(code));
        let prev_hash = std::mem::replace(&mut a.code_hash, hash);
        s.journal.push(Journal::Code(*addr, prev_code, prev_hash));
    }

    fn get_rlp_encoded_state_object(&self, addr: &Address) -> Result<Vec<u8>, StateError> {
        let s = self.inner.borrow();
        let a = s.accounts.get(addr).ok_or_else(|| StateError("account not found".into()))?;
        // account RLP: [nonce, balance, root, codeHash] (root omitted: not tracked here)
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            quorum_rlp::append_uint_be(o, &a.nonce.to_be_bytes());
            quorum_rlp::append_uint_be(o, &a.balance.to_be_bytes::<32>());
            quorum_rlp::append_bytes(o, &quorum_common::EMPTY_ROOT_HASH.0);
            quorum_rlp::append_bytes(o, &a.code_hash.0);
        });
        Ok(out)
    }

    fn get_proof(&self, _addr: &Address) -> Result<Vec<Vec<u8>>, StateError> {
        Err(StateError("proofs are not supported by the in-memory state".into()))
    }

    fn get_storage_proof(&self, _addr: &Address, _key: &Hash) -> Result<Vec<Vec<u8>>, StateError> {
        Err(StateError("proofs are not supported by the in-memory state".into()))
    }

    fn storage_trie(&self, _addr: &Address) -> Option<Box<dyn StorageTrie>> {
        None
    }

    fn error(&self) -> Option<StateError> {
        None
    }

    fn get_code_hash(&self, addr: &Address) -> Hash {
        self.inner.borrow().accounts.get(addr).map(|a| a.code_hash).unwrap_or(Hash::ZERO)
    }

    fn set_state(&self, addr: &Address, key: &Hash, value: &Hash) {
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        let prev = a.storage.get(key).copied();
        if prev.unwrap_or(Hash::ZERO) == *value {
            return;
        }
        if value.is_zero() {
            a.storage.remove(key);
        } else {
            a.storage.insert(*key, *value);
        }
        // Only the first change of a slot since the latest snapshot needs a journal entry: every
        // revert pops the whole window since some snapshot (never part of it), and restoring the
        // earliest `prev` is all that matters.
        let window_start = s.revisions.last().map_or(0, |r| r.1);
        let k = (*addr, *key);
        let covered = match s.slot_idx.get(&k) {
            Some(&i) => i >= window_start && matches!(s.journal.get(i), Some(Journal::Storage(a, kk, _)) if a == addr && kk == key),
            None => false,
        };
        if !covered {
            let i = s.journal.len();
            s.journal.push(Journal::Storage(*addr, *key, prev));
            s.slot_idx.insert(k, i);
        }
    }

    fn set_storage(&self, addr: &Address, storage: HashMap<Hash, Hash>) {
        let mut s = self.inner.borrow_mut();
        let a = Self::get_or_new(&mut s, addr);
        a.storage.clear();
        for (k, v) in storage {
            if !v.is_zero() {
                a.storage.insert(k, v);
            }
        }
        a.committed = a.storage.clone();
    }
}

impl StateDB for MemoryStateDB {
    fn create_account(&self, addr: &Address) {
        let mut s = self.inner.borrow_mut();
        let mut new_obj = Account::new();
        new_obj.touched = true;
        match s.accounts.get(addr) {
            None => {
                s.accounts.insert(*addr, new_obj);
                s.journal.push(Journal::CreateObject(*addr));
            }
            Some(prev) => {
                new_obj.balance = prev.balance;
                let prev = Box::new(prev.clone());
                s.accounts.insert(*addr, new_obj);
                s.journal.push(Journal::ResetObject(*addr, prev));
            }
        }
    }

    fn sub_balance(&self, addr: &Address, amount: &U256) {
        let mut s = self.inner.borrow_mut();
        Self::get_or_new(&mut s, addr);
        if amount.is_zero() {
            return;
        }
        let a = s.accounts.get_mut(addr).unwrap();
        let prev = a.balance;
        a.balance = prev.wrapping_sub(*amount);
        s.journal.push(Journal::Balance(*addr, prev));
    }

    fn add_balance(&self, addr: &Address, amount: &U256) {
        let mut s = self.inner.borrow_mut();
        Self::get_or_new(&mut s, addr);
        if amount.is_zero() {
            if s.accounts[addr].is_empty() {
                Self::touch(&mut s, addr);
            }
            return;
        }
        let a = s.accounts.get_mut(addr).unwrap();
        let prev = a.balance;
        a.balance = prev.wrapping_add(*amount);
        s.journal.push(Journal::Balance(*addr, prev));
    }

    fn get_code_size(&self, addr: &Address) -> usize {
        self.inner.borrow().accounts.get(addr).map(|a| a.code.len()).unwrap_or(0)
    }

    fn add_refund(&self, gas: u64) {
        let mut s = self.inner.borrow_mut();
        let prev = s.refund;
        s.journal.push(Journal::Refund(prev));
        s.refund += gas;
    }

    fn sub_refund(&self, gas: u64) {
        let mut s = self.inner.borrow_mut();
        let prev = s.refund;
        s.journal.push(Journal::Refund(prev));
        if gas > prev {
            panic!("Refund counter below zero (gas: {} > refund: {})", gas, prev);
        }
        s.refund -= gas;
    }

    fn get_refund(&self) -> u64 {
        self.inner.borrow().refund
    }

    fn get_committed_state(&self, addr: &Address, key: &Hash) -> Hash {
        self.inner
            .borrow()
            .accounts
            .get(addr)
            .and_then(|a| a.committed.get(key).copied())
            .unwrap_or(Hash::ZERO)
    }

    fn suicide(&self, addr: &Address) -> bool {
        let mut s = self.inner.borrow_mut();
        let a = match s.accounts.get_mut(addr) {
            None => return false,
            Some(a) => a,
        };
        let prev = a.suicided;
        let prev_balance = a.balance;
        a.suicided = true;
        a.balance = U256::ZERO;
        s.journal.push(Journal::Suicide { addr: *addr, prev, prev_balance });
        true
    }

    fn has_suicided(&self, addr: &Address) -> bool {
        self.inner.borrow().accounts.get(addr).map(|a| a.suicided).unwrap_or(false)
    }

    fn exist(&self, addr: &Address) -> bool {
        self.inner.borrow().accounts.contains_key(addr)
    }

    fn empty(&self, addr: &Address) -> bool {
        match self.inner.borrow().accounts.get(addr) {
            None => true,
            Some(a) => a.is_empty(),
        }
    }

    fn prepare_access_list(&self, sender: &Address, dest: Option<&Address>, precompiles: &[Address], tx_accesses: &AccessList) {
        self.add_address_to_access_list(sender);
        if let Some(d) = dest {
            self.add_address_to_access_list(d);
            // If it's a create-tx, the destination will be added inside evm.create
        }
        for addr in precompiles {
            self.add_address_to_access_list(addr);
        }
        for el in tx_accesses.iter() {
            self.add_address_to_access_list(&el.address);
            for key in &el.storage_keys {
                self.add_slot_to_access_list(&el.address, key);
            }
        }
    }

    fn address_in_access_list(&self, addr: &Address) -> bool {
        self.inner.borrow().access_addresses.contains(addr)
    }

    fn slot_in_access_list(&self, addr: &Address, slot: &Hash) -> (bool, bool) {
        let s = self.inner.borrow();
        let addr_ok = s.access_addresses.contains(addr);
        let slot_ok = s.access_slots.get(addr).map(|m| m.contains(slot)).unwrap_or(false);
        (addr_ok, slot_ok)
    }

    fn add_address_to_access_list(&self, addr: &Address) {
        let mut s = self.inner.borrow_mut();
        if s.access_addresses.insert(*addr) {
            s.journal.push(Journal::AccessAddress(*addr));
        }
    }

    fn add_slot_to_access_list(&self, addr: &Address, slot: &Hash) {
        let mut s = self.inner.borrow_mut();
        if s.access_addresses.insert(*addr) {
            s.journal.push(Journal::AccessAddress(*addr));
        }
        if s.access_slots.entry(*addr).or_default().insert(*slot) {
            s.journal.push(Journal::AccessSlot(*addr, *slot));
        }
    }

    fn revert_to_snapshot(&self, id: i32) {
        let mut s = self.inner.borrow_mut();
        let idx = s.revisions.iter().position(|(rid, _)| *rid >= id).filter(|i| s.revisions[*i].0 == id);
        let idx = match idx {
            Some(i) => i,
            None => panic!("revision id {} cannot be reverted", id),
        };
        let target = s.revisions[idx].1;
        while s.journal.len() > target {
            let entry = s.journal.pop().unwrap();
            match entry {
                Journal::CreateObject(a) => {
                    s.accounts.remove(&a);
                }
                Journal::ResetObject(a, prev) => {
                    s.accounts.insert(a, *prev);
                }
                Journal::Suicide { addr, prev, prev_balance } => {
                    if let Some(acc) = s.accounts.get_mut(&addr) {
                        acc.suicided = prev;
                        acc.balance = prev_balance;
                    }
                }
                Journal::Balance(a, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.balance = prev;
                    }
                }
                Journal::Nonce(a, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.nonce = prev;
                    }
                }
                Journal::Storage(a, k, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        match prev {
                            Some(v) => {
                                acc.storage.insert(k, v);
                            }
                            None => {
                                acc.storage.remove(&k);
                            }
                        }
                    }
                }
                Journal::Code(a, code, hash) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.code = code;
                        acc.code_hash = hash;
                    }
                }
                Journal::Refund(prev) => s.refund = prev,
                Journal::Touch(a, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.touched = prev;
                    }
                }
                Journal::AddLog => {
                    s.logs.pop();
                }
                Journal::AddPreimage(h) => {
                    s.preimages.remove(&h);
                }
                Journal::AccessAddress(a) => {
                    s.access_addresses.remove(&a);
                }
                Journal::AccessSlot(a, slot) => {
                    if let Some(m) = s.access_slots.get_mut(&a) {
                        m.remove(&slot);
                        if m.is_empty() {
                            s.access_slots.remove(&a);
                        }
                    }
                }
                Journal::Privacy(a, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.privacy = prev;
                    }
                }
                Journal::ManagedParties(a, prev) => {
                    if let Some(acc) = s.accounts.get_mut(&a) {
                        acc.managed_parties = prev;
                    }
                }
            }
        }
        s.revisions.truncate(idx);
    }

    fn snapshot(&self) -> i32 {
        let mut s = self.inner.borrow_mut();
        let id = s.next_revision;
        s.next_revision += 1;
        let len = s.journal.len();
        s.revisions.push((id, len));
        id
    }

    fn add_log(&self, log: Log) {
        let mut s = self.inner.borrow_mut();
        s.journal.push(Journal::AddLog);
        s.logs.push(log);
    }

    fn add_preimage(&self, hash: &Hash, preimage: &[u8]) {
        let mut s = self.inner.borrow_mut();
        if !s.preimages.contains_key(hash) {
            s.journal.push(Journal::AddPreimage(*hash));
            s.preimages.insert(*hash, preimage.to_vec());
        }
    }

    fn for_each_storage(&self, addr: &Address, cb: &mut dyn FnMut(Hash, Hash) -> bool) -> Result<(), StateError> {
        let items: Vec<(Hash, Hash)> = match self.inner.borrow().accounts.get(addr) {
            None => return Ok(()),
            Some(a) => a.storage.iter().map(|(k, v)| (*k, *v)).collect(),
        };
        for (k, v) in items {
            if !cb(k, v) {
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Randomized check of the journal's per-snapshot de-duplication of storage entries against a
    /// naive model that clones the whole storage at every snapshot.
    #[test]
    fn storage_journal_dedupe_matches_naive_model() {
        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let addrs: Vec<Address> = (1u8..=3).map(|i| Address::from([i; 20])).collect();
        let slot = |i: u64| Hash::from([i as u8 + 1; 32]);
        for _round in 0..300 {
            let db = MemoryStateDB::new();
            let mut model: HashMap<(Address, Hash), Hash> = HashMap::new();
            let mut snaps: Vec<(i32, HashMap<(Address, Hash), Hash>)> = Vec::new();
            for _step in 0..200 {
                match next() % 10 {
                    0..=5 => {
                        let a = addrs[(next() % 3) as usize];
                        let k = slot(next() % 4);
                        let v = if next() % 4 == 0 { Hash::ZERO } else { Hash::from([(next() % 3) as u8 + 1; 32]) };
                        db.set_state(&a, &k, &v);
                        if v.is_zero() {
                            model.remove(&(a, k));
                        } else {
                            model.insert((a, k), v);
                        }
                    }
                    6 | 7 => {
                        let id = db.snapshot();
                        snaps.push((id, model.clone()));
                    }
                    8 => {
                        if !snaps.is_empty() {
                            let i = (next() % snaps.len() as u64) as usize;
                            let (id, m) = snaps[i].clone();
                            snaps.truncate(i);
                            db.revert_to_snapshot(id);
                            model = m;
                        }
                    }
                    _ => {
                        // balance changes interleave other journal entries
                        let a = addrs[(next() % 3) as usize];
                        db.add_balance(&a, &U256::from(1u8));
                    }
                }
                for a in &addrs {
                    for i in 0..4 {
                        let k = slot(i);
                        assert_eq!(db.get_state(a, &k), model.get(&(*a, k)).copied().unwrap_or(Hash::ZERO));
                    }
                }
            }
        }
    }
}
