//! Port of `difflayer_test.go`.

use std::collections::{HashMap, HashSet};

use quorum_common::Hash;

use super::helpers::*;
use crate::difflayer::DiffLayer;
use crate::snapshot::Layer;

// TestMergeBasics tests that we can merge layers together and counts the number of
// destructed accounts, accounts and storage lists.
#[test]
fn merge_basics() {
    let _s = serial();
    let mut destructs: HashSet<Hash> = HashSet::new();
    let mut accounts: HashMap<Hash, Vec<u8>> = HashMap::new();
    let mut storage: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::new();
    // Fill up a parent
    for _ in 0..100 {
        let hh = random_hash();
        accounts.insert(hh, random_account());
        if rand_below(4) == 0 {
            destructs.insert(hh);
        }
        if rand_below(2) == 0 {
            let mut acc_storage = HashMap::new();
            acc_storage.insert(random_hash(), random_bytes(32));
            storage.insert(hh, acc_storage);
        }
    }
    // Add some (identical) layers on top
    let parent = DiffLayer::new(Layer::Disk(empty_layer()), Hash::ZERO, destructs.clone(), accounts.clone(), storage.clone());
    let mut child = DiffLayer::new(Layer::Diff(parent), Hash::ZERO, destructs.clone(), accounts.clone(), storage.clone());
    for _ in 0..3 {
        child = DiffLayer::new(Layer::Diff(child), Hash::ZERO, destructs.clone(), accounts.clone(), storage.clone());
    }
    let merged = child.flatten();

    {
        // Check account lists
        assert_eq!(merged.inner.read().unwrap().account_list.as_ref().map_or(0, |l| l.len()), 0, "accountList wrong");
        assert_eq!(merged.account_list().len(), accounts.len(), "AccountList() wrong");
        assert_eq!(
            merged.inner.read().unwrap().account_list.as_ref().map_or(0, |l| l.len()),
            accounts.len(),
            "accountList [2] wrong"
        );
    }
    {
        // Check account drops
        assert_eq!(merged.inner.read().unwrap().destruct_set.len(), destructs.len(), "accountDrop wrong");
    }
    {
        // Check storage lists
        let mut i = 0;
        for (a_hash, s_map) in &storage {
            assert_eq!(merged.inner.read().unwrap().storage_list.len(), i, "[1] storageList wrong");
            let (list, _) = merged.storage_list(a_hash);
            assert_eq!(list.map_or(0, |l| l.len()), s_map.len(), "[2] StorageList() wrong");
            assert_eq!(
                merged.inner.read().unwrap().storage_list.get(a_hash).map_or(0, |l| l.len()),
                s_map.len(),
                "storageList wrong"
            );
            i += 1;
        }
    }
}

// TestMergeDelete tests that if we create a diff layer with some items destructed, then
// flattening those, the merged layer keeps the destructs.
#[test]
fn merge_delete() {
    let _s = serial();
    let storage: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::new();
    let h1 = h("0x01");
    let h2 = h("0x02");

    let flip_drops = || HashSet::from([h2]);
    let flip_accs = || HashMap::from([(h1, random_account())]);
    let flop_drops = || HashSet::from([h1]);
    let flop_accs = || HashMap::from([(h2, random_account())]);

    // Add some flipFlops
    let parent = DiffLayer::new(Layer::Disk(empty_layer()), Hash::ZERO, flip_drops(), flip_accs(), storage.clone());
    let mut child = parent.update(Hash::ZERO, flop_drops(), flop_accs(), storage.clone());
    child = child.update(Hash::ZERO, flip_drops(), flip_accs(), storage.clone());
    child = child.update(Hash::ZERO, flop_drops(), flop_accs(), storage.clone());
    child = child.update(Hash::ZERO, flip_drops(), flip_accs(), storage.clone());
    child = child.update(Hash::ZERO, flop_drops(), flop_accs(), storage.clone());
    child = child.update(Hash::ZERO, flip_drops(), flip_accs(), storage.clone());

    assert!(child.account(&h1).unwrap().is_some(), "last diff layer: expected {h1:?} account to be non-nil");
    assert!(child.account(&h2).unwrap().is_none(), "last diff layer: expected {h2:?} account to be nil");
    // And ensure that the drops are correct
    assert!(!child.inner.read().unwrap().destruct_set.contains(&h1), "last diff layer: expected {h1:?} drop to be missing");
    assert!(child.inner.read().unwrap().destruct_set.contains(&h2), "last diff layer: expected {h2:?} drop to be present");
    // And flatten
    let merged = child.flatten();

    assert!(merged.account(&h1).unwrap().is_some(), "merged layer: expected {h1:?} account to be non-nil");
    assert!(merged.account(&h2).unwrap().is_none(), "merged layer: expected {h2:?} account to be nil");
    // Note, drops stay alive until persisted to disk!
    assert!(merged.inner.read().unwrap().destruct_set.contains(&h1), "merged diff layer: expected {h1:?} drop to be present");
    assert!(merged.inner.read().unwrap().destruct_set.contains(&h2), "merged diff layer: expected {h2:?} drop to be present");
}

// This tests that if we create a new account, and set a slot, and then merge it, the slot
// is available (and was not erased).
#[test]
fn insert_and_merge() {
    let _s = serial();
    let acc = h("0x01");
    let slot = h("0x02");

    let parent = DiffLayer::new(Layer::Disk(empty_layer()), Hash::ZERO, HashSet::new(), HashMap::new(), HashMap::new());
    let accounts = HashMap::from([(acc, random_account())]);
    let storage = HashMap::from([(acc, HashMap::from([(slot, vec![0x01u8])]))]);
    let child = DiffLayer::new(Layer::Diff(parent), Hash::ZERO, HashSet::new(), accounts, storage);
    let merged = child.flatten();
    // Check that slot value is present
    let have = merged.storage(&acc, &slot).unwrap();
    assert_eq!(have, vec![0x01u8], "merged slot value wrong");
}

// A stack of 128 layers gives the same answers whether the account is read through the diffs
// (bloom hits and misses): the fill of Go BenchmarkSearch.
#[test]
fn search_through_stack() {
    let _s = serial();
    let key = random_hash();
    let mut layer = Layer::Disk(empty_layer());
    for i in 0..128 {
        let mut accounts = HashMap::new();
        for _ in 0..50 {
            accounts.insert(random_hash(), random_account());
        }
        if i == 3 {
            accounts.insert(key, vec![1, 2, 3]);
        }
        layer = Layer::Diff(DiffLayer::new(layer, Hash::ZERO, HashSet::new(), accounts, HashMap::new()));
    }
    assert_eq!(layer.account_rlp(&key).unwrap(), vec![1, 2, 3]);
    assert!(layer.account_rlp(&random_hash()).unwrap().is_empty());
}

// The fills of Go BenchmarkFlatten and BenchmarkJournal: a deep stack flattens down to the
// bottom-most diff and journals without failing.
#[test]
fn flatten_and_journal_stack() {
    let _s = serial();
    let mut layer = Layer::Disk(empty_layer());
    for _ in 1..40 {
        let mut accounts = HashMap::new();
        let mut storage = HashMap::new();
        for _ in 0..10 {
            let key = random_hash();
            accounts.insert(key, random_account());
            let mut acc_storage = HashMap::new();
            for _ in 0..20 {
                acc_storage.insert(random_hash(), random_bytes(32));
            }
            storage.insert(key, acc_storage);
        }
        layer = Layer::Diff(DiffLayer::new(layer, Hash::ZERO, HashSet::new(), accounts, storage));
    }
    let mut buf = Vec::new();
    layer.journal(&mut buf).expect("journal");
    assert!(!buf.is_empty());
    let Layer::Diff(top) = layer else { panic!("not a diff layer") };
    let flat = top.flatten();
    assert!(matches!(flat.parent(), Layer::Disk(_)));
}
