//! The snapshot related fields of Go's `StateDB` (`snaps`, `snap`, `snapDestructs`,
//! `snapAccounts`, `snapStorage`).

use crate::{FastMap, FastSet};
use quorum_common::Hash;
use quorum_snapshot::{Snapshot, Tree};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct SnapState {
    pub(crate) snaps: Option<Arc<Tree>>,
    pub(crate) snap: Option<Arc<dyn Snapshot>>,
    pub(crate) destructs: FastSet<Hash>,
    pub(crate) accounts: FastMap<Hash, Vec<u8>>,
    pub(crate) storage: FastMap<Hash, FastMap<Hash, Vec<u8>>>,
}

impl SnapState {
    pub(crate) fn new(snaps: Option<Arc<Tree>>, root: &Hash) -> SnapState {
        let mut s = SnapState { snaps, ..Default::default() };
        s.acquire(root);
        s
    }

    /// Re-acquires the snapshot of `root` and clears the pending data (New / Reset).
    pub(crate) fn acquire(&mut self, root: &Hash) {
        self.accounts = Default::default();
        self.destructs = Default::default();
        self.storage = Default::default();
        self.snap = None;
        if let Some(snaps) = &self.snaps {
            self.snap = snaps.snapshot(root);
        }
    }

    pub(crate) fn copy(&self) -> SnapState {
        if self.snaps.is_none() {
            return SnapState::default();
        }
        // In order for the miner to be able to use and make additions to the snapshot tree,
        // we need to copy that aswell. Otherwise, any block mined by ourselves will cause
        // gaps in the tree, and force the miner to operate trie-backed only.
        SnapState {
            snaps: self.snaps.clone(),
            snap: self.snap.clone(),
            destructs: self.destructs.clone(),
            accounts: self.accounts.clone(),
            storage: self.storage.clone(),
        }
    }
}
