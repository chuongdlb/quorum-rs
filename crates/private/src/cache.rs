//! Port of `private/cache/cache.go` and the `go-cache` behaviour it relies on.

use crate::engine::ExtraMetadata;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DEFAULT_EXPIRATION: Duration = Duration::from_secs(5 * 60);
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Go `PrivateCacheItem`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivateCacheItem {
    /// `None` is a Go nil slice (payload not found), `Some(vec![])` an empty non-nil one
    pub payload: Option<Vec<u8>>,
    pub extra: ExtraMetadata,
}

struct Entry<V> {
    value: V,
    expires: Instant,
}

/// A TTL cache with go-cache semantics (`Set` with the default expiration, `Get` that never
/// returns expired items, `Delete`). Expired items are removed lazily every `CLEANUP_INTERVAL`
/// instead of by a janitor goroutine, so no thread is spawned.
pub struct Cache<V: Clone> {
    inner: Mutex<(HashMap<String, Entry<V>>, Instant)>,
    expiration: Duration,
    cleanup: Duration,
}

impl<V: Clone> Cache<V> {
    /// Go `gocache.New(DefaultExpiration, CleanupInterval)`.
    pub fn new_default() -> Cache<V> {
        Cache::new(DEFAULT_EXPIRATION, CLEANUP_INTERVAL)
    }

    pub fn new(expiration: Duration, cleanup: Duration) -> Cache<V> {
        Cache { inner: Mutex::new((HashMap::new(), Instant::now())), expiration, cleanup }
    }

    fn purge(g: &mut (HashMap<String, Entry<V>>, Instant), cleanup: Duration) {
        let now = Instant::now();
        if now.duration_since(g.1) >= cleanup {
            g.0.retain(|_, e| e.expires > now);
            g.1 = now;
        }
    }

    pub fn set(&self, key: &str, value: V) {
        let mut g = self.inner.lock().unwrap();
        Cache::purge(&mut g, self.cleanup);
        g.0.insert(key.to_string(), Entry { value, expires: Instant::now() + self.expiration });
    }

    pub fn get(&self, key: &str) -> Option<V> {
        let mut g = self.inner.lock().unwrap();
        Cache::purge(&mut g, self.cleanup);
        match g.0.get(key) {
            Some(e) if e.expires > Instant::now() => Some(e.value.clone()),
            _ => None,
        }
    }

    pub fn delete(&self, key: &str) {
        self.inner.lock().unwrap().0.remove(key);
    }
}
