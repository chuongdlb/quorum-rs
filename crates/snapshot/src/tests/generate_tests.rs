//! Port of `generate_test.go`.

use std::sync::Arc;
use std::time::Duration;

use quorum_common::{keccak256, Hash, EMPTY_CODE_HASH, EMPTY_ROOT_HASH, U256};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::rawdb;
use quorum_ethdb::{KeyValueWriter, KeyValueStore};
use quorum_trie::{Database as TrieDatabase, SecureTrie, Trie};

use super::helpers::*;
use crate::account::Account;
use crate::conversion::{generate_trie_root, GenerateStats, LeafIter};
use crate::disklayer::DiskLayer;
use crate::generate::generate_snapshot;
use crate::snapshot::Layer;

fn acc(balance: u64, root: &[u8]) -> Account {
    Account { nonce: 0, balance: U256::from(balance), root: root.to_vec(), code_hash: EMPTY_CODE_HASH.0.to_vec() }
}

fn rlp_of(a: &Account) -> Vec<u8> {
    quorum_rlp::encode(a)
}

fn hash_data(input: &[u8]) -> Hash {
    keccak256(input)
}

fn wait_pending(snap: &Arc<DiskLayer>, timeout: Duration) -> bool {
    snap.gen_pending().expect("a generating layer").wait_timeout(timeout)
}

/// `snap.genAbort <- stop; <-stop`.
fn stop_generator(snap: &Arc<DiskLayer>) {
    snap.abort_generation();
}

fn new_db() -> (Arc<MemoryDb>, Arc<TrieDatabase>) {
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = TrieDatabase::new(diskdb.clone());
    (diskdb, triedb)
}

fn check_snap_root(snap: &Arc<DiskLayer>, trie_root: &Hash) {
    let mut acc_it = Layer::Disk(snap.clone()).account_iterator(&Hash::ZERO);
    let snap2 = snap.clone();
    let callback = move |_db: Option<&quorum_trie::StackDb>, account_hash: &Hash, _code_hash: &Hash, stat: &GenerateStats| {
        let (mut storage_it, _) = Layer::Disk(snap2.clone()).storage_iterator(account_hash, &Hash::ZERO);
        let hash = generate_trie_root(None, LeafIter::Storage(&mut *storage_it), *account_hash, None, Some(Arc::new(stat.share())), false);
        storage_it.release();
        hash
    };
    let snap_root = generate_trie_root(
        None,
        LeafIter::Account(&mut *acc_it),
        Hash::ZERO,
        Some(&callback),
        Some(Arc::new(GenerateStats::new())),
        true,
    );
    acc_it.release();
    let snap_root = snap_root.expect("generateTrieRoot");
    assert_eq!(snap_root, *trie_root, "snaproot: {snap_root:?} != trieroot {trie_root:?}");
}

fn storage_trie(triedb: &Arc<TrieDatabase>, pairs: &[(&str, &str)]) -> SecureTrie {
    let mut st = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    for (k, v) in pairs {
        st.update(k.as_bytes(), v.as_bytes());
    }
    st.commit(None);
    st
}

const THREE: [(&str, &str); 3] = [("key-1", "val-1"), ("key-2", "val-2"), ("key-3", "val-3")];

fn commit(triedb: &Arc<TrieDatabase>, root: Hash) {
    triedb.commit(root, false, None).unwrap();
}

fn kv(db: &Arc<MemoryDb>) -> Arc<dyn KeyValueStore> {
    db.clone()
}

#[test]
fn generation() {
    let _s = serial();
    // We can't use statedb to make a test trie (circular dependency), so make
    // a fake one manually. We're going with a small account trie of 3 accounts,
    // two of which also has the same 3-slot storage trie attached.
    let (diskdb, triedb) = new_db();
    let mut st = storage_trie(&triedb, &THREE); // Root: 0xddefcd9376dd029653ef384bd2f0a126bb755fe84fdcc9e7cf421ba454f2bc67
    let st_root = st.hash();

    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    acc_trie.update(b"acc-1", &rlp_of(&acc(1, &st_root.0))); // 0x9250573b9c18c664139f3b6a7a8081b7d8f8916a8fcc5d94feec6c29f5fd4e9e
    acc_trie.update(b"acc-2", &rlp_of(&acc(2, &EMPTY_ROOT_HASH.0))); // 0x65145f923027566669a1ae5ccac66f945b55ff6eaeb17d2ea8e048b7d381f2d7
    acc_trie.update(b"acc-3", &rlp_of(&acc(3, &st_root.0))); // 0x50815097425d000edfc8b3a4a13e175fc2bdcfee8bdfbf2d1ff61041d3c235b2
    let root = acc_trie.commit(None); // Root: 0xe3712f1a226f3782caca78ca770ccc19ee000552813a9f59d479f8611db9b1fd
    commit(&triedb, root);

    assert_eq!(root, h("0xe3712f1a226f3782caca78ca770ccc19ee000552813a9f59d479f8611db9b1fd"), "root mismatch");
    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
}

// Tests that snapshot generation with existent flat state.
#[test]
fn generate_existent_state() {
    let _s = serial();
    let (diskdb, triedb) = new_db();
    let mut st = storage_trie(&triedb, &THREE);
    let st_root = st.hash();

    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    let val = rlp_of(&acc(1, &st_root.0));
    acc_trie.update(b"acc-1", &val);
    rawdb::write_account_snapshot(&*diskdb, &hash_data(b"acc-1"), &val);
    for (k, v) in THREE {
        rawdb::write_storage_snapshot(&*diskdb, &hash_data(b"acc-1"), &hash_data(k.as_bytes()), v.as_bytes());
    }

    let val = rlp_of(&acc(2, &EMPTY_ROOT_HASH.0));
    acc_trie.update(b"acc-2", &val);
    diskdb.put(&hash_data(b"acc-2").0, &val).unwrap();
    rawdb::write_account_snapshot(&*diskdb, &hash_data(b"acc-2"), &val);

    let val = rlp_of(&acc(3, &st_root.0));
    acc_trie.update(b"acc-3", &val);
    rawdb::write_account_snapshot(&*diskdb, &hash_data(b"acc-3"), &val);
    for (k, v) in THREE {
        rawdb::write_storage_snapshot(&*diskdb, &hash_data(b"acc-3"), &hash_data(k.as_bytes()), v.as_bytes());
    }
    let root = acc_trie.commit(None);
    commit(&triedb, root);

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    stop_generator(&snap);
}

struct TestHelper {
    diskdb: Arc<MemoryDb>,
    triedb: Arc<TrieDatabase>,
    acc_trie: SecureTrie,
}

impl TestHelper {
    fn new() -> TestHelper {
        let (diskdb, triedb) = new_db();
        let acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
        TestHelper { diskdb, triedb, acc_trie }
    }

    fn add_trie_account(&mut self, acckey: &str, a: &Account) {
        self.acc_trie.update(acckey.as_bytes(), &rlp_of(a));
    }

    fn add_snap_account(&self, acckey: &str, a: &Account) {
        rawdb::write_account_snapshot(&*self.diskdb, &hash_data(acckey.as_bytes()), &rlp_of(a));
    }

    fn add_account(&mut self, acckey: &str, a: &Account) {
        self.add_trie_account(acckey, a);
        self.add_snap_account(acckey, a);
    }

    fn add_snap_storage(&self, acc_key: &str, keys: &[&str], vals: &[&str]) {
        let acc_hash = hash_data(acc_key.as_bytes());
        for (i, key) in keys.iter().enumerate() {
            rawdb::write_storage_snapshot(&*self.diskdb, &acc_hash, &hash_data(key.as_bytes()), vals[i].as_bytes());
        }
    }

    fn make_storage_trie(&self, keys: &[&str], vals: &[&str]) -> Vec<u8> {
        let mut st = SecureTrie::new(Hash::ZERO, self.triedb.clone()).unwrap();
        for (i, k) in keys.iter().enumerate() {
            st.update(k.as_bytes(), vals[i].as_bytes());
        }
        st.commit(None).0.to_vec()
    }

    fn generate(&mut self) -> (Hash, Arc<DiskLayer>) {
        let root = self.acc_trie.commit(None);
        commit(&self.triedb, root);
        let snap = generate_snapshot(kv(&self.diskdb), self.triedb.clone(), 16, root);
        (root, snap)
    }
}

// Tests that snapshot generation with existent flat state, where the flat state
// storage is correct, but incomplete.
// The incomplete part is on the second range
// snap: [ 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a] ... (see Go)
#[test]
fn generate_existent_state_with_wrong_storage() {
    let _s = serial();
    let mut helper = TestHelper::new();

    // Account one, empty root but non-empty database
    let st_root = helper.make_storage_trie(&["key-1", "key-2", "key-3"], &["val-1", "val-2", "val-3"]);
    helper.add_account("acc-1", &acc(1, &EMPTY_ROOT_HASH.0));
    helper.add_snap_storage("acc-1", &["key-1", "key-2", "key-3"], &["val-1", "val-2", "val-3"]);

    // Account two, non empty root but empty database
    helper.add_account("acc-2", &acc(1, &st_root));

    // Miss slots
    {
        // Account three, non empty root but misses slots in the beginning
        helper.add_account("acc-3", &acc(1, &st_root));
        helper.add_snap_storage("acc-3", &["key-2", "key-3"], &["val-2", "val-3"]);

        // Account four, non empty root but misses slots in the middle
        helper.add_account("acc-4", &acc(1, &st_root));
        helper.add_snap_storage("acc-4", &["key-1", "key-3"], &["val-1", "val-3"]);

        // Account five, non empty root but misses slots in the end
        helper.add_account("acc-5", &acc(1, &st_root));
        helper.add_snap_storage("acc-5", &["key-1", "key-2"], &["val-1", "val-2"]);
    }

    // Wrong storage slots
    {
        // Account six, non empty root but wrong slots in the beginning
        helper.add_account("acc-6", &acc(1, &st_root));
        helper.add_snap_storage("acc-6", &["key-1", "key-2", "key-3"], &["badval-1", "val-2", "val-3"]);

        // Account seven, non empty root but wrong slots in the middle
        helper.add_account("acc-7", &acc(1, &st_root));
        helper.add_snap_storage("acc-7", &["key-1", "key-2", "key-3"], &["val-1", "badval-2", "val-3"]);

        // Account eight, non empty root but wrong slots in the end
        helper.add_account("acc-8", &acc(1, &st_root));
        helper.add_snap_storage("acc-8", &["key-1", "key-2", "key-3"], &["val-1", "val-2", "badval-3"]);

        // Account 9, non empty root but rotated slots
        helper.add_account("acc-9", &acc(1, &st_root));
        helper.add_snap_storage("acc-9", &["key-1", "key-2", "key-3"], &["val-1", "val-3", "val-2"]);
    }

    // Extra storage slots
    {
        // Account 10, non empty root but extra slots in the beginning
        helper.add_account("acc-10", &acc(1, &st_root));
        helper.add_snap_storage("acc-10", &["key-0", "key-1", "key-2", "key-3"], &["val-0", "val-1", "val-2", "val-3"]);

        // Account 11, non empty root but extra slots in the middle
        helper.add_account("acc-11", &acc(1, &st_root));
        helper.add_snap_storage("acc-11", &["key-1", "key-2", "key-2-1", "key-3"], &["val-1", "val-2", "val-2-1", "val-3"]);

        // Account 12, non empty root but extra slots in the end
        helper.add_account("acc-12", &acc(1, &st_root));
        helper.add_snap_storage("acc-12", &["key-1", "key-2", "key-3", "key-4"], &["val-1", "val-2", "val-3", "val-4"]);
    }

    let (root, snap) = helper.generate();
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    stop_generator(&snap);
}

// Tests that snapshot generation with existent flat state, where the flat state
// account is correct, but incomplete.
#[test]
fn generate_existent_state_with_wrong_accounts() {
    let _s = serial();
    let mut helper = TestHelper::new();

    let st_root = helper.make_storage_trie(&["key-1", "key-2", "key-3"], &["val-1", "val-2", "val-3"]);

    // Trie accounts [acc-1, acc-2, acc-3, acc-4, acc-6]
    // Extra accounts [acc-0, acc-5, acc-7]

    // Missing accounts, only in the trie
    {
        helper.add_trie_account("acc-1", &acc(1, &st_root)); // Beginning
        helper.add_trie_account("acc-4", &acc(1, &st_root)); // Middle
        helper.add_trie_account("acc-6", &acc(1, &st_root)); // End
    }

    // Wrong accounts
    {
        helper.add_trie_account("acc-2", &acc(1, &st_root));
        let mut wrong = acc(1, &st_root);
        wrong.code_hash = quorum_common::hexutil::from_hex_lossy("0x1234");
        helper.add_snap_account("acc-2", &wrong);

        helper.add_trie_account("acc-3", &acc(1, &st_root));
        helper.add_snap_account("acc-3", &acc(1, &EMPTY_ROOT_HASH.0));
    }

    // Extra accounts, only in the snap
    {
        let mut a = acc(1, &st_root);
        a.code_hash = EMPTY_ROOT_HASH.0.to_vec();
        helper.add_snap_account("acc-0", &a); // before the beginning
        let mut a = acc(1, &EMPTY_ROOT_HASH.0);
        a.code_hash = quorum_common::hexutil::from_hex_lossy("0x1234");
        helper.add_snap_account("acc-5", &a); // Middle
        let mut a = acc(1, &EMPTY_ROOT_HASH.0);
        a.code_hash = EMPTY_ROOT_HASH.0.to_vec();
        helper.add_snap_account("acc-7", &a); // after the end
    }

    let (root, snap) = helper.generate();
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    stop_generator(&snap);
}

// Tests that snapshot generation errors out correctly in case of a missing trie
// node in the account trie.
#[test]
fn generate_corrupt_account_trie() {
    let _s = serial();
    // We can't use statedb to make a test trie (circular dependency), so make
    // a fake one manually. We're going with a small account trie of 3 accounts,
    // without any storage slots to keep the test smaller.
    let (diskdb, triedb) = new_db();
    let mut tr = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    tr.update(b"acc-1", &rlp_of(&acc(1, &EMPTY_ROOT_HASH.0))); // 0xc7a30f39aff471c95d8a837497ad0e49b65be475cc0953540f80cfcdbdcd9074
    tr.update(b"acc-2", &rlp_of(&acc(2, &EMPTY_ROOT_HASH.0))); // 0x65145f923027566669a1ae5ccac66f945b55ff6eaeb17d2ea8e048b7d381f2d7
    tr.update(b"acc-3", &rlp_of(&acc(3, &EMPTY_ROOT_HASH.0))); // 0x19ead688e907b0fab07176120dceec244a72aff2f0aa51e8b827584e378772f4
    tr.commit(None); // Root: 0xa04693ea110a31037fb5ee814308a6f1d76bdab0b11676bdf4541d2de55ba978

    // Delete an account trie leaf and ensure the generator chokes
    let root = h("0xa04693ea110a31037fb5ee814308a6f1d76bdab0b11676bdf4541d2de55ba978");
    commit(&triedb, root);
    diskdb.delete(&h("0x65145f923027566669a1ae5ccac66f945b55ff6eaeb17d2ea8e048b7d381f2d7").0).unwrap();

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    // The generation is expected to fail: it must NOT finish
    assert!(!wait_pending(&snap, Duration::from_millis(250)), "Snapshot generated against corrupt account trie");
    stop_generator(&snap);
}

fn setup_two_account_storage_db() -> (Arc<MemoryDb>, Arc<TrieDatabase>, Hash) {
    let (diskdb, triedb) = new_db();
    let mut st = storage_trie(&triedb, &THREE); // Root: 0xddefcd9376dd029653ef384bd2f0a126bb755fe84fdcc9e7cf421ba454f2bc67
    let st_root = st.hash();

    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    acc_trie.update(b"acc-1", &rlp_of(&acc(1, &st_root.0))); // 0x9250573b9c18c664139f3b6a7a8081b7d8f8916a8fcc5d94feec6c29f5fd4e9e
    acc_trie.update(b"acc-2", &rlp_of(&acc(2, &EMPTY_ROOT_HASH.0))); // 0x65145f923027566669a1ae5ccac66f945b55ff6eaeb17d2ea8e048b7d381f2d7
    acc_trie.update(b"acc-3", &rlp_of(&acc(3, &st_root.0))); // 0x50815097425d000edfc8b3a4a13e175fc2bdcfee8bdfbf2d1ff61041d3c235b2
    let root = acc_trie.commit(None); // Root: 0xe3712f1a226f3782caca78ca770ccc19ee000552813a9f59d479f8611db9b1fd
    assert_eq!(root, h("0xe3712f1a226f3782caca78ca770ccc19ee000552813a9f59d479f8611db9b1fd"));

    // Account 1 and 3 reference the same storage trie
    triedb.reference(
        h("0xddefcd9376dd029653ef384bd2f0a126bb755fe84fdcc9e7cf421ba454f2bc67"),
        h("0x9250573b9c18c664139f3b6a7a8081b7d8f8916a8fcc5d94feec6c29f5fd4e9e"),
    );
    triedb.reference(
        h("0xddefcd9376dd029653ef384bd2f0a126bb755fe84fdcc9e7cf421ba454f2bc67"),
        h("0x50815097425d000edfc8b3a4a13e175fc2bdcfee8bdfbf2d1ff61041d3c235b2"),
    );
    commit(&triedb, root);
    (diskdb, triedb, root)
}

// Tests that snapshot generation errors out correctly in case of a missing root
// trie node for a storage trie. It's similar to internal corruption but it is
// handled differently inside the generator.
#[test]
fn generate_missing_storage_trie() {
    let _s = serial();
    let (diskdb, triedb, root) = setup_two_account_storage_db();
    // Delete a storage trie root and ensure the generator chokes
    diskdb.delete(&h("0xddefcd9376dd029653ef384bd2f0a126bb755fe84fdcc9e7cf421ba454f2bc67").0).unwrap();

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(!wait_pending(&snap, Duration::from_millis(250)), "Snapshot generated against corrupt storage trie");
    stop_generator(&snap);
}

// Tests that snapshot generation errors out correctly in case of a missing trie
// node in a storage trie.
#[test]
fn generate_corrupt_storage_trie() {
    let _s = serial();
    let (diskdb, triedb, root) = setup_two_account_storage_db();
    // Delete a storage trie leaf and ensure the generator chokes
    diskdb.delete(&h("0x18a0f4d79cff4459642dd7604f303886ad9d77c30cf3d7d7cedb3a693ab6d371").0).unwrap();

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(!wait_pending(&snap, Duration::from_millis(250)), "Snapshot generated against corrupt storage trie");
    stop_generator(&snap);
}

fn get_storage_trie(n: usize, triedb: &Arc<TrieDatabase>) -> SecureTrie {
    let mut st = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    for i in 0..n {
        st.update(format!("key-{i}").as_bytes(), format!("val-{i}").as_bytes());
    }
    st.commit(None);
    st
}

// Tests that snapshot generation when an extra account with storage exists in the snap state.
#[test]
fn generate_with_extra_accounts() {
    let _s = serial();
    let (diskdb, triedb) = new_db();
    let mut st = get_storage_trie(5, &triedb);
    let st_root = st.hash();
    // Create an account trie
    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    {
        // Account one in the trie
        let val = rlp_of(&acc(1, &st_root.0));
        acc_trie.update(b"acc-1", &val); // 0x9250573b9c18c664139f3b6a7a8081b7d8f8916a8fcc5d94feec6c29f5fd4e9e
        // Identical in the snap
        let key = hash_data(b"acc-1");
        rawdb::write_account_snapshot(&*diskdb, &key, &val);
        for (k, v) in [("key-1", "val-1"), ("key-2", "val-2"), ("key-3", "val-3"), ("key-4", "val-4"), ("key-5", "val-5")] {
            rawdb::write_storage_snapshot(&*diskdb, &key, &hash_data(k.as_bytes()), v.as_bytes());
        }
    }
    {
        // Account two exists only in the snapshot
        let val = rlp_of(&acc(1, &st_root.0));
        let key = hash_data(b"acc-2");
        rawdb::write_account_snapshot(&*diskdb, &key, &val);
        for (k, v) in [("b-key-1", "b-val-1"), ("b-key-2", "b-val-2"), ("b-key-3", "b-val-3")] {
            rawdb::write_storage_snapshot(&*diskdb, &key, &hash_data(k.as_bytes()), v.as_bytes());
        }
    }
    let root = acc_trie.commit(None);
    commit(&triedb, root);

    // To verify the test: If we now inspect the snap db, there should exist extraneous storage items
    assert!(
        !rawdb::read_storage_snapshot(&*diskdb, &hash_data(b"acc-2"), &hash_data(b"b-key-1")).is_empty(),
        "expected snap storage to exist"
    );
    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
    // If we now inspect the snap db, there should exist no extraneous storage items
    assert!(
        rawdb::read_storage_snapshot(&*diskdb, &hash_data(b"acc-2"), &hash_data(b"b-key-1")).is_empty(),
        "expected slot to be removed"
    );
}

// Tests that snapshot generation when many extra accounts exist in the snap state.
#[test]
fn generate_with_many_extra_accounts() {
    let _s = serial();
    let (diskdb, triedb) = new_db();
    let mut st = get_storage_trie(3, &triedb);
    let st_root = st.hash();
    // Create an account trie
    let mut acc_trie = SecureTrie::new(Hash::ZERO, triedb.clone()).unwrap();
    {
        // Account one in the trie
        let val = rlp_of(&acc(1, &st_root.0));
        acc_trie.update(b"acc-1", &val); // 0x9250573b9c18c664139f3b6a7a8081b7d8f8916a8fcc5d94feec6c29f5fd4e9e
        // Identical in the snap
        let key = hash_data(b"acc-1");
        rawdb::write_account_snapshot(&*diskdb, &key, &val);
        for (k, v) in THREE {
            rawdb::write_storage_snapshot(&*diskdb, &key, &hash_data(k.as_bytes()), v.as_bytes());
        }
    }
    {
        // 1000 accounts exist only in snapshot
        for i in 0..1000u64 {
            let val = rlp_of(&acc(i, &EMPTY_ROOT_HASH.0));
            let key = hash_data(format!("acc-{i}").as_bytes());
            rawdb::write_account_snapshot(&*diskdb, &key, &val);
        }
    }
    let root = acc_trie.commit(None);
    commit(&triedb, root);

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    stop_generator(&snap);
}

// Tests this case
// maxAccountRange 3
// snapshot-accounts: 01, 02, 03, 04, 05, 06, 07
// trie-accounts:             03,             07
//
// We iterate three snapshot storage slots (max = 3) from the database. They are 0x01, 0x02, 0x03.
// The trie has a lot of deletions.
// So in trie, we iterate 2 entries 0x03, 0x07. We create the 0x07 in the database and abort the
// procedure, because the trie is exhausted.
// But in the database, we still have the stale storage slots 0x04, 0x05. They are not iterated yet,
// but the procedure is finished.
#[test]
fn generate_with_extra_before_and_after() {
    let _s = serial();
    set_check_ranges(Some(3), None);
    let (diskdb, triedb) = new_db();
    let mut acc_trie = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    {
        let val = rlp_of(&acc(1, &EMPTY_ROOT_HASH.0));
        acc_trie.update(&h("0x03").0, &val);
        acc_trie.update(&h("0x07").0, &val);

        for i in 1..=7u8 {
            rawdb::write_account_snapshot(&*diskdb, &h(&format!("0x{i:02x}")), &val);
        }
    }
    let root = acc_trie.commit(None);
    commit(&triedb, root);
    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
}

// TestGenerateWithMalformedSnapdata tests what happes if we have some junk
// in the snapshot database, which cannot be parsed back to an account
#[test]
fn generate_with_malformed_snapdata() {
    let _s = serial();
    set_check_ranges(Some(3), None);
    let (diskdb, triedb) = new_db();
    let mut acc_trie = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    {
        let val = rlp_of(&acc(1, &EMPTY_ROOT_HASH.0));
        acc_trie.update(&h("0x03").0, &val);

        let mut junk = vec![0u8; 100];
        junk[0] = 0xde;
        junk[1] = 0xad;
        for i in 2..=5u8 {
            rawdb::write_account_snapshot(&*diskdb, &h(&format!("0x{i:02x}")), &junk);
        }
    }
    let root = acc_trie.commit(None);
    commit(&triedb, root);

    let snap = generate_snapshot(kv(&diskdb), triedb, 16, root);
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
    // If we now inspect the snap db, there should exist no extraneous storage items
    assert!(
        rawdb::read_storage_snapshot(&*diskdb, &hash_data(b"acc-2"), &hash_data(b"b-key-1")).is_empty(),
        "expected slot to be removed"
    );
}

#[test]
fn generate_from_empty_snap() {
    let _s = serial();
    set_check_ranges(Some(10), Some(20));
    let mut helper = TestHelper::new();
    let st_root = helper.make_storage_trie(&["key-1", "key-2", "key-3"], &["val-1", "val-2", "val-3"]);
    // Add 1K accounts to the trie
    for i in 0..400 {
        helper.add_trie_account(&format!("acc-{i}"), &acc(1, &st_root));
    }
    let (root, snap) = helper.generate();
    assert!(wait_pending(&snap, Duration::from_secs(1)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
}

// Tests that snapshot generation with existent flat state, where the flat state
// storage is correct, but incomplete in the middle of the range.
#[test]
fn generate_with_incomplete_storage() {
    let _s = serial();
    set_check_ranges(None, Some(4));
    let mut helper = TestHelper::new();
    let st_keys = ["1", "2", "3", "4", "5", "6", "7", "8"];
    let st_vals = ["v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8"];
    let st_root = helper.make_storage_trie(&st_keys, &st_vals);
    // We add 8 accounts, each one is missing exactly one of the storage slots. This means
    // we don't have to order the keys and figure out exactly which hash-key winds up
    // on the sensitive spots at the boundaries of the "chunks" of storage that we check
    for i in 0..8u64 {
        let acc_key = format!("acc-{i}");
        helper.add_account(&acc_key, &acc(i, &st_root));
        let mut modded_keys = Vec::new();
        let mut modded_vals = Vec::new();
        for ii in 0..8usize {
            if ii != i as usize {
                modded_keys.push(st_keys[ii]);
                modded_vals.push(st_vals[ii]);
            }
        }
        helper.add_snap_storage(&acc_key, &modded_keys, &modded_vals);
    }
    let (root, snap) = helper.generate();
    assert!(wait_pending(&snap, Duration::from_millis(250)), "Snapshot generation failed");
    check_snap_root(&snap, &root);
    // Signal abortion to the generator and wait for it to tear down
    stop_generator(&snap);
}
