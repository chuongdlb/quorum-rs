//! Port of `core/privatecache`: where the private states keep their trie nodes.

use quorum_common::Hash;
use quorum_ethdb::Database;
use quorum_state::StateDatabase;
use quorum_trie::Config as TrieConfig;
use std::sync::Arc;

/// `privatecache.Provider`
pub trait Provider: Send + Sync {
    fn get_cache(&self) -> Arc<StateDatabase>;
    fn get_cache_with_config(&self) -> Arc<StateDatabase>;
    fn commit(&self, db: &StateDatabase, hash: Hash) -> Result<(), String>;
    fn reference(&self, child: Hash, parent: Hash);
}

/// `NewPrivateCacheProvider`
pub fn new_private_cache_provider(db: Arc<dyn Database>, config: Option<TrieConfig>, cache: Option<Arc<StateDatabase>>, private_cache_enabled: bool) -> Arc<dyn Provider> {
    if private_cache_enabled {
        log::info!("Using UnifiedCacheProvider.");
        Arc::new(UnifiedCacheProvider { cache: cache.expect("the unified cache provider needs the public state cache") })
    } else {
        log::info!("Using SegregatedCacheProvider.");
        Arc::new(SegregatedCacheProvider { db, config })
    }
}

struct SegregatedCacheProvider {
    db: Arc<dyn Database>,
    config: Option<TrieConfig>,
}

impl Provider for SegregatedCacheProvider {
    fn get_cache(&self) -> Arc<StateDatabase> {
        StateDatabase::new(self.db.clone())
    }

    fn get_cache_with_config(&self) -> Arc<StateDatabase> {
        StateDatabase::with_config(self.db.clone(), self.config.as_ref())
    }

    fn commit(&self, db: &StateDatabase, hash: Hash) -> Result<(), String> {
        db.trie_db().commit(hash, false, None).map_err(|e| e.to_string())
    }

    fn reference(&self, _child: Hash, _parent: Hash) {
        // do nothing
    }
}

struct UnifiedCacheProvider {
    cache: Arc<StateDatabase>,
}

impl Provider for UnifiedCacheProvider {
    fn get_cache(&self) -> Arc<StateDatabase> {
        self.cache.clone()
    }

    fn get_cache_with_config(&self) -> Arc<StateDatabase> {
        self.cache.clone()
    }

    fn commit(&self, _db: &StateDatabase, _hash: Hash) -> Result<(), String> {
        // do nothing since the references will handle the actual commit (when the public root
        // is committed)
        Ok(())
    }

    fn reference(&self, child: Hash, parent: Hash) {
        self.cache.trie_db().reference(child, parent);
    }
}
