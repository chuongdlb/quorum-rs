//! Ports of the Go `core/rawdb` tests that do not need block types (`table_test.go`,
//! `freezer_test.go`, `database_quorum_test.go`) plus differential tests of
//! `InspectDatabase` and the freezer start-up consistency checks.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use quorum_common::{Hash, EMPTY_ROOT_HASH};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb::*;
use quorum_ethdb::*;

// ---- table_test.go ----

#[derive(Default)]
struct TestReplayer {
    puts: Mutex<Vec<Vec<u8>>>,
    dels: Mutex<Vec<Vec<u8>>>,
}

impl KeyValueWriter for TestReplayer {
    fn put(&self, key: &[u8], _value: &[u8]) -> Result<()> {
        self.puts.lock().unwrap().push(key.to_vec());
        Ok(())
    }
    fn delete(&self, key: &[u8]) -> Result<()> {
        self.dels.lock().unwrap().push(key.to_vec());
        Ok(())
    }
}

fn test_table_database(prefix: &str) {
    let db = new_table(new_memory_database(), prefix);
    let entries: [(&[u8], &[u8]); 6] = [
        (&[0x01, 0x02], &[0x0a, 0x0b]),
        (&[0x03, 0x04], &[0x0c, 0x0d]),
        (&[0x05, 0x06], &[0x0e, 0x0f]),
        (&[0xff, 0xff, 0x01], &[0x1a, 0x1b]),
        (&[0xff, 0xff, 0x02], &[0x1c, 0x1d]),
        (&[0xff, 0xff, 0x03], &[0x1e, 0x1f]),
    ];
    // Test Put/Get operation
    for (k, v) in entries {
        db.put(k, v).unwrap();
    }
    for (k, v) in entries {
        assert_eq!(db.get(k).unwrap(), v);
    }
    // Test batch operation
    let db = new_table(new_memory_database(), prefix);
    let batch = db.new_batch();
    for (k, v) in entries {
        batch.put(k, v).unwrap();
    }
    batch.write().unwrap();
    for (k, v) in entries {
        assert_eq!(db.get(k).unwrap(), v);
    }
    // Test batch replayer
    let r = TestReplayer::default();
    batch.replay(&r).unwrap();
    for (index, (k, _)) in entries.iter().enumerate() {
        assert_eq!(&r.puts.lock().unwrap()[index][..], *k);
    }
    let check = |mut iter: Box<dyn DbIterator>, exp_count: usize, mut index: usize| {
        let mut count = 0;
        while iter.next() {
            assert_eq!(iter.key(), entries[index].0);
            assert_eq!(iter.value(), entries[index].1);
            index += 1;
            count += 1;
        }
        assert_eq!(count, exp_count);
        iter.release();
    };
    // Test iterators
    check(db.new_iterator(&[], &[]), 6, 0);
    // Test iterators with prefix
    check(db.new_iterator(&[0xff, 0xff], &[]), 3, 3);
    // Test iterators with start point
    check(db.new_iterator(&[], &[0xff, 0xff, 0x02]), 2, 4);
    // Test iterators with prefix and start point
    check(db.new_iterator(&[0xee], &[]), 0, 0);
    check(db.new_iterator(&[], &[0x00]), 6, 0);
}

#[test]
fn table_database() {
    test_table_database("prefix");
}

#[test]
fn empty_prefix_table_database() {
    test_table_database("");
}

#[test]
fn table_prefixes_the_underlying_keys_and_compacts_its_range() {
    let inner = new_memory_database();
    let t = new_table(inner.clone(), "ab");
    t.put(b"k", b"v").unwrap();
    assert_eq!(inner.get(b"abk").unwrap(), b"v");
    assert!(inner.get(b"k").is_err());
    t.compact(&[], &[]).unwrap();
    // Closing a table does not close the wrapped database
    t.close().unwrap();
    assert_eq!(inner.get(b"abk").unwrap(), b"v");
}

// ---- freezer_test.go (Quorum) ----

#[test]
fn freezer_close_twice() {
    let dir = tempdir("fz-close");
    let f = Freezer::new(&dir, "", false).unwrap();
    f.close().unwrap();
    // Close second time must not hang nor fail
    let f = Arc::new(f);
    let f2 = f.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(f2.close()).unwrap());
    rx.recv_timeout(std::time::Duration::from_secs(1)).expect("freezer.Close() timed out").unwrap();
    // and the directory lock is free again
    Freezer::new(&dir, "", false).unwrap().close().unwrap();
}

#[test]
fn freezer_is_locked_against_double_open() {
    let dir = tempdir("fz-lock");
    let f = Freezer::new(&dir, "", false).unwrap();
    let err = Freezer::new(&dir, "", false).err().expect("double open must fail");
    assert_eq!(err.to_string(), "resource temporarily unavailable");
    f.close().unwrap();
}

#[test]
fn freezer_rejects_symlink_datadir() {
    let dir = tempdir("fz-symlink");
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let err = Freezer::new(&link, "", false).err().unwrap();
    assert!(err.is_static(ERR_SYMLINK_DATADIR), "{err}");
}

#[test]
fn freezer_append_rules() {
    let dir = tempdir("fz-append");
    let f = Freezer::new(&dir, "", false).unwrap();
    let h = [1u8; 32];
    // out-of-order insertion is rejected
    let e = f.append_ancient(1, &h, b"h", b"b", b"r", b"t").unwrap_err();
    assert_eq!(e.to_string(), "the append operation is out-order");
    f.append_ancient(0, &h, b"h", b"b", b"r", b"t").unwrap();
    assert_eq!(f.ancients().unwrap(), 1);
    assert!(f.has_ancient("headers", 0).unwrap());
    assert!(!f.has_ancient("headers", 1).unwrap());
    assert!(!f.has_ancient("nope", 0).unwrap());
    assert_eq!(f.ancient("nope", 0).unwrap_err().to_string(), "unknown table");
    assert_eq!(f.ancient_size("nope").unwrap_err().to_string(), "unknown table");
    assert_eq!(f.ancient("bodies", 5).unwrap_err().to_string(), "out of bounds");
    f.truncate_ancients(0).unwrap();
    assert_eq!(f.ancients().unwrap(), 0);
    f.close().unwrap();
    // read only freezers refuse mutations
    let f = Freezer::new(&dir, "", true).unwrap();
    assert_eq!(f.append_ancient(0, &h, b"h", b"b", b"r", b"t").unwrap_err().to_string(), "read only");
    assert_eq!(f.truncate_ancients(0).unwrap_err().to_string(), "read only");
    f.close().unwrap();
}

#[test]
fn nofreezedb_has_no_ancients() {
    let db = new_memory_database();
    assert_eq!(db.ancients().unwrap_err().to_string(), "this operation is not supported");
    assert_eq!(db.sync().unwrap_err().to_string(), "this operation is not supported");
    assert!(db.has_ancient("headers", 0).is_err());
}

// ---- database_quorum_test.go ----

fn hash(b: u8) -> Hash {
    let mut h = [0u8; 32];
    h[0] = b;
    Hash(h)
}

fn hex_hash(s: &str) -> Hash {
    Hash::from_slice(&hex_decode(s))
}

fn hex_decode(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

#[test]
fn is_quorum_eip155_active() {
    let db = new_memory_database();
    assert!(!get_is_quorum_eip155_activated(&*db));
    let db_set = new_memory_database();
    write_quorum_eip155_activation(&*db_set).unwrap();
    assert!(get_is_quorum_eip155_activated(&*db_set));
}

#[test]
fn account_extra_data_linker_when_linking_empty_root() {
    let db = new_memory_database();
    let psr = hash(1);
    let linker = new_account_extra_data_linker(db.clone());
    linker.link(&psr, &EMPTY_ROOT_HASH).unwrap();
    let mut key = STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX.to_vec();
    key.extend_from_slice(psr.as_bytes());
    assert!(db.get(&key).is_err(), "the mapping should not have been stored");
}

#[test]
fn account_extra_data_linker_when_linking_roots() {
    let db = new_memory_database();
    let (psr, pmr) = (hash(1), hash(2));
    let linker = new_account_extra_data_linker(db.clone());
    linker.link(&psr, &pmr).unwrap();
    let mut key = STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX.to_vec();
    key.extend_from_slice(psr.as_bytes());
    assert_eq!(db.get(&key).unwrap(), pmr.as_bytes());
}

/// `ReadOnlyDB`: a memorydb whose Put fails with the freezer's read only error.
struct ReadOnlyDb(MemoryDb);

impl KeyValueReader for ReadOnlyDb {
    fn has(&self, k: &[u8]) -> Result<bool> {
        self.0.has(k)
    }
    fn get(&self, k: &[u8]) -> Result<Vec<u8>> {
        self.0.get(k)
    }
}
impl KeyValueWriter for ReadOnlyDb {
    fn put(&self, _k: &[u8], _v: &[u8]) -> Result<()> {
        Err(Error::Static(ERR_READ_ONLY))
    }
    fn delete(&self, k: &[u8]) -> Result<()> {
        self.0.delete(k)
    }
}
impl Batcher for ReadOnlyDb {
    fn new_batch(&self) -> Box<dyn Batch> {
        self.0.new_batch()
    }
}
impl Iteratee for ReadOnlyDb {
    fn new_iterator(&self, p: &[u8], s: &[u8]) -> Box<dyn DbIterator> {
        self.0.new_iterator(p, s)
    }
}
impl Stater for ReadOnlyDb {
    fn stat(&self, p: &str) -> Result<String> {
        self.0.stat(p)
    }
}
impl Compacter for ReadOnlyDb {
    fn compact(&self, s: &[u8], l: &[u8]) -> Result<()> {
        self.0.compact(s, l)
    }
}
impl Closer for ReadOnlyDb {
    fn close(&self) -> Result<()> {
        self.0.close()
    }
}

#[test]
fn account_extra_data_linker_when_error() {
    let db = new_database(Arc::new(ReadOnlyDb(MemoryDb::new())));
    let linker = new_account_extra_data_linker(db);
    let err = linker.link(&hash(1), &hash(2)).expect_err("expecting a read only error to be returned");
    assert!(err.is_static(ERR_READ_ONLY), "expecting the read only error to be returned");
}

#[test]
fn account_extra_data_linker_when_finding_and_not_found() {
    let db = new_memory_database();
    let (psr, pmr) = (hash(1), hash(2));
    let mut key = STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX.to_vec();
    key.extend_from_slice(psr.as_bytes());
    db.put(&key, pmr.as_bytes()).unwrap();
    let pml = new_account_extra_data_linker(db.clone());
    assert_eq!(pml.get_account_extra_data_root(&psr), pmr);
    assert!(new_account_extra_data_linker(new_memory_database()).get_account_extra_data_root(&psr).is_zero());
}

#[test]
fn private_states_trie_root_and_private_state_root() {
    let db = new_memory_database();
    let block_root = hex_hash("4c50c7d11e58e5c6f40fa1a630ffcb3a017453e7f9d0ec8ccb01033fcf9f2210");
    let root = hex_hash("5c46375b6b333983077e152d1b6ca101d0586a6565fa75750deb1b07154bbdca");
    write_private_states_trie_root(&*db, &block_root, &root).unwrap();
    assert_eq!(get_private_states_trie_root(&*db, &block_root), root);
    assert_eq!(get_private_states_trie_root(&*db, &Hash::default()), Hash::default());
    write_private_state_root(&*db, &block_root, &root).unwrap();
    assert_eq!(get_private_state_root(&*db, &block_root), root);
    assert_eq!(get_private_state_root(&*db, &Hash::default()), Hash::default());
}

// ---- NewDatabaseWithFreezer consistency checks ----

fn put_genesis_kv(kv: &MemoryDb, genesis: &[u8; 32]) {
    kv.put(&header_hash_key(0), genesis).unwrap();
}

#[test]
fn freezer_database_genesis_checks() {
    // freezer holds block 0 with a different genesis hash than the key-value store
    let dir = tempdir("fz-genesis");
    {
        let f = Freezer::new(&dir, "", false).unwrap();
        f.append_ancient(0, &[7u8; 32], b"h", b"b", b"r", b"t").unwrap();
        f.close().unwrap();
    }
    let kv = MemoryDb::new();
    put_genesis_kv(&kv, &[9u8; 32]);
    let err = new_database_with_freezer(Arc::new(kv), &dir, "", false).err().unwrap();
    assert_eq!(
        err.to_string(),
        format!("genesis mismatch: 0x{} (leveldb) != 0x{} (ancients)", "09".repeat(32), "07".repeat(32))
    );
    // matching genesis but a kv head beyond the freezer with a gap
    let kv = MemoryDb::new();
    put_genesis_kv(&kv, &[7u8; 32]);
    let head = Hash([3u8; 32]);
    write_head_header_hash(&kv, &head);
    write_header_number(&kv, &head, 5);
    let err = new_database_with_freezer(Arc::new(kv), &dir, "", false).err().unwrap();
    assert_eq!(err.to_string(), "gap (#1) in the chain between ancients and leveldb");
    // consistent: the kv head (genesis, #0) is not beyond the freezer. (Go dereferences the
    // missing head number and panics when there is no head at all.)
    let kv = MemoryDb::new();
    put_genesis_kv(&kv, &[7u8; 32]);
    let genesis = Hash([7u8; 32]);
    write_head_header_hash(&kv, &genesis);
    write_header_number(&kv, &genesis, 0);
    let db = new_database_with_freezer(Arc::new(kv), &dir, "", true).unwrap();
    assert_eq!(db.ancients().unwrap(), 1);
    db.close().unwrap();

    // empty freezer but the key-value store moved on without block #1: data was extracted
    let dir2 = tempdir("fz-extracted");
    let kv = MemoryDb::new();
    put_genesis_kv(&kv, &[7u8; 32]);
    write_head_header_hash(&kv, &head);
    let err = new_database_with_freezer(Arc::new(kv), &dir2, "", false).err().unwrap();
    assert_eq!(
        err.to_string(),
        "ancient chain segments already extracted, please set --datadir.ancient to the correct path"
    );
}

// ---- InspectDatabase against Go ----

#[test]
fn inspect_database_matches_go() {
    let base = tempdir("inspect");
    run_oracle(&["freeze-prepare", base.to_str().unwrap(), "100"]);
    run_oracle(&["freeze-run", base.to_str().unwrap(), "20"]);
    // add one key of every category (plus an unaccounted one) from Rust
    {
        let db = new_level_db_database_with_freezer(base.join("chaindata"), 16, 16, base.join("ancient"), "", false)
            .unwrap();
        let h = Hash([0x42; 32]);
        write_code(&*db, &h, &[1u8; 100]);
        write_trie_node(&*db, &h, &[2u8; 70]);
        db.put(&tx_lookup_key(&h), &[3u8; 5]).unwrap();
        db.put(&account_snapshot_key(&h), &[4u8; 20]).unwrap();
        db.put(&storage_snapshot_key(&h, &h), &[5u8; 20]).unwrap();
        db.put(&preimage_key(&h), &[6u8; 32]).unwrap();
        db.put(&bloom_bits_key(3, 4, &h), &[7u8; 512]).unwrap();
        db.put(b"iBsomething", &[8u8; 12]).unwrap();
        let mut clique = b"clique-".to_vec();
        clique.extend_from_slice(h.as_bytes());
        db.put(&clique, &[9u8; 40]).unwrap();
        db.put(b"cht-1", &[1u8; 1500]).unwrap();
        db.put(b"blt-1", &[1u8; 3000000]).unwrap();
        db.put(UNCLEAN_SHUTDOWN_KEY, &[1u8; 30]).unwrap();
        db.put(DATABASE_VERSION_KEY, &[1u8]).unwrap();
        db.put(b"unaccounted-key", &[1u8; 9]).unwrap();
        db.close().unwrap();
    }
    let go = {
        let out = std::process::Command::new(oracle_bin()).args(["inspect", base.to_str().unwrap()]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let db = new_level_db_database_with_freezer(base.join("chaindata"), 16, 16, base.join("ancient"), "", true).unwrap();
    let mut rs = Vec::new();
    inspect_database_to(&*db, &[], &[], &mut rs).unwrap();
    db.close().unwrap();
    assert_eq!(String::from_utf8(rs).unwrap(), go);
    let _ = std::fs::remove_dir_all(&base);
}
