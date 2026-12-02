//! Ports of the Go `trie/*_test.go` files plus fixture and differential tests.
//!
//! These live inside the crate (not under `tests/`) because several Go tests poke at
//! package-private state (`db.dirties`, `decodeNode`, `hexToCompactInPlace`, ...).
#![allow(dead_code)]

#[path = "../../tests/common/gorand.rs"]
pub(crate) mod gorand;

mod database_test;
mod differential;
mod encoding_test;
mod ethtests;
mod iterator_test;
mod node_test;
mod proof_test;
mod secure_trie_test;
mod stacktrie_test;
mod sync_test;
mod trie_test;

use std::sync::{Arc, Mutex};

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{
    Batch, Batcher, Closer, Compacter, DbIterator, Iteratee, KeyValueReader, KeyValueStore, KeyValueWriter,
    Stater,
};
use tiny_keccak::{Hasher as _, Keccak};

use crate::database::Database;
use crate::trie::Trie;

pub(crate) fn mem_db() -> Arc<Database> {
    Database::new(Arc::new(MemoryDb::new()))
}

/// Go `newEmpty`.
pub(crate) fn new_empty() -> Trie {
    Trie::new(Hash::ZERO, mem_db()).unwrap()
}

pub(crate) fn hash_hex(s: &str) -> Hash {
    let b = hex::decode(s.trim_start_matches("0x")).unwrap();
    let mut h = [0u8; 32];
    h[32 - b.len()..].copy_from_slice(&b);
    Hash(h)
}

pub(crate) fn update_string(t: &mut Trie, k: &str, v: &str) {
    t.update(k.as_bytes(), v.as_bytes());
}

pub(crate) fn delete_string(t: &mut Trie, k: &str) {
    t.delete_key(k.as_bytes());
}

pub(crate) fn get_string(t: &mut Trie, k: &str) -> Option<Vec<u8>> {
    t.get(k.as_bytes())
}

pub(crate) fn keccak(data: &[u8]) -> Vec<u8> {
    quorum_common::keccak256(data).0.to_vec()
}

/// Go `makeAccounts`.
pub(crate) fn make_accounts(size: usize) -> (Vec<[u8; 20]>, Vec<Vec<u8>>) {
    // Make the random benchmark deterministic
    let mut random = gorand::Rand::new(0);
    let mut addresses = vec![[0u8; 20]; size];
    for a in addresses.iter_mut() {
        let data = random.bytes(20);
        a.copy_from_slice(&data);
    }
    let mut accounts = Vec::with_capacity(size);
    for _ in 0..size {
        let nonce = random.int63() as u64;
        let root = crate::EMPTY_ROOT;
        let code = quorum_common::keccak256(&[]);
        let num_bytes = random.uint32() % 33; // [0, 32] bytes
        let balance_bytes = random.bytes(num_bytes as usize);
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            quorum_rlp::append_uint64(o, nonce);
            let skip = balance_bytes.iter().take_while(|b| **b == 0).count();
            let b = &balance_bytes[skip..];
            if b.len() == 1 && b[0] < 0x80 {
                o.push(b[0]);
            } else {
                quorum_rlp::append_bytes(o, b);
            }
            quorum_rlp::append_bytes(o, &root.0);
            quorum_rlp::append_bytes(o, &code.0);
        });
        accounts.push(out);
    }
    (addresses, accounts)
}

/// Go `spongeDb`: a dummy db backend which accumulates writes in a sponge.
pub(crate) struct SpongeDb {
    pub sponge: Mutex<Keccak>,
    pub id: String,
    pub journal: Mutex<Vec<String>>,
}

impl SpongeDb {
    pub fn new(id: &str) -> Arc<SpongeDb> {
        Arc::new(SpongeDb { sponge: Mutex::new(Keccak::v256()), id: id.to_string(), journal: Mutex::new(vec![]) })
    }

    pub fn sum(&self) -> Vec<u8> {
        let s = self.sponge.lock().unwrap().clone();
        let mut out = [0u8; 32];
        s.finalize(&mut out);
        out.to_vec()
    }

    fn put_inner(&self, key: &[u8], value: &[u8]) {
        let valbrief = &value[..value.len().min(8)];
        self.journal.lock().unwrap().push(format!(
            "{}: PUT([{}...], [{} bytes] {}...)\n",
            self.id,
            hex::encode(&key[..8]),
            value.len(),
            hex::encode(valbrief)
        ));
        let mut s = self.sponge.lock().unwrap();
        s.update(key);
        s.update(value);
    }
}

impl KeyValueReader for SpongeDb {
    fn has(&self, _key: &[u8]) -> quorum_ethdb::Result<bool> {
        panic!("implement me")
    }
    fn get(&self, _key: &[u8]) -> quorum_ethdb::Result<Vec<u8>> {
        Err(quorum_ethdb::Error::other("no such elem"))
    }
}

impl KeyValueWriter for SpongeDb {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.put_inner(key, value);
        Ok(())
    }
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("implement me")
    }
}

impl Stater for SpongeDb {
    fn stat(&self, _p: &str) -> quorum_ethdb::Result<String> {
        panic!("implement me")
    }
}
impl Compacter for SpongeDb {
    fn compact(&self, _s: &[u8], _l: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("implement me")
    }
}
impl Closer for SpongeDb {
    fn close(&self) -> quorum_ethdb::Result<()> {
        Ok(())
    }
}
impl Iteratee for SpongeDb {
    fn new_iterator(&self, _prefix: &[u8], _start: &[u8]) -> Box<dyn DbIterator> {
        panic!("implement me")
    }
}
impl Batcher for SpongeDb {
    fn new_batch(&self) -> Box<dyn Batch> {
        // Safety net: the batch needs an owning handle to the db, which `&self` cannot give.
        // Callers create batches through `SpongeHandle`.
        panic!("use SpongeHandle::new_batch")
    }
}

/// An `Arc<SpongeDb>` that can hand out Go-style `spongeBatch`es.
#[derive(Clone)]
pub(crate) struct SpongeHandle(pub Arc<SpongeDb>);

impl KeyValueReader for SpongeHandle {
    fn has(&self, key: &[u8]) -> quorum_ethdb::Result<bool> {
        self.0.has(key)
    }
    fn get(&self, key: &[u8]) -> quorum_ethdb::Result<Vec<u8>> {
        self.0.get(key)
    }
}
impl KeyValueWriter for SpongeHandle {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.delete(key)
    }
}
impl Stater for SpongeHandle {
    fn stat(&self, p: &str) -> quorum_ethdb::Result<String> {
        self.0.stat(p)
    }
}
impl Compacter for SpongeHandle {
    fn compact(&self, s: &[u8], l: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.compact(s, l)
    }
}
impl Closer for SpongeHandle {
    fn close(&self) -> quorum_ethdb::Result<()> {
        Ok(())
    }
}
impl Iteratee for SpongeHandle {
    fn new_iterator(&self, p: &[u8], s: &[u8]) -> Box<dyn DbIterator> {
        self.0.new_iterator(p, s)
    }
}
impl Batcher for SpongeHandle {
    fn new_batch(&self) -> Box<dyn Batch> {
        Box::new(SpongeBatch { db: self.0.clone() })
    }
}

/// Go `spongeBatch`: a dummy batch which immediately writes to the underlying spongedb.
pub(crate) struct SpongeBatch {
    db: Arc<SpongeDb>,
}

impl KeyValueWriter for SpongeBatch {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.db.put_inner(key, value);
        Ok(())
    }
    fn delete(&self, _key: &[u8]) -> quorum_ethdb::Result<()> {
        panic!("implement me")
    }
}

impl Batch for SpongeBatch {
    fn value_size(&self) -> usize {
        100
    }
    fn write(&self) -> quorum_ethdb::Result<()> {
        Ok(())
    }
    fn reset(&self) {}
    fn replay(&self, _w: &dyn KeyValueWriter) -> quorum_ethdb::Result<()> {
        Ok(())
    }
}

pub(crate) fn sponge_database(s: &Arc<SpongeDb>) -> Arc<Database> {
    let store: Arc<dyn KeyValueStore> = Arc::new(SpongeHandle(s.clone()));
    Database::new(store)
}
