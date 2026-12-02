//! Shared helpers of the tests (Go `snapshot_test.go` and `difflayer_test.go` helpers).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use quorum_common::{Hash, EMPTY_CODE_HASH, U256};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::KeyValueStore;
use quorum_rlp::encode;
use quorum_trie::FastCache;
use quorum_trie::Database as TrieDatabase;

use crate::account::Account;
use crate::difflayer::AGGREGATOR_MEMORY_LIMIT;
use crate::disklayer::DiskLayer;
use crate::snapshot::{Layer, Tree};

static SERIAL: Mutex<()> = Mutex::new(());

/// Serialises the tests touching the process-wide `AGGREGATOR_MEMORY_LIMIT` (a mutable global
/// in Go too). Restores the limit when dropped.
pub struct Serial {
    _guard: MutexGuard<'static, ()>,
    saved: u64,
    saved_ranges: (usize, usize),
}

impl Drop for Serial {
    fn drop(&mut self) {
        AGGREGATOR_MEMORY_LIMIT.store(self.saved, Ordering::SeqCst);
        crate::generate::ACCOUNT_CHECK_RANGE.store(self.saved_ranges.0, Ordering::SeqCst);
        crate::generate::STORAGE_CHECK_RANGE.store(self.saved_ranges.1, Ordering::SeqCst);
    }
}

/// Sets Go `accountCheckRange` and `storageCheckRange` (restored by the `Serial` guard).
pub fn set_check_ranges(account: Option<usize>, storage: Option<usize>) {
    if let Some(a) = account {
        crate::generate::ACCOUNT_CHECK_RANGE.store(a, Ordering::SeqCst);
    }
    if let Some(s) = storage {
        crate::generate::STORAGE_CHECK_RANGE.store(s, Ordering::SeqCst);
    }
}

/// Takes the global test lock keeping the default aggregator limit.
pub fn serial() -> Serial {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    Serial {
        _guard: guard,
        saved: AGGREGATOR_MEMORY_LIMIT.load(Ordering::SeqCst),
        saved_ranges: (
            crate::generate::ACCOUNT_CHECK_RANGE.load(Ordering::SeqCst),
            crate::generate::STORAGE_CHECK_RANGE.load(Ordering::SeqCst),
        ),
    }
}

/// Takes the global test lock and sets `aggregatorMemoryLimit` (restored on drop).
pub fn serial_with_limit(limit: u64) -> Serial {
    let s = serial();
    AGGREGATOR_MEMORY_LIMIT.store(limit, Ordering::SeqCst);
    s
}

/// Sets the aggregator limit for the rest of the test (restored by the `Serial` guard).
pub fn set_limit(limit: u64) {
    AGGREGATOR_MEMORY_LIMIT.store(limit, Ordering::SeqCst);
}

thread_local! {
    static RNG: Cell<u64> = Cell::new(0);
}

/// A xorshift64* generator seeded from the OS per thread (the tests only need unpredictable
/// bytes, not cryptographic ones).
pub fn rand_u64() -> u64 {
    RNG.with(|r| {
        let mut x = r.get();
        if x == 0 {
            let mut seed = [0u8; 8];
            getrandom::fill(&mut seed).expect("os randomness");
            x = u64::from_le_bytes(seed) | 1;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        r.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    })
}

/// A uniform number in `0..n`.
pub fn rand_below(n: u64) -> u64 {
    rand_u64() % n
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).expect("os randomness");
    v
}

pub fn random_hash() -> Hash {
    Hash::from_slice(&random_bytes(32))
}

/// Go `randomAccount`.
pub fn random_account() -> Vec<u8> {
    let root = random_hash();
    let a = Account {
        balance: U256::from(rand_u64() >> 1),
        nonce: rand_u64(),
        root: root.0.to_vec(),
        code_hash: EMPTY_CODE_HASH.0.to_vec(),
    };
    encode(&a)
}

/// Go `common.HexToHash`.
pub fn h(s: &str) -> Hash {
    Hash::from_hex_lossy(s)
}

/// Go `randomAccountSet`.
pub fn random_account_set(hashes: &[&str]) -> HashMap<Hash, Vec<u8>> {
    hashes.iter().map(|x| (h(x), random_account())).collect()
}

/// Go `randomStorageSet`.
pub fn random_storage_set(
    accounts: &[&str],
    hashes: &[&[&str]],
    nil_storage: &[&[&str]],
) -> HashMap<Hash, HashMap<Hash, Vec<u8>>> {
    let mut storages: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::new();
    for (index, account) in accounts.iter().enumerate() {
        let entry = storages.entry(h(account)).or_default();
        if index < hashes.len() {
            for hash in hashes[index] {
                entry.insert(h(hash), random_hash().0.to_vec());
            }
        }
        if index < nil_storage.len() {
            for hash in nil_storage[index] {
                entry.insert(h(hash), Vec::new());
            }
        }
    }
    storages
}

pub fn no_destructs() -> HashSet<Hash> {
    HashSet::new()
}

/// A trie database on top of a throwaway key-value store (Go leaves it nil in the tests).
pub fn dummy_triedb() -> Arc<TrieDatabase> {
    TrieDatabase::new(Arc::new(MemoryDb::new()))
}

/// Go `&diskLayer{diskdb: db, root: root, cache: fastcache.New(1024 * 500)}`.
pub fn disk_layer(db: Arc<dyn KeyValueStore>, root: Hash, gen_marker: Option<Vec<u8>>) -> Arc<DiskLayer> {
    Arc::new(DiskLayer::new(db, dummy_triedb(), Arc::new(FastCache::new(1024 * 500)), root, gen_marker))
}

/// Go `emptyLayer`.
pub fn empty_layer() -> Arc<DiskLayer> {
    Arc::new(DiskLayer::new(
        Arc::new(MemoryDb::new()),
        dummy_triedb(),
        Arc::new(FastCache::new(500 * 1024)),
        Hash::ZERO,
        None,
    ))
}

/// Go `&Tree{layers: map[common.Hash]snapshot{base.root: base}}`.
pub fn tree_with_base(base: Arc<DiskLayer>) -> Tree {
    let db = base.diskdb.clone();
    Tree::from_layers(db, dummy_triedb(), vec![Layer::Disk(base)])
}

/// A tree on top of a fresh in-memory disk layer with the given root.
pub fn mem_tree(root: Hash) -> Tree {
    tree_with_base(disk_layer(Arc::new(MemoryDb::new()), root, None))
}

pub fn diff_of(tree: &Tree, root: &Hash) -> Arc<crate::difflayer::DiffLayer> {
    match tree.snapshot_layer(root) {
        Some(Layer::Diff(d)) => d,
        _ => panic!("not a diff layer: {root:?}"),
    }
}
