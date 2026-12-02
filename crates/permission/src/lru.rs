//! The LRU cache of `github.com/hashicorp/golang-lru` (`Cache` over `simplelru.LRU`) as far as
//! the permission caches use it: `Add` (an existing key is updated and moved to the front),
//! `Get` (moves to the front), `Keys` (oldest to newest) and the eviction callback of
//! `NewWithEvict` (here the return value of [`Lru::add`]).
//!
//! The order matters: the lists the `quorumPermission_*` API returns are the keys from the
//! oldest to the newest use, and a `Get` while walking the keys keeps that order.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Mutex;

struct Inner<K, V> {
    size: usize,
    /// front = most recently used, back = oldest
    order: VecDeque<K>,
    items: HashMap<K, V>,
}

pub struct Lru<K, V> {
    inner: Mutex<Inner<K, V>>,
}

impl<K: Hash + Eq + Clone, V: Clone> Lru<K, V> {
    /// `lru.NewWithEvict(size, ..)`. Go fails for a size of 0 or less (and the caches built on it
    /// panic on first use); here such a cache holds a single entry.
    pub fn new(size: usize) -> Lru<K, V> {
        Lru { inner: Mutex::new(Inner { size: size.max(1), order: VecDeque::new(), items: HashMap::new() }) }
    }

    fn touch(inner: &mut Inner<K, V>, k: &K) {
        if let Some(pos) = inner.order.iter().position(|x| x == k) {
            let key = inner.order.remove(pos).unwrap();
            inner.order.push_front(key);
        }
    }

    /// `Add`: returns true if an entry was evicted.
    pub fn add(&self, k: K, v: V) -> bool {
        let mut g = self.inner.lock().unwrap();
        if g.items.contains_key(&k) {
            Self::touch(&mut g, &k);
            g.items.insert(k, v);
            return false;
        }
        g.order.push_front(k.clone());
        g.items.insert(k, v);
        if g.order.len() > g.size {
            if let Some(old) = g.order.pop_back() {
                g.items.remove(&old);
            }
            return true;
        }
        false
    }

    /// `Get`
    pub fn get(&self, k: &K) -> Option<V> {
        let mut g = self.inner.lock().unwrap();
        if !g.items.contains_key(k) {
            return None;
        }
        Self::touch(&mut g, k);
        g.items.get(k).cloned()
    }

    /// `Keys`: from the oldest to the newest.
    pub fn keys(&self) -> Vec<K> {
        let g = self.inner.lock().unwrap();
        g.order.iter().rev().cloned().collect()
    }

    /// `Len`
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_and_order_follow_golang_lru() {
        let c: Lru<u32, u32> = Lru::new(3);
        assert!(!c.add(1, 10));
        assert!(!c.add(2, 20));
        assert!(!c.add(3, 30));
        assert_eq!(c.keys(), vec![1, 2, 3]);
        // Get moves to the front
        assert_eq!(c.get(&1), Some(10));
        assert_eq!(c.keys(), vec![2, 3, 1]);
        // Add of an existing key updates and moves to the front without eviction
        assert!(!c.add(2, 21));
        assert_eq!(c.keys(), vec![3, 1, 2]);
        assert_eq!(c.get(&2), Some(21));
        // a new key evicts the oldest
        assert!(c.add(4, 40));
        assert_eq!(c.keys(), vec![1, 2, 4]);
        assert_eq!(c.get(&3), None);
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn walking_the_keys_with_get_keeps_the_order() {
        let c: Lru<u32, u32> = Lru::new(4);
        for i in 0..4 {
            c.add(i, i);
        }
        for k in c.keys() {
            c.get(&k);
        }
        assert_eq!(c.keys(), vec![0, 1, 2, 3]);
    }
}
