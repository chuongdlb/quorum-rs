//! Port of `core/state/journal.go`.

use crate::extra_data::AccountExtraData;
use crate::state_object::StateObject;
use quorum_common::{Address, Hash, U256};
use std::sync::Arc;

/// A modification entry in the state change journal that can be reverted on demand.
pub(crate) enum Entry {
    // Changes to the account trie.
    CreateObject(Address),
    ResetObject { prev: Box<StateObject>, prevdestruct: bool },
    Suicide { account: Address, prev: bool, prevbalance: U256 },
    // Changes to individual accounts.
    Balance { account: Address, prev: U256 },
    Nonce { account: Address, prev: u64 },
    Storage { account: Address, key: Hash, prevalue: Hash },
    Code { account: Address, prevcode: Option<Arc<Vec<u8>>>, prevhash: Vec<u8> },
    /// Quorum - changes to AccountExtraData
    AccountExtraData { account: Address, prev: Option<AccountExtraData> },
    // Changes to other state values.
    Refund { prev: u64 },
    AddLog { txhash: Hash },
    AddPreimage { hash: Hash },
    Touch { account: Address },
    // Changes to the access list
    AccessListAddAccount { address: Address },
    AccessListAddSlot { address: Address, slot: Hash },
}

impl Entry {
    /// The Ethereum address modified by this journal entry.
    pub(crate) fn dirtied(&self) -> Option<Address> {
        match self {
            Entry::CreateObject(a) => Some(*a),
            Entry::Suicide { account, .. }
            | Entry::Balance { account, .. }
            | Entry::Nonce { account, .. }
            | Entry::Storage { account, .. }
            | Entry::Code { account, .. }
            | Entry::AccountExtraData { account, .. }
            | Entry::Touch { account } => Some(*account),
            _ => None,
        }
    }
}

/// The list of state modifications applied since the last state commit. These are tracked to
/// be able to be reverted in case of an execution exception or revertal request.
#[derive(Default)]
pub(crate) struct Journal {
    /// Current changes tracked by the journal
    pub(crate) entries: Vec<Entry>,
    /// Dirty accounts and the number of changes
    pub(crate) dirties: crate::FastMap<Address, usize>,
    /// Footprint optimisation (no Go counterpart): index of the newest `Storage` entry of every
    /// (account, key). A further change of the same slot after that entry, with no snapshot taken
    /// in between, does not need its own entry: every revert that undoes the later change also
    /// undoes the earlier entry, whose `prevalue` is the one that matters.
    storage_last: crate::FastMap<(Address, Hash), usize>,
    /// Journal length at the newest valid snapshot (0 if none): entries at or after it can absorb
    /// further changes of the same slot.
    barrier: usize,
}

impl Journal {
    pub(crate) fn new() -> Journal {
        Journal::default()
    }

    /// append inserts a new modification entry to the end of the change journal.
    pub(crate) fn append(&mut self, entry: Entry) {
        if let Some(addr) = entry.dirtied() {
            *self.dirties.entry(addr).or_insert(0) += 1;
        }
        self.entries.push(entry);
    }

    /// Explicitly sets an address to dirty, even if the change entries would otherwise suggest
    /// it as clean. This method is an ugly hack to handle the RIPEMD precompile consensus
    /// exception.
    pub(crate) fn dirty(&mut self, addr: Address) {
        *self.dirties.entry(addr).or_insert(0) += 1;
    }

    /// `append(storageChange{...})` with the coalescing described at `storage_last`.
    pub(crate) fn append_storage(&mut self, account: Address, key: Hash, prevalue: Hash) {
        if let Some(&i) = self.storage_last.get(&(account, key)) {
            if i >= self.barrier {
                return;
            }
        }
        self.storage_last.insert((account, key), self.entries.len());
        self.append(Entry::Storage { account, key, prevalue });
    }

    /// Called when a snapshot is taken (`journal_index` = current length) or discarded by a
    /// revert (`journal_index` = index of the newest remaining snapshot).
    pub(crate) fn set_barrier(&mut self, journal_index: usize) {
        self.barrier = journal_index;
    }

    pub(crate) fn length(&self) -> usize {
        self.entries.len()
    }

    /// Removes the entries from `snapshot` on and drops their dirty tracking; the caller undoes
    /// them (newest first).
    pub(crate) fn drain_for_revert(&mut self, snapshot: usize) -> Vec<Entry> {
        let entries = self.entries.split_off(snapshot);
        for e in entries.iter().rev() {
            if let Entry::Storage { account, key, .. } = e {
                if self.storage_last.get(&(*account, *key)).map_or(false, |&i| i >= snapshot) {
                    self.storage_last.remove(&(*account, *key));
                }
            }
            // Drop any dirty tracking induced by the change
            if let Some(addr) = e.dirtied() {
                if let Some(c) = self.dirties.get_mut(&addr) {
                    *c -= 1;
                    if *c == 0 {
                        self.dirties.remove(&addr);
                    }
                }
            }
        }
        entries
    }
}
