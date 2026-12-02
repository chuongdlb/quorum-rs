//! Port of `trie/sync_bloom.go`.
//!
//! The Go code uses `holiman/bloomfilter`; this is an equivalent in-memory bloom filter with
//! 4 hash functions derived from the 64-bit key prefix (the filter is never persisted, so only
//! its false positive behaviour matters). Metrics (`trie/bloom/*`) and info logs are omitted.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use quorum_ethdb::rawdb::is_code_key;
use quorum_ethdb::Iteratee;

const BLOOM_K: u64 = 4;

struct Bits {
    words: RwLock<Vec<AtomicU64>>,
    nbits: u64,
    n: AtomicU64,
}

impl Bits {
    fn new(nbits: u64) -> Bits {
        let nbits = nbits.max(64).div_ceil(64) * 64;
        let words = (0..nbits / 64).map(|_| AtomicU64::new(0)).collect();
        Bits { words: RwLock::new(words), nbits, n: AtomicU64::new(0) }
    }

    fn positions(&self, hash: u64) -> impl Iterator<Item = u64> + '_ {
        let h2 = hash.rotate_left(32) | 1;
        (0..BLOOM_K).map(move |i| hash.wrapping_add(i.wrapping_mul(h2)) % self.nbits)
    }

    fn add(&self, hash: u64) {
        let words = self.words.read().unwrap();
        if words.is_empty() {
            return;
        }
        for p in self.positions(hash) {
            words[(p / 64) as usize].fetch_or(1 << (p % 64), Ordering::Relaxed);
        }
        self.n.fetch_add(1, Ordering::Relaxed);
    }

    fn contains(&self, hash: u64) -> bool {
        let words = self.words.read().unwrap();
        if words.is_empty() {
            return true;
        }
        self.positions(hash).all(|p| words[(p / 64) as usize].load(Ordering::Relaxed) & (1 << (p % 64)) != 0)
    }

    fn free(&self) {
        *self.words.write().unwrap() = Vec::new();
    }
}

struct Shared {
    bloom: Bits,
    inited: AtomicBool,
    closed: AtomicBool,
}

/// Go `SyncBloom`: a bloom filter used during fast sync to quickly decide if a trie node or
/// contract code already exists on disk or not. It self populates from the provided disk
/// database on creation in a background thread and will only start returning live results once
/// that's finished.
pub struct SyncBloom {
    shared: Arc<Shared>,
    init: Mutex<Option<JoinHandle<()>>>,
}

fn prefix_u64(hash: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&hash[..8]);
    u64::from_be_bytes(b)
}

impl SyncBloom {
    /// Go `NewSyncBloom`: creates a new bloom filter of the given size (in megabytes) and
    /// initializes it from the database. The bloom is hard coded to use 4 hash functions.
    pub fn new(memory: u64, database: Arc<dyn Iteratee + Send + Sync>) -> SyncBloom {
        // Create the bloom filter to track known trie nodes
        let shared = Arc::new(Shared {
            bloom: Bits::new(memory * 1024 * 1024 * 8),
            inited: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });
        // Assemble the fast sync bloom and init it from previous sessions
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("sync-bloom-init".into())
            .spawn(move || init(&s, &*database))
            .expect("failed to spawn the bloom initializer");
        SyncBloom { shared, init: Mutex::new(Some(handle)) }
    }

    /// Go `Close`: terminates any background initializer still running and releases all the
    /// memory allocated for the bloom.
    pub fn close(&self) {
        let mut g = self.init.lock().unwrap();
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Ensure the initializer is stopped
        if let Some(h) = g.take() {
            let _ = h.join();
        }
        // Wipe the bloom, but mark it "uninited" just in case someone attempts an access
        self.shared.inited.store(false, Ordering::SeqCst);
        self.shared.bloom.free();
    }

    /// Go `Add`: inserts a new trie node hash into the bloom filter.
    pub fn add(&self, hash: &[u8]) {
        if self.shared.closed.load(Ordering::SeqCst) {
            return;
        }
        self.shared.bloom.add(prefix_u64(hash));
    }

    /// Go `Contains`: tests if the bloom filter contains the given hash:
    ///   - false: the bloom definitely does not contain hash
    ///   - true:  the bloom maybe contains hash
    ///
    /// While the bloom is being initialized, any query will return true.
    pub fn contains(&self, hash: &[u8]) -> bool {
        if !self.shared.inited.load(Ordering::SeqCst) {
            // We didn't load all the trie nodes from the previous run of Geth yet. As such, we
            // can't say for sure if a hash is not present for anything. Until the init is
            // done, we're faking "possible presence" for everything.
            return true;
        }
        // Bloom initialized, check the real one
        self.shared.bloom.contains(prefix_u64(hash))
    }

    /// Whether the background initialization finished (test support).
    pub fn is_inited(&self) -> bool {
        self.shared.inited.load(Ordering::SeqCst)
    }
}

impl Drop for SyncBloom {
    fn drop(&mut self) {
        self.close();
    }
}

/// Go `init`: iterates over the database, pushing every trie hash into the bloom filter.
fn init(s: &Shared, database: &dyn Iteratee) {
    // Iterate over the database, but restart every now and again to avoid holding a persistent
    // snapshot since fast sync can push a ton of data concurrently, bloating the disk.
    //
    // Note, this is fine, because everything inserted into leveldb by fast sync is also pushed
    // into the bloom directly, so we're not missing anything when the iterator is swapped out
    // for a new one.
    let mut it = database.new_iterator(&[], &[]);
    let mut swap = Instant::now();
    while it.next() && !s.closed.load(Ordering::SeqCst) {
        // If the database entry is a trie node, add it to the bloom
        let key = it.key();
        if key.len() == 32 {
            s.bloom.add(prefix_u64(key));
        } else if let Some(hash) = is_code_key(key) {
            // If the database entry is a contract code, add it to the bloom
            s.bloom.add(prefix_u64(hash));
        }
        // If enough time elapsed since the last iterator swap, restart
        if swap.elapsed() > Duration::from_secs(8) {
            let key = it.key().to_vec();
            it.release();
            it = database.new_iterator(&[], &key);
            swap = Instant::now();
        }
    }
    it.release();
    // Mark the bloom filter inited and return
    s.inited.store(true, Ordering::SeqCst);
}
