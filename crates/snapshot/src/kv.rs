//! Adapter from a full `ethdb.Database` (key-value store plus freezer) to the `KeyValueStore`
//! the snapshot tree is built on (Go passes the `ethdb.Database` where a `KeyValueStore` is
//! expected, since the interface is a subset).

use std::sync::Arc;

use quorum_ethdb::{
    Batch, Batcher, Closer, Compacter, Database, DbIterator, Iteratee, KeyValueReader, KeyValueWriter, Result, Stater,
};

/// Adapts a full `ethdb.Database` to a `KeyValueStore`.
pub struct KvAdapter(pub Arc<dyn Database>);

impl KeyValueReader for KvAdapter {
    fn has(&self, key: &[u8]) -> Result<bool> {
        self.0.has(key)
    }
    fn get(&self, key: &[u8]) -> Result<Vec<u8>> {
        self.0.get(key)
    }
}

impl KeyValueWriter for KvAdapter {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.0.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> Result<()> {
        self.0.delete(key)
    }
}

impl Batcher for KvAdapter {
    fn new_batch(&self) -> Box<dyn Batch> {
        self.0.new_batch()
    }
}

impl Iteratee for KvAdapter {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        self.0.new_iterator(prefix, start)
    }
}

impl Stater for KvAdapter {
    fn stat(&self, property: &str) -> Result<String> {
        self.0.stat(property)
    }
}

impl Compacter for KvAdapter {
    fn compact(&self, start: &[u8], limit: &[u8]) -> Result<()> {
        self.0.compact(start, limit)
    }
}

impl Closer for KvAdapter {
    fn close(&self) -> Result<()> {
        self.0.close()
    }
}
