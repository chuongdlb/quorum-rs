//! A small thread-safe LRU cache (`github.com/hashicorp/golang-lru` `Cache`).

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::Mutex;

struct Inner<K, V> {
    cap: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
    order: BTreeMap<u64, K>,
}

/// Fixed-size LRU cache. Values are cloned on read (use `Arc` for big ones).
pub struct Lru<K, V> {
    inner: Mutex<Inner<K, V>>,
}

impl<K: Hash + Eq + Clone, V: Clone> Lru<K, V> {
    /// `lru.New(size)`
    pub fn new(cap: usize) -> Lru<K, V> {
        Lru { inner: Mutex::new(Inner { cap: cap.max(1), tick: 0, map: HashMap::new(), order: BTreeMap::new() }) }
    }

    /// `Get`: marks the entry as recently used.
    pub fn get(&self, k: &K) -> Option<V> {
        let mut g = self.inner.lock().unwrap();
        let g = &mut *g;
        g.tick += 1;
        let tick = g.tick;
        let e = g.map.get_mut(k)?;
        g.order.remove(&e.1);
        e.1 = tick;
        g.order.insert(tick, k.clone());
        Some(e.0.clone())
    }

    /// `Peek`: no recency update.
    pub fn peek(&self, k: &K) -> Option<V> {
        self.inner.lock().unwrap().map.get(k).map(|e| e.0.clone())
    }

    /// `Contains`: no recency update.
    pub fn contains(&self, k: &K) -> bool {
        self.inner.lock().unwrap().map.contains_key(k)
    }

    /// `Add`: returns whether an eviction occurred.
    pub fn add(&self, k: K, v: V) -> bool {
        let mut g = self.inner.lock().unwrap();
        let g = &mut *g;
        g.tick += 1;
        let tick = g.tick;
        if let Some(old) = g.map.insert(k.clone(), (v, tick)) {
            g.order.remove(&old.1);
        }
        g.order.insert(tick, k);
        if g.map.len() > g.cap {
            if let Some((&t, _)) = g.order.iter().next() {
                let key = g.order.remove(&t).unwrap();
                g.map.remove(&key);
                return true;
            }
        }
        false
    }

    /// `Remove`
    pub fn remove(&self, k: &K) {
        let mut g = self.inner.lock().unwrap();
        if let Some(e) = g.map.remove(k) {
            g.order.remove(&e.1);
        }
    }

    /// `Purge`
    pub fn purge(&self) {
        let mut g = self.inner.lock().unwrap();
        g.map.clear();
        g.order.clear();
    }

    /// `Len`
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `Keys`: oldest to newest.
    pub fn keys(&self) -> Vec<K> {
        self.inner.lock().unwrap().order.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used() {
        let c: Lru<u32, u32> = Lru::new(2);
        c.add(1, 1);
        c.add(2, 2);
        assert_eq!(c.get(&1), Some(1));
        assert!(c.add(3, 3));
        assert!(!c.contains(&2));
        assert!(c.contains(&1) && c.contains(&3));
        c.purge();
        assert_eq!(c.len(), 0);
    }
}
