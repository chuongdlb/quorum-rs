//! Port of `disklayer_test.go`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb;
use quorum_ethdb::KeyValueWriter;

use super::helpers::*;
use crate::error::Error;
use crate::snapshot::Layer;

// reverse reverses the contents of a byte slice. It's used to update random accs with deterministic
// changes.
fn reverse(blob: &[u8]) -> Vec<u8> {
    blob.iter().rev().copied().collect()
}

fn hb(b: u8) -> Hash {
    let mut x = [0u8; 32];
    x[0] = b;
    Hash(x)
}

// Tests that merging something into a disk layer persists it into the database and invalidates
// any previously written and cached values.
#[test]
fn disk_merge() {
    let _s = serial();
    // Create some accounts in the disk layer
    let db = Arc::new(MemoryDb::new());

    let acc_no_mod_no_cache = hb(0x1);
    let acc_no_mod_cache = hb(0x2);
    let acc_mod_no_cache = hb(0x3);
    let acc_mod_cache = hb(0x4);
    let acc_del_no_cache = hb(0x5);
    let acc_del_cache = hb(0x6);
    let con_no_mod_no_cache = hb(0x7);
    let con_no_mod_no_cache_slot = hb(0x70);
    let con_no_mod_cache = hb(0x8);
    let con_no_mod_cache_slot = hb(0x80);
    let con_mod_no_cache = hb(0x9);
    let con_mod_no_cache_slot = hb(0x90);
    let con_mod_cache = hb(0xa);
    let con_mod_cache_slot = hb(0xa0);
    let con_del_no_cache = hb(0xb);
    let con_del_no_cache_slot = hb(0xb0);
    let con_del_cache = hb(0xc);
    let con_del_cache_slot = hb(0xc0);
    let con_nuke_no_cache = hb(0xd);
    let con_nuke_no_cache_slot = hb(0xd0);
    let con_nuke_cache = hb(0xe);
    let con_nuke_cache_slot = hb(0xe0);
    let base_root = random_hash();
    let diff_root = random_hash();

    for a in [acc_no_mod_no_cache, acc_no_mod_cache, acc_mod_no_cache, acc_mod_cache, acc_del_no_cache, acc_del_cache] {
        rawdb::write_account_snapshot(&*db, &a, &a.0);
    }
    for (c, s) in [
        (con_no_mod_no_cache, con_no_mod_no_cache_slot),
        (con_no_mod_cache, con_no_mod_cache_slot),
        (con_mod_no_cache, con_mod_no_cache_slot),
        (con_mod_cache, con_mod_cache_slot),
        (con_del_no_cache, con_del_no_cache_slot),
        (con_del_cache, con_del_cache_slot),
        (con_nuke_no_cache, con_nuke_no_cache_slot),
        (con_nuke_cache, con_nuke_cache_slot),
    ] {
        rawdb::write_account_snapshot(&*db, &c, &c.0);
        rawdb::write_storage_snapshot(&*db, &c, &s, &s.0);
    }
    rawdb::write_snapshot_root(&*db, &base_root);

    let snaps = tree_with_base(disk_layer(db.clone(), base_root, None));

    // Retrieve all the data through the disk layer, ensuring they are cached
    let base = snaps.snapshot(&base_root).unwrap();
    base.account_rlp(&acc_no_mod_cache).unwrap();
    base.account_rlp(&acc_mod_cache).unwrap();
    base.account_rlp(&acc_del_cache).unwrap();

    base.storage(&con_no_mod_cache, &con_no_mod_cache_slot).unwrap();
    base.storage(&con_mod_cache, &con_mod_cache_slot).unwrap();
    base.storage(&con_del_cache, &con_del_cache_slot).unwrap();
    base.storage(&con_nuke_cache, &con_nuke_cache_slot).unwrap();

    // Modify or delete some accounts, flatten everything onto disk
    snaps
        .update(
            diff_root,
            base_root,
            HashSet::from([acc_del_no_cache, acc_del_cache, con_nuke_no_cache, con_nuke_cache]),
            HashMap::from([(acc_mod_no_cache, reverse(&acc_mod_no_cache.0)), (acc_mod_cache, reverse(&acc_mod_cache.0))]),
            HashMap::from([
                (con_mod_no_cache, HashMap::from([(con_mod_no_cache_slot, reverse(&con_mod_no_cache_slot.0))])),
                (con_mod_cache, HashMap::from([(con_mod_cache_slot, reverse(&con_mod_cache_slot.0))])),
                (con_del_no_cache, HashMap::from([(con_del_no_cache_slot, Vec::new())])),
                (con_del_cache, HashMap::from([(con_del_cache_slot, Vec::new())])),
            ]),
        )
        .expect("failed to update snapshot tree");
    snaps.cap(&diff_root, 0).expect("failed to flatten snapshot tree");

    // Retrieve all the data through the disk layer, ensuring they are cached
    let base = match snaps.snapshot_layer(&diff_root) {
        Some(Layer::Disk(d)) => d,
        _ => panic!("update not flattend into the disk layer"),
    };
    // assertAccount ensures that an account matches the given blob.
    let assert_account = |account: &Hash, data: &[u8]| {
        let blob = base.account_rlp(account).unwrap_or_else(|e| panic!("account access ({account:?}) failed: {e}"));
        assert_eq!(blob, data, "account access ({account:?}) mismatch");
    };
    assert_account(&acc_no_mod_no_cache, &acc_no_mod_no_cache.0);
    assert_account(&acc_no_mod_cache, &acc_no_mod_cache.0);
    assert_account(&acc_mod_no_cache, &reverse(&acc_mod_no_cache.0));
    assert_account(&acc_mod_cache, &reverse(&acc_mod_cache.0));
    assert_account(&acc_del_no_cache, &[]);
    assert_account(&acc_del_cache, &[]);

    // assertStorage ensures that a storage slot matches the given blob.
    let assert_storage = |account: &Hash, slot: &Hash, data: &[u8]| {
        let blob = base.storage(account, slot).unwrap_or_else(|e| panic!("storage access ({account:?}:{slot:?}) failed: {e}"));
        assert_eq!(blob, data, "storage access ({account:?}:{slot:?}) mismatch");
    };
    assert_storage(&con_no_mod_no_cache, &con_no_mod_no_cache_slot, &con_no_mod_no_cache_slot.0);
    assert_storage(&con_no_mod_cache, &con_no_mod_cache_slot, &con_no_mod_cache_slot.0);
    assert_storage(&con_mod_no_cache, &con_mod_no_cache_slot, &reverse(&con_mod_no_cache_slot.0));
    assert_storage(&con_mod_cache, &con_mod_cache_slot, &reverse(&con_mod_cache_slot.0));
    assert_storage(&con_del_no_cache, &con_del_no_cache_slot, &[]);
    assert_storage(&con_del_cache, &con_del_cache_slot, &[]);
    assert_storage(&con_nuke_no_cache, &con_nuke_no_cache_slot, &[]);
    assert_storage(&con_nuke_cache, &con_nuke_cache_slot, &[]);

    // Retrieve all the data directly from the database, ensuring they are persisted
    let assert_db_account = |account: &Hash, data: &[u8]| {
        let blob = rawdb::read_account_snapshot(&*db, account);
        assert_eq!(blob, data, "account database access ({account:?}) mismatch");
    };
    assert_db_account(&acc_no_mod_no_cache, &acc_no_mod_no_cache.0);
    assert_db_account(&acc_no_mod_cache, &acc_no_mod_cache.0);
    assert_db_account(&acc_mod_no_cache, &reverse(&acc_mod_no_cache.0));
    assert_db_account(&acc_mod_cache, &reverse(&acc_mod_cache.0));
    assert_db_account(&acc_del_no_cache, &[]);
    assert_db_account(&acc_del_cache, &[]);

    let assert_db_storage = |account: &Hash, slot: &Hash, data: &[u8]| {
        let blob = rawdb::read_storage_snapshot(&*db, account, slot);
        assert_eq!(blob, data, "storage database access ({account:?}:{slot:?}) mismatch");
    };
    assert_db_storage(&con_no_mod_no_cache, &con_no_mod_no_cache_slot, &con_no_mod_no_cache_slot.0);
    assert_db_storage(&con_no_mod_cache, &con_no_mod_cache_slot, &con_no_mod_cache_slot.0);
    assert_db_storage(&con_mod_no_cache, &con_mod_no_cache_slot, &reverse(&con_mod_no_cache_slot.0));
    assert_db_storage(&con_mod_cache, &con_mod_cache_slot, &reverse(&con_mod_cache_slot.0));
    assert_db_storage(&con_del_no_cache, &con_del_no_cache_slot, &[]);
    assert_db_storage(&con_del_cache, &con_del_cache_slot, &[]);
    assert_db_storage(&con_nuke_no_cache, &con_nuke_no_cache_slot, &[]);
    assert_db_storage(&con_nuke_cache, &con_nuke_cache_slot, &[]);
}

// Tests that merging something into a disk layer persists it into the database and invalidates
// any previously written and cached values, discarding anything after the in-progress generation
// marker.
#[test]
fn disk_partial_merge() {
    let _s = serial();
    // Iterate the test a few times to ensure we pick various internal orderings for the
    // data slots as well as the progress marker.
    for i in 0..1024 {
        // Create some accounts in the disk layer
        let db = Arc::new(MemoryDb::new());

        let acc_no_mod_no_cache = random_hash();
        let acc_no_mod_cache = random_hash();
        let acc_mod_no_cache = random_hash();
        let acc_mod_cache = random_hash();
        let acc_del_no_cache = random_hash();
        let acc_del_cache = random_hash();
        let con_no_mod_no_cache = random_hash();
        let con_no_mod_no_cache_slot = random_hash();
        let con_no_mod_cache = random_hash();
        let con_no_mod_cache_slot = random_hash();
        let con_mod_no_cache = random_hash();
        let con_mod_no_cache_slot = random_hash();
        let con_mod_cache = random_hash();
        let con_mod_cache_slot = random_hash();
        let con_del_no_cache = random_hash();
        let con_del_no_cache_slot = random_hash();
        let con_del_cache = random_hash();
        let con_del_cache_slot = random_hash();
        let con_nuke_no_cache = random_hash();
        let con_nuke_no_cache_slot = random_hash();
        let con_nuke_cache = random_hash();
        let con_nuke_cache_slot = random_hash();
        let base_root = random_hash();
        let diff_root = random_hash();
        let mut gen_marker = random_hash().0.to_vec();
        gen_marker.extend_from_slice(&random_hash().0);

        // insertAccount injects an account into the database if it's after the generator marker,
        // drops the op otherwise. This is needed to seed the database with a valid starting
        // snapshot.
        let insert_account = |account: &Hash, data: &[u8]| {
            if account.0[..] <= gen_marker[..] {
                rawdb::write_account_snapshot(&*db, account, data);
            }
        };
        insert_account(&acc_no_mod_no_cache, &acc_no_mod_no_cache.0);
        insert_account(&acc_no_mod_cache, &acc_no_mod_cache.0);
        insert_account(&acc_mod_no_cache, &acc_mod_no_cache.0);
        insert_account(&acc_mod_cache, &acc_mod_cache.0);
        insert_account(&acc_del_no_cache, &acc_del_no_cache.0);
        insert_account(&acc_del_cache, &acc_del_cache.0);

        // insertStorage injects a storage slot into the database if it's after the generator
        // marker, drops the op otherwise. This is needed to seed the database with a valid
        // starting snapshot.
        let insert_storage = |account: &Hash, slot: &Hash, data: &[u8]| {
            let mut key = account.0.to_vec();
            key.extend_from_slice(&slot.0);
            if key[..] <= gen_marker[..] {
                rawdb::write_storage_snapshot(&*db, account, slot, data);
            }
        };
        for (c, s) in [
            (con_no_mod_no_cache, con_no_mod_no_cache_slot),
            (con_no_mod_cache, con_no_mod_cache_slot),
            (con_mod_no_cache, con_mod_no_cache_slot),
            (con_mod_cache, con_mod_cache_slot),
            (con_del_no_cache, con_del_no_cache_slot),
            (con_del_cache, con_del_cache_slot),
            (con_nuke_no_cache, con_nuke_no_cache_slot),
            (con_nuke_cache, con_nuke_cache_slot),
        ] {
            insert_account(&c, &c.0);
            insert_storage(&c, &s, &s.0);
        }
        rawdb::write_snapshot_root(&*db, &base_root);

        let snaps = tree_with_base(disk_layer(db.clone(), base_root, Some(gen_marker.clone())));

        // Retrieve all the data through the disk layer, ensuring they are cached
        let base = snaps.snapshot(&base_root).unwrap();

        // assertAccount ensures that an account matches the given blob if it's already covered
        // by the disk snapshot, and errors out otherwise.
        let assert_account = |base: &Arc<dyn crate::snapshot::Snapshot>, account: &Hash, data: &[u8]| {
            let r = base.account_rlp(account);
            if account.0[..] > gen_marker[..] {
                assert!(matches!(r, Err(Error::NotCoveredYet)), "test {i}: post-marker ({gen_marker:x?}) account access ({account:?}) succeeded: {r:?}");
            } else {
                assert_eq!(r.unwrap(), data, "test {i}: pre-marker account access ({account:?}) mismatch");
            }
        };
        assert_account(&base, &acc_no_mod_cache, &acc_no_mod_cache.0);
        assert_account(&base, &acc_mod_cache, &acc_mod_cache.0);
        assert_account(&base, &acc_del_cache, &acc_del_cache.0);

        // assertStorage ensures that a storage slot matches the given blob if it's already
        // covered by the disk snapshot, and errors out otherwise.
        let assert_storage = |base: &Arc<dyn crate::snapshot::Snapshot>, account: &Hash, slot: &Hash, data: &[u8]| {
            let mut key = account.0.to_vec();
            key.extend_from_slice(&slot.0);
            let r = base.storage(account, slot);
            if key[..] > gen_marker[..] {
                assert!(matches!(r, Err(Error::NotCoveredYet)), "test {i}: post-marker storage access ({account:?}:{slot:?}) succeeded: {r:?}");
            } else {
                assert_eq!(r.unwrap(), data, "test {i}: pre-marker storage access ({account:?}:{slot:?}) mismatch");
            }
        };
        assert_storage(&base, &con_no_mod_cache, &con_no_mod_cache_slot, &con_no_mod_cache_slot.0);
        assert_storage(&base, &con_mod_cache, &con_mod_cache_slot, &con_mod_cache_slot.0);
        assert_storage(&base, &con_del_cache, &con_del_cache_slot, &con_del_cache_slot.0);
        assert_storage(&base, &con_nuke_cache, &con_nuke_cache_slot, &con_nuke_cache_slot.0);

        // Modify or delete some accounts, flatten everything onto disk
        snaps
            .update(
                diff_root,
                base_root,
                HashSet::from([acc_del_no_cache, acc_del_cache, con_nuke_no_cache, con_nuke_cache]),
                HashMap::from([(acc_mod_no_cache, reverse(&acc_mod_no_cache.0)), (acc_mod_cache, reverse(&acc_mod_cache.0))]),
                HashMap::from([
                    (con_mod_no_cache, HashMap::from([(con_mod_no_cache_slot, reverse(&con_mod_no_cache_slot.0))])),
                    (con_mod_cache, HashMap::from([(con_mod_cache_slot, reverse(&con_mod_cache_slot.0))])),
                    (con_del_no_cache, HashMap::from([(con_del_no_cache_slot, Vec::new())])),
                    (con_del_cache, HashMap::from([(con_del_cache_slot, Vec::new())])),
                ]),
            )
            .unwrap_or_else(|e| panic!("test {i}: failed to update snapshot tree: {e}"));
        snaps.cap(&diff_root, 0).unwrap_or_else(|e| panic!("test {i}: failed to flatten snapshot tree: {e}"));

        // Retrieve all the data through the disk layer, ensuring they are cached
        let base = match snaps.snapshot_layer(&diff_root) {
            Some(Layer::Disk(d)) => d as Arc<dyn crate::snapshot::Snapshot>,
            _ => panic!("test {i}: update not flattend into the disk layer"),
        };
        assert_account(&base, &acc_no_mod_no_cache, &acc_no_mod_no_cache.0);
        assert_account(&base, &acc_no_mod_cache, &acc_no_mod_cache.0);
        assert_account(&base, &acc_mod_no_cache, &reverse(&acc_mod_no_cache.0));
        assert_account(&base, &acc_mod_cache, &reverse(&acc_mod_cache.0));
        assert_account(&base, &acc_del_no_cache, &[]);
        assert_account(&base, &acc_del_cache, &[]);

        assert_storage(&base, &con_no_mod_no_cache, &con_no_mod_no_cache_slot, &con_no_mod_no_cache_slot.0);
        assert_storage(&base, &con_no_mod_cache, &con_no_mod_cache_slot, &con_no_mod_cache_slot.0);
        assert_storage(&base, &con_mod_no_cache, &con_mod_no_cache_slot, &reverse(&con_mod_no_cache_slot.0));
        assert_storage(&base, &con_mod_cache, &con_mod_cache_slot, &reverse(&con_mod_cache_slot.0));
        assert_storage(&base, &con_del_no_cache, &con_del_no_cache_slot, &[]);
        assert_storage(&base, &con_del_cache, &con_del_cache_slot, &[]);
        assert_storage(&base, &con_nuke_no_cache, &con_nuke_no_cache_slot, &[]);
        assert_storage(&base, &con_nuke_cache, &con_nuke_cache_slot, &[]);

        // Retrieve all the data directly from the database, ensuring they are persisted
        let assert_db_account = |account: &Hash, data: &[u8]| {
            let blob = rawdb::read_account_snapshot(&*db, account);
            if account.0[..] > gen_marker[..] {
                assert!(blob.is_empty(), "test {i}: post-marker account database access ({account:?}) succeeded: {blob:x?}");
            } else {
                assert_eq!(blob, data, "test {i}: pre-marker account database access ({account:?}) mismatch");
            }
        };
        assert_db_account(&acc_no_mod_no_cache, &acc_no_mod_no_cache.0);
        assert_db_account(&acc_no_mod_cache, &acc_no_mod_cache.0);
        assert_db_account(&acc_mod_no_cache, &reverse(&acc_mod_no_cache.0));
        assert_db_account(&acc_mod_cache, &reverse(&acc_mod_cache.0));
        assert_db_account(&acc_del_no_cache, &[]);
        assert_db_account(&acc_del_cache, &[]);

        let assert_db_storage = |account: &Hash, slot: &Hash, data: &[u8]| {
            let mut key = account.0.to_vec();
            key.extend_from_slice(&slot.0);
            let blob = rawdb::read_storage_snapshot(&*db, account, slot);
            if key[..] > gen_marker[..] {
                assert!(blob.is_empty(), "test {i}: post-marker storage database access ({account:?}:{slot:?}) succeeded: {blob:x?}");
            } else {
                assert_eq!(blob, data, "test {i}: pre-marker storage database access ({account:?}:{slot:?}) mismatch");
            }
        };
        assert_db_storage(&con_no_mod_no_cache, &con_no_mod_no_cache_slot, &con_no_mod_no_cache_slot.0);
        assert_db_storage(&con_no_mod_cache, &con_no_mod_cache_slot, &con_no_mod_cache_slot.0);
        assert_db_storage(&con_mod_no_cache, &con_mod_no_cache_slot, &reverse(&con_mod_no_cache_slot.0));
        assert_db_storage(&con_mod_cache, &con_mod_cache_slot, &reverse(&con_mod_cache_slot.0));
        assert_db_storage(&con_del_no_cache, &con_del_no_cache_slot, &[]);
        assert_db_storage(&con_del_cache, &con_del_cache_slot, &[]);
        assert_db_storage(&con_nuke_no_cache, &con_nuke_no_cache_slot, &[]);
        assert_db_storage(&con_nuke_cache, &con_nuke_cache_slot, &[]);
    }
}

// Tests that when the bottom-most diff layer is merged into the disk layer whether the
// corresponding generator is persisted correctly.
#[test]
fn disk_generator_persistence() {
    let _s = serial();
    let acc_one = random_hash();
    let acc_two = random_hash();
    let acc_one_slot_one = random_hash();
    let acc_one_slot_two = random_hash();

    let acc_three = random_hash();
    let acc_three_slot = random_hash();
    let base_root = random_hash();
    let diff_root = random_hash();
    let diff_two_root = random_hash();
    let mut gen_marker = random_hash().0.to_vec();
    gen_marker.extend_from_slice(&random_hash().0);

    // Testing scenario 1, the disk layer is still under the construction.
    let db = Arc::new(MemoryDb::new());

    rawdb::write_account_snapshot(&*db, &acc_one, &acc_one.0);
    rawdb::write_storage_snapshot(&*db, &acc_one, &acc_one_slot_one, &acc_one_slot_one.0);
    rawdb::write_storage_snapshot(&*db, &acc_one, &acc_one_slot_two, &acc_one_slot_two.0);
    rawdb::write_snapshot_root(&*db, &base_root);

    let snaps = tree_with_base(disk_layer(db.clone(), base_root, Some(gen_marker.clone())));
    // Modify or delete some accounts, flatten everything onto disk
    snaps
        .update(diff_root, base_root, HashSet::new(), HashMap::from([(acc_two, acc_two.0.to_vec())]), HashMap::new())
        .expect("failed to update snapshot tree");
    snaps.cap(&diff_root, 0).expect("failed to flatten snapshot tree");
    let blob = rawdb::read_snapshot_generator(&*db);
    let generator: crate::journal::JournalGenerator = quorum_rlp::decode(&blob).expect("Failed to decode snapshot generator");
    assert_eq!(generator.marker, gen_marker, "Generator marker is not matched");

    // Test scenario 2, the disk layer is fully generated
    // Modify or delete some accounts, flatten everything onto disk
    snaps
        .update(
            diff_two_root,
            diff_root,
            HashSet::new(),
            HashMap::from([(acc_three, acc_three.0.to_vec())]),
            HashMap::from([(acc_three, HashMap::from([(acc_three_slot, acc_three_slot.0.to_vec())]))]),
        )
        .expect("failed to update snapshot tree");
    let disk = snaps.disk_layer().unwrap();
    disk.inner.write().unwrap().gen_marker = None; // Construction finished
    snaps.cap(&diff_two_root, 0).expect("failed to flatten snapshot tree");

    let blob = rawdb::read_snapshot_generator(&*db);
    let generator: crate::journal::JournalGenerator = quorum_rlp::decode(&blob).expect("Failed to decode snapshot generator");
    assert!(generator.marker.is_empty(), "Failed to update snapshot generator");
}

// Tests that merging something into a disk layer persists it into the database and invalidates
// any previously written and cached values, discarding anything after the in-progress generation
// marker.
//
// This test case is a tiny specialized case of TestDiskPartialMerge, which tests when the
// snapshot is not fully generated yet and a mid-account is being generated (Go leaves this
// test empty).
#[test]
fn disk_mid_account_partial_merge() {}

// TestDiskSeek tests that seek-operations work on the disk layer
#[test]
fn disk_seek() {
    let _s = serial();
    // Create some accounts in the disk layer
    let dir = tempdir("disklayer-test");
    let diskdb = quorum_ethdb::leveldb::LevelDb::new(&dir, 256, 0, "", false).expect("leveldb");
    let db = quorum_ethdb::rawdb::new_database(Arc::new(diskdb));

    // Fill even keys [0,2,4...]
    let mut i = 0u32;
    while i < 0xff {
        let mut acc = Hash::ZERO;
        acc.0[0] = i as u8;
        rawdb::write_account_snapshot(&*db, &acc, &acc.0);
        i += 2;
    }
    // Add an 'higher' key, with incorrect (higher) prefix
    let high_key = vec![rawdb::SNAPSHOT_ACCOUNT_PREFIX[0] + 1];
    db.put(&high_key, &[0xff, 0xff]).unwrap();

    let base_root = random_hash();
    rawdb::write_snapshot_root(&*db, &base_root);

    let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(crate::KvAdapter(db.clone()));
    let snaps = tree_with_base(disk_layer(kv, base_root, None));
    // Test some different seek positions
    let cases: [(u8, u8); 5] = [
        (0xff, 0x55), // this should exit immediately without checking key
        (0x01, 0x02),
        (0xfe, 0xfe),
        (0xfd, 0xfe),
        (0x00, 0x00),
    ];
    for (i, (pos, expkey)) in cases.iter().enumerate() {
        let mut seek = Hash::ZERO;
        seek.0[0] = *pos;
        let mut it = snaps.account_iterator(&base_root, &seek).unwrap_or_else(|e| panic!("case {i}, error: {e}"));
        let mut count = 0;
        while it.next() {
            let k = it.hash().0[0];
            let v = it.account().unwrap()[0];
            if let Some(e) = it.error() {
                panic!("test {i}, item {count}, error: {e}");
            }
            if count == 0 && k != *expkey {
                panic!("test {i}, item {count}, got {k} exp {expkey}");
            }
            count += 1;
            assert_eq!(v, k, "test {i}, item {count}, value wrong");
        }
        it.release();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn tempdir(prefix: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("{prefix}-{:016x}", rand_u64()));
    std::fs::create_dir_all(&p).unwrap();
    p
}
