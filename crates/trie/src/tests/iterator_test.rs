//! Port of `trie/iterator_test.go`.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{
    Batch, Batcher, Closer, Compacter, DbIterator, Iteratee, KeyValueReader, KeyValueStore, KeyValueWriter,
    Stater,
};

use super::gorand::Rand;
use super::sync_test::make_test_trie;
use super::*;
use crate::database::Database;
use crate::iterator::{new_difference_iterator, new_union_iterator, Iterator as TrieIterator, NodeIterator};
use crate::secure_trie::SecureTrie;
use crate::trie::Trie;

fn left_pad(b: &[u8], n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n.saturating_sub(b.len())];
    out.extend_from_slice(b);
    out
}

#[test]
fn test_iterator() {
    let mut trie = new_empty();
    let vals = [
        ("do", "verb"),
        ("ether", "wookiedoo"),
        ("horse", "stallion"),
        ("shaman", "horse"),
        ("doge", "coin"),
        ("dog", "puppy"),
        ("somethingveryoddindeedthis is", "myothernodedata"),
    ];
    let mut all = HashMap::new();
    for (k, v) in vals {
        all.insert(k.as_bytes().to_vec(), v.as_bytes().to_vec());
        trie.update(k.as_bytes(), v.as_bytes());
    }
    trie.commit(None);

    let mut found = HashMap::new();
    let mut it = TrieIterator::new(trie.node_iterator(&[]));
    while it.next() {
        found.insert(it.key.clone(), it.value.clone());
    }
    for (k, v) in &all {
        assert_eq!(found.get(k), Some(v), "iterator value mismatch for {:?}", String::from_utf8_lossy(k));
    }
}

#[test]
fn test_iterator_large_data() {
    let mut trie = new_empty();
    let mut vals: HashMap<Vec<u8>, bool> = HashMap::new();

    for i in 0u8..255 {
        let (k1, v1) = (left_pad(&[i], 32), vec![i]);
        let (k2, v2) = (left_pad(&[10, i], 32), vec![i]);
        trie.update(&k1, &v1);
        trie.update(&k2, &v2);
        vals.insert(k1, false);
        vals.insert(k2, false);
    }

    let mut it = TrieIterator::new(trie.node_iterator(&[]));
    while it.next() {
        *vals.get_mut(&it.key).unwrap() = true;
    }
    let untouched = vals.values().filter(|t| !**t).count();
    assert_eq!(untouched, 0, "Missed {untouched} nodes");
}

/// Tests that the node iterator indeed walks over the entire database contents.
#[test]
fn test_node_iterator_coverage() {
    // Create some arbitrary test trie to iterate
    let (db, mut trie, _) = make_test_trie();

    // Gather all the node hashes found by the iterator
    let mut hashes: HashSet<Hash> = HashSet::new();
    let mut it = trie.node_iterator(&[]);
    while it.next(true) {
        if it.hash() != Hash::ZERO {
            hashes.insert(it.hash());
        }
    }
    // Cross check the hashes and the database itself
    for hash in &hashes {
        db.node(hash).unwrap_or_else(|e| panic!("failed to retrieve reported node {:x?}: {e}", hash));
    }
    for hash in db.nodes() {
        assert!(hashes.contains(&hash), "state entry not reported {:x?}", hash);
    }
    let mut it = db.disk_db().new_iterator(&[], &[]);
    while it.next() {
        let key = it.key();
        let mut h = [0u8; 32];
        h.copy_from_slice(key);
        assert!(hashes.contains(&Hash(h)), "state entry not reported {}", hex::encode(key));
    }
    it.release();
}

const TESTDATA1: [(&str, &str); 8] = [
    ("barb", "ba"),
    ("bard", "bc"),
    ("bars", "bb"),
    ("bar", "b"),
    ("fab", "z"),
    ("food", "ab"),
    ("foos", "aa"),
    ("foo", "a"),
];

const TESTDATA2: [(&str, &str); 9] = [
    ("aardvark", "c"),
    ("bar", "b"),
    ("barb", "bd"),
    ("bars", "be"),
    ("fab", "z"),
    ("foo", "a"),
    ("foos", "aa"),
    ("food", "ab"),
    ("jars", "d"),
];

#[test]
fn test_iterator_seek() {
    let mut trie = new_empty();
    for (k, v) in TESTDATA1 {
        trie.update(k.as_bytes(), v.as_bytes());
    }

    // Seek to the middle.
    let mut it = TrieIterator::new(trie.node_iterator(b"fab"));
    check_iterator_order(&TESTDATA1[4..], &mut it).unwrap();

    // Seek to a non-existent key.
    let mut it = TrieIterator::new(trie.node_iterator(b"barc"));
    check_iterator_order(&TESTDATA1[1..], &mut it).unwrap();

    // Seek beyond the end.
    let mut it = TrieIterator::new(trie.node_iterator(b"z"));
    check_iterator_order(&[], &mut it).unwrap();
}

fn check_iterator_order(mut want: &[(&str, &str)], it: &mut TrieIterator) -> Result<(), String> {
    while it.next() {
        if want.is_empty() {
            return Err(format!("didn't expect any more values, got key {:?}", String::from_utf8_lossy(&it.key)));
        }
        if it.key != want[0].0.as_bytes() {
            return Err(format!("wrong key: got {:?}, want {:?}", String::from_utf8_lossy(&it.key), want[0].0));
        }
        want = &want[1..];
    }
    if !want.is_empty() {
        return Err(format!("iterator ended early, want key {:?}", want[0]));
    }
    Ok(())
}

#[test]
fn test_difference_iterator() {
    let mut triea = new_empty();
    for (k, v) in TESTDATA1 {
        triea.update(k.as_bytes(), v.as_bytes());
    }
    triea.commit(None);

    let mut trieb = new_empty();
    for (k, v) in TESTDATA2 {
        trieb.update(k.as_bytes(), v.as_bytes());
    }
    trieb.commit(None);

    let mut found: HashMap<String, String> = HashMap::new();
    let (di, _) = new_difference_iterator(triea.node_iterator(&[]), trieb.node_iterator(&[]));
    let mut it = TrieIterator::new(di);
    while it.next() {
        found.insert(String::from_utf8(it.key.clone()).unwrap(), String::from_utf8(it.value.clone()).unwrap());
    }
    let all = [("aardvark", "c"), ("barb", "bd"), ("bars", "be"), ("jars", "d")];
    for (k, v) in all {
        assert_eq!(found.get(k).map(String::as_str), Some(v), "iterator value mismatch for {k}");
    }
    assert_eq!(found.len(), all.len(), "iterator count mismatch");
}

#[test]
fn test_union_iterator() {
    let mut triea = new_empty();
    for (k, v) in TESTDATA1 {
        triea.update(k.as_bytes(), v.as_bytes());
    }
    triea.commit(None);

    let mut trieb = new_empty();
    for (k, v) in TESTDATA2 {
        trieb.update(k.as_bytes(), v.as_bytes());
    }
    trieb.commit(None);

    let (di, _) = new_union_iterator(vec![triea.node_iterator(&[]), trieb.node_iterator(&[])]);
    let mut it = TrieIterator::new(di);

    let all = [
        ("aardvark", "c"),
        ("barb", "ba"),
        ("barb", "bd"),
        ("bard", "bc"),
        ("bars", "bb"),
        ("bars", "be"),
        ("bar", "b"),
        ("fab", "z"),
        ("food", "ab"),
        ("foos", "aa"),
        ("foo", "a"),
        ("jars", "d"),
    ];
    for (i, (k, v)) in all.iter().enumerate() {
        assert!(it.next(), "Iterator ends prematurely at element {i}");
        assert_eq!(k.as_bytes(), &it.key[..], "iterator value mismatch for element {i}: key");
        assert_eq!(v.as_bytes(), &it.value[..], "iterator value mismatch for element {i}: value");
    }
    assert!(!it.next(), "Iterator returned extra values.");
}

#[test]
fn test_iterator_no_dups() {
    let mut tr = Trie::default();
    for (k, v) in TESTDATA1 {
        tr.update(k.as_bytes(), v.as_bytes());
    }
    check_iterator_no_dups(&mut *tr.node_iterator(&[]), None);
}

/// This test checks that nodeIterator.Next can be retried after inserting missing trie nodes.
#[test]
fn test_iterator_continue_after_error_disk() {
    test_iterator_continue_after_error(false)
}
#[test]
fn test_iterator_continue_after_error_memonly() {
    test_iterator_continue_after_error(true)
}

fn test_iterator_continue_after_error(memonly: bool) {
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());

    let mut tr = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    for (k, v) in TESTDATA1 {
        tr.update(k.as_bytes(), v.as_bytes());
    }
    tr.commit(None);
    if !memonly {
        triedb.commit(tr.hash(), true, None).unwrap();
    }
    let want_node_count = check_iterator_no_dups(&mut *tr.node_iterator(&[]), None);

    let mut disk_keys: Vec<Vec<u8>> = vec![];
    let mut mem_keys: Vec<Hash> = vec![];
    if memonly {
        mem_keys = triedb.nodes();
    } else {
        let mut it = diskdb.new_iterator(&[], &[]);
        while it.next() {
            disk_keys.push(it.key().to_vec());
        }
        it.release();
    }
    let mut rng = Rand::new(7);
    for _ in 0..20 {
        // Create trie that will load all nodes from DB.
        let root = tr.hash();
        let mut tr2 = Trie::new(root, triedb.clone()).unwrap();

        // Remove a random node from the database. It can't be the root node because that one
        // is already loaded.
        let rkey = loop {
            let k = if memonly {
                mem_keys[rng.intn(mem_keys.len())]
            } else {
                Hash::from_slice(&disk_keys[rng.intn(disk_keys.len())])
            };
            if k != tr2.hash() {
                break k;
            }
        };
        let (mut rval, mut robj) = (vec![], None);
        if memonly {
            robj = triedb.test_take_dirty(&rkey);
        } else {
            rval = diskdb.get(&rkey.0).unwrap();
            diskdb.delete(&rkey.0).unwrap();
        }
        // Iterate until the error is hit.
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut it = tr2.node_iterator(&[]);
        check_iterator_no_dups(&mut *it, Some(&mut seen));
        match it.error() {
            Some(m) if m.node_hash == rkey => {}
            other => panic!("didn't hit missing node, got {:?}", other),
        }
        // Add the node back and continue iteration.
        if memonly {
            triedb.test_put_dirty(rkey, robj.unwrap());
        } else {
            diskdb.put(&rkey.0, &rval).unwrap();
        }
        check_iterator_no_dups(&mut *it, Some(&mut seen));
        assert!(it.error().is_none(), "unexpected error {:?}", it.error());
        assert_eq!(seen.len(), want_node_count, "wrong node iteration count");
    }
}

/// Similar to the test above, this one checks that failure to create nodeIterator at a certain
/// key prefix behaves correctly when Next is called. The expectation is that Next should retry
/// seeking before returning true for the first time.
#[test]
fn test_iterator_continue_after_seek_error_disk() {
    test_iterator_continue_after_seek_error(false)
}
#[test]
fn test_iterator_continue_after_seek_error_memonly() {
    test_iterator_continue_after_seek_error(true)
}

fn test_iterator_continue_after_seek_error(memonly: bool) {
    // Commit test trie to db, then remove the node containing "bars".
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());

    let mut ctr = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    for (k, v) in TESTDATA1 {
        ctr.update(k.as_bytes(), v.as_bytes());
    }
    let root = ctr.commit(None);
    if !memonly {
        triedb.commit(root, true, None).unwrap();
    }
    let bar_node_hash = hash_hex("05041990364eb72fcb1127652ce40d8bab765f2bfe53225b1170d276cc101c2e");
    let (mut bar_node_blob, mut bar_node_obj) = (vec![], None);
    if memonly {
        bar_node_obj = triedb.test_take_dirty(&bar_node_hash);
    } else {
        bar_node_blob = diskdb.get(&bar_node_hash.0).unwrap();
        diskdb.delete(&bar_node_hash.0).unwrap();
    }
    // Create a new iterator that seeks to "bars". Seeking can't proceed because the node is
    // missing.
    let mut tr = Trie::new(root, triedb.clone()).unwrap();
    let it = tr.node_iterator(b"bars");
    match it.error() {
        None => panic!("want MissingNodeError"),
        Some(m) => assert_eq!(m.node_hash, bar_node_hash, "wrong node missing"),
    }
    // Reinsert the missing node.
    if memonly {
        triedb.test_put_dirty(bar_node_hash, bar_node_obj.unwrap());
    } else {
        diskdb.put(&bar_node_hash.0, &bar_node_blob).unwrap();
    }
    // Check that iteration produces the right set of values.
    check_iterator_order(&TESTDATA1[2..], &mut TrieIterator::new(it)).unwrap();
}

fn check_iterator_no_dups(it: &mut dyn NodeIterator, seen: Option<&mut HashSet<Vec<u8>>>) -> usize {
    let mut local = HashSet::new();
    let seen = seen.unwrap_or(&mut local);
    while it.next(true) {
        assert!(seen.insert(it.path().to_vec()), "iterator visited node path {} twice", hex::encode(it.path()));
    }
    seen.len()
}

/// Go `loggingDb`.
struct LoggingDb {
    get_count: AtomicU64,
    backend: Arc<MemoryDb>,
}

impl KeyValueReader for LoggingDb {
    fn has(&self, key: &[u8]) -> quorum_ethdb::Result<bool> {
        self.backend.has(key)
    }
    fn get(&self, key: &[u8]) -> quorum_ethdb::Result<Vec<u8>> {
        self.get_count.fetch_add(1, Ordering::SeqCst);
        self.backend.get(key)
    }
}
impl KeyValueWriter for LoggingDb {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.backend.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> quorum_ethdb::Result<()> {
        self.backend.delete(key)
    }
}
impl Batcher for LoggingDb {
    fn new_batch(&self) -> Box<dyn Batch> {
        self.backend.new_batch()
    }
}
impl Iteratee for LoggingDb {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        self.backend.new_iterator(prefix, start)
    }
}
impl Stater for LoggingDb {
    fn stat(&self, p: &str) -> quorum_ethdb::Result<String> {
        self.backend.stat(p)
    }
}
impl Compacter for LoggingDb {
    fn compact(&self, s: &[u8], l: &[u8]) -> quorum_ethdb::Result<()> {
        self.backend.compact(s, l)
    }
}
impl Closer for LoggingDb {
    fn close(&self) -> quorum_ethdb::Result<()> {
        self.backend.close()
    }
}

/// Go `makeLargeTestTrie`: create a sample test trie
fn make_large_test_trie() -> (Arc<Database>, SecureTrie, Arc<LoggingDb>) {
    // Create an empty trie
    let log_db = Arc::new(LoggingDb { get_count: AtomicU64::new(0), backend: Arc::new(MemoryDb::new()) });
    let store: Arc<dyn KeyValueStore> = log_db.clone();
    let triedb = Database::new(store);
    let mut trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();

    // Fill it with some arbitrary data
    for i in 0u64..10000 {
        let mut key = vec![0u8; 32];
        let mut val = vec![0u8; 32];
        key[..8].copy_from_slice(&i.to_be_bytes());
        val[..8].copy_from_slice(&i.to_be_bytes());
        trie.update(&keccak(&key), &keccak(&val));
    }
    trie.commit(None);
    // Return the generated trie
    (triedb, trie, log_db)
}

/// Tests that the node iterator indeed walks over the entire database contents.
#[test]
fn test_node_iterator_large_trie() {
    // Create some arbitrary test trie to iterate
    let (db, mut trie, log_db) = make_large_test_trie();
    db.cap(0.0).unwrap(); // flush everything
    // Do a seek operation
    let key = hex::decode("77667766776677766778855885885885").unwrap();
    let _ = trie.node_iterator(&key);
    // master: 24 get operations
    // this pr: 5 get operations
    assert_eq!(log_db.get_count.load(Ordering::SeqCst), 5, "Too many lookups during seek");
}
