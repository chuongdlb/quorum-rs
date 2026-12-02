//! Port of `ethdb/memorydb`: an ephemeral in-memory key-value store.
//!
//! Iteration order and error texts match Go: keys are iterated in binary-alphabetical
//! order, `get` of a missing key fails with `"not found"` and any use after `close`
//! fails with `"database closed"`.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, Mutex, RwLock};

use crate::batch::{Batch, Batcher};
use crate::database::{Closer, Compacter, KeyValueReader, KeyValueWriter, Stater};
use crate::error::{Error, Result};
use crate::iterator::{DbIterator, Iteratee};

const ERR_CLOSED: &str = "database closed";
const ERR_NOT_FOUND: &str = "not found";

/// A fast non-cryptographic hasher (keys are mostly 32 byte hashes): a Go map is a hash map as
/// well, and iteration sorts the keys at iterator creation like Go's `memorydb`.
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0x9e3779b97f4a7c15;
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 32;
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut b = [0u8; 8];
            b[..rem.len()].copy_from_slice(rem);
            h = (h ^ u64::from_le_bytes(b) ^ ((rem.len() as u64) << 56)).wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 32;
        }
        self.0 = h.wrapping_mul(0xc4ceb9fe1a85ec53);
    }
    fn write_u8(&mut self, _: u8) {}
    fn write_usize(&mut self, _: usize) {}
}

type Map = HashMap<Box<[u8]>, Arc<[u8]>, BuildHasherDefault<KeyHasher>>;

/// Go `memorydb.Database`. Cloning yields another handle to the same store.
#[derive(Clone, Default)]
pub struct MemoryDb {
    db: Arc<RwLock<Option<Map>>>,
}

impl MemoryDb {
    /// Go `memorydb.New`.
    pub fn new() -> MemoryDb {
        MemoryDb { db: Arc::new(RwLock::new(Some(Map::default()))) }
    }

    /// Go `memorydb.NewWithCap`.
    pub fn with_cap(size: usize) -> MemoryDb {
        MemoryDb { db: Arc::new(RwLock::new(Some(Map::with_capacity_and_hasher(size, Default::default())))) }
    }

    /// Go `Database.Len`: the number of items stored (0 once closed).
    pub fn len(&self) -> usize {
        self.db.read().unwrap().as_ref().map_or(0, |m| m.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl KeyValueReader for MemoryDb {
    fn has(&self, key: &[u8]) -> Result<bool> {
        match &*self.db.read().unwrap() {
            None => Err(Error::Closed(ERR_CLOSED)),
            Some(m) => Ok(m.contains_key(key)),
        }
    }

    fn get(&self, key: &[u8]) -> Result<Vec<u8>> {
        match &*self.db.read().unwrap() {
            None => Err(Error::Closed(ERR_CLOSED)),
            Some(m) => m.get(key).map(|v| v.to_vec()).ok_or(Error::NotFound(ERR_NOT_FOUND)),
        }
    }
}

impl KeyValueWriter for MemoryDb {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        match &mut *self.db.write().unwrap() {
            None => Err(Error::Closed(ERR_CLOSED)),
            Some(m) => {
                m.insert(key.into(), Arc::from(value));
                Ok(())
            }
        }
    }

    fn delete(&self, key: &[u8]) -> Result<()> {
        match &mut *self.db.write().unwrap() {
            None => Err(Error::Closed(ERR_CLOSED)),
            Some(m) => {
                m.remove(key);
                Ok(())
            }
        }
    }
}

impl Closer for MemoryDb {
    fn close(&self) -> Result<()> {
        *self.db.write().unwrap() = None;
        Ok(())
    }
}

impl Stater for MemoryDb {
    fn stat(&self, _property: &str) -> Result<String> {
        Err(Error::other("unknown property"))
    }
}

impl Compacter for MemoryDb {
    fn compact(&self, _start: &[u8], _limit: &[u8]) -> Result<()> {
        Ok(())
    }
}

impl Batcher for MemoryDb {
    fn new_batch(&self) -> Box<dyn Batch> {
        Box::new(MemBatch { db: self.clone(), inner: Mutex::new(BatchInner::default()) })
    }
}

impl Iteratee for MemoryDb {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        // The initial key is prefix+start, only keys with the prefix are returned.
        let mut st = Vec::with_capacity(prefix.len() + start.len());
        st.extend_from_slice(prefix);
        st.extend_from_slice(start);
        let mut items: Vec<(Vec<u8>, Arc<[u8]>)> = Vec::new();
        if let Some(m) = &*self.db.read().unwrap() {
            for (k, v) in m.iter() {
                if k.starts_with(prefix) && k[..] >= st[..] {
                    items.push((k.to_vec(), v.clone()));
                }
            }
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        Box::new(MemIterator { items, pos: 0, inited: false })
    }
}

struct MemIterator {
    items: Vec<(Vec<u8>, Arc<[u8]>)>,
    pos: usize,
    inited: bool,
}

impl DbIterator for MemIterator {
    fn next(&mut self) -> bool {
        if !self.inited {
            self.inited = true;
            return self.pos < self.items.len();
        }
        if self.pos < self.items.len() {
            self.pos += 1;
        }
        self.pos < self.items.len()
    }

    fn error(&self) -> Result<()> {
        Ok(())
    }

    fn key(&self) -> &[u8] {
        self.items.get(self.pos).map_or(&[], |(k, _)| k)
    }

    fn value(&self) -> &[u8] {
        self.items.get(self.pos).map_or(&[], |(_, v)| v)
    }

    fn release(&mut self) {
        self.items = Vec::new();
        self.pos = 0;
    }
}

#[derive(Default)]
struct BatchInner {
    writes: Vec<(Vec<u8>, Vec<u8>, bool)>,
    size: usize,
}

struct MemBatch {
    db: MemoryDb,
    inner: Mutex<BatchInner>,
}

impl KeyValueWriter for MemBatch {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut b = self.inner.lock().unwrap();
        b.writes.push((key.to_vec(), value.to_vec(), false));
        b.size += value.len();
        Ok(())
    }

    fn delete(&self, key: &[u8]) -> Result<()> {
        let mut b = self.inner.lock().unwrap();
        b.writes.push((key.to_vec(), Vec::new(), true));
        b.size += key.len();
        Ok(())
    }
}

impl Batch for MemBatch {
    fn value_size(&self) -> usize {
        self.inner.lock().unwrap().size
    }

    fn write(&self) -> Result<()> {
        let b = self.inner.lock().unwrap();
        let mut guard = self.db.db.write().unwrap();
        // Go would panic writing to a closed database; surface an error instead.
        let m = guard.as_mut().ok_or(Error::Closed(ERR_CLOSED))?;
        for (k, v, del) in &b.writes {
            if *del {
                m.remove(&k[..]);
            } else {
                m.insert(k[..].into(), Arc::from(&v[..]));
            }
        }
        Ok(())
    }

    fn reset(&self) {
        let mut b = self.inner.lock().unwrap();
        b.writes.clear();
        b.size = 0;
    }

    fn replay(&self, w: &dyn KeyValueWriter) -> Result<()> {
        let b = self.inner.lock().unwrap();
        for (k, v, del) in &b.writes {
            if *del {
                w.delete(k)?;
            } else {
                w.put(k, v)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbtest;

    #[test]
    fn database_suite() {
        dbtest::test_database_suite(|| Box::new(MemoryDb::new()));
    }

    #[test]
    fn closed_and_not_found_errors() {
        let db = MemoryDb::new();
        assert_eq!(db.get(b"x").unwrap_err().to_string(), "not found");
        db.close().unwrap();
        assert_eq!(db.get(b"x").unwrap_err().to_string(), "database closed");
        assert_eq!(db.stat("x").unwrap_err().to_string(), "unknown property");
    }
}
