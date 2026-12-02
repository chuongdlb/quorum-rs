//! A small O(1) LRU cache standing in for hashicorp's `lru.ARCCache` (the Go engine keeps
//! 128 snapshots and 4096 signatures in ARC caches). Only the eviction order differs from
//! ARC; the cached values are pure functions of their keys, so results are unaffected.

use std::collections::HashMap;
use std::hash::Hash;

const NIL: usize = usize::MAX;

struct Node<K, V> {
    key: K,
    value: V,
    prev: usize,
    next: usize,
}

pub struct Lru<K: Hash + Eq + Clone, V> {
    cap: usize,
    map: HashMap<K, usize>,
    nodes: Vec<Node<K, V>>,
    head: usize, // most recently used
    tail: usize, // least recently used
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    pub fn new(cap: usize) -> Lru<K, V> {
        assert!(cap > 0, "must provide a positive size");
        Lru { cap, map: HashMap::new(), nodes: Vec::new(), head: NIL, tail: NIL }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    fn unlink(&mut self, i: usize) {
        let (p, n) = (self.nodes[i].prev, self.nodes[i].next);
        if p != NIL {
            self.nodes[p].next = n;
        } else {
            self.head = n;
        }
        if n != NIL {
            self.nodes[n].prev = p;
        } else {
            self.tail = p;
        }
    }

    fn push_front(&mut self, i: usize) {
        self.nodes[i].prev = NIL;
        self.nodes[i].next = self.head;
        if self.head != NIL {
            self.nodes[self.head].prev = i;
        }
        self.head = i;
        if self.tail == NIL {
            self.tail = i;
        }
    }

    /// Looks up a key, marking it most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let i = *self.map.get(key)?;
        self.unlink(i);
        self.push_front(i);
        Some(&self.nodes[i].value)
    }

    /// Adds or updates a value, evicting the least recently used entry when full.
    pub fn add(&mut self, key: K, value: V) {
        if let Some(&i) = self.map.get(&key) {
            self.nodes[i].value = value;
            self.unlink(i);
            self.push_front(i);
            return;
        }
        if self.map.len() >= self.cap {
            let t = self.tail;
            self.unlink(t);
            let old = self.nodes[t].key.clone();
            self.map.remove(&old);
            self.nodes[t] = Node { key: key.clone(), value, prev: NIL, next: NIL };
            self.map.insert(key, t);
            self.push_front(t);
        } else {
            self.nodes.push(Node { key: key.clone(), value, prev: NIL, next: NIL });
            let i = self.nodes.len() - 1;
            self.map.insert(key, i);
            self.push_front(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used() {
        let mut c = Lru::new(2);
        c.add(1, "a");
        c.add(2, "b");
        assert_eq!(c.get(&1), Some(&"a")); // 1 is now the most recent
        c.add(3, "c"); // evicts 2
        assert_eq!(c.get(&2), None);
        assert_eq!(c.get(&1), Some(&"a"));
        assert_eq!(c.get(&3), Some(&"c"));
        c.add(1, "z");
        assert_eq!(c.get(&1), Some(&"z"));
        assert_eq!(c.len(), 2);
    }
}
