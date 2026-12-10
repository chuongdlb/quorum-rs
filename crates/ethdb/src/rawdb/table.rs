//! Port of `core/rawdb/table.go`: a database wrapper that prefixes all keys.

use std::sync::Arc;

use crate::error::Result;
use crate::{
    AncientReader, AncientWriter, Batch, Batcher, Closer, Compacter, Database, DbIterator, Iteratee,
    KeyValueReader, KeyValueWriter, Stater,
};

/// Go `table`: a wrapper around a database that prefixes each key access with a pre-configured
/// string.
pub struct Table {
    db: Arc<dyn Database>,
    prefix: Vec<u8>,
}

/// Go `NewTable`: returns a database object that prefixes all keys with a given string.
pub fn new_table(db: Arc<dyn Database>, prefix: &str) -> Table {
    Table { db, prefix: prefix.as_bytes().to_vec() }
}

impl Table {
    fn key(&self, key: &[u8]) -> Vec<u8> {
        let mut k = Vec::with_capacity(self.prefix.len() + key.len());
        k.extend_from_slice(&self.prefix);
        k.extend_from_slice(key);
        k
    }
}

impl Closer for Table {
    /// Go `table.Close`: a no-op, the wrapped database is not closed.
    fn close(&self) -> Result<()> {
        Ok(())
    }
}

impl KeyValueReader for Table {
    fn has(&self, key: &[u8]) -> Result<bool> {
        self.db.has(&self.key(key))
    }
    fn get(&self, key: &[u8]) -> Result<Vec<u8>> {
        self.db.get(&self.key(key))
    }
}

impl KeyValueWriter for Table {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.db.put(&self.key(key), value)
    }
    fn delete(&self, key: &[u8]) -> Result<()> {
        self.db.delete(&self.key(key))
    }
}

impl AncientReader for Table {
    fn has_ancient(&self, kind: &str, number: u64) -> Result<bool> {
        self.db.has_ancient(kind, number)
    }
    fn ancient(&self, kind: &str, number: u64) -> Result<Vec<u8>> {
        self.db.ancient(kind, number)
    }
    fn ancients(&self) -> Result<u64> {
        self.db.ancients()
    }
    fn ancient_size(&self, kind: &str) -> Result<u64> {
        self.db.ancient_size(kind)
    }
}

impl AncientWriter for Table {
    fn append_ancient(&self, number: u64, hash: &[u8], header: &[u8], body: &[u8], receipt: &[u8], td: &[u8]) -> Result<()> {
        self.db.append_ancient(number, hash, header, body, receipt, td)
    }
    fn truncate_ancients(&self, n: u64) -> Result<()> {
        self.db.truncate_ancients(n)
    }
    fn sync(&self) -> Result<()> {
        self.db.sync()
    }
}

impl Stater for Table {
    fn stat(&self, property: &str) -> Result<String> {
        self.db.stat(property)
    }
}

impl Compacter for Table {
    /// Go `table.Compact`: an empty (nil) `start` is the table prefix, an empty (nil)
    /// `limit` is the first key after the table prefix range.
    fn compact(&self, start: &[u8], limit: &[u8]) -> Result<()> {
        let start: Vec<u8> = if start.is_empty() { self.prefix.clone() } else { start.to_vec() };
        let limit: Vec<u8> = if limit.is_empty() {
            let mut limit = self.prefix.clone();
            let mut i = limit.len();
            while i > 0 {
                i -= 1;
                limit[i] = limit[i].wrapping_add(1);
                if limit[i] > 0 {
                    break;
                }
                if i == 0 {
                    // every byte wrapped around: unbounded (Go sets limit = nil)
                    limit.clear();
                }
            }
            limit
        } else {
            limit.to_vec()
        };
        self.db.compact(&start, &limit)
    }
}

impl Iteratee for Table {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        let inner_prefix = self.key(prefix);
        let iter = self.db.new_iterator(&inner_prefix, start);
        Box::new(TableIterator { iter, prefix_len: self.prefix.len() })
    }
}

impl Batcher for Table {
    fn new_batch(&self) -> Box<dyn Batch> {
        Box::new(TableBatch { batch: self.db.new_batch(), prefix: self.prefix.clone() })
    }
}

struct TableBatch {
    batch: Box<dyn Batch>,
    prefix: Vec<u8>,
}

impl TableBatch {
    fn key(&self, key: &[u8]) -> Vec<u8> {
        let mut k = Vec::with_capacity(self.prefix.len() + key.len());
        k.extend_from_slice(&self.prefix);
        k.extend_from_slice(key);
        k
    }
}

impl KeyValueWriter for TableBatch {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.batch.put(&self.key(key), value)
    }
    fn delete(&self, key: &[u8]) -> Result<()> {
        self.batch.delete(&self.key(key))
    }
}

struct TableReplayer<'a> {
    w: &'a dyn KeyValueWriter,
    prefix_len: usize,
}

impl KeyValueWriter for TableReplayer<'_> {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.w.put(&key[self.prefix_len..], value)
    }
    fn delete(&self, key: &[u8]) -> Result<()> {
        self.w.delete(&key[self.prefix_len..])
    }
}

impl Batch for TableBatch {
    fn value_size(&self) -> usize {
        self.batch.value_size()
    }
    fn write(&self) -> Result<()> {
        self.batch.write()
    }
    fn reset(&self) {
        self.batch.reset()
    }
    fn replay(&self, w: &dyn KeyValueWriter) -> Result<()> {
        self.batch.replay(&TableReplayer { w, prefix_len: self.prefix.len() })
    }
}

struct TableIterator {
    iter: Box<dyn DbIterator>,
    prefix_len: usize,
}

impl DbIterator for TableIterator {
    fn next(&mut self) -> bool {
        self.iter.next()
    }
    fn error(&self) -> Result<()> {
        self.iter.error()
    }
    fn key(&self) -> &[u8] {
        let key = self.iter.key();
        if key.is_empty() {
            return key;
        }
        &key[self.prefix_len..]
    }
    fn value(&self) -> &[u8] {
        self.iter.value()
    }
    fn release(&mut self) {
        self.iter.release()
    }
}
