//! The meters of the Go snapshot package (`state/snapshot/...`). There is no metrics registry
//! in the workspace yet, so they are plain atomic counters that a registry (or a test) can
//! read; the places that mark them are the ones of the Go code.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

/// A monotonically increasing count (Go `metrics.Meter`, `Counter`).
pub struct Meter(AtomicI64);

impl Meter {
    pub const fn new() -> Meter {
        Meter(AtomicI64::new(0))
    }
    pub fn mark(&self, n: i64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }
    pub fn inc(&self, n: i64) {
        self.mark(n)
    }
    pub fn count(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Default for Meter {
    fn default() -> Self {
        Meter::new()
    }
}

/// Go `metrics.GaugeFloat64`.
pub struct GaugeFloat(AtomicU64);

impl GaugeFloat {
    pub const fn new() -> GaugeFloat {
        GaugeFloat(AtomicU64::new(0))
    }
    pub fn update(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    pub fn value(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

impl Default for GaugeFloat {
    fn default() -> Self {
        GaugeFloat::new()
    }
}

macro_rules! meters {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {
        $( $(#[$m])* pub static $name: Meter = Meter::new(); )*
    };
}

meters! {
    CLEAN_ACCOUNT_HIT, CLEAN_ACCOUNT_MISS, CLEAN_ACCOUNT_INEX, CLEAN_ACCOUNT_READ, CLEAN_ACCOUNT_WRITE,
    CLEAN_STORAGE_HIT, CLEAN_STORAGE_MISS, CLEAN_STORAGE_INEX, CLEAN_STORAGE_READ, CLEAN_STORAGE_WRITE,
    DIRTY_ACCOUNT_HIT, DIRTY_ACCOUNT_MISS, DIRTY_ACCOUNT_INEX, DIRTY_ACCOUNT_READ, DIRTY_ACCOUNT_WRITE,
    DIRTY_STORAGE_HIT, DIRTY_STORAGE_MISS, DIRTY_STORAGE_INEX, DIRTY_STORAGE_READ, DIRTY_STORAGE_WRITE,
    /// Sum of the depths of the dirty account hits (Go histogram `dirty/account/hit/depth`).
    DIRTY_ACCOUNT_HIT_DEPTH, DIRTY_STORAGE_HIT_DEPTH,
    FLUSH_ACCOUNT_ITEM, FLUSH_ACCOUNT_SIZE, FLUSH_STORAGE_ITEM, FLUSH_STORAGE_SIZE,
    BLOOM_ACCOUNT_TRUE_HIT, BLOOM_ACCOUNT_FALSE_HIT, BLOOM_ACCOUNT_MISS,
    BLOOM_STORAGE_TRUE_HIT, BLOOM_STORAGE_FALSE_HIT, BLOOM_STORAGE_MISS,
    /// Total nanoseconds spent in bloom (re)indexing (Go resetting timer `bloom/index`).
    BLOOM_INDEX_NANOS,
    GENERATED_ACCOUNT, RECOVERED_ACCOUNT, WIPED_ACCOUNT, MISSALL_ACCOUNT,
    GENERATED_STORAGE, RECOVERED_STORAGE, WIPED_STORAGE, MISSALL_STORAGE,
    SUCCESSFUL_RANGE_PROOF, FAILED_RANGE_PROOF,
    ACCOUNT_PROVE_NANOS, ACCOUNT_TRIE_READ_NANOS, ACCOUNT_SNAP_READ_NANOS, ACCOUNT_WRITE_NANOS,
    STORAGE_PROVE_NANOS, STORAGE_TRIE_READ_NANOS, STORAGE_SNAP_READ_NANOS, STORAGE_WRITE_NANOS,
}

/// Go `snapshotBloomErrorGauge` (`state/snapshot/bloom/error`).
pub static BLOOM_ERROR: GaugeFloat = GaugeFloat::new();
