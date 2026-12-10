//! Port of `ethdb/dbtest`: a conformance suite run against every `KeyValueStore`
//! implementation. Public so other crates can run it against their own stores.

use std::collections::BTreeMap;

use crate::{DbIterator, KeyValueStore};

type NewDb<'a> = &'a dyn Fn() -> Box<dyn KeyValueStore>;

fn iterate_keys(mut it: Box<dyn DbIterator>) -> Vec<String> {
    let mut keys = Vec::new();
    while it.next() {
        keys.push(String::from_utf8_lossy(it.key()).into_owned());
    }
    keys.sort();
    it.release();
    keys
}

/// Go `dbtest.TestDatabaseSuite`.
pub fn test_database_suite(new: impl Fn() -> Box<dyn KeyValueStore>) {
    let new: NewDb = &new;
    iterator(new);
    iterator_with(new);
    key_value_operations(new);
    batch(new);
    batch_replay(new);
}

fn iterator(new: NewDb) {
    let ka: &[(&str, &str)] = &[
        ("ka1", "va1"), ("ka5", "va5"), ("ka2", "va2"), ("ka4", "va4"), ("ka3", "va3"),
        ("kb1", "vb1"), ("kb5", "vb5"), ("kb2", "vb2"), ("kb4", "vb4"), ("kb3", "vb3"),
    ];
    let k5: &[(&str, &str)] = &[("k1", "v1"), ("k5", "v5"), ("k2", "v2"), ("k4", "v4"), ("k3", "v3")];
    let kv: &[(&str, &str)] = &[("key", "val")];
    #[allow(clippy::type_complexity)]
    let tests: Vec<(&[(&str, &str)], &str, &str, Vec<&str>)> = vec![
        (&[], "", "", vec![]),
        (&[], "non-existent-prefix", "", vec![]),
        (kv, "", "", vec!["key"]),
        (kv, "k", "", vec!["key"]),
        (kv, "l", "", vec![]),
        (k5, "", "", vec!["k1", "k2", "k3", "k4", "k5"]),
        (k5, "k", "", vec!["k1", "k2", "k3", "k4", "k5"]),
        (k5, "l", "", vec![]),
        (ka, "ka", "", vec!["ka1", "ka2", "ka3", "ka4", "ka5"]),
        (ka, "kc", "", vec![]),
        (ka, "ka", "3", vec!["ka3", "ka4", "ka5"]),
        (ka, "ka", "8", vec![]),
    ];
    for (i, (content, prefix, start, order)) in tests.into_iter().enumerate() {
        let db = new();
        let content: BTreeMap<&str, &str> = content.iter().copied().collect();
        for (k, v) in &content {
            db.put(k.as_bytes(), v.as_bytes()).unwrap();
        }
        let mut it = db.new_iterator(prefix.as_bytes(), start.as_bytes());
        let mut idx = 0;
        while it.next() {
            assert!(idx < order.len(), "test {i}: prefix={prefix:?} more items than expected");
            assert_eq!(it.key(), order[idx].as_bytes(), "test {i}: item {idx}: key mismatch");
            assert_eq!(it.value(), content[order[idx]].as_bytes(), "test {i}: item {idx}: value mismatch");
            idx += 1;
        }
        it.error().unwrap_or_else(|e| panic!("test {i}: iteration failed: {e}"));
        assert_eq!(idx, order.len(), "test {i}: iteration terminated prematurely");
        db.close().unwrap();
    }
}

fn iterator_with(new: NewDb) {
    let db = new();
    let mut keys = vec!["1", "2", "3", "4", "6", "10", "11", "12", "20", "21", "22"];
    keys.sort();
    for k in &keys {
        db.put(k.as_bytes(), &[]).unwrap();
    }
    let check = |prefix: &str, start: &str, want: &[&str]| {
        let it = db.new_iterator(prefix.as_bytes(), start.as_bytes());
        let got = iterate_keys(it);
        assert_eq!(got, want, "IteratorWith({prefix:?},{start:?})");
    };
    check("", "", &keys);
    check("1", "", &["1", "10", "11", "12"]);
    check("5", "", &[]);
    check("", "2", &["2", "20", "21", "22", "3", "4", "6"]);
    check("", "5", &["6"]);
    db.close().unwrap();
}

fn key_value_operations(new: NewDb) {
    let db = new();
    let key = b"foo";
    assert!(!db.has(key).unwrap());
    let value = b"hello world";
    db.put(key, value).unwrap();
    assert!(db.has(key).unwrap());
    assert_eq!(db.get(key).unwrap(), value);
    db.delete(key).unwrap();
    assert!(!db.has(key).unwrap());
    assert!(db.get(key).unwrap_err().is_not_found());
    db.close().unwrap();
}

fn batch(new: NewDb) {
    let db = new();
    let b = db.new_batch();
    for k in ["1", "2", "3", "4"] {
        b.put(k.as_bytes(), &[]).unwrap();
    }
    assert!(!db.has(b"1").unwrap(), "db contains element before batch write");
    b.write().unwrap();
    assert_eq!(iterate_keys(db.new_iterator(&[], &[])), ["1", "2", "3", "4"]);

    b.reset();
    assert_eq!(b.value_size(), 0);
    // Mix writes and deletes in batch
    b.put(b"5", &[]).unwrap();
    b.delete(b"1").unwrap();
    b.put(b"6", &[]).unwrap();
    b.delete(b"3").unwrap();
    b.put(b"3", &[]).unwrap();
    b.write().unwrap();
    assert_eq!(iterate_keys(db.new_iterator(&[], &[])), ["2", "3", "4", "5", "6"]);
    db.close().unwrap();
}

fn batch_replay(new: NewDb) {
    let db = new();
    let want = ["1", "2", "3", "4"];
    let b = db.new_batch();
    for k in want {
        b.put(k.as_bytes(), &[]).unwrap();
    }
    let b2 = db.new_batch();
    b.replay(&*b2).unwrap();
    b2.replay(&*db).unwrap();
    assert_eq!(iterate_keys(db.new_iterator(&[], &[])), want);
    db.close().unwrap();
}
