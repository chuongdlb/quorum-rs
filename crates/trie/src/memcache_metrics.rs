//! The `trie/memcache/*` metrics of Go `trie/database.go` (package variables there, registered when the
//! package is initialised; no-ops unless metrics are enabled, as in Go).

use std::sync::{Arc, OnceLock};

use quorum_metrics::{new_registered_meter, new_registered_resetting_timer, Meter, ResettingTimer};

pub(crate) struct Memcache {
    pub clean_hit: Arc<dyn Meter>,
    pub clean_miss: Arc<dyn Meter>,
    pub clean_read: Arc<dyn Meter>,
    pub clean_write: Arc<dyn Meter>,
    pub dirty_hit: Arc<dyn Meter>,
    pub dirty_miss: Arc<dyn Meter>,
    pub dirty_read: Arc<dyn Meter>,
    pub dirty_write: Arc<dyn Meter>,
    pub flush_time: Arc<dyn ResettingTimer>,
    pub flush_nodes: Arc<dyn Meter>,
    pub flush_size: Arc<dyn Meter>,
    pub gc_time: Arc<dyn ResettingTimer>,
    pub gc_nodes: Arc<dyn Meter>,
    pub gc_size: Arc<dyn Meter>,
    pub commit_time: Arc<dyn ResettingTimer>,
    pub commit_nodes: Arc<dyn Meter>,
    pub commit_size: Arc<dyn Meter>,
}

/// The process-wide metrics, registered on first use.
pub(crate) fn memcache() -> &'static Memcache {
    static M: OnceLock<Memcache> = OnceLock::new();
    M.get_or_init(|| Memcache {
        clean_hit: new_registered_meter("trie/memcache/clean/hit", None),
        clean_miss: new_registered_meter("trie/memcache/clean/miss", None),
        clean_read: new_registered_meter("trie/memcache/clean/read", None),
        clean_write: new_registered_meter("trie/memcache/clean/write", None),
        dirty_hit: new_registered_meter("trie/memcache/dirty/hit", None),
        dirty_miss: new_registered_meter("trie/memcache/dirty/miss", None),
        dirty_read: new_registered_meter("trie/memcache/dirty/read", None),
        dirty_write: new_registered_meter("trie/memcache/dirty/write", None),
        flush_time: new_registered_resetting_timer("trie/memcache/flush/time", None),
        flush_nodes: new_registered_meter("trie/memcache/flush/nodes", None),
        flush_size: new_registered_meter("trie/memcache/flush/size", None),
        gc_time: new_registered_resetting_timer("trie/memcache/gc/time", None),
        gc_nodes: new_registered_meter("trie/memcache/gc/nodes", None),
        gc_size: new_registered_meter("trie/memcache/gc/size", None),
        commit_time: new_registered_resetting_timer("trie/memcache/commit/time", None),
        commit_nodes: new_registered_meter("trie/memcache/commit/nodes", None),
        commit_size: new_registered_meter("trie/memcache/commit/size", None),
    })
}
