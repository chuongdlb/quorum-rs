//! Port of `core/state/sync.go`.
//!
//! In Go the account callback captures the `*trie.Sync` it belongs to and calls
//! `AddSubTrie`/`AddCodeEntry` on it from inside `Process`. The Rust `TrieSync` callbacks
//! cannot reach their owner, so they record the follow-up requests and [`StateSync::process`]
//! applies them right after the result has been processed.

use crate::account::Account;
use quorum_common::Hash;
use quorum_ethdb::{KeyValueReader, KeyValueWriter};
use quorum_trie::{LeafError, SyncBloom, SyncCallback, SyncError, SyncPath, SyncResult, TrieSync};
use std::sync::{Arc, Mutex};

type OnLeaf = Arc<dyn Fn(&[Vec<u8>], &[u8]) -> Result<(), LeafError> + Send + Sync>;

struct Followup {
    root: Hash,
    path: Vec<u8>,
    parent: Hash,
    code_hash: Hash,
}

/// A state trie download scheduler.
pub struct StateSync {
    sync: TrieSync,
    pending: Arc<Mutex<Vec<Followup>>>,
    on_slot: Option<SyncCallback>,
}

/// NewStateSync create a new state trie download scheduler.
pub fn new_state_sync(
    root: Hash,
    database: Arc<dyn KeyValueReader + Send + Sync>,
    bloom: Option<Arc<SyncBloom>>,
    on_leaf: Option<OnLeaf>,
) -> StateSync {
    // Register the storage slot callback if the external callback is specified.
    let on_slot: Option<SyncCallback> = on_leaf.clone().map(|f| {
        Arc::new(move |paths: &[Vec<u8>], _hexpath: &[u8], leaf: &[u8], _parent: Hash| f(paths, leaf)) as SyncCallback
    });
    // Register the account callback to connect the state trie and the storage trie belongs to
    // the contract.
    let pending: Arc<Mutex<Vec<Followup>>> = Arc::new(Mutex::new(Vec::new()));
    let p2 = pending.clone();
    let on_account: SyncCallback = Arc::new(move |paths: &[Vec<u8>], hexpath: &[u8], leaf: &[u8], parent: Hash| {
        if let Some(f) = &on_leaf {
            f(paths, leaf)?;
        }
        let obj: Account = quorum_rlp::decode(leaf).map_err(|e| LeafError::from(e.to_string()))?;
        p2.lock().unwrap().push(Followup {
            root: obj.root,
            path: hexpath.to_vec(),
            parent,
            code_hash: Hash::from_slice(&obj.code_hash),
        });
        Ok(())
    });
    let mut sync = TrieSync::new(root, database, Some(on_account), bloom);
    // Go's account callback calls `AddSubTrie`/`AddCodeEntry` on the scheduler it belongs to
    // while the node's children are examined; the hook replays the recorded requests at the
    // same point, before the node's commit decision.
    let p3 = pending.clone();
    let slot = on_slot.clone();
    sync.after_children = Some(Arc::new(move |ts: &mut TrieSync| {
        let items: Vec<Followup> = std::mem::take(&mut *p3.lock().unwrap());
        for f in items {
            ts.add_sub_trie(f.root, &f.path, f.parent, slot.clone());
            ts.add_code_entry(f.code_hash, &f.path, f.parent);
        }
    }));
    StateSync { sync, pending, on_slot }
}

impl StateSync {
    fn apply_followups(&mut self) {
        let items: Vec<Followup> = std::mem::take(&mut *self.pending.lock().unwrap());
        for f in items {
            self.sync.add_sub_trie(f.root, &f.path, f.parent, self.on_slot.clone());
            self.sync.add_code_entry(f.code_hash, &f.path, f.parent);
        }
    }

    /// Go `Sync.Missing`.
    pub fn missing(&mut self, max: usize) -> (Vec<Hash>, Vec<SyncPath>, Vec<Hash>) {
        self.sync.missing(max)
    }

    /// Go `Sync.Process`.
    pub fn process(&mut self, result: SyncResult) -> Result<(), SyncError> {
        let r = self.sync.process(result);
        self.apply_followups();
        r
    }

    /// Go `Sync.Commit`.
    pub fn commit_batch(&mut self, dbw: &dyn KeyValueWriter) -> Result<(), SyncError> {
        self.sync.commit_batch(dbw)
    }

    /// Go `Sync.Pending`.
    pub fn pending(&self) -> usize {
        self.sync.pending()
    }
}
