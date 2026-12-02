//! The `trie/memcache/*` metrics of Go `trie/database.go`. Own test binary: it switches the process wide metrics on.

use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_metrics::{get_or_register_meter, get_or_register_resetting_timer};
use quorum_trie::{Config, Database, Trie};

fn count(name: &str) -> i64 {
    get_or_register_meter(name, None).count()
}

#[test]
fn memcache_meters_follow_the_cache_traffic() {
    quorum_metrics::set_enabled(true);
    let db = Database::with_config(Arc::new(MemoryDb::new()), Some(&Config { cache: 1, journal: String::new(), preimages: false }));

    let mut t = Trie::new(Hash::ZERO, db.clone()).unwrap();
    for i in 0..200u32 {
        t.update(&i.to_be_bytes(), &[i as u8; 40]);
    }
    let root = t.commit(None);
    assert!(count("trie/memcache/dirty/write") > 0, "dirty/write");

    // a read through the dirty cache
    let mut t = Trie::new(root, db.clone()).unwrap();
    assert_eq!(t.get(&5u32.to_be_bytes()), Some(vec![5u8; 40]));
    assert!(count("trie/memcache/dirty/hit") > 0 && count("trie/memcache/dirty/read") > 0, "dirty hit/read");

    // flush part of it to disk (Cap), then drop the rest (Commit) and read from disk and the clean cache
    db.cap(0.0).unwrap();
    assert!(count("trie/memcache/flush/nodes") > 0 && count("trie/memcache/flush/size") > 0, "flush");
    // first read: dirty miss, loaded from disk into the clean cache; second read: clean hit
    let mut t = Trie::new(root, db.clone()).unwrap();
    assert_eq!(t.get(&7u32.to_be_bytes()), Some(vec![7u8; 40]));
    assert!(count("trie/memcache/dirty/miss") > 0, "dirty/miss");
    assert!(count("trie/memcache/clean/miss") > 0 && count("trie/memcache/clean/write") > 0, "clean miss/write");
    let mut t = Trie::new(root, db.clone()).unwrap();
    assert_eq!(t.get(&7u32.to_be_bytes()), Some(vec![7u8; 40]));
    assert!(count("trie/memcache/clean/hit") > 0 && count("trie/memcache/clean/read") > 0, "clean hit/read");

    // a second trie, committed and dereferenced
    let mut t2 = Trie::new(Hash::ZERO, db.clone()).unwrap();
    for i in 0..50u32 {
        t2.update(&(1000 + i).to_be_bytes(), &[1u8; 33]);
    }
    let root2 = t2.commit(None);
    db.commit(root2, false, None).unwrap();
    assert!(count("trie/memcache/commit/nodes") > 0 && count("trie/memcache/commit/size") > 0, "commit");
    assert!(get_or_register_resetting_timer("trie/memcache/commit/time", None).values().len() > 0, "commit/time");

    let mut t3 = Trie::new(Hash::ZERO, db.clone()).unwrap();
    t3.update(b"abc", &[9u8; 40]);
    let root3 = t3.commit(None);
    db.reference(root3, Hash::ZERO);
    db.dereference(root3);
    assert!(count("trie/memcache/gc/nodes") > 0 && count("trie/memcache/gc/size") > 0, "gc");
    assert!(get_or_register_resetting_timer("trie/memcache/gc/time", None).values().len() > 0, "gc/time");
}
