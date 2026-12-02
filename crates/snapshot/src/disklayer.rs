//! Port of `core/state/snapshot/disklayer.go`: the persistent base layer of the snapshot tree.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::KeyValueStore;
use quorum_trie::{Database as TrieDatabase, FastCache};

use crate::account::Account;
use crate::difflayer::DiffLayer;
use crate::error::{Error, Result};
use crate::generate::GeneratorStats;
use crate::metrics as m;
use crate::snapshot::Layer;

/// Go `chan struct{}` closed when done: the `genPending` notification channel of a disk layer.
pub struct Pending {
    done: Mutex<bool>,
    cv: Condvar,
}

impl Pending {
    pub(crate) fn new() -> Arc<Pending> {
        Arc::new(Pending { done: Mutex::new(false), cv: Condvar::new() })
    }

    /// Go `close(ch)`.
    pub(crate) fn close(&self) {
        *self.done.lock().unwrap() = true;
        self.cv.notify_all();
    }

    /// Whether the channel was closed (a `select` with `default`).
    pub fn is_closed(&self) -> bool {
        *self.done.lock().unwrap()
    }

    /// Go `<-ch`: blocks until the channel is closed.
    pub fn wait(&self) {
        let mut g = self.done.lock().unwrap();
        while !*g {
            g = self.cv.wait(g).unwrap();
        }
    }

    /// `select { case <-ch: ... case <-time.After(d): ... }`: whether it was closed in time.
    pub fn wait_timeout(&self, d: Duration) -> bool {
        let g = self.done.lock().unwrap();
        let (g, _) = self.cv.wait_timeout_while(g, d, |done| !*done).unwrap();
        *g
    }
}

/// The reply channel of an abort request (Go `chan *generatorStats`).
pub(crate) type AbortReply = Sender<Option<GeneratorStats>>;
/// Go `chan chan *generatorStats`: the channel to abort the generator of a disk layer.
pub(crate) type AbortTx = Sender<AbortReply>;

/// The state of a disk layer Go guards with `diskLayer.lock`.
pub(crate) struct DiskInner {
    /// Signals that the layer became stale (state progressed)
    pub stale: bool,
    /// Marker for the state that's indexed during initial layer generation (`None`: done)
    pub gen_marker: Option<Vec<u8>>,
}

/// Go `diskLayer`: a low level persistent snapshot built on top of a key-value store.
pub struct DiskLayer {
    /// Key-value store containing the base snapshot
    pub(crate) diskdb: Arc<dyn KeyValueStore>,
    /// Trie node cache for reconstruction purposes
    pub(crate) triedb: Arc<TrieDatabase>,
    /// Cache to avoid hitting the disk for direct access
    pub(crate) cache: Arc<FastCache>,
    /// Root hash of the base snapshot
    pub(crate) root: Hash,
    pub(crate) inner: RwLock<DiskInner>,
    /// Notification channel when generation is done (test synchronicity)
    pub(crate) gen_pending: Option<Arc<Pending>>,
    /// Notification channel to abort generating the snapshot in this layer
    pub(crate) gen_abort: Option<AbortTx>,
}

impl DiskLayer {
    /// A disk layer without a running generator (the struct literal of the Go tests).
    #[cfg(test)]
    pub(crate) fn new(
        diskdb: Arc<dyn KeyValueStore>,
        triedb: Arc<TrieDatabase>,
        cache: Arc<FastCache>,
        root: Hash,
        gen_marker: Option<Vec<u8>>,
    ) -> DiskLayer {
        DiskLayer {
            diskdb,
            triedb,
            cache,
            root,
            inner: RwLock::new(DiskInner { stale: false, gen_marker }),
            gen_pending: None,
            gen_abort: None,
        }
    }

    /// Go `Root`.
    pub fn root(&self) -> Hash {
        self.root
    }

    /// Go `Stale`.
    pub fn stale(&self) -> bool {
        self.inner.read().unwrap().stale
    }

    /// The generation marker (`None` once the snapshot is fully generated).
    pub fn gen_marker(&self) -> Option<Vec<u8>> {
        self.inner.read().unwrap().gen_marker.clone()
    }

    /// The notification channel closed once the generation finished.
    pub fn gen_pending(&self) -> Option<Arc<Pending>> {
        self.gen_pending.clone()
    }

    /// `layer.genAbort <- abort; stats := <-abort`: asks the generator to stop and returns its
    /// statistics. A layer without a (live) generator yields `None`.
    pub(crate) fn abort_generation(&self) -> Option<GeneratorStats> {
        let tx = self.gen_abort.as_ref()?;
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if tx.send(reply_tx).is_err() {
            return None; // the generator is gone
        }
        reply_rx.recv().unwrap_or(None)
    }

    /// Go `Account`.
    pub fn account(&self, hash: &Hash) -> Result<Option<Account>> {
        let data = self.account_rlp(hash)?;
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(quorum_rlp::decode::<Account>(&data).unwrap_or_else(|e| panic!("{}", e))))
    }

    /// Go `AccountRLP`.
    pub fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>> {
        let g = self.inner.read().unwrap();
        // If the layer was flattened into, consider it invalid (any live reference to the
        // original should be marked as unusable).
        if g.stale {
            return Err(Error::SnapshotStale);
        }
        // If the layer is being generated, ensure the requested hash has already been covered by
        // the generator.
        if let Some(marker) = &g.gen_marker {
            if hash.0[..] > marker[..] {
                return Err(Error::NotCoveredYet);
            }
        }
        // If we're in the disk layer, all diff layers missed
        m::DIRTY_ACCOUNT_MISS.mark(1);

        // Try to retrieve the account from the memory cache
        if let Some(blob) = self.cache.get(&hash.0) {
            m::CLEAN_ACCOUNT_HIT.mark(1);
            m::CLEAN_ACCOUNT_READ.mark(blob.len() as i64);
            return Ok(blob);
        }
        // Cache doesn't contain account, pull from disk and cache for later
        let blob = rawdb::read_account_snapshot(&*self.diskdb, hash);
        self.cache.set(&hash.0, &blob);

        m::CLEAN_ACCOUNT_MISS.mark(1);
        if !blob.is_empty() {
            m::CLEAN_ACCOUNT_WRITE.mark(blob.len() as i64);
        } else {
            m::CLEAN_ACCOUNT_INEX.mark(1);
        }
        Ok(blob)
    }

    /// Go `Storage`: directly retrieves the storage data associated with a particular hash,
    /// within a particular account.
    pub fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>> {
        let g = self.inner.read().unwrap();
        // If the layer was flattened into, consider it invalid (any live reference to the
        // original should be marked as unusable).
        if g.stale {
            return Err(Error::SnapshotStale);
        }
        let mut key = [0u8; 64];
        key[..32].copy_from_slice(&account_hash.0);
        key[32..].copy_from_slice(&storage_hash.0);

        // If the layer is being generated, ensure the requested hash has already been covered by
        // the generator.
        if let Some(marker) = &g.gen_marker {
            if key[..] > marker[..] {
                return Err(Error::NotCoveredYet);
            }
        }
        // If we're in the disk layer, all diff layers missed
        m::DIRTY_STORAGE_MISS.mark(1);

        // Try to retrieve the storage slot from the memory cache
        if let Some(blob) = self.cache.get(&key) {
            m::CLEAN_STORAGE_HIT.mark(1);
            m::CLEAN_STORAGE_READ.mark(blob.len() as i64);
            return Ok(blob);
        }
        // Cache doesn't contain storage slot, pull from disk and cache for later
        let blob = rawdb::read_storage_snapshot(&*self.diskdb, account_hash, storage_hash);
        self.cache.set(&key, &blob);

        m::CLEAN_STORAGE_MISS.mark(1);
        if !blob.is_empty() {
            m::CLEAN_STORAGE_WRITE.mark(blob.len() as i64);
        } else {
            m::CLEAN_STORAGE_INEX.mark(1);
        }
        Ok(blob)
    }

    /// Go `Update`: creates a new layer on top of the existing snapshot diff tree with the
    /// specified data items.
    pub(crate) fn update(
        self: &Arc<Self>,
        block_hash: Hash,
        destructs: HashSet<Hash>,
        accounts: HashMap<Hash, Vec<u8>>,
        storage: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
    ) -> Arc<DiffLayer> {
        DiffLayer::new(Layer::Disk(self.clone()), block_hash, destructs, accounts, storage)
    }
}
