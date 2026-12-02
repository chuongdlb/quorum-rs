//! Port of `core/state/pruner` (`bloom.go`, `pruner.go`): offline pruning of the stale state
//! trie nodes using the snapshot to determine the live set. The state bloom file is the Go
//! one (gzip of the `holiman/bloomfilter/v2` binary format).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use quorum_common::{Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH};
use quorum_ethdb::rawdb;
use quorum_ethdb::{Database, KeyValueWriter, IDEAL_BATCH_SIZE};
use quorum_trie::{Database as TrieDatabase, SecureTrie, StackDb};

use crate::account::Account;
use crate::bloom::Filter;
use crate::error::{Error, Result};
use crate::journal::Hex;
use crate::kv::KvAdapter;
use crate::snapshot::{generate_trie_with, Snapshot, Tree};
use crate::wipe::pretty;

/// Go `stateBloomFilePrefix`: the filename prefix of state bloom filter.
const STATE_BLOOM_FILE_PREFIX: &str = "statebloom";
/// Go `stateBloomFileSuffix`: the filename suffix of state bloom filter.
const STATE_BLOOM_FILE_SUFFIX: &str = "bf.gz";
/// Go `stateBloomFileTempSuffix`: the filename suffix of state bloom filter while it is being
/// written. It is also used for recovery.
const STATE_BLOOM_FILE_TEMP_SUFFIX: &str = ".tmp";
/// Go `rangeCompactionThreshold`: the minimal deleted entry number for triggering range
/// compaction. It's a quite arbitrary number but just to avoid triggering range compaction
/// because of small deletion.
const RANGE_COMPACTION_THRESHOLD: usize = 100000;

/// Go `stateBloomHasher.Sum64`: the 64 bit mini hash of a trie hash or contract code hash.
fn state_bloom_hash(key: &[u8]) -> u64 {
    u64::from_be_bytes(key[..8].try_into().expect("a hash of at least 8 bytes"))
}

/// Go `stateBloom`: a bloom filter used during the state conversion (snapshot->state). The keys
/// of all generated entries will be recorded here so that in the pruning stage the entries
/// belong to the specific version can be avoided for deletion.
///
/// The false-positive is allowed here. The "false-positive" entries means they actually don't
/// belong to the specific version but they are not deleted in the pruning. The downside of the
/// false-positive allowance is we may leave some "dangling" nodes in the disk. But in practice
/// the it's very unlike the dangling node is state root. So in theory this pruned state
/// shouldn't be visited anymore.
///
/// After the entire state is generated, the bloom filter should be persisted into the disk. It
/// indicates the whole generation procedure is finished.
pub struct StateBloom {
    bloom: RwLock<Filter>,
}

impl StateBloom {
    /// Go `newStateBloomWithSize`: creates a brand new state bloom for state generation. The
    /// bloom filter will be created by the passing bloom filter size (in megabytes). The
    /// parameters are picked so that the false-positive rate for mainnet is low enough.
    pub fn new_with_size(size: u64) -> Result<StateBloom> {
        let bloom = Filter::new(size * 1024 * 1024 * 8, 4).map_err(Error::Other)?;
        log::info!(
            "Initialized state bloom size={}",
            quorum_common::format::StorageSize((bloom.m() / 8) as f64)
        );
        Ok(StateBloom { bloom: RwLock::new(bloom) })
    }

    /// Go `NewStateBloomFromDisk`: loads the state bloom from the given file. In this case the
    /// assumption is held the bloom filter is complete.
    pub fn from_disk(filename: impl AsRef<Path>) -> Result<StateBloom> {
        let bloom = Filter::read_file(filename).map_err(Error::Other)?;
        Ok(StateBloom { bloom: RwLock::new(bloom) })
    }

    /// Go `Commit`: flushes the bloom filter content into the disk and marks the bloom as
    /// complete.
    pub fn commit(&self, filename: impl AsRef<Path>, tempname: impl AsRef<Path>) -> Result<()> {
        // Write the bloom out into a temporary file
        self.bloom.read().unwrap().write_file(tempname.as_ref()).map_err(|e| Error::Other(e.to_string()))?;
        // Ensure the file is synced to disk
        let f = std::fs::File::open(tempname.as_ref()).map_err(|e| Error::Other(e.to_string()))?;
        f.sync_all().map_err(|e| Error::Other(e.to_string()))?;
        drop(f);

        // Move the teporary file into it's final location
        std::fs::rename(tempname.as_ref(), filename.as_ref()).map_err(|e| Error::Other(e.to_string()))
    }

    /// Go `Contain`: the wrapper of the underlying contains function which reports whether the
    /// key is contained.
    /// - If it says yes, the key may be contained
    /// - If it says no, the key is definitely not contained.
    pub fn contain(&self, key: &[u8]) -> Result<bool> {
        Ok(self.bloom.read().unwrap().contains_hash(state_bloom_hash(key)))
    }

    /// The bits of the underlying bloom filter (for tests).
    pub fn filter(&self) -> Filter {
        self.bloom.read().unwrap().copy()
    }
}

impl KeyValueWriter for StateBloom {
    /// Go `Put`: implements the KeyValueWriter interface. But here only the key is needed.
    fn put(&self, key: &[u8], _value: &[u8]) -> quorum_ethdb::Result<()> {
        // If the key length is not 32bytes, ensure it's contract code entry with new scheme.
        if key.len() != 32 {
            let Some(code_key) = rawdb::is_code_key(key) else {
                return Err(quorum_ethdb::Error::other("invalid entry"));
            };
            self.bloom.write().unwrap().add_hash(state_bloom_hash(code_key));
            return Ok(());
        }
        self.bloom.write().unwrap().add_hash(state_bloom_hash(key));
        Ok(())
    }

    /// Go `Delete`: removes the key from the key-value data store.
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("not supported")
    }
}

/// Go `Pruner`: the pruner instance to delete the stale state trie nodes.
pub struct Pruner {
    db: Arc<dyn Database>,
    state_bloom: Arc<StateBloom>,
    datadir: PathBuf,
    trie_cache_path: PathBuf,
    head_root: Hash,
    head_number: u64,
    snaptree: Tree,
}

impl Pruner {
    /// Go `NewPruner`: creates the pruner instance.
    pub fn new(db: Arc<dyn Database>, datadir: impl AsRef<Path>, trie_cache_path: impl AsRef<Path>, mut bloom_size: u64) -> Result<Pruner> {
        let head_block = rawdb::read_head_block(&*db).ok_or_else(|| Error::other("Failed to load head block"))?;
        let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(KvAdapter(db.clone()));
        let snaptree = Tree::new(kv.clone(), TrieDatabase::new(kv), 256, head_block.root(), false, false, false)?;
        // Sanitize the bloom filter size if it's too small.
        if bloom_size < 256 {
            log::warn!("Sanitizing bloomfilter size provided(MB)={bloom_size} updated(MB)=256");
            bloom_size = 256;
        }
        let state_bloom = Arc::new(StateBloom::new_with_size(bloom_size)?);
        Ok(Pruner {
            db,
            state_bloom,
            datadir: datadir.as_ref().to_path_buf(),
            trie_cache_path: trie_cache_path.as_ref().to_path_buf(),
            head_root: head_block.root(),
            head_number: head_block.number_u64(),
            snaptree,
        })
    }

    /// Go `Prune`: deletes all historical state nodes except the nodes belong to the specified
    /// state version. If user doesn't specify the state version, use the bottom-most snapshot
    /// diff layer as the target.
    pub fn prune(&self, mut root: Hash) -> Result<()> {
        // If the state bloom filter is already committed previously, reuse it for pruning to
        // avoid generating a new one. It's impossible that we have a stale bloom filter that
        // is left in the datadir because the Pruner is only created when the snapshot is
        // reachable.
        let (_, state_bloom_root) = find_bloom_filter(&self.datadir)?;
        if state_bloom_root != Hash::ZERO {
            return recover_pruning(&self.datadir, self.db.clone(), &self.trie_cache_path);
        }
        // Retrieve all snapshot layers from the current HEAD. In theory there are 128 difflayers
        // + 1 disk layer present, so 128 diff layers are expected to be returned.
        let mut layers: Vec<Arc<dyn Snapshot>> = Vec::new();
        if root == Hash::ZERO {
            // Retrieve all snapshot layers from the current HEAD. In theory there are 128
            // difflayers + 1 disk layer present, so 128 diff layers are expected to be returned.
            layers = self.snaptree.snapshots(&self.head_root, 128, true);
            if layers.len() != 128 {
                // Reject if the accumulated diff layers are less than 128. It might be in
                // fast sync scenario. Because in this case the state is not recoverable.
                return Err(Error::Other(format!("snapshot not old enough yet: need {} more blocks", 128 - layers.len())));
            }
            // Use the bottom-most diff layer as the target
            root = layers[layers.len() - 1].root();
        }
        // Ensure the root is really present. The weak assumption is the presence of root
        // can indicate the presence of the entire trie.
        if rawdb::read_trie_node(&*self.db, &root).is_empty() {
            // The special case is for clique based networks, it's possible that two adjacent
            // blocks will have the same state root. In this case there won't be the state
            // trie for the second one but the root is the same as the first one, so it's
            // fine to pick the middle layer.
            let mut found = false;
            let mut i = layers.len() as isize - 2;
            while i >= 2 {
                let layer_root = layers[i as usize].root();
                if !rawdb::read_trie_node(&*self.db, &layer_root).is_empty() {
                    root = layer_root;
                    found = true;
                    log::info!("Selecting middle-layer as the pruning target root={:#x} depth={i}", Hex(&root.0));
                    break;
                }
                i -= 1;
            }
            if !found {
                if !layers.is_empty() {
                    return Err(Error::other("no snapshot paired state"));
                }
                return Err(Error::Other(format!("associated state[{}] is not present", hex(&root.0))));
            }
        } else if !layers.is_empty() {
            log::info!(
                "Selecting bottom-most difflayer as the pruning target root={:#x} height={}",
                Hex(&root.0),
                self.head_number.wrapping_sub(127)
            );
        } else {
            log::info!("Selecting user-specified state as the pruning target root={:#x}", Hex(&root.0));
        }
        // All the state roots of the middle layer should be forcibly pruned, otherwise the
        // dangling state will be left.
        let mut middle_roots: HashSet<Hash> = HashSet::new();
        for layer in &layers {
            if layer.root() == root {
                break;
            }
            middle_roots.insert(layer.root());
        }
        // Before start the pruning, delete the clean trie cache first. It's necessary otherwise
        // in some extreme scenarios the clean cache is invalid. e.g. After pruning the root
        // node is deleted, but the node is still in the clean cache, so when the pruning is
        // done, the clean cache is still valid, but the data is not there.
        delete_clean_trie_cache(&self.trie_cache_path);

        // Traverse the target state, re-construct the whole state trie and commit to the
        // given bloom filter.
        let start = Instant::now();
        let dst: StackDb = self.state_bloom.clone();
        generate_trie_with(&self.snaptree, &root, &*self.db, dst)?;
        // Traverse the genesis, put all genesis state entries into the bloom filter too.
        extract_genesis(&self.db, &self.state_bloom)?;

        let filter_name = bloom_filter_name(&self.datadir, &root);
        log::info!("Writing state bloom to disk name={}", filter_name.display());
        let temp = PathBuf::from(format!("{}{}", filter_name.display(), STATE_BLOOM_FILE_TEMP_SUFFIX));
        self.state_bloom.commit(&filter_name, &temp)?;
        log::info!("State bloom filter committed name={}", filter_name.display());

        prune(&self.snaptree, &root, &*self.db, &self.state_bloom, &filter_name, &middle_roots, start)
    }
}

/// Go `prune`: deletes all historical state nodes except the nodes belong to the specified
/// state version, using the state bloom filter to determine the live set.
fn prune(
    snaptree: &Tree,
    root: &Hash,
    maindb: &dyn Database,
    state_bloom: &StateBloom,
    bloom_path: &Path,
    middle_state_roots: &HashSet<Hash>,
    start: Instant,
) -> Result<()> {
    // Delete all stale trie nodes in the disk. With the help of state bloom, the trie nodes
    // (and the contract codes) belong to the active state will be filtered out. A very small
    // part of stale tries will also be filtered because of the false-positive rate of bloom
    // filter. But it's acceptable because the false-positive rate is low enough (~0.05%). The
    // finku of the pruning is the (hashed) snapshot, so no further dangling node is left.
    let mut count: usize = 0;
    let mut size: f64 = 0.0;
    let pstart = Instant::now();
    let mut logged = Instant::now();

    let batch = maindb.new_batch();
    let mut iter = maindb.new_iterator(&[], &[]);
    while iter.next() {
        let key = iter.key().to_vec();
        let code_key = rawdb::is_code_key(&key).map(|k| k.to_vec());
        if key.len() == 32 || code_key.is_some() {
            let check_key: &[u8] = code_key.as_deref().unwrap_or(&key);
            // Skip the entries in the bloom (the live state), unless it's a forcibly deleted
            // middle state root.
            if middle_state_roots.contains(&Hash::from_slice(check_key)) {
                log::debug!("Forcibly delete the middle state roots hash={:#x}", Hex(&Hash::from_slice(check_key).0));
            } else if state_bloom.contain(check_key)? {
                continue;
            }
            count += 1;
            size += (key.len() + iter.value().len()) as f64;
            let _ = batch.delete(&key);
            let mut eta = std::time::Duration::ZERO; // Realistically will never remain uninited
            let done = u64::from_be_bytes(key[..8].try_into().unwrap());
            if done > 0 {
                let left = u64::MAX - done;
                let speed = done / (pstart.elapsed().as_millis() as u64 + 1) + 1; // +1s to avoid division by zero
                eta = std::time::Duration::from_millis(left / speed);
            }
            if logged.elapsed() > std::time::Duration::from_secs(8) {
                log::info!(
                    "Pruning state data nodes={count} size={} elapsed={} eta={}",
                    quorum_common::format::StorageSize(size),
                    pretty(pstart.elapsed()),
                    pretty(eta)
                );
                logged = Instant::now();
            }
            // Recreate the iterator after every batch commit in order to allow the underlying
            // compactor to delete the entries.
            if batch.value_size() >= IDEAL_BATCH_SIZE {
                let _ = batch.write();
                batch.reset();

                iter.release();
                iter = maindb.new_iterator(&[], &key);
            }
        }
    }
    if batch.value_size() > 0 {
        let _ = batch.write();
        batch.reset();
    }
    iter.release();
    log::info!(
        "Pruned state data nodes={count} size={} elapsed={}",
        quorum_common::format::StorageSize(size),
        pretty(pstart.elapsed())
    );

    // Pruning is done, now drop the "useless" layers from the snapshot. Firstly, flushing the
    // target layer into the disk. After that all diff layers below the target will all be merged
    // into the disk. Secondly, flushing the snapshot journal into the disk. All diff layers
    // upon the target layer are dropped silently. Eventually the entire snapshot tree is
    // converted into a single disk layer with the pruning target identified.
    snaptree.cap(root, 0)?;
    snaptree.journal(root)?;

    // Delete the state bloom, it marks the entire pruning procedure is finished. If any crashes
    // or manual exit happens before this, `RecoverPruning` will pick it up in the next restarts
    // to redo the pruning.
    let _ = std::fs::remove_dir_all(bloom_path).or_else(|_| std::fs::remove_file(bloom_path));

    // Start compactions, will remove the deleted data from the disk immediately. Note for
    // small pruning, the compaction is skipped.
    if count >= RANGE_COMPACTION_THRESHOLD {
        let cstart = Instant::now();
        let mut b: u32 = 0x00;
        while b <= 0xf0 {
            let start = [b as u8];
            let end: Vec<u8> = if b == 0xf0 { Vec::new() } else { vec![(b + 0x10) as u8] };
            log::info!(
                "Compacting database range=0x{:02x}-{} elapsed={}",
                start[0],
                if end.is_empty() { "0x".to_string() } else { format!("0x{:02x}", end[0]) },
                pretty(cstart.elapsed())
            );
            if let Err(e) = maindb.compact(&start, &end) {
                log::error!("Database compaction failed error={e}");
                return Err(e.into());
            }
            b += 0x10;
        }
        log::info!("Database compaction finished elapsed={}", pretty(cstart.elapsed()));
    }
    log::info!(
        "State pruning successful pruned={} elapsed={}",
        quorum_common::format::StorageSize(size),
        pretty(start.elapsed())
    );
    Ok(())
}

/// Go `RecoverPruning`: restarts the state pruning from the last stopped one. A pruning that
/// was interrupted left its state bloom filter (the marker of an unfinished pruning) in the
/// data directory.
pub fn recover_pruning(datadir: impl AsRef<Path>, db: Arc<dyn Database>, trie_cache_path: impl AsRef<Path>) -> Result<()> {
    let (state_bloom_path, state_bloom_root) = find_bloom_filter(datadir.as_ref())?;
    let Some(state_bloom_path) = state_bloom_path else {
        return Ok(()); // nothing to recover
    };
    let head_block = rawdb::read_head_block(&*db).ok_or_else(|| Error::other("Failed to load head block"))?;
    // Initialize the snapshot tree in recovery mode to handle this special case:
    // - Users run the `prune-state` command multiple times
    // - Neither these `prune-state` running is finished(e.g. interrupted manually)
    // - The state bloom filter is already generated, a part of state is deleted, so that
    //   resuming the pruning here is mandatory
    // - The state HEAD is rewound already because of multiple incomplete `prune-state`
    // In this case, even the state HEAD is not exactly matched with snapshot, it still
    // feasible to recover the pruning correctly.
    let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(KvAdapter(db.clone()));
    let snaptree = Tree::new(kv.clone(), TrieDatabase::new(kv), 256, head_block.root(), false, false, true)?;
    let state_bloom = StateBloom::from_disk(&state_bloom_path)?;
    log::info!("Loaded state bloom filter path={}", state_bloom_path.display());

    // Before start the pruning, delete the clean trie cache first. It's necessary otherwise
    // in some extreme scenarios the clean cache is invalid. e.g. After pruning the root node
    // is deleted, but the node is still in the clean cache, so when the pruning is done, the
    // clean cache is still valid, but the data is not there.
    delete_clean_trie_cache(trie_cache_path.as_ref());

    // All the state roots of the middle layers should be forcibly pruned, otherwise the
    // dangling state will be left.
    let mut found = false;
    let layers = snaptree.snapshots(&head_block.root(), 128, true);
    let mut middle_roots: HashSet<Hash> = HashSet::new();
    for layer in &layers {
        if layer.root() == state_bloom_root {
            found = true;
            break;
        }
        middle_roots.insert(layer.root());
    }
    if !found {
        log::error!("Pruning target state is not existent");
        return Err(Error::other("non-existent target state"));
    }
    prune(&snaptree, &state_bloom_root, &*db, &state_bloom, &state_bloom_path, &middle_roots, Instant::now())
}

/// Go `extractGenesis`: extracts the nodes of the genesis state (account trie, storage tries
/// and contract codes) into the state bloom.
///
/// The genesis state is never pruned: it is always kept on disk, but it is not necessarily
/// part of the pruned state (the snapshot only has the latest states).
fn extract_genesis(db: &Arc<dyn Database>, state_bloom: &StateBloom) -> Result<()> {
    let genesis_hash = rawdb::read_canonical_hash(&**db, 0);
    if genesis_hash == Hash::ZERO {
        return Err(Error::other("missing genesis hash"));
    }
    let genesis = rawdb::read_block(&**db, &genesis_hash, 0).ok_or_else(|| Error::other("missing genesis block"))?;
    let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(KvAdapter(db.clone()));
    let mut t = SecureTrie::new(genesis.root(), TrieDatabase::new(kv.clone())).map_err(|e| Error::Other(e.to_string()))?;
    let mut acc_iter = t.node_iterator(&[]);
    while acc_iter.next(true) {
        let hash = acc_iter.hash();
        if hash != Hash::ZERO {
            let _ = state_bloom.put(&hash.0, &[]);
        }
        if acc_iter.leaf() {
            let acc: Account = quorum_rlp::decode(acc_iter.leaf_blob()).map_err(Error::from)?;
            if acc.root.len() != 32 {
                return Err(Error::other("rlp: input string too short for common.Hash, decoding into (state.Account).Root"));
            }
            if acc.root[..] != EMPTY_ROOT_HASH.0 {
                let mut storage_trie =
                    SecureTrie::new(Hash::from_slice(&acc.root), TrieDatabase::new(kv.clone())).map_err(|e| Error::Other(e.to_string()))?;
                let mut storage_iter = storage_trie.node_iterator(&[]);
                while storage_iter.next(true) {
                    let hash = storage_iter.hash();
                    if hash != Hash::ZERO {
                        let _ = state_bloom.put(&hash.0, &[]);
                    }
                }
                if let Some(e) = storage_iter.error() {
                    return Err(Error::Other(e.to_string()));
                }
            }
            if acc.code_hash[..] != EMPTY_CODE_HASH.0 {
                let _ = state_bloom.put(&acc.code_hash, &[]);
            }
        }
    }
    match acc_iter.error() {
        Some(e) => Err(Error::Other(e.to_string())),
        None => Ok(()),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Go `bloomFilterName`: the file name of the state bloom filter of a state root.
pub fn bloom_filter_name(datadir: &Path, hash: &Hash) -> PathBuf {
    datadir.join(format!("{}.{:#x}.{}", STATE_BLOOM_FILE_PREFIX, Hex(&hash.0), STATE_BLOOM_FILE_SUFFIX))
}

/// Go `isBloomFilter`: checks whether the given file is a state filter file and returns the
/// state root if so.
pub fn is_bloom_filter(filename: &str) -> (bool, Hash) {
    let filename = Path::new(filename).file_name().and_then(|s| s.to_str()).unwrap_or("");
    if filename.starts_with(STATE_BLOOM_FILE_PREFIX) && filename.ends_with(STATE_BLOOM_FILE_SUFFIX) {
        let start = STATE_BLOOM_FILE_PREFIX.len() + 1;
        let end = filename.len().saturating_sub(STATE_BLOOM_FILE_SUFFIX.len() + 1);
        if start <= end {
            return (true, Hash::from_hex_lossy(&filename[start..end]));
        }
        return (true, Hash::ZERO);
    }
    (false, Hash::ZERO)
}

/// Go `findBloomFilter`: scans the data directory for the state bloom filter and returns its
/// path (the last one found) and the state root it was made for.
pub fn find_bloom_filter(datadir: &Path) -> Result<(Option<PathBuf>, Hash)> {
    let mut found: Option<PathBuf> = None;
    let mut root = Hash::ZERO;
    fn walk(dir: &Path, found: &mut Option<PathBuf>, root: &mut Hash) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        // filepath.Walk visits the entries in lexical order
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&p, found, root),
                Ok(_) => {
                    let (ok, r) = is_bloom_filter(&p.to_string_lossy());
                    if ok {
                        *found = Some(p);
                        *root = r;
                    }
                }
                Err(_) => {}
            }
        }
    }
    walk(datadir, &mut found, &mut root);
    Ok((found, root))
}

/// Go `warningLog`.
const WARNING_LOG: &str = "
WARNING!

The clean trie cache is not found. Please delete it by yourself after the 
pruning. Remember don't start the Geth without deleting the clean trie cache
otherwise the entire database may be damaged!

Check the command description \"geth snapshot prune-state --help\" for more details.
";

/// Go `deleteCleanTrieCache`: deletes the clean trie cache directory.
fn delete_clean_trie_cache(path: &Path) {
    if !path.exists() {
        log::warn!("{WARNING_LOG}");
        return;
    }
    let _ = std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path));
    log::info!("Deleted trie clean cache path={}", path.display());
}
