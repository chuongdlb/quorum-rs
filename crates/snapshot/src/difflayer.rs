//! Port of `core/state/snapshot/difflayer.go`: the in-memory diff layers of the snapshot tree.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use quorum_common::Hash;

use crate::account::Account;
use crate::bloom::Filter;
use crate::disklayer::DiskLayer;
use crate::error::{Error, Result};
use crate::metrics as m;
use crate::snapshot::Layer;

/// Go `aggregatorMemoryLimit`: the maximum size of the bottom-most diff layer that aggregates
/// the writes from above until it's flushed into the disk layer. A mutable variable in Go (the
/// tests lower it), an atomic here.
pub static AGGREGATOR_MEMORY_LIMIT: AtomicU64 = AtomicU64::new(4 * 1024 * 1024);

/// The default of [`AGGREGATOR_MEMORY_LIMIT`] the bloom sizes derive from (Go computes them at
/// package initialisation).
const DEFAULT_AGGREGATOR_MEMORY_LIMIT: u64 = 4 * 1024 * 1024;

/// Go `bloomTargetError`: the target false positive rate when the aggregator layer is at its
/// fullest.
const BLOOM_TARGET_ERROR: f64 = 0.02;

/// Go `bloomSize` / `bloomFuncs`: the bloom filter geometry matching the item limit.
pub(crate) fn bloom_geometry() -> (u64, u64) {
    static G: OnceLock<(u64, u64)> = OnceLock::new();
    *G.get_or_init(|| {
        let item_limit = (DEFAULT_AGGREGATOR_MEMORY_LIMIT / 42) as f64;
        let size = (item_limit * BLOOM_TARGET_ERROR.ln() / (1.0 / 2f64.powf(std::f64::consts::LN_2)).ln()).ceil();
        let funcs = ((size / item_limit) * std::f64::consts::LN_2).round();
        (size as u64, funcs as u64)
    })
}

/// Go `bloom*HasherOffset`: random offsets (0..25) into the hashes, so that the three kinds of
/// bloom keys are independent of each other (and between runs).
fn offsets() -> (usize, usize, usize) {
    static O: OnceLock<(usize, usize, usize)> = OnceLock::new();
    *O.get_or_init(|| {
        let mut b = [0u8; 3];
        let intn = |b: &mut [u8; 3], i: usize| -> usize {
            getrandom::fill(&mut b[i..i + 1]).expect("cannot read from the system random source");
            (b[i] as usize) % 25
        };
        let destruct = intn(&mut b, 0);
        let mut account = intn(&mut b, 1);
        let storage = intn(&mut b, 2);
        while account == destruct {
            account = intn(&mut b, 1);
        }
        (destruct, account, storage)
    })
}

#[inline]
fn be64(h: &Hash, off: usize) -> u64 {
    u64::from_be_bytes(h.0[off..off + 8].try_into().unwrap())
}

/// Go `destructBloomHasher.Sum64`.
#[inline]
pub(crate) fn destruct_bloom(h: &Hash) -> u64 {
    be64(h, offsets().0)
}

/// Go `accountBloomHasher.Sum64`.
#[inline]
pub(crate) fn account_bloom(h: &Hash) -> u64 {
    be64(h, offsets().1)
}

/// Go `storageBloomHasher.Sum64`.
#[inline]
pub(crate) fn storage_bloom(account: &Hash, slot: &Hash) -> u64 {
    let o = offsets().2;
    be64(account, o) ^ be64(slot, o)
}

/// The mutable state of a diff layer (everything Go guards with `diffLayer.lock`).
pub(crate) struct DiffInner {
    /// Base disk layer to directly use on bloom misses
    pub origin: Arc<DiskLayer>,
    /// Parent snapshot modified by this one, never nil
    pub parent: Layer,
    /// Approximate guess as to how much memory we use
    pub memory: u64,
    /// Keyed markers for deleted (and potentially) recreated accounts
    pub destruct_set: HashSet<Hash>,
    /// List of account for iteration. If it exists, it's sorted, otherwise it's nil
    pub account_list: Option<Arc<Vec<Hash>>>,
    /// Keyed accounts for direct retrieval (nil means deleted)
    pub account_data: HashMap<Hash, Vec<u8>>,
    /// List of storage slots for iterated retrievals, one per account. Any existing lists are
    /// sorted if non-nil
    pub storage_list: HashMap<Hash, Arc<Vec<Hash>>>,
    /// Keyed storage slots for direct retrieval. one per account (nil means deleted)
    pub storage_data: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
    /// Bloom filter tracking all the diffed items up to the disk layer
    pub diffed: Arc<Filter>,
}

/// Go `diffLayer`: a collection of modifications made to a state snapshot after running a block
/// on top. It contains one sorted list for the account trie and one-one list for each storage
/// tries.
///
/// The goal of a diff layer is to act as a journal, tracking recent modifications made to the
/// state, that have not yet graduated into a semi-immutable state.
pub struct DiffLayer {
    /// Root hash to which this snapshot diff belongs to
    pub(crate) root: Hash,
    /// Signals that the layer became stale (state progressed)
    pub(crate) stale: AtomicBool,
    pub(crate) inner: RwLock<DiffInner>,
}

/// The bloom filter of a layer on top of `parent` holding the given changes.
fn build_bloom(
    parent: &Layer,
    destructs: &HashSet<Hash>,
    accounts: &HashMap<Hash, Vec<u8>>,
    storage: &HashMap<Hash, HashMap<Hash, Vec<u8>>>,
) -> Filter {
    // Start with a bloom filter that already covers the parent's changes
    let mut f = match parent {
        Layer::Diff(p) => p.inner.read().unwrap().diffed.copy(),
        Layer::Disk(_) => {
            let (size, funcs) = bloom_geometry();
            Filter::new(size, funcs).expect("valid bloom filter parameters")
        }
    };
    for h in destructs {
        f.add_hash(destruct_bloom(h));
    }
    for h in accounts.keys() {
        f.add_hash(account_bloom(h));
    }
    for (ah, slots) in storage {
        for sh in slots.keys() {
            f.add_hash(storage_bloom(ah, sh));
        }
    }
    // Calculate the current false positive rate and update the error rate meter. This is a bit
    // expensive, so we still need a way to avoid the hash.
    let (k, n, mm) = (f.k() as f64, f.n() as f64, f.m() as f64);
    m::BLOOM_ERROR.update((1.0 - (-k * (n + 0.5) / (mm - 1.0)).exp()).powf(k));
    f
}

impl DiffLayer {
    /// Go `newDiffLayer`: creates a new diff on top of an existing snapshot, whether that's a
    /// low level persistent database or a hierarchical diff already.
    pub(crate) fn new(
        parent: Layer,
        root: Hash,
        destructs: HashSet<Hash>,
        accounts: HashMap<Hash, Vec<u8>>,
        storage: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
    ) -> Arc<DiffLayer> {
        let origin = match &parent {
            Layer::Disk(d) => d.clone(),
            Layer::Diff(d) => d.origin(),
        };
        let start = Instant::now();
        let diffed = build_bloom(&parent, &destructs, &accounts, &storage);
        m::BLOOM_INDEX_NANOS.mark(start.elapsed().as_nanos() as i64);
        let mut memory = 0u64;
        for blob in accounts.values() {
            // Determine memory size and track the dirty writes
            memory += (32 + blob.len()) as u64;
            m::DIRTY_ACCOUNT_WRITE.mark(blob.len() as i64);
        }
        for slots in storage.values() {
            for data in slots.values() {
                memory += (32 + data.len()) as u64;
                m::DIRTY_STORAGE_WRITE.mark(data.len() as i64);
            }
        }
        memory += (destructs.len() * 32) as u64;
        Arc::new(DiffLayer {
            root,
            stale: AtomicBool::new(false),
            inner: RwLock::new(DiffInner {
                origin,
                parent,
                memory,
                destruct_set: destructs,
                account_list: None,
                account_data: accounts,
                storage_list: HashMap::new(),
                storage_data: storage,
                diffed: Arc::new(diffed),
            }),
        })
    }

    /// Go `rebloom`: discards the layer's current bloom and rebuilds it from scratch based on
    /// the parent's and the local diffs.
    pub(crate) fn rebloom(&self, origin: &Arc<DiskLayer>) {
        let mut g = self.inner.write().unwrap();
        let start = Instant::now();
        g.origin = origin.clone();
        let f = build_bloom(&g.parent, &g.destruct_set, &g.account_data, &g.storage_data);
        g.diffed = Arc::new(f);
        m::BLOOM_INDEX_NANOS.mark(start.elapsed().as_nanos() as i64);
    }

    /// Go `Root`.
    pub fn root(&self) -> Hash {
        self.root
    }

    /// Go `Parent`: the subsequent layer of a snapshot.
    pub(crate) fn parent(&self) -> Layer {
        self.inner.read().unwrap().parent.clone()
    }

    pub(crate) fn origin(&self) -> Arc<DiskLayer> {
        self.inner.read().unwrap().origin.clone()
    }

    /// Go `Stale`: whether this layer has become stale (was flattened across) or if it's still
    /// live.
    pub fn stale(&self) -> bool {
        self.stale.load(Ordering::SeqCst)
    }

    /// Go `Account`: directly retrieves the account associated with a particular hash in the
    /// snapshot slim data format.
    pub fn account(&self, hash: &Hash) -> Result<Option<Account>> {
        let data = self.account_rlp(hash)?;
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(quorum_rlp::decode::<Account>(&data).unwrap_or_else(|e| panic!("{}", e))))
    }

    /// Go `AccountRLP`: directly retrieves the account RLP associated with a particular hash in
    /// the snapshot slim data format.
    pub fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>> {
        // Check the bloom filter first whether there's even a point in reaching into all the
        // maps in all the layers below
        let origin = {
            let g = self.inner.read().unwrap();
            // A stale layer must never serve data, even when the bloom filter misses
            // and the query would otherwise be answered by the origin disk layer.
            if self.stale() {
                return Err(Error::SnapshotStale);
            }
            let hit = g.diffed.contains_hash(account_bloom(hash)) || g.diffed.contains_hash(destruct_bloom(hash));
            if hit {
                None
            } else {
                Some(g.origin.clone()) // extract origin while holding the lock
            }
        };
        // If the bloom filter misses, don't even bother with traversing the memory diff layers,
        // reach straight into the bottom persistent disk layer
        if let Some(origin) = origin {
            m::BLOOM_ACCOUNT_MISS.mark(1);
            return origin.account_rlp(hash);
        }
        // The bloom filter hit, start poking in the internal maps
        self.account_rlp_at(hash, 0)
    }

    /// Go `accountRLP`: the internal version of `AccountRLP` that skips the bloom filter checks.
    fn account_rlp_at(&self, hash: &Hash, depth: i64) -> Result<Vec<u8>> {
        let g = self.inner.read().unwrap();
        // If the layer was flattened into, consider it invalid (any live reference to the
        // original should be marked as unusable).
        if self.stale() {
            return Err(Error::SnapshotStale);
        }
        // If the account is known locally, return it
        if let Some(data) = g.account_data.get(hash) {
            m::DIRTY_ACCOUNT_HIT.mark(1);
            m::DIRTY_ACCOUNT_HIT_DEPTH.mark(depth);
            m::DIRTY_ACCOUNT_READ.mark(data.len() as i64);
            m::BLOOM_ACCOUNT_TRUE_HIT.mark(1);
            return Ok(data.clone());
        }
        // If the account is known locally, but deleted, return it
        if g.destruct_set.contains(hash) {
            m::DIRTY_ACCOUNT_HIT.mark(1);
            m::DIRTY_ACCOUNT_HIT_DEPTH.mark(depth);
            m::DIRTY_ACCOUNT_INEX.mark(1);
            m::BLOOM_ACCOUNT_TRUE_HIT.mark(1);
            return Ok(Vec::new());
        }
        // Account unknown to this diff, resolve from parent
        if let Layer::Diff(diff) = &g.parent {
            return diff.account_rlp_at(hash, depth + 1);
        }
        // Failed to resolve through diff layers, mark a bloom error and use the disk
        m::BLOOM_ACCOUNT_FALSE_HIT.mark(1);
        g.parent.account_rlp(hash)
    }

    /// Go `Storage`: directly retrieves the storage data associated with a particular hash,
    /// within a particular account. If the slot is unknown to this diff, it's parent is
    /// consulted.
    pub fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>> {
        // Check the bloom filter first whether there's even a point in reaching into all the
        // maps in all the layers below
        let origin = {
            let g = self.inner.read().unwrap();
            // A stale layer must never serve data, even when the bloom filter misses
            // and the query would otherwise be answered by the origin disk layer.
            if self.stale() {
                return Err(Error::SnapshotStale);
            }
            let hit = g.diffed.contains_hash(storage_bloom(account_hash, storage_hash))
                || g.diffed.contains_hash(destruct_bloom(account_hash));
            if hit {
                None
            } else {
                Some(g.origin.clone())
            }
        };
        // If the bloom filter misses, don't even bother with traversing the memory diff layers,
        // reach straight into the bottom persistent disk layer
        if let Some(origin) = origin {
            m::BLOOM_STORAGE_MISS.mark(1);
            return origin.storage(account_hash, storage_hash);
        }
        // The bloom filter hit, start poking in the internal maps
        self.storage_at(account_hash, storage_hash, 0)
    }

    /// Go `storage`: the internal version of `Storage` that skips the bloom filter checks.
    fn storage_at(&self, account_hash: &Hash, storage_hash: &Hash, depth: i64) -> Result<Vec<u8>> {
        let g = self.inner.read().unwrap();
        // If the layer was flattened into, consider it invalid (any live reference to the
        // original should be marked as unusable).
        if self.stale() {
            return Err(Error::SnapshotStale);
        }
        // If the account is known locally, try to resolve the slot locally
        if let Some(storage) = g.storage_data.get(account_hash) {
            if let Some(data) = storage.get(storage_hash) {
                m::DIRTY_STORAGE_HIT.mark(1);
                m::DIRTY_STORAGE_HIT_DEPTH.mark(depth);
                if !data.is_empty() {
                    m::DIRTY_STORAGE_READ.mark(data.len() as i64);
                } else {
                    m::DIRTY_STORAGE_INEX.mark(1);
                }
                m::BLOOM_STORAGE_TRUE_HIT.mark(1);
                return Ok(data.clone());
            }
        }
        // If the account is known locally, but deleted, return an empty slot
        if g.destruct_set.contains(account_hash) {
            m::DIRTY_STORAGE_HIT.mark(1);
            m::DIRTY_STORAGE_HIT_DEPTH.mark(depth);
            m::DIRTY_STORAGE_INEX.mark(1);
            m::BLOOM_STORAGE_TRUE_HIT.mark(1);
            return Ok(Vec::new());
        }
        // Storage slot unknown to this diff, resolve from parent
        if let Layer::Diff(diff) = &g.parent {
            return diff.storage_at(account_hash, storage_hash, depth + 1);
        }
        // Failed to resolve through diff layers, mark a bloom error and use the disk
        m::BLOOM_STORAGE_FALSE_HIT.mark(1);
        g.parent.storage(account_hash, storage_hash)
    }

    /// Go `Update`: creates a new layer on top of the existing snapshot diff tree with the
    /// specified data items.
    pub(crate) fn update(
        self: &Arc<Self>,
        block_root: Hash,
        destructs: HashSet<Hash>,
        accounts: HashMap<Hash, Vec<u8>>,
        storage: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
    ) -> Arc<DiffLayer> {
        DiffLayer::new(Layer::Diff(self.clone()), block_root, destructs, accounts, storage)
    }

    /// Go `flatten`: pushes all data from this point downwards, flattening everything into a
    /// single diff at the bottom. Since usually the lowermost diff is the largest, the flattening
    /// builds up from there in reverse.
    pub(crate) fn flatten(self: &Arc<Self>) -> Arc<DiffLayer> {
        // If the parent is not diff, we're the first in line, return unmodified
        let parent = match self.parent() {
            Layer::Diff(p) => p,
            Layer::Disk(_) => return self.clone(),
        };
        // Parent is a diff, flatten it first (note, apart from weird corned cases, flatten will
        // realistically only ever merge 1 layer, so there's no need to be smarter about grouping
        // flattens together).
        let parent = parent.flatten();

        // (lock order: child, then parent, as in `rebloom`)
        let sg = self.inner.read().unwrap();
        let mut pg = parent.inner.write().unwrap();
        // Before actually writing all our data to the parent, first ensure that the parent hasn't
        // been 'corrupted' by someone else already flattening into it
        if parent.stale.swap(true, Ordering::SeqCst) {
            panic!("parent diff layer is stale"); // we've flattened into the same parent from two children, boo
        }
        // Overwrite all the updated accounts blindly, merge the sorted list
        for hash in sg.destruct_set.iter() {
            pg.destruct_set.insert(*hash);
            pg.account_data.remove(hash);
            pg.storage_data.remove(hash);
        }
        for (hash, data) in sg.account_data.iter() {
            pg.account_data.insert(*hash, data.clone());
        }
        // Overwrite all the updated storage slots (individually)
        for (account_hash, storage) in sg.storage_data.iter() {
            // If storage didn't exist (or was deleted) in the parent, overwrite blindly
            match pg.storage_data.get_mut(account_hash) {
                None => {
                    pg.storage_data.insert(*account_hash, storage.clone());
                }
                Some(combo) => {
                    // Storage exists in both parent and child, merge the slots
                    for (storage_hash, data) in storage {
                        combo.insert(*storage_hash, data.clone());
                    }
                }
            }
        }
        // Return the combo parent
        let merged = DiffLayer {
            root: self.root,
            stale: AtomicBool::new(false),
            inner: RwLock::new(DiffInner {
                origin: pg.origin.clone(),
                parent: pg.parent.clone(),
                memory: pg.memory + sg.memory,
                destruct_set: std::mem::take(&mut pg.destruct_set),
                account_list: None,
                account_data: std::mem::take(&mut pg.account_data),
                storage_list: HashMap::new(),
                storage_data: std::mem::take(&mut pg.storage_data),
                diffed: sg.diffed.clone(),
            }),
        };
        drop(sg);
        Arc::new(merged)
    }

    /// Go `AccountList`: returns a sorted list of all accounts in this diffLayer, including the
    /// deleted ones.
    ///
    /// Note, the returned slice is not a copy, so do not modify it.
    pub(crate) fn account_list(&self) -> Arc<Vec<Hash>> {
        // If an old list already exists, return it
        if let Some(list) = &self.inner.read().unwrap().account_list {
            return list.clone();
        }
        // No old sorted account list exists, generate a new one
        let mut g = self.inner.write().unwrap();
        if let Some(list) = &g.account_list {
            return list.clone();
        }
        let mut list: Vec<Hash> = Vec::with_capacity(g.destruct_set.len() + g.account_data.len());
        list.extend(g.account_data.keys().copied());
        for hash in g.destruct_set.iter() {
            if !g.account_data.contains_key(hash) {
                list.push(*hash);
            }
        }
        list.sort_unstable();
        g.memory += (list.len() * 32) as u64;
        let list = Arc::new(list);
        g.account_list = Some(list.clone());
        list
    }

    /// Go `StorageList`: returns a sorted list of all storage slot hashes in this diffLayer for
    /// the given account. If the whole storage is destructed in this layer, then an additional
    /// flag *destructed = true* will be returned, otherwise the flag is false. Besides, the
    /// returned list will include the hash of deleted storage slot. Note a special case is an
    /// account is deleted in a prior tx but is recreated in the following tx with some storage
    /// slots set. In this case the returned list is not empty but the flag is true.
    ///
    /// Note, the returned slice is not a copy, so do not modify it.
    pub(crate) fn storage_list(&self, account_hash: &Hash) -> (Option<Arc<Vec<Hash>>>, bool) {
        {
            let g = self.inner.read().unwrap();
            let destructed = g.destruct_set.contains(account_hash);
            if !g.storage_data.contains_key(account_hash) {
                return (None, destructed);
            }
            // Account has storage, check for a cached list
            if let Some(list) = g.storage_list.get(account_hash) {
                return (Some(list.clone()), destructed); // the cached list can't be nil
            }
        }
        // No old sorted account list exists, generate a new one
        let mut g = self.inner.write().unwrap();
        let destructed = g.destruct_set.contains(account_hash);
        if let Some(list) = g.storage_list.get(account_hash) {
            return (Some(list.clone()), destructed);
        }
        let mut list: Vec<Hash> = match g.storage_data.get(account_hash) {
            Some(m) => m.keys().copied().collect(),
            None => return (None, destructed),
        };
        list.sort_unstable();
        let list = Arc::new(list);
        g.storage_list.insert(*account_hash, list.clone());
        g.memory += (g.storage_list.len() * 32 + 32) as u64;
        (Some(list), destructed)
    }

    /// Whether the layer holds the account in its diff (test helper mirroring direct map
    /// access in the Go tests).
    #[cfg(test)]
    pub(crate) fn memory(&self) -> u64 {
        self.inner.read().unwrap().memory
    }
}
