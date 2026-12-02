//! Port of `core/state/snapshot/snapshot.go`: the snapshot tree (a disk layer plus a hierarchy
//! of in-memory diff layers) that gives flat access to accounts and storage slots.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Batch, KeyValueStore, IDEAL_BATCH_SIZE};
use quorum_trie::{Database as TrieDatabase, StackDb};

use crate::account::Account;
use crate::conversion::{generate_trie_root, GenerateStats, LeafIter};
pub(crate) use crate::conversion::generate_trie as generate_trie_with;
use crate::difflayer::{DiffLayer, AGGREGATOR_MEMORY_LIMIT};
use crate::disklayer::DiskLayer;
use crate::error::{Error, Result};
use crate::generate::{generate_snapshot, spawn_generator, GeneratorStats};
use crate::iterator::{AccountIterator, StorageIterator};
use crate::iterator_fast::new_fast_iterator;
use crate::journal::{journal_progress, load_snapshot, Hex, JOURNAL_VERSION};
use crate::metrics as m;
use quorum_rlp::Encodable;

/// Go `Snapshot`: represents the functionality supported by a snapshot storage layer.
pub trait Snapshot: Send + Sync {
    /// Go `Root`: returns the root hash for which this snapshot was made.
    fn root(&self) -> Hash;

    /// Go `Account`: directly retrieves the account associated with a particular hash in the
    /// snapshot slim data format.
    fn account(&self, hash: &Hash) -> Result<Option<Account>>;

    /// Go `AccountRLP`: directly retrieves the account RLP associated with a particular hash
    /// in the snapshot slim data format. An empty result means the account does not exist.
    fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>>;

    /// Go `Storage`: directly retrieves the storage data associated with a particular hash,
    /// within a particular account. An empty result means the slot does not exist.
    fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>>;
}

impl Snapshot for DiskLayer {
    fn root(&self) -> Hash {
        DiskLayer::root(self)
    }
    fn account(&self, hash: &Hash) -> Result<Option<Account>> {
        DiskLayer::account(self, hash)
    }
    fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>> {
        DiskLayer::account_rlp(self, hash)
    }
    fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>> {
        DiskLayer::storage(self, account_hash, storage_hash)
    }
}

impl Snapshot for DiffLayer {
    fn root(&self) -> Hash {
        DiffLayer::root(self)
    }
    fn account(&self, hash: &Hash) -> Result<Option<Account>> {
        DiffLayer::account(self, hash)
    }
    fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>> {
        DiffLayer::account_rlp(self, hash)
    }
    fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>> {
        DiffLayer::storage(self, account_hash, storage_hash)
    }
}

/// Go `snapshot`: the internal type of a layer, either a disk layer or a diff layer.
#[derive(Clone)]
pub(crate) enum Layer {
    Disk(Arc<DiskLayer>),
    Diff(Arc<DiffLayer>),
}

impl Layer {
    pub(crate) fn root(&self) -> Hash {
        match self {
            Layer::Disk(d) => d.root,
            Layer::Diff(d) => d.root,
        }
    }

    /// Go `Parent`: the subsequent layer of a snapshot, or nil if the base was reached.
    pub(crate) fn parent_layer(&self) -> Option<Layer> {
        match self {
            Layer::Disk(_) => None,
            Layer::Diff(d) => Some(d.parent()),
        }
    }

    /// Go `Stale`.
    pub(crate) fn stale(&self) -> bool {
        match self {
            Layer::Disk(d) => d.stale(),
            Layer::Diff(d) => d.stale(),
        }
    }

    pub(crate) fn account_rlp(&self, hash: &Hash) -> Result<Vec<u8>> {
        match self {
            Layer::Disk(d) => d.account_rlp(hash),
            Layer::Diff(d) => d.account_rlp(hash),
        }
    }

    pub(crate) fn storage(&self, account_hash: &Hash, storage_hash: &Hash) -> Result<Vec<u8>> {
        match self {
            Layer::Disk(d) => d.storage(account_hash, storage_hash),
            Layer::Diff(d) => d.storage(account_hash, storage_hash),
        }
    }

    /// Go `snapshot.Update`.
    pub(crate) fn update(
        &self,
        block_root: Hash,
        destructs: HashSet<Hash>,
        accounts: HashMap<Hash, Vec<u8>>,
        storage: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
    ) -> Arc<DiffLayer> {
        match self {
            Layer::Disk(d) => d.update(block_root, destructs, accounts, storage),
            Layer::Diff(d) => d.update(block_root, destructs, accounts, storage),
        }
    }

    /// Go `snapshot.Journal`: commits an entire diff hierarchy to disk into a single journal
    /// entry. This is meant to be used during shutdown to persist the snapshot without
    /// flattening everything down (bad for reorgs).
    pub(crate) fn journal(&self, buffer: &mut Vec<u8>) -> Result<Hash> {
        match self {
            Layer::Disk(d) => d.journal(buffer),
            Layer::Diff(d) => d.journal(buffer),
        }
    }

    fn as_snapshot(&self) -> Arc<dyn Snapshot> {
        match self {
            Layer::Disk(d) => d.clone(),
            Layer::Diff(d) => d.clone(),
        }
    }
}

/// The maps of a state update (Go `destructs`, `accounts`, `storage` of `Tree.Update`).
pub type Destructs = HashSet<Hash>;
pub type Accounts = HashMap<Hash, Vec<u8>>;
pub type StorageMap = HashMap<Hash, HashMap<Hash, Vec<u8>>>;

/// Go `Tree`: an Ethereum state snapshot tree. It consists of one persistent base layer backed
/// by a key-value store, on top of which arbitrarily many in-memory diff layers are topped.
/// The memory diffs can form a tree with branching, but the disk layer is singleton and
/// common to all. If a reorg goes deeper than the disk layer, everything needs to be deleted.
///
/// The goal of a state snapshot is twofold: to allow direct access to account and storage data
/// to avoid expensive multi-level trie lookups; and to allow sorted, cheap iteration of the
/// account/storage tries for sync aid.
pub struct Tree {
    /// Persistent database to store the snapshot
    diskdb: Arc<dyn KeyValueStore>,
    /// In-memory cache to access the trie through
    triedb: Arc<TrieDatabase>,
    /// Megabytes permitted to use for read caches
    cache: usize,
    /// Collection of all known layers
    layers: RwLock<HashMap<Hash, Layer>>,
}

impl Tree {
    /// Go `New`: attempts to load an already existing snapshot from a persistent key-value
    /// store (with a number of memory layers from a journal), ensuring that the head of the
    /// snapshot matches the expected one.
    ///
    /// If the snapshot is missing or the disk layer is broken, the snapshot will be
    /// reconstructed using both the existing data and the state trie. The repair happens on a
    /// background thread.
    ///
    /// If the memory layers in the journal do not match the disk layer (e.g. there is a gap)
    /// or the journal is missing, there are two repair cases:
    ///
    /// - if the 'recovery' parameter is true, memory diff-layers and the disk-layer will all
    ///   be kept. This case happens when the snapshot is 'ahead' of the state trie.
    /// - otherwise, the entire snapshot is considered invalid and will be recreated on a
    ///   background thread.
    pub fn new(
        diskdb: Arc<dyn KeyValueStore>,
        triedb: Arc<TrieDatabase>,
        cache: usize,
        root: Hash,
        async_: bool,
        rebuild: bool,
        recovery: bool,
    ) -> Result<Tree> {
        // Create a new, empty snapshot tree
        let snap = Tree { diskdb: diskdb.clone(), triedb: triedb.clone(), cache, layers: RwLock::new(HashMap::new()) };
        let wait = |snap: &Tree| {
            if !async_ {
                snap.wait_build();
            }
        };
        // Attempt to load a previously persisted snapshot and rebuild one if failed
        match load_snapshot(&diskdb, &triedb, cache, &root, recovery) {
            Ok(None) => {
                log::warn!("Snapshot maintenance disabled (syncing)");
                wait(&snap);
                Ok(snap)
            }
            Err(e) => {
                if rebuild {
                    log::warn!("Failed to load snapshot, regenerating err={e}");
                    snap.rebuild(&root);
                    wait(&snap);
                    return Ok(snap);
                }
                wait(&snap);
                Err(e) // Bail out the error, don't rebuild automatically.
            }
            Ok(Some(mut head)) => {
                // Existing snapshot loaded, seed all the layers
                {
                    let mut layers = snap.layers.write().unwrap();
                    loop {
                        layers.insert(head.root(), head.clone());
                        match head.parent_layer() {
                            Some(p) => head = p,
                            None => break,
                        }
                    }
                }
                wait(&snap);
                Ok(snap)
            }
        }
    }

    /// A tree over the given layers (the struct literal of the Go tests).
    #[cfg(test)]
    pub(crate) fn from_layers(diskdb: Arc<dyn KeyValueStore>, triedb: Arc<TrieDatabase>, layers: Vec<Layer>) -> Tree {
        Tree {
            diskdb,
            triedb,
            cache: 0,
            layers: RwLock::new(layers.into_iter().map(|l| (l.root(), l)).collect()),
        }
    }

    #[cfg(test)]
    pub(crate) fn layer_count(&self) -> usize {
        self.layers.read().unwrap().len()
    }

    /// Go `waitBuild`: blocks until the snapshot finishes rebuilding. This method is meant to
    /// be used by tests to ensure we're testing what we believe we are.
    pub fn wait_build(&self) {
        // Find the rebuild termination channel
        let mut done = None;
        for layer in self.layers.read().unwrap().values() {
            if let Layer::Disk(d) = layer {
                done = d.gen_pending.clone();
                break;
            }
        }
        // Wait until the snapshot is generated
        if let Some(done) = done {
            done.wait();
        }
    }

    /// Go `Disable`: interrupts any pending snapshot generator, deletes all the snapshot layers
    /// in memory and marks snapshots disabled globally. In order to resume the snapshot
    /// functionality, the caller must invoke `Rebuild`.
    pub fn disable(&self) {
        // Interrupt any live layer generation and mark them stale
        let mut layers = self.layers.write().unwrap();
        for layer in layers.values() {
            match layer {
                Layer::Disk(d) => {
                    // If the base layer is generating, abort it
                    if d.gen_abort.is_some() {
                        d.abort_generation();
                    }
                    // Layer should be inactive now, mark it as stale
                    d.inner.write().unwrap().stale = true;
                }
                Layer::Diff(d) => {
                    // If the layer is a simple diff, simply mark as stale
                    d.stale.store(true, Ordering::SeqCst);
                }
            }
        }
        layers.clear();

        // Delete all snapshot liveness information from the database
        let batch = self.diskdb.new_batch();
        rawdb::write_snapshot_disabled(&*batch);
        rawdb::delete_snapshot_root(&*batch);
        rawdb::delete_snapshot_journal(&*batch);
        rawdb::delete_snapshot_generator(&*batch);
        rawdb::delete_snapshot_recovery_number(&*batch);
        // Note, we don't delete the sync progress

        if let Err(e) = batch.write() {
            panic!("Failed to disable snapshots err={e}");
        }
    }

    /// Go `Snapshot`: retrieves a snapshot belonging to the given block root, or nil if no
    /// snapshot is maintained for that block.
    pub fn snapshot(&self, block_root: &Hash) -> Option<Arc<dyn Snapshot>> {
        self.layers.read().unwrap().get(block_root).map(|l| l.as_snapshot())
    }

    /// The layer of a block root (internal).
    pub(crate) fn snapshot_layer(&self, block_root: &Hash) -> Option<Layer> {
        self.layers.read().unwrap().get(block_root).cloned()
    }

    /// Go `Snapshots`: returns all visited layers from the topmost layer with specific root
    /// and traverses downward. The layer amount is limited by the given number. If nodisk is
    /// set, then disk layer is excluded.
    pub fn snapshots(&self, root: &Hash, limits: usize, nodisk: bool) -> Vec<Arc<dyn Snapshot>> {
        let layers = self.layers.read().unwrap();
        if limits == 0 {
            return Vec::new();
        }
        let Some(mut layer) = layers.get(root).cloned() else { return Vec::new() };
        let mut limits = limits;
        let mut ret: Vec<Arc<dyn Snapshot>> = Vec::new();
        loop {
            if matches!(layer, Layer::Disk(_)) && nodisk {
                break;
            }
            ret.push(layer.as_snapshot());
            limits -= 1;
            if limits == 0 {
                break;
            }
            match layer.parent_layer() {
                Some(parent) => layer = parent,
                None => break,
            }
        }
        ret
    }

    /// Go `Update`: adds a new snapshot into the tree, if that can be linked to an existing
    /// old parent. It is disallowed to insert a disk layer (the origin of all).
    pub fn update(
        &self,
        block_root: Hash,
        parent_root: Hash,
        destructs: Destructs,
        accounts: Accounts,
        storage: StorageMap,
    ) -> Result<()> {
        // Reject noop updates to avoid self-loops in the snapshot tree. This is a special case
        // that can only happen for Clique networks where empty blocks don't modify the state
        // (0 block subsidy).
        //
        // Although we could silently ignore this internally, it should be the caller's
        // responsibility to avoid even attempting to insert such a snapshot.
        if block_root == parent_root {
            return Err(Error::SnapshotCycle);
        }
        // Generate a new snapshot on top of the parent
        let parent = self
            .snapshot_layer(&parent_root)
            .ok_or_else(|| Error::Other(format!("parent [{:#x}] snapshot missing", Hex(&parent_root.0))))?;
        let snap = parent.update(block_root, destructs, accounts, storage);

        // Save the new snapshot for later
        self.layers.write().unwrap().insert(snap.root, Layer::Diff(snap));
        Ok(())
    }

    /// Go `Cap`: traverses downwards the snapshot tree from a head block hash until the number
    /// of allowed layers are crossed. All layers beyond the permitted number are flattened
    /// downwards.
    ///
    /// Note, the final diff layer count in general will be one more than the amount requested.
    /// This happens because the bottom-most diff layer is the accumulator which may or may not
    /// overflow and cascade to disk. Since this last layer's survival is only known *after*
    /// capping, we need to omit it from the count if we want to ensure that *at least* the
    /// requested number of diff layers remain.
    pub fn cap(&self, root: &Hash, layers: usize) -> Result<()> {
        // Retrieve the head snapshot to cap from
        let snap = self
            .snapshot_layer(root)
            .ok_or_else(|| Error::Other(format!("snapshot [{:#x}] missing", Hex(&root.0))))?;
        let diff = match snap {
            Layer::Diff(d) => d,
            Layer::Disk(_) => return Err(Error::Other(format!("snapshot [{:#x}] is disk layer", Hex(&root.0)))),
        };
        let mut layers = layers;
        // If the generator is still running, use a more aggressive cap
        if diff.origin().gen_marker().is_some() && layers > 8 {
            layers = 8;
        }
        // Run the internal capping and discard all stale layers
        let mut tree = self.layers.write().unwrap();

        // Flattening the bottom-most diff layer requires special casing since there's no child
        // to rewire to the grandparent. In that case we can fake a temporary child for the
        // capping and then remove it.
        if layers == 0 {
            // If full commit was requested, flatten the diffs and merge onto disk
            let flat = diff.flatten();
            let base = {
                let g = flat.inner.read().unwrap();
                diff_to_disk(flat.root, &g)
            };
            // Replace the entire snapshot tree with the flat base
            tree.clear();
            tree.insert(base.root, Layer::Disk(base));
            return Ok(());
        }
        let persisted = Tree::cap_layers(&mut tree, &diff, layers);

        // Remove any layer that is stale or links into a stale layer
        let mut children: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for (root, snap) in tree.iter() {
            if let Layer::Diff(d) = snap {
                let parent = d.parent().root();
                children.entry(parent).or_default().push(*root);
            }
        }
        fn remove(tree: &mut HashMap<Hash, Layer>, children: &mut HashMap<Hash, Vec<Hash>>, root: Hash) {
            tree.remove(&root);
            if let Some(kids) = children.get(&root).cloned() {
                for child in kids {
                    remove(tree, children, child);
                }
            }
            children.remove(&root);
        }
        let stale: Vec<Hash> = tree.iter().filter(|(_, s)| s.stale()).map(|(r, _)| *r).collect();
        for root in stale {
            if tree.contains_key(&root) {
                remove(&mut tree, &mut children, root);
            }
        }
        // If the disk layer was modified, regenerate all the cumulative blooms
        if let Some(persisted) = persisted {
            fn rebloom(
                tree: &HashMap<Hash, Layer>,
                children: &HashMap<Hash, Vec<Hash>>,
                root: Hash,
                persisted: &Arc<DiskLayer>,
            ) {
                if let Some(Layer::Diff(d)) = tree.get(&root) {
                    d.rebloom(persisted);
                }
                if let Some(kids) = children.get(&root) {
                    for child in kids {
                        rebloom(tree, children, *child, persisted);
                    }
                }
            }
            rebloom(&tree, &children, persisted.root, &persisted);
        }
        Ok(())
    }

    /// Go `cap`: the internal version of `Cap` that expects the snapshot tree to be locked.
    ///
    /// The method returns the new disk layer if diffs were persistend into it.
    ///
    /// Note, the method is not thread safe, the tree has to be locked by the caller.
    fn cap_layers(tree: &mut HashMap<Hash, Layer>, diff: &Arc<DiffLayer>, layers: usize) -> Option<Arc<DiskLayer>> {
        // Dive until we run out of layers or reach the persistent database
        let mut diff = diff.clone();
        for _ in 0..layers.saturating_sub(1) {
            // If we still have diff layers below, continue down
            let parent = diff.parent();
            if let Layer::Diff(p) = parent {
                diff = p;
            } else {
                // Diff stack too shallow, return without modifications
                return None;
            }
        }
        // We're out of layers, flatten anything below, stopping if it's the disk or if the
        // memory limit is not yet exceeded.
        let parent = diff.parent();
        let mut dg = match parent {
            Layer::Disk(_) => return None,
            Layer::Diff(parent) => {
                // Flatten the parent into the grandparent. The flattening internally obtains a
                // write lock on grandparent.
                let flattened = parent.flatten();
                tree.insert(flattened.root, Layer::Diff(flattened.clone()));

                let mut dg = diff.inner.write().unwrap();
                dg.parent = Layer::Diff(flattened.clone());
                let (memory, fparent) = {
                    let fg = flattened.inner.read().unwrap();
                    (fg.memory, fg.parent.clone())
                };
                if memory < AGGREGATOR_MEMORY_LIMIT.load(Ordering::SeqCst) {
                    // Accumulator layer is smaller than the limit, so we can abort, unless
                    // there's a snapshot being generated currently. In that case, the trie
                    // will move from underneath the generator so we **must** merge all the
                    // partial data down into the snapshot and restart the generation.
                    let Layer::Disk(disk) = fparent else { panic!("interface conversion: not a diskLayer") };
                    if disk.gen_abort.is_none() {
                        return None;
                    }
                }
                dg
            }
        };
        // If the bottom-most layer is larger than our memory cap, persist to disk
        let bottom = match &dg.parent {
            Layer::Diff(b) => b.clone(),
            Layer::Disk(_) => panic!("interface conversion: not a diffLayer"),
        };
        let base = {
            let bg = bottom.inner.read().unwrap();
            diff_to_disk(bottom.root, &bg)
        };
        tree.insert(base.root, Layer::Disk(base.clone()));
        dg.parent = Layer::Disk(base.clone());
        Some(base)
    }

    /// Go `Journal`: terminates any in-progress snapshot generation, also implicitly pushing
    /// the progress into the database. It commits the whole diff hierarchy of the layer with
    /// the given root into a single journal entry in the database.
    pub fn journal(&self, root: &Hash) -> Result<Hash> {
        // Retrieve the head snapshot to journal from var snap snapshot
        let snap = self
            .snapshot_layer(root)
            .ok_or_else(|| Error::Other(format!("snapshot [{:#x}] missing", Hex(&root.0))))?;
        // Run the journaling
        let layers = self.layers.write().unwrap();

        // Firstly write out the metadata of journal
        let mut journal = Vec::new();
        JOURNAL_VERSION.rlp_append(&mut journal);
        let diskroot = Tree::disk_root_of(&layers);
        if diskroot == Hash::ZERO {
            return Err(Error::other("invalid disk root"));
        }
        // Secondly write out the disk layer root, ensure the diff journal is continuous with
        // disk.
        diskroot.rlp_append(&mut journal);

        // Finally write out the journal of each layer in reverse order.
        let base = snap.journal(&mut journal)?;
        // Store the journal into the database and return
        rawdb::write_snapshot_journal(&*self.diskdb, &journal);
        drop(layers);
        Ok(base)
    }

    /// Go `Rebuild`: wipes all available snapshot data from the persistent database and
    /// discard all caches and diff layers. Afterwards, it starts a new snapshot generator with
    /// the given root hash.
    pub fn rebuild(&self, root: &Hash) {
        let mut layers = self.layers.write().unwrap();

        // Firstly delete any recovery flag in the database. Because now we are building a brand
        // new snapshot. Also reenable the snapshot feature.
        rawdb::delete_snapshot_recovery_number(&*self.diskdb);
        rawdb::delete_snapshot_disabled(&*self.diskdb);

        // Iterate over and mark all layers stale
        for layer in layers.values() {
            match layer {
                Layer::Disk(d) => {
                    // If the base layer is generating, abort it and save
                    if d.gen_abort.is_some() {
                        d.abort_generation();
                    }
                    // Layer should be inactive now, mark it as stale
                    d.inner.write().unwrap().stale = true;
                }
                Layer::Diff(d) => {
                    // If the layer is a simple diff, simply mark as stale
                    d.stale.store(true, Ordering::SeqCst);
                }
            }
        }
        // Start generating a new snapshot from scratch on a background thread. The generator
        // will run a wiper first if there's not one running right now.
        log::info!("Rebuilding state snapshot");
        layers.clear();
        let base = generate_snapshot(self.diskdb.clone(), self.triedb.clone(), self.cache, *root);
        layers.insert(*root, Layer::Disk(base));
    }

    /// Go `AccountIterator`: creates a new account iterator for the specified root hash and
    /// seeks to a starting account hash.
    pub fn account_iterator(&self, root: &Hash, seek: &Hash) -> Result<Box<dyn AccountIterator>> {
        let ok = self.generating()?;
        if ok {
            return Err(Error::NotConstructed);
        }
        Ok(Box::new(new_fast_iterator(self, root, &Hash::ZERO, seek, true)?))
    }

    /// Go `StorageIterator`: creates a new storage iterator for the specified root hash and
    /// account. The iterator will be move to the specific start position.
    pub fn storage_iterator(&self, root: &Hash, account: &Hash, seek: &Hash) -> Result<Box<dyn StorageIterator>> {
        let ok = self.generating()?;
        if ok {
            return Err(Error::NotConstructed);
        }
        Ok(Box::new(new_fast_iterator(self, root, account, seek, false)?))
    }

    /// Go `Verify`: iterates the whole state(all the accounts as well as the corresponding
    /// storages) with the specific root and compares the re-computed hash with the original
    /// one.
    pub fn verify(&self, root: &Hash) -> Result<()> {
        let mut acct_it = self.account_iterator(root, &Hash::ZERO)?;
        let cb = |_db: Option<&StackDb>, account_hash: &Hash, _code_hash: &Hash, stat: &GenerateStats| -> Result<Hash> {
            let mut storage_it = self.storage_iterator(root, account_hash, &Hash::ZERO)?;
            let hash = generate_trie_root(
                None,
                LeafIter::Storage(&mut *storage_it),
                *account_hash,
                None,
                Some(Arc::new(stat.share())),
                false,
            );
            storage_it.release();
            hash
        };
        let got = generate_trie_root(
            None,
            LeafIter::Account(&mut *acct_it),
            Hash::ZERO,
            Some(&cb),
            Some(Arc::new(GenerateStats::new())),
            true,
        );
        acct_it.release();
        let got = got?;
        if got != *root {
            return Err(Error::Other(format!("state root hash mismatch: got {}, want {}", hex(&got.0), hex(&root.0))));
        }
        Ok(())
    }

    /// Go `disklayer`: retrieves the object db layer.
    fn disk_layer_of(layers: &HashMap<Hash, Layer>) -> Option<Arc<DiskLayer>> {
        let snap = layers.values().next()?;
        match snap {
            Layer::Disk(d) => Some(d.clone()),
            Layer::Diff(d) => Some(d.origin()),
        }
    }

    /// Go `diskRoot`: gets the root hash of the disk layer.
    fn disk_root_of(layers: &HashMap<Hash, Layer>) -> Hash {
        match Tree::disk_layer_of(layers) {
            None => Hash::ZERO,
            Some(d) => d.root,
        }
    }

    /// Go `generating`: returns an indicator whether the snapshot is in generating.
    fn generating(&self) -> Result<bool> {
        let layers = self.layers.write().unwrap();
        let layer = Tree::disk_layer_of(&layers).ok_or_else(|| Error::other("disk layer is missing"))?;
        let g = layer.inner.read().unwrap();
        Ok(g.gen_marker.is_some())
    }

    /// Go `DiskRoot`: external function which returns the whole tree's base layer root.
    pub fn disk_root(&self) -> Hash {
        Tree::disk_root_of(&self.layers.write().unwrap())
    }

    /// The disk layer of the tree (used by tests).
    #[cfg(test)]
    pub(crate) fn disk_layer(&self) -> Option<Arc<DiskLayer>> {
        Tree::disk_layer_of(&self.layers.read().unwrap())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Go `diffToDisk`: merges a bottom-most diff into the persistent disk layer underneath it.
/// The method will panic if called onto a non-bottom-most diff layer.
///
/// The disk layer persistence should be operated in an atomic way. All the diff layers above
/// the disk layer can be lost, but the disk layer is allowed to be recovered. Meanwhile the
/// disk layer is stale. So during the update the disk layer should be marked as stale.
pub(crate) fn diff_to_disk(bottom_root: Hash, bottom: &crate::difflayer::DiffInner) -> Arc<DiskLayer> {
    let base = match &bottom.parent {
        Layer::Disk(d) => d.clone(),
        Layer::Diff(_) => panic!("interface conversion: not a diskLayer"),
    };
    let batch = base.diskdb.new_batch();
    let mut stats: Option<GeneratorStats> = None;

    // If the disk layer is running a snapshot generator, abort it
    if base.gen_abort.is_some() {
        stats = base.abort_generation();
    }
    // Put the deletion in the batch writer, flush all updates in the final step.
    rawdb::delete_snapshot_root(&*batch);

    // Mark the original base as stale as we're going to create a new wrapper
    let gen_marker = {
        let mut g = base.inner.write().unwrap();
        if g.stale {
            panic!("parent disk layer is stale"); // we've committed into the same base from two children, boo
        }
        g.stale = true;
        g.gen_marker.clone()
    };
    let skip = |hash: &[u8]| gen_marker.as_ref().map_or(false, |gm| hash > &gm[..]);

    let flush_if_big = |batch: &Box<dyn Batch>, what: &str| {
        if batch.value_size() > IDEAL_BATCH_SIZE {
            if let Err(e) = batch.write() {
                panic!("Failed to write {what} err={e}");
            }
            batch.reset();
        }
    };
    // Destroy all the destructed accounts from the database
    for hash in bottom.destruct_set.iter() {
        // Skip any account not covered yet by the snapshot
        if skip(&hash.0) {
            continue;
        }
        // Remove all storage slots
        rawdb::delete_account_snapshot(&*batch, hash);
        base.cache.set(&hash.0, &[]);

        let mut it = rawdb::iterate_storage_snapshots(&*base.diskdb, hash);
        while it.next() {
            let key = it.key().to_vec();
            if key.len() == 65 {
                // TODO(karalabe): Yuck, we should move this into the iterator
                let _ = batch.delete(&key);
                base.cache.del(&key[1..]);
                m::FLUSH_STORAGE_ITEM.mark(1);

                // Ensure we don't delete too much data blindly (contract can be huge). It's ok
                // to flush, the root will go missing in case of a crash and we'll detect and
                // regenerate the snapshot.
                flush_if_big(&batch, "storage deletions");
            }
        }
        it.release();
    }
    // Push all updated accounts into the database
    for (hash, data) in bottom.account_data.iter() {
        // Skip any account not covered yet by the snapshot
        if skip(&hash.0) {
            continue;
        }
        // Push the account to disk
        rawdb::write_account_snapshot(&*batch, hash, data);
        base.cache.set(&hash.0, data);
        m::CLEAN_ACCOUNT_WRITE.mark(data.len() as i64);

        m::FLUSH_ACCOUNT_ITEM.mark(1);
        m::FLUSH_ACCOUNT_SIZE.mark(data.len() as i64);

        // Ensure we don't write too much data blindly. It's ok to flush, the root will go
        // missing in case of a crash and we'll detect and regen the snapshot.
        flush_if_big(&batch, "storage deletions");
    }
    // Push all the storage slots into the database
    for (account_hash, storage) in bottom.storage_data.iter() {
        // Skip any account not covered yet by the snapshot
        if skip(&account_hash.0) {
            continue;
        }
        // Generation might be mid-account, track that case too
        let mid_account = gen_marker.as_ref().map_or(false, |gm| account_hash.0[..] == gm[..32.min(gm.len())]);

        for (storage_hash, data) in storage {
            // Skip any slot not covered yet by the snapshot
            if mid_account && storage_hash.0[..] > gen_marker.as_ref().unwrap()[32..] {
                continue;
            }
            let mut key = [0u8; 64];
            key[..32].copy_from_slice(&account_hash.0);
            key[32..].copy_from_slice(&storage_hash.0);
            if !data.is_empty() {
                rawdb::write_storage_snapshot(&*batch, account_hash, storage_hash, data);
                base.cache.set(&key, data);
                m::CLEAN_STORAGE_WRITE.mark(data.len() as i64);
            } else {
                rawdb::delete_storage_snapshot(&*batch, account_hash, storage_hash);
                base.cache.set(&key, &[]);
            }
            m::FLUSH_STORAGE_ITEM.mark(1);
            m::FLUSH_STORAGE_SIZE.mark(data.len() as i64);
        }
    }
    // Update the snapshot block marker and write any remainder data
    rawdb::write_snapshot_root(&*batch, &bottom_root);

    // Write out the generator progress marker and report
    journal_progress(&*batch, gen_marker.as_deref(), stats.as_ref());

    // Flush all the updates in the single db operation. Ensure the disk layer transition is
    // atomic.
    if let Err(e) = batch.write() {
        panic!("Failed to write leftover snapshot err={e}");
    }
    log::debug!("Journalled disk layer root={:#x} complete={}", Hex(&bottom_root.0), gen_marker.is_none());

    // If snapshot generation hasn't finished yet, port over all the starts and continue where
    // the previous round left off.
    //
    // Note, the `base.genAbort` comparison is not used normally, it's checked to allow the
    // tests to play with the marker without triggering this path.
    let resume = gen_marker.is_some() && base.gen_abort.is_some();
    let (gen_abort, rx) = if resume {
        let (tx, rx) = std::sync::mpsc::channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let res = Arc::new(DiskLayer {
        root: bottom_root,
        cache: base.cache.clone(),
        diskdb: base.diskdb.clone(),
        triedb: base.triedb.clone(),
        inner: RwLock::new(crate::disklayer::DiskInner { stale: false, gen_marker: gen_marker.clone() }),
        gen_pending: base.gen_pending.clone(),
        gen_abort,
    });
    if let Some(rx) = rx {
        spawn_generator(res.clone(), stats.unwrap_or_else(GeneratorStats::new), rx);
    }
    res
}
