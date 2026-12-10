//! Port of `snapshot_test.go`.

use std::collections::HashMap;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;

use super::helpers::*;
use crate::error::Error;
use crate::snapshot::Layer;

fn set_account(key: &str) -> HashMap<Hash, Vec<u8>> {
    HashMap::from([(h(key), random_account())])
}

fn update(tree: &crate::snapshot::Tree, root: &str, parent: &str, accounts: HashMap<Hash, Vec<u8>>) {
    tree.update(h(root), h(parent), Default::default(), accounts, Default::default()).unwrap();
}

// Tests that if a disk layer becomes stale, no active external references will
// be returned with junk data. This version of the test flattens every diff layer
// to check internal corner case around the bottom-most memory accumulator.
#[test]
fn disk_layer_external_invalidation_full_flatten() {
    let _s = serial();
    // Create an empty base layer and a snapshot tree out of it
    let base = disk_layer(std::sync::Arc::new(MemoryDb::new()), h("0x01"), None);
    let snaps = tree_with_base(base.clone());

    // Retrieve a reference to the base and commit a diff on top
    let r = snaps.snapshot(&base.root).unwrap();

    let accounts = HashMap::from([(h("0xa1"), random_account())]);
    snaps.update(h("0x02"), h("0x01"), Default::default(), accounts, Default::default()).expect("failed to create a diff layer");
    assert_eq!(snaps.layer_count(), 2, "pre-cap layer count mismatch");

    // Commit the diff layer onto the disk and ensure it's persisted
    snaps.cap(&h("0x02"), 0).expect("failed to merge diff layer onto disk");
    // Since the base layer was modified, ensure that data retrieval on the external reference
    // fail
    assert!(matches!(r.account(&h("0x01")), Err(Error::SnapshotStale)), "stale reference returned account");
    assert!(matches!(r.storage(&h("0xa1"), &h("0xb1")), Err(Error::SnapshotStale)), "stale reference returned storage slot");
    assert_eq!(snaps.layer_count(), 1, "post-cap layer count mismatch");
}

// Tests that if a disk layer becomes stale, no active external references will
// be returned with junk data. This version of the test retains the bottom diff
// layer to check the usual mode of operation where the accumulator is retained.
#[test]
fn disk_layer_external_invalidation_partial_flatten() {
    let _s = serial();
    let base = disk_layer(std::sync::Arc::new(MemoryDb::new()), h("0x01"), None);
    let snaps = tree_with_base(base.clone());

    let r = snaps.snapshot(&base.root).unwrap();

    let accounts = HashMap::from([(h("0xa1"), random_account())]);
    snaps.update(h("0x02"), h("0x01"), Default::default(), accounts.clone(), Default::default()).expect("failed to create a diff layer");
    snaps.update(h("0x03"), h("0x02"), Default::default(), accounts, Default::default()).expect("failed to create a diff layer");
    assert_eq!(snaps.layer_count(), 3, "pre-cap layer count mismatch");

    // Commit the diff layer onto the disk and ensure it's persisted
    set_limit(0);
    snaps.cap(&h("0x03"), 1).expect("failed to merge accumulator onto disk");

    assert!(matches!(r.account(&h("0x01")), Err(Error::SnapshotStale)), "stale reference returned account");
    assert!(matches!(r.storage(&h("0xa1"), &h("0xb1")), Err(Error::SnapshotStale)), "stale reference returned storage slot");
    assert_eq!(snaps.layer_count(), 2, "post-cap layer count mismatch");
}

// Tests that if a diff layer becomes stale, no active external references will
// be returned with junk data. This version of the test retains the bottom diff
// layer to check the usual mode of operation where the accumulator is retained.
#[test]
fn diff_layer_external_invalidation_partial_flatten() {
    let _s = serial();
    let base = disk_layer(std::sync::Arc::new(MemoryDb::new()), h("0x01"), None);
    let snaps = tree_with_base(base);

    let accounts = HashMap::from([(h("0xa1"), random_account())]);
    for (r, p) in [("0x02", "0x01"), ("0x03", "0x02"), ("0x04", "0x03")] {
        snaps.update(h(r), h(p), Default::default(), accounts.clone(), Default::default()).expect("failed to create a diff layer");
    }
    assert_eq!(snaps.layer_count(), 4, "pre-cap layer count mismatch");

    // Obtain a reference to the bottom-most diff layer
    let r = snaps.snapshot(&h("0x02")).unwrap();

    // Flatten the diff layers into the bottom accumulator
    let exp = snaps.layer_count();
    snaps.cap(&h("0x04"), 2000).expect("failed to flatten diff layer into accumulator");
    assert_eq!(snaps.layer_count(), exp, "layers modified");

    snaps.cap(&h("0x04"), 1).expect("failed to flatten diff layer into accumulator");

    // Since the accumulator diff layer was modified, ensure that data retrieval on the
    // external reference fail
    assert!(matches!(r.account(&h("0x01")), Err(Error::SnapshotStale)), "stale reference returned account");
    assert!(matches!(r.storage(&h("0xa1"), &h("0xb1")), Err(Error::SnapshotStale)), "stale reference returned storage slot");
    assert_eq!(snaps.layer_count(), 3, "post-cap layer count mismatch");
}

// TestPostCapBasicDataAccess tests some functionality regarding capping/flattening.
#[test]
fn post_cap_basic_data_access() {
    let _s = serial();
    let base = disk_layer(std::sync::Arc::new(MemoryDb::new()), h("0x01"), None);
    let snaps = tree_with_base(base);
    // The lowest difflayer
    update(&snaps, "0xa1", "0x01", set_account("0xa1"));
    update(&snaps, "0xa2", "0xa1", set_account("0xa2"));
    update(&snaps, "0xb2", "0xa1", set_account("0xb2"));
    update(&snaps, "0xa3", "0xa2", set_account("0xa3"));
    update(&snaps, "0xb3", "0xb2", set_account("0xb3"));

    // checkExist verifies if an account exists in a snapshot
    let check_exist = |layer: &crate::difflayer::DiffLayer, key: &str| match layer.account(&h(key)) {
        Ok(Some(_)) => Ok(()),
        _ => Err(format!("expected {} to exist, got nil", h(key).to_hex())),
    };
    // shouldErr checks that an account access errors as expected
    let should_err = |layer: &crate::difflayer::DiffLayer, key: &str| match layer.account(&h(key)) {
        Err(_) => Ok(()),
        Ok(data) => Err(format!("expected error, got data {data:?}")),
    };
    let snap = diff_of(&snaps, &h("0xb3"));
    check_exist(&snap, "0xa1").unwrap();
    check_exist(&snap, "0xb2").unwrap();
    check_exist(&snap, "0xb3").unwrap();

    // Cap to a bad root should fail
    assert!(snaps.cap(&h("0x1337"), 0).is_err(), "expected error, got none");

    // Now, merge the a-chain
    let _ = snaps.cap(&h("0xa3"), 0);

    // At this point, a2 got merged into a1. Thus, a1 is now modified, and as a1 is the
    // parent of b2, b2 should no longer be able to iterate into parent.

    // These should still be accessible
    check_exist(&snap, "0xb2").unwrap();
    check_exist(&snap, "0xb3").unwrap();

    // But these would need iteration into the modified parent
    should_err(&snap, "0xa1").unwrap();
    should_err(&snap, "0xa2").unwrap();
    should_err(&snap, "0xa3").unwrap();

    // Now, merge it again, just for fun. It should now error, since a3 is a disk layer
    assert!(snaps.cap(&h("0xa3"), 0).is_err(), "expected error capping the disk layer, got none");
}

// TestSnaphots tests the functionality for retrieving the layers
// according to the given root.
#[test]
fn snapshots() {
    let _s = serial();
    let make_root = |height: u64| {
        let mut buffer = [0u8; 8];
        buffer.copy_from_slice(&height.to_be_bytes());
        Hash::from_slice(&buffer)
    };
    let base = disk_layer(std::sync::Arc::new(MemoryDb::new()), make_root(1), None);
    let snaps = tree_with_base(base);
    // Construct the snapshots with 129 layers, flattening whatever's above that
    let mut last = h("0x01");
    let mut head = Hash::ZERO;
    for i in 0..129u64 {
        head = make_root(i + 2);
        snaps.update(head, last, Default::default(), set_account(&format!("{}", i + 2)), Default::default()).unwrap();
        last = head;
        snaps.cap(&head, 128).unwrap(); // 130 layers (128 diffs + 1 accumulator + 1 disk)
    }
    struct Case {
        limit: usize,
        nodisk: bool,
        expected: usize,
        expect_bottom: Hash,
    }
    let cases = [
        Case { limit: 0, nodisk: false, expected: 0, expect_bottom: Hash::ZERO },
        Case { limit: 64, nodisk: false, expected: 64, expect_bottom: make_root(129 + 2 - 64) },
        Case { limit: 128, nodisk: false, expected: 128, expect_bottom: make_root(3) }, // Normal diff layers, no accumulator
        Case { limit: 129, nodisk: true, expected: 129, expect_bottom: make_root(2) },  // All diff layers, including accumulator
        Case { limit: 130, nodisk: false, expected: 130, expect_bottom: make_root(1) }, // All diff layers + disk layer
    ];
    for (i, c) in cases.iter().enumerate() {
        let layers = snaps.snapshots(&head, c.limit, c.nodisk);
        assert_eq!(layers.len(), c.expected, "non-overflow test {i}: returned snapshot layers are mismatched");
        if layers.is_empty() {
            continue;
        }
        let bottommost = layers.last().unwrap();
        assert_eq!(bottommost.root(), c.expect_bottom, "non-overflow test {i}: snapshot mismatch");
    }
    // Above we've tested the normal capping, which leaves the accumulator live.
    // Test that if the bottommost accumulator diff layer overflows the allowed
    // memory limit, the snapshot tree gets capped to one less layer.
    // Resize the accumulator to force overflow
    set_limit(0);
    snaps.cap(&head, 128).unwrap(); // 129 (128 diffs + 1 overflown accumulator + 1 disk)

    let cases = [
        Case { limit: 0, nodisk: false, expected: 0, expect_bottom: Hash::ZERO },
        Case { limit: 64, nodisk: false, expected: 64, expect_bottom: make_root(129 + 2 - 64) },
        Case { limit: 128, nodisk: false, expected: 128, expect_bottom: make_root(3) }, // All diff layers, accumulator was flattened
        Case { limit: 129, nodisk: true, expected: 128, expect_bottom: make_root(3) },  // All diff layers, accumulator was flattened
        Case { limit: 130, nodisk: false, expected: 129, expect_bottom: make_root(2) }, // All diff layers + disk layer
    ];
    for (i, c) in cases.iter().enumerate() {
        let layers = snaps.snapshots(&head, c.limit, c.nodisk);
        assert_eq!(layers.len(), c.expected, "overflow test {i}: returned snapshot layers are mismatched");
        if layers.is_empty() {
            continue;
        }
        let bottommost = layers.last().unwrap();
        assert_eq!(bottommost.root(), c.expect_bottom, "overflow test {i}: snapshot mismatch");
    }
}

#[allow(dead_code)]
fn _layer_is_used(_: Layer) {}
