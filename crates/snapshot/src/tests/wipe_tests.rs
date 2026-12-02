//! Port of `wipe_test.go`.

use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb;
use quorum_ethdb::{Iteratee, KeyValueWriter};

use super::helpers::*;
use crate::wipe::wipe_snapshot;

// Tests that given a database with random data content, all parts of a snapshot can be
// crudely wiped out.
#[test]
fn wipe() {
    // Create a database with some random snapshot data
    let db = MemoryDb::new();
    for _ in 0..128 {
        let account = random_hash();
        rawdb::write_account_snapshot(&db, &account, &random_hash().0);
        for _ in 0..1024 {
            rawdb::write_storage_snapshot(&db, &account, &random_hash(), &random_hash().0);
        }
    }
    rawdb::write_snapshot_root(&db, &random_hash());

    // Add some random non-snapshot data too to make wiping harder
    for _ in 0..65536 {
        // Generate a key that's the wrong length for a state snapshot item
        let mut keysize = 0;
        while keysize == 0 || keysize == 32 || keysize == 64 {
            keysize = 8 + rand_below(64) as usize; // +8 to ensure we will "never" randomize duplicates
        }
        // Randomize the suffix, dedup and inject it under the snapshot namespace
        let keysuffix = random_bytes(keysize);
        let mut key = if rand_below(2) == 0 { rawdb::SNAPSHOT_ACCOUNT_PREFIX.to_vec() } else { rawdb::SNAPSHOT_STORAGE_PREFIX.to_vec() };
        key.extend_from_slice(&keysuffix);
        db.put(&key, &random_hash().0).unwrap();
    }
    // Sanity check that all the keys are present
    let count_items = |db: &MemoryDb| {
        let mut items = 0;
        let mut it = db.new_iterator(rawdb::SNAPSHOT_ACCOUNT_PREFIX, &[]);
        while it.next() {
            if it.key().len() == rawdb::SNAPSHOT_ACCOUNT_PREFIX.len() + 32 {
                items += 1;
            }
        }
        it.release();
        let mut it = db.new_iterator(rawdb::SNAPSHOT_STORAGE_PREFIX, &[]);
        while it.next() {
            if it.key().len() == rawdb::SNAPSHOT_STORAGE_PREFIX.len() + 64 {
                items += 1;
            }
        }
        it.release();
        items
    };
    let items = count_items(&db);
    assert_eq!(items, 128 + 128 * 1024, "snapshot size mismatch");
    assert_ne!(rawdb::read_snapshot_root(&db), Hash::ZERO, "snapshot block marker mismatch");

    // Wipe all snapshot entries from the database
    let db: Arc<MemoryDb> = Arc::new(db);
    wipe_snapshot(db.clone(), true).wait();

    // Iterate over the database end ensure no snapshot information remains
    assert_eq!(count_items(&db), 0, "snapshot entry remained after wipe");
    assert_eq!(rawdb::read_snapshot_root(&*db), Hash::ZERO, "snapshot block marker remained after wipe");

    // Iterate over the database and ensure miscellaneous items are present
    let mut items = 0;
    let mut it = db.new_iterator(&[], &[]);
    while it.next() {
        items += 1;
    }
    it.release();
    assert_eq!(items, 65536, "misc item count mismatch");
}
