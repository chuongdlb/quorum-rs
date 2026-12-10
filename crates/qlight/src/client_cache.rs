//! Port of `qlight/client_cache.go`: the qlight client's cache of the private data a server sent
//! with its blocks.

use crate::types::*;
use quorum_common::{base64_to_hash, empty_hash, EncryptedPayloadHash, Hash};
use quorum_ethdb::rawdb::get_private_state_root;
use quorum_ethdb::Database;
use quorum_private::qlightptm::CachingProxyTxManager;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Go `cache.DefaultExpiration` (private/cache): five minutes.
const DEFAULT_EXPIRATION: Duration = Duration::from_secs(5 * 60);

/// The go-cache `Add` semantic (fails if the key exists and has not expired) over a TTL map.
struct PrivateBlockCache {
    items: Mutex<HashMap<String, (String, Instant)>>,
}

impl PrivateBlockCache {
    fn add(&self, key: &str, value: String) -> Result<(), String> {
        let mut g = self.items.lock().unwrap();
        let now = Instant::now();
        if let Some((_, exp)) = g.get(key) {
            if *exp > now {
                return Err(format!("Item {key} already exists"));
            }
        }
        // expired items are dropped when another one is added (go-cache cleans in a janitor)
        g.retain(|_, (_, exp)| *exp > now);
        g.insert(key.to_string(), (value, now + DEFAULT_EXPIRATION));
        Ok(())
    }

    fn get(&self, key: &str) -> Option<String> {
        let g = self.items.lock().unwrap();
        g.get(key).filter(|(_, exp)| *exp > Instant::now()).map(|(v, _)| v.clone())
    }
}

/// Go `clientCache`.
pub struct ClientCache {
    tx_cache: Arc<dyn CacheWithEmpty>,
    private_block_cache: PrivateBlockCache,
    db: Arc<dyn Database>,
}

impl ClientCache {
    /// Go `NewClientCache`: Go asserts that `private.P` is the caching proxy; here the caching
    /// proxy that was installed as `private.P` is passed in.
    pub fn new(db: Arc<dyn Database>, caching_proxy: Arc<CachingProxyTxManager>) -> Arc<ClientCache> {
        ClientCache::new_with_empty(db, caching_proxy)
    }

    /// Go `NewClientCacheWithEmpty`.
    pub fn new_with_empty(db: Arc<dyn Database>, tx_cache: Arc<dyn CacheWithEmpty>) -> Arc<ClientCache> {
        Arc::new(ClientCache { tx_cache, private_block_cache: PrivateBlockCache { items: Mutex::new(HashMap::new()) }, db })
    }
}

impl ClientCache {
    /// Not in Go: the private state root (base64) cached for a block hash, if any (tests).
    pub fn cached_private_state_root(&self, block_hash: &Hash) -> Option<String> {
        self.private_block_cache.get(&block_hash.to_base64())
    }
}

impl PrivateClientCache for ClientCache {
    fn add_private_block(&self, block_private_data: &BlockPrivateData) -> Result<(), String> {
        for pvt_tx in &block_private_data.private_transactions {
            self.tx_cache.cache(&pvt_tx.to_cachable())?;
        }
        if !empty_hash(&block_private_data.private_state_root) {
            return self.private_block_cache.add(&block_private_data.block_hash.to_base64(), block_private_data.private_state_root.to_base64());
        }
        Ok(())
    }

    fn check_and_add_empty_entry(&self, hash: &EncryptedPayloadHash) {
        self.tx_cache.check_and_add_empty_to_cache(hash);
    }
}

impl PrivateStateRootHashValidator for ClientCache {
    fn validate_private_state_root(&self, block_hash: &Hash, public_state_root: &Hash) -> Result<(), String> {
        let db_private_state_root = get_private_state_root(&*self.db, public_state_root);
        let Some(cache_private_state_root_b64) = self.private_block_cache.get(&block_hash.to_base64()) else {
            // this means that we don't have private data for this block or that the server does
            // not have the corresponding private state root (which can happen when caching is
            // enabled on the server side)
            return Ok(());
        };
        let cache_private_state_root = base64_to_hash(&cache_private_state_root_b64).map_err(|_| format!("Invalid encoding for private state root: {cache_private_state_root_b64}"))?;
        if cache_private_state_root.as_bytes() != db_private_state_root.as_bytes() {
            quorum_log::error!("QLight - Private state root hash check failure for block", "hash" => format!("{:#x}", block_hash));
            return Err(format!("Private root hash missmatch for block {:#x}", block_hash));
        }
        quorum_log::info!("QLight - Private state root hash check successful for block", "hash" => format!("{:#x}", block_hash));
        Ok(())
    }
}
