//! Port of `iterator_test.go`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;

use super::helpers::*;
use crate::difflayer::DiffLayer;
use crate::error::Error;
use crate::iterator::{AccountIterator, SnapIterator, StorageIterator};
use crate::iterator_fast::FastIterator;
use crate::snapshot::{diff_to_disk, Layer, Tree};

// TestAccountIteratorBasics tests some simple single-layer(diff and disk) iteration
#[test]
fn account_iterator_basics() {
    let _s = serial();
    let mut destructs = HashSet::new();
    let mut accounts = HashMap::new();
    let mut storage = HashMap::new();
    // Fill up a parent
    for _ in 0..100 {
        let hh = random_hash();
        accounts.insert(hh, random_account());
        if rand_below(4) == 0 {
            destructs.insert(hh);
        }
        if rand_below(2) == 0 {
            storage.insert(hh, HashMap::from([(random_hash(), random_bytes(32))]));
        }
    }
    // Add some (identical) layers on top
    let diff_layer = DiffLayer::new(Layer::Disk(empty_layer()), Hash::ZERO, destructs, accounts, storage);
    let mut it = Layer::Diff(diff_layer.clone()).account_iterator(&Hash::ZERO);
    verify_account_iterator(100, &mut *it, false); // Nil is allowed for single layer iterator

    let disk = diff_to_disk(diff_layer.root, &diff_layer.inner.read().unwrap());
    let mut it = Layer::Disk(disk).account_iterator(&Hash::ZERO);
    verify_account_iterator(100, &mut *it, false); // Nil is allowed for single layer iterator
}

// TestStorageIteratorBasics tests some simple single-layer(diff and disk) iteration for storage
#[test]
fn storage_iterator_basics() {
    let _s = serial();
    let mut nil_storage: HashMap<Hash, usize> = HashMap::new();
    let mut accounts = HashMap::new();
    let mut storage = HashMap::new();
    // Fill some random data
    for _ in 0..10 {
        let hh = random_hash();
        accounts.insert(hh, random_account());

        let mut acc_storage = HashMap::new();
        let mut nilstorage = 0;
        for _ in 0..100 {
            if rand_below(2) == 0 {
                acc_storage.insert(random_hash(), random_bytes(32));
            } else {
                acc_storage.insert(random_hash(), Vec::new()); // delete slot
                nilstorage += 1;
            }
        }
        storage.insert(hh, acc_storage);
        nil_storage.insert(hh, nilstorage);
    }
    let diff_layer = DiffLayer::new(Layer::Disk(empty_layer()), Hash::ZERO, HashSet::new(), accounts.clone(), storage);
    for account in accounts.keys() {
        let (mut it, _) = Layer::Diff(diff_layer.clone()).storage_iterator(account, &Hash::ZERO);
        verify_storage_iterator(100, &mut *it, false); // Nil is allowed for single layer iterator
    }
    let disk = diff_to_disk(diff_layer.root, &diff_layer.inner.read().unwrap());
    for account in accounts.keys() {
        let (mut it, _) = Layer::Disk(disk.clone()).storage_iterator(account, &Hash::ZERO);
        verify_storage_iterator(100 - nil_storage[account], &mut *it, false); // Nil is allowed for single layer iterator
    }
}

/// A fast-iterator input over a sorted list of hash tails (Go `testIterator`, which
/// is used there on an iterator whose `Next` drops the first element before reading it; this
/// one positions on the first element on the first call so the merge is actually checked).
struct TestIterator {
    values: Vec<u8>,
    pos: isize,
}

impl SnapIterator for TestIterator {
    fn next(&mut self) -> bool {
        self.pos += 1;
        (self.pos as usize) < self.values.len()
    }
    fn error(&self) -> Option<Error> {
        None
    }
    fn hash(&self) -> Hash {
        Hash::from_slice(&[self.values[self.pos as usize]])
    }
    fn release(&mut self) {}
}

impl StorageIterator for TestIterator {
    fn slot(&mut self) -> Option<Vec<u8>> {
        Some(vec![1])
    }
}

#[test]
fn fast_iterator_basics() {
    struct TestCase {
        lists: Vec<Vec<u8>>,
        exp_keys: Vec<u8>,
    }
    for (i, tc) in [
        TestCase {
            lists: vec![vec![0, 1, 8], vec![1, 2, 8], vec![2, 9], vec![4], vec![7, 14, 15], vec![9, 13, 15, 16]],
            exp_keys: vec![0, 1, 2, 4, 7, 8, 9, 13, 14, 15, 16],
        },
        TestCase {
            lists: vec![vec![0, 8], vec![1, 2, 8], vec![7, 14, 15], vec![8, 9], vec![9, 10], vec![10, 13, 15, 16]],
            exp_keys: vec![0, 1, 2, 7, 8, 9, 10, 13, 14, 15, 16],
        },
    ]
    .into_iter()
    .enumerate()
    {
        let iterators: Vec<(Box<dyn StorageIterator>, usize)> = tc
            .lists
            .iter()
            .enumerate()
            .map(|(i, data)| (Box::new(TestIterator { values: data.clone(), pos: -1 }) as Box<dyn StorageIterator>, i))
            .collect();
        let mut fi = FastIterator::for_test(iterators, true);
        let mut count = 0;
        while fi.next() {
            let got = fi.hash().0[31];
            assert_eq!(got, tc.exp_keys[count], "tc {i}, [{count}]");
            count += 1;
        }
        assert_eq!(count, tc.exp_keys.len(), "tc {i}: key count");
    }
}

fn verify_account_iterator(exp_count: usize, it: &mut dyn AccountIterator, verify_values: bool) {
    let mut count = 0;
    let mut last = Hash::ZERO;
    while it.next() {
        let hash = it.hash();
        assert!(last.0[..] < hash.0[..], "wrong order: {last:?} >= {hash:?}");
        count += 1;
        if verify_values {
            assert!(it.account().map_or(false, |a| !a.is_empty()), "iterator returned nil-value for hash {hash:?}");
        }
        last = hash;
    }
    assert_eq!(count, exp_count, "iterator count mismatch");
    if let Some(err) = it.error() {
        panic!("iterator failed: {err}");
    }
}

fn verify_storage_iterator(exp_count: usize, it: &mut dyn StorageIterator, verify_values: bool) {
    let mut count = 0;
    let mut last = Hash::ZERO;
    while it.next() {
        let hash = it.hash();
        assert!(last.0[..] < hash.0[..], "wrong order: {last:?} >= {hash:?}");
        count += 1;
        if verify_values {
            assert!(it.slot().map_or(false, |a| !a.is_empty()), "iterator returned nil-value for hash {hash:?}");
        }
        last = hash;
    }
    assert_eq!(count, exp_count, "iterator count mismatch");
    if let Some(err) = it.error() {
        panic!("iterator failed: {err}");
    }
}

fn base_tree() -> Tree {
    tree_with_base(disk_layer(Arc::new(MemoryDb::new()), h("0x01"), None))
}

fn upd(
    snaps: &Tree,
    root: &str,
    parent: &str,
    destructs: HashSet<Hash>,
    accounts: HashMap<Hash, Vec<u8>>,
    storage: HashMap<Hash, HashMap<Hash, Vec<u8>>>,
) {
    snaps.update(h(root), h(parent), destructs, accounts, storage).unwrap();
}

fn head_diff(snaps: &Tree, root: &str) -> Arc<DiffLayer> {
    diff_of(snaps, &h(root))
}

// TestAccountIteratorTraversal tests some simple multi-layer iteration.
#[test]
fn account_iterator_traversal() {
    let _s = serial();
    let snaps = base_tree();

    // Stack three diff layers on top with various overlaps
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa", "0xee", "0xff", "0xf0"]), Default::default());
    upd(&snaps, "0x03", "0x02", no_destructs(), random_account_set(&["0xbb", "0xdd", "0xf0"]), Default::default());
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0xcc", "0xf0", "0xff"]), Default::default());

    // Verify the single and multi-layer iterators
    let head = head_diff(&snaps, "0x04");

    let mut it = Layer::Diff(head.clone()).account_iterator(&Hash::ZERO);
    verify_account_iterator(3, &mut *it, false);
    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(7, &mut *it, true);

    let mut it = snaps.account_iterator(&h("0x04"), &Hash::ZERO).unwrap();
    verify_account_iterator(7, &mut *it, true);
    it.release();

    // Test after persist some bottom-most layers into the disk, the functionalities still
    // work.
    set_limit(0); // Force pushing the bottom-most layer into disk
    snaps.cap(&h("0x04"), 2).unwrap();
    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(7, &mut *it, true);

    let mut it = snaps.account_iterator(&h("0x04"), &Hash::ZERO).unwrap();
    verify_account_iterator(7, &mut *it, true);
    it.release();
}

#[test]
fn storage_iterator_traversal() {
    let _s = serial();
    let snaps = base_tree();

    // Stack three diff layers on top with various overlaps
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x01", "0x02", "0x03"]], &[]));
    upd(&snaps, "0x03", "0x02", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x04", "0x05", "0x06"]], &[]));
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x01", "0x02", "0x03"]], &[]));

    // Verify the single and multi-layer iterators
    let head = head_diff(&snaps, "0x04");

    let (mut diff_iter, _) = Layer::Diff(head.clone()).storage_iterator(&h("0xaa"), &Hash::ZERO);
    verify_storage_iterator(3, &mut *diff_iter, false);

    let mut it = head.new_binary_storage_iterator(&h("0xaa"));
    verify_storage_iterator(6, &mut *it, true);

    let mut it = snaps.storage_iterator(&h("0x04"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(6, &mut *it, true);
    it.release();

    // Test after persist some bottom-most layers into the disk, the functionalities still
    // work.
    set_limit(0); // Force pushing the bottom-most layer into disk
    snaps.cap(&h("0x04"), 2).unwrap();
    let mut it = head.new_binary_storage_iterator(&h("0xaa"));
    verify_storage_iterator(6, &mut *it, true);

    let mut it = snaps.storage_iterator(&h("0x04"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(6, &mut *it, true);
    it.release();
}

fn layered_values() -> Vec<HashMap<Hash, Vec<u8>>> {
    let mut m: Vec<HashMap<Hash, Vec<u8>>> = (0..8).map(|_| HashMap::new()).collect();
    for i in 2u8..0xff {
        let mut key = Hash::ZERO;
        key.0[0] = i;
        let val = |layer: usize| format!("layer-{layer}, key {i}").into_bytes();
        m[0].insert(key, val(0));
        if i > 20 && i % 2 == 0 {
            m[1].insert(key, val(1));
        }
        if i % 4 == 0 {
            m[2].insert(key, val(2));
        }
        if i % 7 == 0 {
            m[3].insert(key, val(3));
        }
        if i % 8 == 0 {
            m[4].insert(key, val(4));
        }
        if i > 50 || i < 85 {
            m[5].insert(key, val(5));
        }
        if i % 64 == 0 {
            m[6].insert(key, val(6));
        }
        if i % 128 == 0 {
            m[7].insert(key, val(7));
        }
    }
    m
}

// TestAccountIteratorTraversalValues tests some multi-layer iteration, where we
// also expect the correct values to show up.
#[test]
fn account_iterator_traversal_values() {
    let _s = serial();
    let snaps = base_tree();
    let layers = layered_values();
    for (i, l) in layers.iter().enumerate() {
        upd(&snaps, &format!("0x{:02x}", i + 2), &format!("0x{:02x}", i + 1), no_destructs(), l.clone(), Default::default());
    }
    let check = |snaps: &Tree| {
        let head = snaps.snapshot(&h("0x09")).unwrap();
        let mut it = snaps.account_iterator(&h("0x09"), &Hash::ZERO).unwrap();
        while it.next() {
            let hash = it.hash();
            let want = head.account_rlp(&hash).expect("failed to retrieve expected account");
            let have = it.account().unwrap_or_default();
            assert_eq!(want, have, "hash {hash:?}: account mismatch");
        }
        it.release();
    };
    check(&snaps);
    // Test after persist some bottom-most layers into the disk, the functionalities still
    // work.
    set_limit(0); // Force pushing the bottom-most layer into disk
    snaps.cap(&h("0x09"), 2).unwrap();
    check(&snaps);
}

#[test]
fn storage_iterator_traversal_values() {
    let _s = serial();
    let snaps = base_tree();
    let wrap_storage = |storage: &HashMap<Hash, Vec<u8>>| HashMap::from([(h("0xaa"), storage.clone())]);
    let l = layered_values();
    // The Go test updates layer 0x07 with `e` again instead of `f`; kept as is.
    let order = [0usize, 1, 2, 3, 4, 4, 6, 7];
    for (i, idx) in order.iter().enumerate() {
        upd(
            &snaps,
            &format!("0x{:02x}", i + 2),
            &format!("0x{:02x}", i + 1),
            no_destructs(),
            random_account_set(&["0xaa"]),
            wrap_storage(&l[*idx]),
        );
    }
    let check = |snaps: &Tree| {
        let head = snaps.snapshot(&h("0x09")).unwrap();
        let mut it = snaps.storage_iterator(&h("0x09"), &h("0xaa"), &Hash::ZERO).unwrap();
        while it.next() {
            let hash = it.hash();
            let want = head.storage(&h("0xaa"), &hash).expect("failed to retrieve expected storage slot");
            let have = it.slot().unwrap_or_default();
            assert_eq!(want, have, "hash {hash:?}: slot mismatch");
        }
        it.release();
    };
    check(&snaps);
    // Test after persist some bottom-most layers into the disk, the functionalities still
    // work.
    set_limit(0); // Force pushing the bottom-most layer into disk
    snaps.cap(&h("0x09"), 2).unwrap();
    check(&snaps);
}

// This testcase is notorious, all layers contain the exact same 200 accounts.
#[test]
fn account_iterator_large_traversal() {
    let _s = serial();
    // Create a custom account factory to recreate the same addresses
    let make_accounts = |num: usize| -> HashMap<Hash, Vec<u8>> {
        (0..num)
            .map(|i| {
                let mut hh = Hash::ZERO;
                hh.0[..8].copy_from_slice(&((i + 1) as u64).to_be_bytes());
                (hh, random_account())
            })
            .collect()
    };
    // Build up a large stack of snapshots
    let snaps = base_tree();
    for i in 1..128 {
        upd(&snaps, &format!("0x{:02x}", i + 1), &format!("0x{:02x}", i), no_destructs(), make_accounts(200), Default::default());
    }
    // Iterate the entire stack and ensure everything is hit only once
    let head = head_diff(&snaps, "0x80");
    let mut it = Layer::Diff(head.clone()).account_iterator(&Hash::ZERO);
    verify_account_iterator(200, &mut *it, false);
    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(200, &mut *it, true);

    let mut it = snaps.account_iterator(&h("0x80"), &Hash::ZERO).unwrap();
    verify_account_iterator(200, &mut *it, true);
    it.release();

    // Test after persist some bottom-most layers into the disk, the functionalities still
    // work.
    set_limit(0); // Force pushing the bottom-most layer into disk
    snaps.cap(&h("0x80"), 2).unwrap();

    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(200, &mut *it, true);

    let mut it = snaps.account_iterator(&h("0x80"), &Hash::ZERO).unwrap();
    verify_account_iterator(200, &mut *it, true);
    it.release();
}

// TestAccountIteratorFlattening tests what happens when we
// - have a live iterator on child C (parent C1 -> C2 .. CN)
// - flattens C2 all the way into CN
// - continues iterating
#[test]
fn account_iterator_flattening() {
    let _s = serial();
    let snaps = base_tree();
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa", "0xee", "0xff", "0xf0"]), Default::default());
    upd(&snaps, "0x03", "0x02", no_destructs(), random_account_set(&["0xbb", "0xdd", "0xf0"]), Default::default());
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0xcc", "0xf0", "0xff"]), Default::default());

    // Create an iterator and flatten the data from underneath it
    let mut it = snaps.account_iterator(&h("0x04"), &Hash::ZERO).unwrap();
    snaps.cap(&h("0x04"), 1).expect("failed to flatten snapshot stack");
    it.release();
}

#[test]
fn account_iterator_seek() {
    let _s = serial();
    let snaps = base_tree();
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa", "0xee", "0xff", "0xf0"]), Default::default());
    upd(&snaps, "0x03", "0x02", no_destructs(), random_account_set(&["0xbb", "0xdd", "0xf0"]), Default::default());
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0xcc", "0xf0", "0xff"]), Default::default());

    // Account set is now
    // 02: aa, ee, f0, ff
    // 03: aa, bb, dd, ee, f0 (, f0), ff
    // 04: aa, bb, cc, dd, ee, f0 (, f0), ff (, ff)
    // Construct various iterators and ensure their traversal is correct
    let cases: [(&str, &str, usize); 9] = [
        ("0x02", "0xdd", 3),  // expected: ee, f0, ff
        ("0x02", "0xaa", 4),  // expected: aa, ee, f0, ff
        ("0x02", "0xff", 1),  // expected: ff
        ("0x02", "0xff1", 0), // expected: nothing
        ("0x04", "0xbb", 6),  // expected: bb, cc, dd, ee, f0, ff
        ("0x04", "0xef", 2),  // expected: f0, ff
        ("0x04", "0xf0", 2),  // expected: f0, ff
        ("0x04", "0xff", 1),  // expected: ff
        ("0x04", "0xff1", 0), // expected: nothing
    ];
    for (root, seek, count) in cases {
        let mut it = snaps.account_iterator(&h(root), &h(seek)).unwrap();
        verify_account_iterator(count, &mut *it, true);
        it.release();
    }
}

#[test]
fn storage_iterator_seek() {
    let _s = serial();
    let snaps = base_tree();
    // Stack three diff layers on top with various overlaps
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x01", "0x03", "0x05"]], &[]));
    upd(&snaps, "0x03", "0x02", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x02", "0x05", "0x06"]], &[]));
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x01", "0x05", "0x08"]], &[]));

    // Account set is now
    // 02: 01, 03, 05
    // 03: 01, 02, 03, 05 (, 05), 06
    // 04: 01(, 01), 02, 03, 05(, 05, 05), 06, 08
    // Construct various iterators and ensure their traversal is correct
    let cases: [(&str, &str, usize); 8] = [
        ("0x02", "0x01", 3), // expected: 01, 03, 05
        ("0x02", "0x02", 2), // expected: 03, 05
        ("0x02", "0x5", 1),  // expected: 05
        ("0x02", "0x6", 0),  // expected: nothing
        ("0x04", "0x01", 6), // expected: 01, 02, 03, 05, 06, 08
        ("0x04", "0x05", 3), // expected: 05, 06, 08
        ("0x04", "0x08", 1), // expected: 08
        ("0x04", "0x09", 0), // expected: nothing
    ];
    for (root, seek, count) in cases {
        let mut it = snaps.storage_iterator(&h(root), &h("0xaa"), &h(seek)).unwrap();
        verify_storage_iterator(count, &mut *it, true);
        it.release();
    }
}

// TestAccountIteratorDeletions tests that the iterator behaves correct when there are
// deleted accounts (where the Account() value is nil). The iterator
// should not output any accounts or nil-values for those cases.
#[test]
fn account_iterator_deletions() {
    let _s = serial();
    let snaps = base_tree();
    // Stack three diff layers on top with various overlaps
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0x11", "0x22", "0x33"]), Default::default());

    let deleted = h("0x22");
    let destructed = HashSet::from([deleted]);
    upd(&snaps, "0x03", "0x02", destructed, random_account_set(&["0x11", "0x33"]), Default::default());
    upd(&snaps, "0x04", "0x03", no_destructs(), random_account_set(&["0x33", "0x44", "0x55"]), Default::default());

    // The output should be 11,33,44,55
    let mut it = snaps.account_iterator(&h("0x04"), &Hash::ZERO).unwrap();
    // Do a quick check
    verify_account_iterator(4, &mut *it, true);
    it.release();

    // And a more detailed verification that we indeed do not see '0x22'
    let mut it = snaps.account_iterator(&h("0x04"), &Hash::ZERO).unwrap();
    while it.next() {
        let hash = it.hash();
        assert!(it.account().is_some(), "iterator returned nil-value for hash {hash:?}");
        assert_ne!(hash, deleted, "expected deleted elem {deleted:?} to not be returned by iterator");
    }
    it.release();
}

#[test]
fn storage_iterator_deletions() {
    let _s = serial();
    let snaps = base_tree();
    // Stack three diff layers on top with various overlaps
    upd(&snaps, "0x02", "0x01", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x01", "0x03", "0x05"]], &[]));
    upd(
        &snaps,
        "0x03",
        "0x02",
        no_destructs(),
        random_account_set(&["0xaa"]),
        random_storage_set(&["0xaa"], &[&["0x02", "0x04", "0x06"]], &[&["0x01", "0x03"]]),
    );

    // The output should be 02,04,05,06
    let mut it = snaps.storage_iterator(&h("0x03"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(4, &mut *it, true);
    it.release();

    // The output should be 04,05,06
    let mut it = snaps.storage_iterator(&h("0x03"), &h("0xaa"), &h("0x03")).unwrap();
    verify_storage_iterator(3, &mut *it, true);
    it.release();

    // Destruct the whole storage
    let destructed = HashSet::from([h("0xaa")]);
    upd(&snaps, "0x04", "0x03", destructed.clone(), Default::default(), Default::default());

    let mut it = snaps.storage_iterator(&h("0x04"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(0, &mut *it, true);
    it.release();

    // Re-insert the slots of the same account
    upd(&snaps, "0x05", "0x04", no_destructs(), random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x07", "0x08", "0x09"]], &[]));

    // The output should be 07,08,09
    let mut it = snaps.storage_iterator(&h("0x05"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(3, &mut *it, true);
    it.release();

    // Destruct the whole storage but re-create the account in the same layer
    upd(&snaps, "0x06", "0x05", destructed, random_account_set(&["0xaa"]), random_storage_set(&["0xaa"], &[&["0x11", "0x12"]], &[]));
    let mut it = snaps.storage_iterator(&h("0x06"), &h("0xaa"), &Hash::ZERO).unwrap();
    verify_storage_iterator(2, &mut *it, true); // The output should be 11,12
    it.release();

    let mut it = head_diff(&snaps, "0x06").new_binary_storage_iterator(&h("0xaa"));
    verify_storage_iterator(2, &mut *it, true);
}

// Go BenchmarkAccountIteratorTraversal and BenchmarkAccountIteratorLargeBaselayer check the
// binary and fast iterators visit the same number of items; do the same without timing.
#[test]
fn account_iterator_bench_shapes() {
    let _s = serial();
    let make_accounts = |num: usize| -> HashMap<Hash, Vec<u8>> {
        (0..num)
            .map(|i| {
                let mut hh = Hash::ZERO;
                hh.0[..8].copy_from_slice(&((i + 1) as u64).to_be_bytes());
                (hh, random_account())
            })
            .collect()
    };
    // Traversal: 100 layers of the same 200 accounts
    let snaps = base_tree();
    for i in 1..=100 {
        upd(&snaps, &format!("0x{:02x}", i + 1), &format!("0x{:02x}", i), no_destructs(), make_accounts(200), Default::default());
    }
    let head = head_diff(&snaps, "0x65");
    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(200, &mut *it, true);
    let mut it = snaps.account_iterator(&h("0x65"), &Hash::ZERO).unwrap();
    verify_account_iterator(200, &mut *it, true);
    it.release();

    // Large base layer: 2000 accounts then small layers
    let snaps = base_tree();
    upd(&snaps, "0x02", "0x01", no_destructs(), make_accounts(2000), Default::default());
    for i in 2..=100 {
        upd(&snaps, &format!("0x{:02x}", i + 1), &format!("0x{:02x}", i), no_destructs(), make_accounts(20), Default::default());
    }
    let head = head_diff(&snaps, "0x65");
    let mut it = head.new_binary_account_iterator();
    verify_account_iterator(2000, &mut *it, true);
    let mut it = snaps.account_iterator(&h("0x65"), &Hash::ZERO).unwrap();
    verify_account_iterator(2000, &mut *it, true);
    it.release();
}
