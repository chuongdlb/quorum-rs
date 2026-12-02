//! Ports of the Go unit tests of `core/state`: `statedb_test.go`, `state_test.go`,
//! `state_object_test.go` (benchmarks only; not ported), `iterator_test.go`,
//! `account_extra_data_test.go` and `sync_test.go`.
//!
//! Differences from Go (all intentional): the randomized `TestSnapshotRandom` uses a
//! xorshift generator instead of `testing/quick`; `TestCopy` finalises the three states one
//! after the other (the state handle is a single-threaded `RefCell`); the gocheck-style
//! `TestDumpAddress*` methods (never run by `go test`) are plain tests here.

use crate::dump::go_json_line;
use crate::extra_data::{decode_privacy_metadata, encode_privacy_metadata};
use crate::journal::Entry;
use crate::*;
use quorum_common::{keccak256, Address, EncryptedPayloadHash, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_ethdb::{Database as EthDb, KeyValueReader, KeyValueStore};
use quorum_types::{Log, PrivacyFlagType, PRIVACY_FLAG_PARTY_PROTECTION, PRIVACY_FLAG_STATE_VALIDATION};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn new_state() -> (Arc<dyn EthDb>, Arc<StateDatabase>, StateDb) {
    let db = rawdb::new_memory_database();
    let sdb = StateDatabase::new(db.clone());
    let state = StateDb::new(Hash::ZERO, sdb.clone()).unwrap();
    (db, sdb, state)
}

fn addr(b: &[u8]) -> Address {
    Address::from_slice(b)
}

fn hash(b: &[u8]) -> Hash {
    Hash::from_slice(b)
}

fn u(n: u64) -> U256 {
    U256::from(n)
}

/// `state.GetOrNewStateObject(addr)` + `obj.AddBalance(amount)` + `state.updateStateObject(obj)`
fn obj_add_balance_update(s: &StateDb, a: &Address, amount: u64) {
    let mut i = s.inner.borrow_mut();
    i.get_or_new(a);
    i.with_obj_ctx(a, |o, c| o.add_balance(c.journal, &u(amount)));
    i.update_state_object(a);
}

fn obj_balance(s: &StateDb, a: &Address) -> U256 {
    let mut i = s.inner.borrow_mut();
    i.get_or_new(a);
    i.state_objects[a].data.balance
}

fn journal_revert(s: &StateDb, n: usize) {
    let mut i = s.inner.borrow_mut();
    let entries = i.journal.drain_for_revert(n);
    for e in entries.into_iter().rev() {
        i.revert_entry(e);
    }
}

fn db_is_empty(db: &Arc<dyn EthDb>) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut it = db.new_iterator(&[], &[]);
    if it.next() {
        return Some((it.key().to_vec(), it.value().to_vec()));
    }
    None
}

// ============================================================================ statedb_test.go

/// Tests that updating a state trie does not leak any database writes prior to actually
/// committing the state.
#[test]
fn test_update_leaks() {
    let (db, sdb, state) = new_state();
    for i in 0..255u8 {
        let a = addr(&[i]);
        state.add_balance(&a, &u(11 * i as u64));
        state.set_nonce(&a, 42 * i as u64);
        if i % 2 == 0 {
            state.set_state(&a, &hash(&[i, i, i]), &hash(&[i, i, i, i]));
        }
        if i % 3 == 0 {
            state.set_code(&a, vec![i, i, i, i, i]);
        }
    }
    let root = state.intermediate_root(false);
    sdb.trie_db().commit(root, false, None).unwrap_or_else(|_| panic!("can not commit trie {root:?} to persistent database"));
    // Ensure that no data was leaked into the database
    if let Some((k, v)) = db_is_empty(&db) {
        panic!("State leaked into database: {} -> {}", hex::encode(k), hex::encode(v));
    }
}

/// Tests that no intermediate state of an object is stored into the database, only the one
/// right before the commit.
#[test]
fn test_intermediate_leaks() {
    let (trans_db, trans_sdb, trans_state) = new_state();
    let (final_db, final_sdb, final_state) = new_state();

    let modify = |state: &StateDb, a: &Address, i: u8, tweak: u8| {
        state.set_balance(a, &u(11 * i as u64 + tweak as u64));
        state.set_nonce(a, 42 * i as u64 + tweak as u64);
        if i % 2 == 0 {
            state.set_state(a, &Hash([i, i, i, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), &Hash::ZERO);
            let mut k = [0u8; 32];
            k[..4].copy_from_slice(&[i, i, i, tweak]);
            let mut v = [0u8; 32];
            v[..5].copy_from_slice(&[i, i, i, i, tweak]);
            state.set_state(a, &Hash(k), &Hash(v));
        }
        if i % 3 == 0 {
            state.set_code(a, vec![i, i, i, i, i, tweak]);
        }
    };
    let ad = |i: u8| {
        let mut a = [0u8; 20];
        a[0] = i;
        Address(a)
    };

    // Modify the transient state.
    for i in 0..255u8 {
        modify(&trans_state, &ad(i), i, 0);
    }
    // Write modifications to trie.
    trans_state.intermediate_root(false);

    // Overwrite all the data with new values in the transient database.
    for i in 0..255u8 {
        modify(&trans_state, &ad(i), i, 99);
        modify(&final_state, &ad(i), i, 99);
    }

    // Commit and cross check the databases.
    let trans_root = trans_state.commit(false).expect("failed to commit transition state");
    trans_sdb.trie_db().commit(trans_root, false, None).expect("can not commit trie to persistent database");
    let final_root = final_state.commit(false).expect("failed to commit final state");
    final_sdb.trie_db().commit(final_root, false, None).expect("can not commit trie to persistent database");

    let mut it = final_db.new_iterator(&[], &[]);
    while it.next() {
        let (key, fvalue) = (it.key().to_vec(), it.value().to_vec());
        let tvalue = trans_db.get(&key).unwrap_or_else(|_| panic!("entry missing from the transition database: {} -> {}", hex::encode(&key), hex::encode(&fvalue)));
        assert_eq!(fvalue, tvalue, "the value associate key {} is mismatch", hex::encode(&key));
    }
    let mut it = trans_db.new_iterator(&[], &[]);
    while it.next() {
        let (key, tvalue) = (it.key().to_vec(), it.value().to_vec());
        let fvalue = final_db.get(&key).unwrap_or_else(|_| panic!("extra entry in the transition database: {} -> {}", hex::encode(&key), hex::encode(&tvalue)));
        assert_eq!(fvalue, tvalue, "the value associate key {} is mismatch", hex::encode(&key));
    }
}

/// TestCopy tests that copying a StateDB object indeed makes the original and the copy
/// independent of each other. This test is a regression test against
/// https://github.com/ethereum/go-ethereum/pull/15549.
#[test]
fn test_copy() {
    // Create a random state test to copy and modify "independently"
    let (_db, _sdb, orig) = new_state();
    for i in 0..255u8 {
        obj_add_balance_update(&orig, &addr(&[i]), i as u64);
    }
    orig.finalise(false);

    // Copy the state
    let copy = orig.copy();
    // Copy the copy state
    let ccopy = copy.copy();

    // modify all in memory
    for i in 0..255u8 {
        let a = addr(&[i]);
        obj_add_balance_update(&orig, &a, 2 * i as u64);
        obj_add_balance_update(&copy, &a, 3 * i as u64);
        obj_add_balance_update(&ccopy, &a, 4 * i as u64);
    }

    // Finalise the changes on all of them
    orig.finalise(true);
    copy.finalise(true);
    ccopy.finalise(true);

    // Verify that the three states have been updated independently
    for i in 0..255u8 {
        let a = addr(&[i]);
        assert_eq!(obj_balance(&orig, &a), u(3 * i as u64), "orig obj {i}: balance mismatch");
        assert_eq!(obj_balance(&copy, &a), u(4 * i as u64), "copy obj {i}: balance mismatch");
        assert_eq!(obj_balance(&ccopy, &a), u(5 * i as u64), "ccopy obj {i}: balance mismatch");
    }
}

// ---------------------------------------------------------------------------- TestSnapshotRandom

/// xorshift64* (the Go test uses `testing/quick`'s time-seeded `math/rand`).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn intn(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
}

#[derive(Clone)]
struct TestAction {
    name: &'static str,
    addr: Address,
    args: Vec<i64>,
}

const ACTION_NAMES: [&str; 13] = [
    "SetBalance",
    "AddBalance",
    "SetNonce",
    "SetState",
    "SetCode",
    "SetPrivacyMetadata",
    "CreateAccount",
    "Suicide",
    "AddRefund",
    "AddLog",
    "AddPreimage",
    "AddAddressToAccessList",
    "AddSlotToAccessList",
];

fn action_nargs(name: &str) -> usize {
    match name {
        "SetBalance" | "AddBalance" | "SetNonce" | "AddRefund" | "AddLog" | "AddPreimage" | "AddSlotToAccessList" => 1,
        "SetState" | "SetCode" | "SetPrivacyMetadata" => 2,
        _ => 0,
    }
}

/// newTestAction creates a random action that changes state.
fn new_test_action(a: Address, r: &mut Rng) -> TestAction {
    let name = ACTION_NAMES[r.intn(ACTION_NAMES.len() as u64) as usize];
    let args = (0..action_nargs(name)).map(|_| r.intn(100) as i64).collect();
    TestAction { name, addr: a, args }
}

impl TestAction {
    fn apply(&self, s: &StateDb) {
        let a = &self.addr;
        let arg = |i: usize| self.args[i];
        match self.name {
            "SetBalance" => s.set_balance(a, &u(arg(0) as u64)),
            "AddBalance" => s.add_balance(a, &u(arg(0) as u64)),
            "SetNonce" => s.set_nonce(a, arg(0) as u64),
            "SetState" => {
                let mut key = [0u8; 32];
                let mut val = [0u8; 32];
                key[..2].copy_from_slice(&(arg(0) as u16).to_be_bytes());
                val[..2].copy_from_slice(&(arg(1) as u16).to_be_bytes());
                s.set_state(a, &Hash(key), &Hash(val));
            }
            "SetCode" => {
                let mut code = vec![0u8; 16];
                code[..8].copy_from_slice(&(arg(0) as u64).to_be_bytes());
                code[8..].copy_from_slice(&(arg(1) as u64).to_be_bytes());
                s.set_code(a, code);
            }
            "SetPrivacyMetadata" => {
                let flag = PrivacyFlagType((arg(0) as u64 % 2) * 2 + 1); // the only possible values should be 1 and 3
                let hash = quorum_common::bytes_to_encrypted_payload_hash(&(arg(1) as u64).to_be_bytes());
                s.set_privacy_metadata(a, Some(PrivacyMetadata { creation_tx_hash: hash, privacy_flag: flag }));
            }
            "CreateAccount" => s.create_account(a),
            "Suicide" => {
                s.suicide(a);
            }
            "AddRefund" => s.add_refund(arg(0) as u64),
            "AddLog" => s.add_log(Log { address: *a, data: (arg(0) as u16).to_be_bytes().to_vec(), ..Default::default() }),
            "AddPreimage" => {
                let preimage = [1u8];
                s.add_preimage(&hash(&preimage), &preimage);
            }
            "AddAddressToAccessList" => s.add_address_to_access_list(a),
            "AddSlotToAccessList" => {
                let mut h = [0u8; 32];
                h[0] = arg(0) as u8;
                s.add_slot_to_access_list(a, &Hash(h));
            }
            other => unreachable!("{other}"),
        }
    }

    fn describe(&self) -> String {
        let mut nameargs = Vec::new();
        if self.name != "AddRefund" {
            nameargs.push(self.addr.hex());
        }
        nameargs.extend(self.args.iter().map(|a| a.to_string()));
        format!("{}{}", self.name, nameargs.join(", "))
    }
}

/// A snapshotTest checks that reverting StateDB snapshots properly undoes all changes
/// captured by the snapshot.
struct SnapshotTest {
    addrs: Vec<Address>,
    actions: Vec<TestAction>,
    snapshots: Vec<usize>,
}

impl SnapshotTest {
    /// Generate returns a new snapshot test of the given size. All randomness is derived from r.
    fn generate(r: &mut Rng, size: usize) -> SnapshotTest {
        let addrs: Vec<Address> = (0..50u8)
            .map(|i| {
                let mut a = [0u8; 20];
                a[0] = i;
                Address(a)
            })
            .collect();
        let actions: Vec<TestAction> = (0..size)
            .map(|_| {
                let a = addrs[r.intn(addrs.len() as u64) as usize];
                new_test_action(a, r)
            })
            .collect();
        // Generate snapshot indexes.
        let mut nsnapshots = (size as f64).sqrt() as usize;
        if size > 0 && nsnapshots == 0 {
            nsnapshots = 1;
        }
        let snaplen = actions.len() / nsnapshots;
        let snapshots = (0..nsnapshots).map(|i| i * snaplen + r.intn(snaplen as u64) as usize).collect();
        SnapshotTest { addrs, actions, snapshots }
    }

    fn describe(&self) -> String {
        let mut out = String::new();
        let mut sindex = 0;
        for (i, a) in self.actions.iter().enumerate() {
            if self.snapshots.len() > sindex && i == self.snapshots[sindex] {
                out.push_str(&format!("---- snapshot {sindex} ----\n"));
                sindex += 1;
            }
            out.push_str(&format!("{:4}: {}\n", i, a.describe()));
        }
        out
    }

    fn run(&self) -> Result<(), String> {
        // Run all actions and create snapshots.
        let (_db, sdb, state) = new_state();
        let mut snapshot_revs = vec![0i32; self.snapshots.len()];
        let mut sindex = 0;
        for (i, action) in self.actions.iter().enumerate() {
            if self.snapshots.len() > sindex && i == self.snapshots[sindex] {
                snapshot_revs[sindex] = state.snapshot();
                sindex += 1;
            }
            action.apply(&state);
        }
        // Revert all snapshots in reverse order. Each revert must yield a state that is
        // equivalent to fresh state with all actions up the snapshot applied.
        while sindex > 0 {
            sindex -= 1;
            let checkstate = StateDb::new(Hash::ZERO, sdb.clone()).unwrap();
            for action in &self.actions[..self.snapshots[sindex]] {
                action.apply(&checkstate);
            }
            state.revert_to_snapshot(snapshot_revs[sindex]);
            self.check_equal(&state, &checkstate).map_err(|e| format!("state mismatch after revert to snapshot {sindex}\n{e}"))?;
        }
        Ok(())
    }

    /// checkEqual checks that methods of state and checkstate return the same values.
    fn check_equal(&self, state: &StateDb, checkstate: &StateDb) -> Result<(), String> {
        for a in &self.addrs {
            macro_rules! checkeq {
                ($op:expr, $x:expr, $y:expr) => {{
                    let (x, y) = ($x, $y);
                    if x != y {
                        return Err(format!("got {}({}) == {:?}, want {:?}", $op, a.hex(), x, y));
                    }
                }};
            }
            // Check basic accessor methods.
            checkeq!("Exist", state.exist(a), checkstate.exist(a));
            checkeq!("HasSuicided", state.has_suicided(a), checkstate.has_suicided(a));
            checkeq!("GetBalance", state.get_balance(a), checkstate.get_balance(a));
            checkeq!("GetNonce", state.get_nonce(a), checkstate.get_nonce(a));
            checkeq!("GetCode", state.get_code(a), checkstate.get_code(a));
            checkeq!("GetCodeHash", state.get_code_hash(a), checkstate.get_code_hash(a));
            checkeq!("GetCodeSize", state.get_code_size(a), checkstate.get_code_size(a));
            let state_pm = state.get_privacy_metadata(a).ok().flatten();
            let check_pm = checkstate.get_privacy_metadata(a).ok().flatten();
            checkeq!("GetPrivacyMetadata", state_pm, check_pm);
            // Check storage.
            let exists = {
                let mut i = state.inner.borrow_mut();
                i.load(a)
            };
            if exists {
                let mut kv: Vec<(Hash, Hash)> = Vec::new();
                state.for_each_storage(a, &mut |k, v| {
                    kv.push((k, v));
                    true
                })
                .unwrap();
                for (k, v) in kv {
                    checkeq!(format!("GetState({})", k.hex()), checkstate.get_state(a, &k), v);
                }
                let mut kv: Vec<(Hash, Hash)> = Vec::new();
                checkstate
                    .for_each_storage(a, &mut |k, v| {
                        kv.push((k, v));
                        true
                    })
                    .unwrap();
                for (k, v) in kv {
                    checkeq!(format!("GetState({})", k.hex()), checkstate.get_state(a, &k), v);
                }
            }
        }
        if state.get_refund() != checkstate.get_refund() {
            return Err(format!("got GetRefund() == {}, want GetRefund() == {}", state.get_refund(), checkstate.get_refund()));
        }
        if state.get_logs(&Hash::ZERO) != checkstate.get_logs(&Hash::ZERO) {
            return Err(format!("got GetLogs(common.Hash{{}}) == {:?}, want {:?}", state.get_logs(&Hash::ZERO), checkstate.get_logs(&Hash::ZERO)));
        }
        Ok(())
    }
}

#[test]
fn test_snapshot_random() {
    // testing/quick: 1000 tests of size 50
    let mut r = Rng(0x9E3779B97F4A7C15);
    for n in 0..1000 {
        let test = SnapshotTest::generate(&mut r, 50);
        if let Err(e) = test.run() {
            panic!("test {n}: {e}:\n{}", test.describe());
        }
    }
}

#[test]
fn test_touch_delete() {
    let (_db, sdb, state) = new_state();
    {
        let mut i = state.inner.borrow_mut();
        i.get_or_new(&Address::ZERO);
    }
    let root = state.commit(false).unwrap();
    let state = StateDb::new(root, sdb).unwrap();

    let snapshot = state.snapshot();
    state.add_balance(&Address::ZERO, &U256::ZERO);

    assert_eq!(state.inner.borrow().journal.dirties.len(), 1, "expected one dirty state object");
    state.revert_to_snapshot(snapshot);
    assert_eq!(state.inner.borrow().journal.dirties.len(), 0, "expected no dirty state object");
}

/// TestCopyOfCopy tests that modified objects are carried over to the copy, and the copy of
/// the copy. See https://github.com/ethereum/go-ethereum/pull/15225#issuecomment-380191512
#[test]
fn test_copy_of_copy() {
    let (_db, _sdb, state) = new_state();
    let a = Address::from_hex("aaaa");
    state.set_balance(&a, &u(42));

    assert_eq!(state.copy().get_balance(&a), u(42), "1st copy fail");
    assert_eq!(state.copy().copy().get_balance(&a), u(42), "2nd copy fail");
}

fn check_copy_state(s: &StateDb, name: &str, a: &Address, skey: &Hash, sval: &Hash, committed: bool) {
    assert_eq!(s.get_balance(a), u(42), "{name}: balance mismatch");
    assert_eq!(*s.get_code(a), b"hello".to_vec(), "{name}: code mismatch");
    assert_eq!(s.get_state(a, skey), *sval, "{name}: non-committed storage slot mismatch");
    let want = if committed { *sval } else { Hash::ZERO };
    assert_eq!(s.get_committed_state(a, skey), want, "{name}: committed storage slot mismatch");
}

/// Tests a regression where committing a copy lost some internal meta information, leading
/// to corrupted subsequent copies. See https://github.com/ethereum/go-ethereum/issues/20106.
#[test]
fn test_copy_commit_copy() {
    let (_db, _sdb, state) = new_state();
    // Create an account and check if the retrieved balance is correct
    let a = Address::from_hex("0xaffeaffeaffeaffeaffeaffeaffeaffeaffeaffe");
    let skey = Hash::from_hex("aaa");
    let sval = Hash::from_hex("bbb");

    state.set_balance(&a, &u(42)); // Change the account trie
    state.set_code(&a, b"hello".to_vec()); // Change an external metadata
    state.set_state(&a, &skey, &sval); // Change the storage trie
    check_copy_state(&state, "initial", &a, &skey, &sval, false);

    // Copy the non-committed state database and check pre/post commit balance
    let copy_one = state.copy();
    check_copy_state(&copy_one, "first copy pre-commit", &a, &skey, &sval, false);
    copy_one.commit(false).unwrap();
    check_copy_state(&copy_one, "first copy post-commit", &a, &skey, &sval, true);

    // Copy the copy and check the balance once more
    let copy_two = copy_one.copy();
    check_copy_state(&copy_two, "second copy", &a, &skey, &sval, true);
}

/// See https://github.com/ethereum/go-ethereum/issues/20106.
#[test]
fn test_copy_copy_commit_copy() {
    let (_db, _sdb, state) = new_state();
    let a = Address::from_hex("0xaffeaffeaffeaffeaffeaffeaffeaffeaffeaffe");
    let skey = Hash::from_hex("aaa");
    let sval = Hash::from_hex("bbb");

    state.set_balance(&a, &u(42));
    state.set_code(&a, b"hello".to_vec());
    state.set_state(&a, &skey, &sval);
    check_copy_state(&state, "initial", &a, &skey, &sval, false);

    let copy_one = state.copy();
    check_copy_state(&copy_one, "first copy", &a, &skey, &sval, false);

    let copy_two = copy_one.copy();
    check_copy_state(&copy_two, "second copy pre-commit", &a, &skey, &sval, false);
    copy_two.commit(false).unwrap();
    check_copy_state(&copy_two, "second copy post-commit", &a, &skey, &sval, true);

    // Copy the copy-copy and check the balance once more
    let copy_three = copy_two.copy();
    check_copy_state(&copy_three, "third copy", &a, &skey, &sval, true);
}

/// TestDeleteCreateRevert tests a weird state transition corner case: a contract is
/// self-destructed, then in a follow-up transaction (but same block) it's created again and
/// the transaction reverted.
#[test]
fn test_delete_create_revert() {
    // Create an initial state with a single contract
    let (_db, sdb, state) = new_state();
    let a = addr(b"so");
    state.set_balance(&a, &u(1));

    let root = state.commit(false).unwrap();
    let state = StateDb::new(root, sdb.clone()).unwrap();

    // Simulate self-destructing in one transaction, then create-reverting in another
    state.suicide(&a);
    state.finalise(true);

    let id = state.snapshot();
    state.set_balance(&a, &u(2));
    state.revert_to_snapshot(id);

    // Commit the entire state and make sure we don't crash and have the correct state
    let root = state.commit(true).unwrap();
    let state = StateDb::new(root, sdb).unwrap();

    assert!(!state.inner.borrow_mut().load(&a), "self-destructed contract came alive");
}

/// TestMissingTrieNodes tests that if the StateDB fails to load parts of the trie, the
/// Commit operation fails with an error. If we are missing trie nodes, we should not
/// continue writing to the trie.
#[test]
fn test_missing_trie_nodes() {
    // Create an initial state with a few accounts
    let mem_db = rawdb::new_memory_database();
    let db = StateDatabase::new(mem_db.clone());
    let a = addr(b"so");
    let root;
    {
        let state = StateDb::new(Hash::ZERO, db.clone()).unwrap();
        state.set_balance(&a, &u(1));
        state.set_code(&a, vec![1, 2, 3]);
        let a2 = addr(b"another");
        state.set_balance(&a2, &u(100));
        state.set_code(&a2, vec![1, 2, 4]);
        root = state.commit(false).unwrap();
        // force-flush
        state.database().trie_db().cap(0.0).unwrap();
    }
    // Create a new state on the old root
    let state = StateDb::new(root, db).unwrap();
    // Now we clear out the memdb
    let mut keys = Vec::new();
    let mut it = mem_db.new_iterator(&[], &[]);
    while it.next() {
        keys.push(it.key().to_vec());
    }
    drop(it);
    for k in keys {
        // Leave the root intact
        if k != root.0 {
            mem_db.delete(&k).unwrap();
        }
    }
    let balance = state.get_balance(&a);
    // The removed elem should lead to it returning zero balance
    assert_eq!(balance, U256::ZERO);
    // Modify the state
    state.set_balance(&a, &u(2));
    let r = state.commit(false);
    assert!(r.is_err(), "expected error, got root :{r:?}");
}

#[test]
fn test_state_db_access_list() {
    // Some helpers
    let addr = |a: &str| Address::from_hex(a);
    let slot = |a: &str| Hash::from_hex(a);

    let (_db, _sdb, state) = new_state();
    state.inner.borrow_mut().access_list = StateAccessList::new();

    let verify_addrs = |state: &StateDb, astrings: &[&str]| {
        let addresses: Vec<Address> = astrings.iter().map(|a| addr(a)).collect();
        let address_map: HashSet<Address> = addresses.iter().copied().collect();
        // Check that the given addresses are in the access list
        for a in &addresses {
            assert!(state.address_in_access_list(a), "expected {} to be in access list", hex::encode(a.0));
        }
        // Check that only the expected addresses are present in the acesslist
        for a in state.inner.borrow().access_list.addresses() {
            assert!(address_map.contains(a), "extra address {} in access list", hex::encode(a.0));
        }
    };
    let verify_slots = |state: &StateDb, addr_string: &str, slot_strings: &[&str]| {
        assert!(state.address_in_access_list(&addr(addr_string)), "scope missing address/slots {addr_string}");
        let address = addr(addr_string);
        let slots: Vec<Hash> = slot_strings.iter().map(|s| slot(s)).collect();
        let slot_map: HashSet<Hash> = slots.iter().copied().collect();
        // Check that the expected items are in the access list
        for (i, s) in slots.iter().enumerate() {
            assert!(state.slot_in_access_list(&address, s).1, "input {i}: scope missing slot {} (address {addr_string})", s.hex());
        }
        // Check that no extra elements are in the access list
        let inner = state.inner.borrow();
        if let Some(state_slots) = inner.access_list.slots_of(&address) {
            for s in state_slots {
                assert!(slot_map.contains(s), "scope has extra slot {} (address {addr_string})", s.hex());
            }
        }
    };

    state.add_address_to_access_list(&addr("aa")); // 1
    state.add_slot_to_access_list(&addr("bb"), &slot("01")); // 2,3
    state.add_slot_to_access_list(&addr("bb"), &slot("02")); // 4
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "bb", &["01", "02"]);

    // Make a copy
    let state_copy1 = state.copy();
    assert_eq!(state.inner.borrow().journal.length(), 4, "journal length mismatch");

    // same again, should cause no journal entries
    state.add_slot_to_access_list(&addr("bb"), &slot("01"));
    state.add_slot_to_access_list(&addr("bb"), &slot("02"));
    state.add_address_to_access_list(&addr("aa"));
    assert_eq!(state.inner.borrow().journal.length(), 4, "journal length mismatch");
    // some new ones
    state.add_slot_to_access_list(&addr("bb"), &slot("03")); // 5
    state.add_slot_to_access_list(&addr("aa"), &slot("01")); // 6
    state.add_slot_to_access_list(&addr("cc"), &slot("01")); // 7,8
    state.add_address_to_access_list(&addr("cc"));
    assert_eq!(state.inner.borrow().journal.length(), 8, "journal length mismatch");

    verify_addrs(&state, &["aa", "bb", "cc"]);
    verify_slots(&state, "aa", &["01"]);
    verify_slots(&state, "bb", &["01", "02", "03"]);
    verify_slots(&state, "cc", &["01"]);

    // now start rolling back changes
    journal_revert(&state, 7);
    assert!(!state.slot_in_access_list(&addr("cc"), &slot("01")).1, "slot present, expected missing");
    verify_addrs(&state, &["aa", "bb", "cc"]);
    verify_slots(&state, "aa", &["01"]);
    verify_slots(&state, "bb", &["01", "02", "03"]);

    journal_revert(&state, 6);
    assert!(!state.address_in_access_list(&addr("cc")), "addr present, expected missing");
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "aa", &["01"]);
    verify_slots(&state, "bb", &["01", "02", "03"]);

    journal_revert(&state, 5);
    assert!(!state.slot_in_access_list(&addr("aa"), &slot("01")).1, "slot present, expected missing");
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "bb", &["01", "02", "03"]);

    journal_revert(&state, 4);
    assert!(!state.slot_in_access_list(&addr("bb"), &slot("03")).1, "slot present, expected missing");
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "bb", &["01", "02"]);

    journal_revert(&state, 3);
    assert!(!state.slot_in_access_list(&addr("bb"), &slot("02")).1, "slot present, expected missing");
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "bb", &["01"]);

    journal_revert(&state, 2);
    assert!(!state.slot_in_access_list(&addr("bb"), &slot("01")).1, "slot present, expected missing");
    verify_addrs(&state, &["aa", "bb"]);

    journal_revert(&state, 1);
    assert!(!state.address_in_access_list(&addr("bb")), "addr present, expected missing");
    verify_addrs(&state, &["aa"]);

    journal_revert(&state, 0);
    assert!(!state.address_in_access_list(&addr("aa")), "addr present, expected missing");
    assert_eq!(state.inner.borrow().access_list.addresses().count(), 0, "expected empty");
    assert_eq!(state.inner.borrow().access_list.slots_len(), 0, "expected empty");
    // Check the copy
    let state = state_copy1;
    verify_addrs(&state, &["aa", "bb"]);
    verify_slots(&state, "bb", &["01", "02"]);
    assert_eq!(state.inner.borrow().access_list.addresses().count(), 2, "expected 2 addresses");
    assert_eq!(state.inner.borrow().access_list.slots_len(), 1, "expected 1 slot set");
}

// Quorum

#[test]
fn test_storage_root() {
    let (_mem, db, state) = new_state();
    let a = Address([1; 20].map(|_| 0).map(|_| 0));
    let a = {
        let mut x = [0u8; 20];
        x[0] = 1;
        let _ = a;
        Address(x)
    };
    let key = Hash({
        let mut x = [0u8; 32];
        x[0] = 1;
        x
    });
    let value = Hash({
        let mut x = [0u8; 32];
        x[0] = 42;
        x
    });
    let empty = Hash::from_hex("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421");

    state.inner.borrow_mut().get_or_new(&a);
    let empty_root = state.inner.borrow_mut().with_obj_ctx(&a, |o, c| o.storage_root(c.db));
    assert_eq!(empty_root, empty, "Invalid empty storage root");

    // add a bit of state
    state.inner.borrow_mut().with_obj_ctx(&a, |o, c| o.set_state(c.db, c.journal, key, value));
    state.commit(false).unwrap();
    let _ = db;

    let root = state.inner.borrow_mut().with_obj_ctx(&a, |o, c| o.storage_root(c.db));
    let expected = Hash::from_hex("63511abd258fa907afa30cb118b53744a4f49055bb3f531da512c6b866fc2ffb");
    assert_eq!(expected, root, "Invalid storage root");
}

// End Quorum

// Quorum - Privacy Enhancements

fn party_protection_pm(hash_byte: u8) -> PrivacyMetadata {
    let mut h = [0u8; 64];
    h[0] = hash_byte;
    PrivacyMetadata { privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION, creation_tx_hash: EncryptedPayloadHash(h) }
}

#[test]
fn test_privacy_metadata_is_saved_on_state_db_commit() {
    let (_db, _sdb, state) = new_state();
    let a = addr(&[1]);
    let a = Address({
        let mut x = [0u8; 20];
        x[0] = 1;
        let _ = a;
        x
    });
    state.create_account(&a);

    state.set_nonce(&a, 1);
    state.set_privacy_metadata(&a, Some(party_protection_pm(1)));

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_none(), "privacy metadata should not have been stored before commit");

    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_some(), "privacy metadata should have been stored during commit");
}

fn first_address() -> Address {
    let mut x = [0u8; 20];
    x[0] = 1;
    Address(x)
}

#[test]
fn test_privacy_metadata_is_updated_on_account_re_create_with_different_privacy_metadata() {
    let (_db, _sdb, state) = new_state();
    let a = first_address();
    state.create_account(&a);

    state.set_nonce(&a, 1);
    state.set_privacy_metadata(&a, Some(party_protection_pm(1)));
    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_some(), "privacy metadata should have been stored during commit");

    state.create_account(&a);
    state.set_nonce(&a, 1);
    let mut pm2 = party_protection_pm(1);
    pm2.privacy_flag = PRIVACY_FLAG_STATE_VALIDATION;
    state.set_privacy_metadata(&a, Some(pm2));

    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten().expect("privacy metadata should have been updated during commit");
    assert_eq!(pm.privacy_flag, PRIVACY_FLAG_STATE_VALIDATION, "privacy metadata should have StateValidation as the the privacy flag");
}

#[test]
fn test_privacy_metadata_is_removed_on_account_suicide() {
    let (_db, _sdb, state) = new_state();
    let a = first_address();
    state.create_account(&a);

    state.set_nonce(&a, 1);
    state.set_privacy_metadata(&a, Some(party_protection_pm(1)));
    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_some(), "privacy metadata should have been stored during commit");

    state.suicide(&a);
    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_none(), "privacy metadata should have been deleted during account suicide");
}

#[test]
fn test_privacy_metadata_changes_are_rolled_back_on_revert() {
    let (_db, _sdb, state) = new_state();
    let a = first_address();
    state.create_account(&a);

    let eph = |s: &[u8]| quorum_common::bytes_to_encrypted_payload_hash(s);
    state.set_nonce(&a, 1);
    state.set_privacy_metadata(&a, Some(PrivacyMetadata { privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION, creation_tx_hash: eph(b"one") }));
    state.commit(false).unwrap();

    let pm = state.get_committed_state_privacy_metadata(&a).ok().flatten();
    assert!(pm.is_some(), "privacy metadata should have been stored during commit");

    // update privacy metadata
    state.set_privacy_metadata(&a, Some(PrivacyMetadata { privacy_flag: PRIVACY_FLAG_STATE_VALIDATION, creation_tx_hash: eph(b"two") }));

    // record the snapshot
    let snapshot = state.snapshot();

    let pm = state.get_privacy_metadata(&a).unwrap().unwrap();
    assert_eq!(pm.creation_tx_hash, eph(b"two"), "current privacy metadata creation tx hash does not match the expected value");

    // update the metadata
    state.set_privacy_metadata(&a, Some(PrivacyMetadata { privacy_flag: PRIVACY_FLAG_STATE_VALIDATION, creation_tx_hash: eph(b"three") }));

    let pm = state.get_privacy_metadata(&a).unwrap().unwrap();
    assert_eq!(pm.creation_tx_hash, eph(b"three"), "current privacy metadata creation tx hash does not match the expected value");

    // revert to snapshot
    state.revert_to_snapshot(snapshot);

    let pm = state.get_privacy_metadata(&a).unwrap().unwrap();
    assert_eq!(pm.creation_tx_hash, eph(b"two"), "current privacy metadata creation tx hash does not match the expected value");
}

// End Quorum - Privacy Enhancements

// ============================================================================ state_test.go

fn dump_fixture() -> StateDb {
    let (_db, _sdb, state) = new_state();
    let a1 = addr(&[0x01]);
    let a2 = addr(&[0x01, 0x02]);
    let a3 = addr(&[0x02]);
    {
        let mut i = state.inner.borrow_mut();
        i.get_or_new(&a1);
        i.with_obj_ctx(&a1, |o, c| o.add_balance(c.journal, &u(22)));
        i.get_or_new(&a2);
        let code = vec![3u8; 7];
        i.with_obj_ctx(&a2, |o, c| o.set_code_journaled(c.db, c.journal, keccak256(&code), code.clone()));
        i.get_or_new(&a3);
        i.with_obj_ctx(&a3, |o, c| o.set_balance(c.journal, u(44)));
        // write some of them to the trie
        i.update_state_object(&a1);
        i.update_state_object(&a2);
    }
    state.commit(false).unwrap();
    state
}

#[test]
fn test_dump() {
    let state = dump_fixture();
    // check that DumpToCollector contains the state objects that are in trie
    let got = String::from_utf8(state.dump(false, false, true)).unwrap();
    let want = r#"{
    "root": "71edff0130dd2385947095001c73d9e28d862fc286fca2b922ca6f6f3cddfdd2",
    "accounts": {
        "0x0000000000000000000000000000000000000001": {
            "balance": "22",
            "nonce": 0,
            "root": "56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421",
            "codeHash": "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        },
        "0x0000000000000000000000000000000000000002": {
            "balance": "44",
            "nonce": 0,
            "root": "56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421",
            "codeHash": "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        },
        "0x0000000000000000000000000000000000000102": {
            "balance": "0",
            "nonce": 0,
            "root": "56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421",
            "codeHash": "87874902497a5bb968da31a2998d8f22e949d1ef6214bcdedd8bae24cca4b9e3",
            "code": "03030303030303"
        }
    }
}"#;
    assert_eq!(got, want, "DumpToCollector mismatch");
}

#[test]
fn test_dump_address() {
    let state = dump_fixture();
    let (got, found) = state.dump_address(&addr(&[0x01]));
    assert!(found);
    let out = serde_json::to_string(&got).unwrap();
    let want = r#"{"balance":"22","nonce":0,"root":"56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421","codeHash":"c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"}"#;
    assert_eq!(out, want, "dump mismatch");
}

#[test]
fn test_dump_address_not_found() {
    let state = dump_fixture();
    let (_, found) = state.dump_address(&addr(&[0x09]));
    assert!(!found, "dump mismatch: got true want false");
}

#[test]
fn test_null() {
    let (_db, _sdb, state) = new_state();
    let a = Address::from_hex("0x823140710bf13990e4500136726d8b55");
    state.create_account(&a);
    let value = Hash::ZERO;

    state.set_state(&a, &Hash::ZERO, &value);
    state.commit(false).unwrap();

    assert_eq!(state.get_state(&a, &Hash::ZERO), Hash::ZERO, "expected empty current value");
    assert_eq!(state.get_committed_state(&a, &Hash::ZERO), Hash::ZERO, "expected empty committed value");
}

#[test]
fn test_snapshot() {
    let stateobjaddr = addr(b"aa");
    let storageaddr = Hash::ZERO;
    let data1 = hash(&[42]);
    let data2 = hash(&[43]);
    let (_db, _sdb, state) = new_state();

    // snapshot the genesis state
    let genesis = state.snapshot();

    // set initial state object value
    state.set_state(&stateobjaddr, &storageaddr, &data1);
    let snapshot = state.snapshot();

    // set a new state object value, revert it and ensure correct content
    state.set_state(&stateobjaddr, &storageaddr, &data2);
    state.revert_to_snapshot(snapshot);

    assert_eq!(state.get_state(&stateobjaddr, &storageaddr), data1, "wrong storage value");
    assert_eq!(state.get_committed_state(&stateobjaddr, &storageaddr), Hash::ZERO, "wrong committed storage value");

    // revert up to the genesis state and ensure correct content
    state.revert_to_snapshot(genesis);
    assert_eq!(state.get_state(&stateobjaddr, &storageaddr), Hash::ZERO, "wrong storage value");
    assert_eq!(state.get_committed_state(&stateobjaddr, &storageaddr), Hash::ZERO, "wrong committed storage value");
}

#[test]
fn test_snapshot_empty() {
    let (_db, _sdb, state) = new_state();
    state.revert_to_snapshot(state.snapshot());
}

#[test]
fn test_snapshot2() {
    let (_db, sdb, state) = new_state();

    let stateobjaddr0 = addr(b"so0");
    let stateobjaddr1 = addr(b"so1");
    let storageaddr = Hash::ZERO;

    let data0 = hash(&[17]);
    let data1 = hash(&[18]);

    state.set_state(&stateobjaddr0, &storageaddr, &data0);
    state.set_state(&stateobjaddr1, &storageaddr, &data1);

    // db, trie are already non-empty values
    {
        let mut i = state.inner.borrow_mut();
        assert!(i.load(&stateobjaddr0));
        let code = b"cafe".to_vec();
        i.with_obj_ctx(&stateobjaddr0, |so0, c| {
            so0.set_balance(c.journal, u(42));
            so0.set_nonce(c.journal, 43);
            so0.set_code_journaled(c.db, c.journal, keccak256(&code), code.clone());
        });
        let so0 = i.state_objects.get_mut(&stateobjaddr0).unwrap();
        so0.suicided = false;
        so0.deleted = false;
    }

    let root = state.commit(false).unwrap();
    // `so0` of the Go test is the (pre-reload) object of the committed state; compare against it
    let so0_snapshot = {
        let i = state.inner.borrow();
        let o = &i.state_objects[&stateobjaddr0];
        (o.address, o.data.clone(), o.code.clone(), o.dirty_storage.clone(), o.origin_storage.clone())
    };
    let state = StateDb::new(root, sdb).unwrap();

    // and one with deleted == true
    {
        let mut i = state.inner.borrow_mut();
        assert!(i.load(&stateobjaddr1));
        let code = b"cafe2".to_vec();
        i.with_obj_ctx(&stateobjaddr1, |so1, c| {
            so1.set_balance(c.journal, u(52));
            so1.set_nonce(c.journal, 53);
            so1.set_code_journaled(c.db, c.journal, keccak256(&code), code.clone());
            so1.suicided = true;
            so1.deleted = true;
        });
        assert!(!i.load(&stateobjaddr1), "deleted object not nil when getting");
    }

    let snapshot = state.snapshot();
    state.revert_to_snapshot(snapshot);

    // Update lazily-loaded values before comparing.
    let mut i = state.inner.borrow_mut();
    assert!(i.load(&stateobjaddr0));
    i.with_obj_ctx(&stateobjaddr0, |so, c| {
        so.get_state(c.db, &storageaddr);
        so.code(c.db);
    });
    // non-deleted is equal (restored)
    let so0 = &i.state_objects[&stateobjaddr0];
    let (addr0, data0_acc, code0, dirty0, origin0) = so0_snapshot;
    assert_eq!(so0.address, addr0, "Address mismatch");
    assert_eq!(so0.data.balance, data0_acc.balance, "Balance mismatch");
    assert_eq!(so0.data.nonce, data0_acc.nonce, "Nonce mismatch");
    assert_eq!(so0.data.root, data0_acc.root, "Root mismatch");
    assert_eq!(so0.data.code_hash, data0_acc.code_hash, "CodeHash mismatch");
    assert_eq!(so0.code, code0, "Code mismatch");
    assert_eq!(so0.dirty_storage, dirty0, "Dirty storage mismatch");
    assert_eq!(so0.origin_storage, origin0, "Origin storage mismatch");
    assert_eq!(so0.origin_storage.get(&storageaddr), Some(&data0));

    // deleted should be nil, both before and after restore of state copy
    assert!(!i.load(&stateobjaddr1), "deleted object not nil after restoring snapshot");
}

// ============================================================================ account_extra_data_test.go

fn arbitrary_hash(s: &[u8]) -> EncryptedPayloadHash {
    quorum_common::bytes_to_encrypted_payload_hash(s)
}

/// `privacyMetadataOld`: the pre-AccountExtraData RLP of the privacy metadata.
fn privacy_metadata_old_encode(hash: &EncryptedPayloadHash, flag: u64) -> Vec<u8> {
    use quorum_rlp::Encodable;
    let mut out = Vec::new();
    quorum_rlp::encode_list(&mut out, |o| {
        hash.rlp_append(o);
        flag.rlp_append(o);
    });
    out
}

#[test]
fn test_rlp_privacy_metadata_decode_backward_compatibility() {
    let h = arbitrary_hash(b"arbitrary-hash");
    let existing = privacy_metadata_old_encode(&h, PRIVACY_FLAG_STATE_VALIDATION.0);
    let actual = decode_privacy_metadata(&existing).expect("Must decode PrivacyMetadata successfully");
    assert_eq!(h, actual.creation_tx_hash);
    assert_eq!(PRIVACY_FLAG_STATE_VALIDATION, actual.privacy_flag);
}

#[test]
fn test_rlp_privacy_metadata_decode_forward_compatibility() {
    let pm = PrivacyMetadata { creation_tx_hash: arbitrary_hash(b"arbitrary-hash"), privacy_flag: PRIVACY_FLAG_STATE_VALIDATION };
    let existing = encode_privacy_metadata(&pm);
    // the old decoder: [hash, flag]
    let mut buf = &existing[..];
    let mut l = quorum_rlp::ListDecoder::new(&mut buf).unwrap();
    let h = l.next::<EncryptedPayloadHash>().unwrap();
    let f = l.next::<u64>().unwrap();
    assert_eq!(pm.creation_tx_hash, h);
    assert_eq!(pm.privacy_flag.0, f);
}

/// From initial privacy enhancements, the privacy metadata is RLP encoded; we now wrap
/// PrivacyMetadata in a more generic struct. This test is to make sure we support backward
/// compatibility.
#[test]
fn test_rlp_account_extra_data_backward_compatibility() {
    let existing_md = PrivacyMetadata {
        creation_tx_hash: arbitrary_hash(b"arbitrary-existing-privacy-metadata-creation-hash"),
        privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION,
    };
    let existing = encode_privacy_metadata(&existing_md);
    let actual: AccountExtraData = quorum_rlp::decode(&existing).expect("Must decode successfully");
    let pm = actual.privacy_metadata.unwrap();
    assert_eq!(existing_md.creation_tx_hash, pm.creation_tx_hash);
    assert_eq!(existing_md.privacy_flag, pm.privacy_flag);
}

#[test]
fn test_rlp_account_extra_data_with_field_managed_parties() {
    let ed = AccountExtraData {
        privacy_metadata: Some(PrivacyMetadata {
            creation_tx_hash: arbitrary_hash(b"arbitrary-existing-privacy-metadata-creation-hash"),
            privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION,
        }),
        managed_parties: vec!["Arbitrary PK1".into(), "Arbitrary PK2".into()],
    };
    let existing = quorum_rlp::encode(&ed);
    let actual: AccountExtraData = quorum_rlp::decode(&existing).expect("Must decode successfully");
    assert_eq!(ed.privacy_metadata, actual.privacy_metadata);
    assert_eq!(ed.managed_parties, actual.managed_parties);
}

#[test]
fn test_rlp_account_extra_data_when_typical() {
    let expected = AccountExtraData {
        privacy_metadata: Some(PrivacyMetadata { creation_tx_hash: arbitrary_hash(b"arbitrary-payload-hash"), privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION }),
        managed_parties: vec!["XYZ".into()],
    };
    let data = quorum_rlp::encode(&expected);
    let actual: AccountExtraData = quorum_rlp::decode(&data).unwrap();
    assert_eq!(expected.privacy_metadata, actual.privacy_metadata);
    assert_eq!(expected.managed_parties, actual.managed_parties);
}

#[test]
fn test_rlp_account_extra_data_when_having_privacy_metadata_only() {
    let expected = AccountExtraData {
        privacy_metadata: Some(PrivacyMetadata { creation_tx_hash: arbitrary_hash(b"arbitrary-payload-hash"), privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION }),
        managed_parties: Vec::new(),
    };
    let data = quorum_rlp::encode(&expected);
    let actual: AccountExtraData = quorum_rlp::decode(&data).unwrap();
    assert_eq!(expected.privacy_metadata, actual.privacy_metadata);
}

#[test]
fn test_rlp_account_extra_data_when_having_nil_managed_parties() {
    let expected = AccountExtraData { privacy_metadata: None, managed_parties: Vec::new() };
    let data = quorum_rlp::encode(&expected);
    let actual: AccountExtraData = quorum_rlp::decode(&data).unwrap();
    assert!(actual.managed_parties.is_empty());
    assert!(actual.privacy_metadata.is_none());
}

#[test]
fn test_rlp_account_extra_data_when_having_empty_managed_parties() {
    // RLP encodes an empty slice and a nil slice identically
    test_rlp_account_extra_data_when_having_nil_managed_parties();
}

// TestCopy_whenNil: `(*AccountExtraData)(nil).copy()` is `Option::cloned` on `None` here.
#[test]
fn test_copy_when_nil() {
    let t: Option<AccountExtraData> = None;
    assert!(t.clone().is_none());
}

// ============================================================================ sync_test.go + iterator_test.go

/// testAccount is the data associated with an account used by the state tests.
struct TestAccount {
    address: Address,
    balance: U256,
    nonce: u64,
    code: Vec<u8>,
}

/// makeTestState create a sample test state to test node-wise reconstruction.
fn make_test_state() -> (Arc<dyn EthDb>, Arc<StateDatabase>, Hash, Vec<TestAccount>) {
    // Create an empty state
    let (mem, db, state) = new_state();

    // Fill it with some arbitrary data
    let mut accounts = Vec::new();
    for i in 0..96u8 {
        let a = addr(&[i]);
        let mut acc = TestAccount { address: a, balance: U256::ZERO, nonce: 0, code: Vec::new() };
        {
            let mut inner = state.inner.borrow_mut();
            inner.get_or_new(&a);
            inner.with_obj_ctx(&a, |obj, c| {
                obj.add_balance(c.journal, &u(11 * i as u64));
                acc.balance = u(11 * i as u64);

                obj.set_nonce(c.journal, 42 * i as u64);
                acc.nonce = 42 * i as u64;

                if i % 3 == 0 {
                    let code = vec![i; 5];
                    obj.set_code_journaled(c.db, c.journal, keccak256(&code), code.clone());
                    acc.code = code;
                }
                if i % 5 == 0 {
                    for j in 0..5u8 {
                        let h = keccak256(&[i, i, i, i, i, j, j]);
                        obj.set_state(c.db, c.journal, h, h);
                    }
                }
            });
            inner.update_state_object(&a);
        }
        accounts.push(acc);
    }
    let root = state.commit(false).unwrap();

    // Return the generated state
    (mem, db, root, accounts)
}

fn as_kv(db: &Arc<dyn EthDb>) -> Arc<dyn KeyValueStore> {
    Arc::new(crate::database::KvAdapter(db.clone()))
}

/// checkStateAccounts cross references a reconstructed state with an expected account array.
fn check_state_accounts(db: &Arc<dyn EthDb>, root: Hash, accounts: &[TestAccount]) {
    // Check root availability and state contents
    let state = StateDb::new(root, StateDatabase::new(db.clone())).unwrap_or_else(|e| panic!("failed to create state trie at {root:?}: {e}"));
    check_state_consistency(db, root).unwrap_or_else(|e| panic!("inconsistent state trie at {root:?}: {e}"));
    for (i, acc) in accounts.iter().enumerate() {
        assert_eq!(state.get_balance(&acc.address), acc.balance, "account {i}: balance mismatch");
        assert_eq!(state.get_nonce(&acc.address), acc.nonce, "account {i}: nonce mismatch");
        assert_eq!(*state.get_code(&acc.address), acc.code, "account {i}: code mismatch");
    }
}

/// checkTrieConsistency checks that all nodes in a (sub-)trie are indeed present.
fn check_trie_consistency(db: &Arc<dyn EthDb>, root: Hash) -> Result<(), String> {
    if db.get(&root.0).map_or(true, |v| v.is_empty()) {
        return Ok(()); // Consider a non existent state consistent.
    }
    let mut trie = quorum_trie::Trie::new(root, quorum_trie::Database::new(as_kv(db))).map_err(|e| e.to_string())?;
    let mut it = trie.node_iterator(&[]);
    while it.next(true) {}
    match it.error() {
        Some(e) => Err(e.to_string()),
        None => Ok(()),
    }
}

/// checkStateConsistency checks that all data of a state root is present.
fn check_state_consistency(db: &Arc<dyn EthDb>, root: Hash) -> Result<(), String> {
    // Create and iterate a state trie rooted in a sub-node
    if db.get(&root.0).is_err() {
        return Ok(()); // Consider a non existent state consistent.
    }
    let state = StateDb::new(root, StateDatabase::new(db.clone()))?;
    let mut it = NodeIterator::new(&state);
    while it.next() {}
    match it.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Tests that the node iterator indeed walks over the entire database contents.
#[test]
fn test_node_iterator_coverage() {
    // Create some arbitrary test state to iterate
    let (mem, db, root, _) = make_test_state();
    db.trie_db().commit(root, false, None).unwrap();

    let state = StateDb::new(root, db.clone()).unwrap_or_else(|e| panic!("failed to create state trie at {root:?}: {e}"));
    // Gather all the node hashes found by the iterator
    let mut hashes = HashSet::new();
    let mut it = NodeIterator::new(&state);
    while it.next() {
        if it.hash != Hash::ZERO {
            hashes.insert(it.hash);
        }
    }
    // Cross check the iterated hashes and the database/nodepool content
    for h in &hashes {
        let ok = db.trie_db().node(h).is_ok() || db.contract_code(&Hash::ZERO, h).is_ok();
        assert!(ok, "failed to retrieve reported node {}", hex::encode(h.0));
    }
    for h in db.trie_db().nodes() {
        assert!(hashes.contains(&h), "state entry not reported {}", hex::encode(h.0));
    }
    let mut it = mem.new_iterator(&[], &[]);
    while it.next() {
        let key = it.key().to_vec();
        if key.starts_with(b"secure-key-") {
            continue;
        }
        // the Quorum account-extra-data linkage keys are not trie nodes
        if key.len() != 32 {
            continue;
        }
        assert!(hashes.contains(&Hash::from_slice(&key)), "state entry not reported {}", hex::encode(&key));
    }
}

fn empty_root() -> Hash {
    Hash::from_hex("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421")
}

fn new_sync(root: Hash, dst: &Arc<dyn EthDb>) -> crate::sync::StateSync {
    let reader: Arc<dyn KeyValueReader + Send + Sync> = Arc::new(KvRead(dst.clone()));
    let bloom = Arc::new(quorum_trie::SyncBloom::new(1, dst.clone()));
    new_state_sync(root, reader, Some(bloom), None)
}

/// A read-only view of a database for the sync scheduler.
struct KvRead(Arc<dyn EthDb>);

impl KeyValueReader for KvRead {
    fn has(&self, key: &[u8]) -> quorum_ethdb::Result<bool> {
        self.0.has(key)
    }
    fn get(&self, key: &[u8]) -> quorum_ethdb::Result<Vec<u8>> {
        self.0.get(key)
    }
}

/// Tests that an empty state is not scheduled for syncing.
#[test]
fn test_empty_state_sync() {
    let dst = rawdb::new_memory_database();
    let mut sync = new_sync(empty_root(), &dst);
    let (nodes, paths, codes) = sync.missing(1);
    assert!(nodes.is_empty() && paths.is_empty() && codes.is_empty(), "content requested for empty state: {nodes:?}, {paths:?}, {codes:?}");
}

fn src_data(src_db: &Arc<StateDatabase>, h: &Hash) -> Vec<u8> {
    match src_db.trie_db().node(h) {
        Ok(d) => d,
        Err(_) => src_db.contract_code(&Hash::ZERO, h).unwrap_or_else(|_| panic!("failed to retrieve node data for hash {}", hex::encode(h.0))).to_vec(),
    }
}

fn commit_sched(sched: &mut crate::sync::StateSync, dst: &Arc<dyn EthDb>) {
    let batch = dst.new_batch();
    sched.commit_batch(&*batch).expect("failed to commit data");
    batch.write().unwrap();
}

// Tests that given a root hash, a state can sync iteratively on a single thread, requesting
// retrieval tasks and returning all of them in one go.
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_individual() {
    test_iterative_state_sync(1, false, false);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_batched() {
    test_iterative_state_sync(100, false, false);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_individual_from_disk() {
    test_iterative_state_sync(1, true, false);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_batched_from_disk() {
    test_iterative_state_sync(100, true, false);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_individual_by_path() {
    test_iterative_state_sync(1, false, true);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_state_sync_batched_by_path() {
    test_iterative_state_sync(100, false, true);
}

fn test_iterative_state_sync(count: usize, commit: bool, bypath: bool) {
    // Create a random state to copy
    let (_src_mem, src_db, src_root, src_accounts) = make_test_state();
    if commit {
        src_db.trie_db().commit(src_root, false, None).unwrap();
    }
    let mut src_trie = quorum_trie::Trie::new(src_root, src_db.trie_db().clone()).unwrap();

    // Create a destination state and sync with the scheduler
    let dst_db = rawdb::new_memory_database();
    let mut sched = new_sync(src_root, &dst_db);

    let (nodes, paths, codes) = sched.missing(count);
    let (mut hash_queue, mut path_queue): (Vec<Hash>, Vec<Vec<Vec<u8>>>);
    if !bypath {
        hash_queue = nodes.iter().chain(codes.iter()).copied().collect();
        path_queue = Vec::new();
    } else {
        hash_queue = codes.clone();
        path_queue = paths;
    }
    while !hash_queue.is_empty() || !path_queue.is_empty() {
        let mut results: Vec<quorum_trie::SyncResult> = Vec::new();
        for h in &hash_queue {
            results.push(quorum_trie::SyncResult { hash: *h, data: src_data(&src_db, h) });
        }
        for path in &path_queue {
            if path.len() == 1 {
                let (data, _) = src_trie.try_get_node(&path[0]).unwrap_or_else(|_| panic!("failed to retrieve node data for path {path:?}"));
                let data = data.expect("node data");
                results.push(quorum_trie::SyncResult { hash: keccak256(&data), data });
            } else {
                let acc: Account = quorum_rlp::decode(&src_trie.get(&path[0]).expect("account")).unwrap_or_else(|e| panic!("failed to decode account on path {path:?}: {e}"));
                let mut st_trie = quorum_trie::Trie::new(acc.root, src_db.trie_db().clone()).unwrap_or_else(|e| panic!("failed to retriev storage trie for path {path:?}: {e}"));
                let (data, _) = st_trie.try_get_node(&path[1]).unwrap_or_else(|_| panic!("failed to retrieve node data for path {path:?}"));
                let data = data.expect("node data");
                results.push(quorum_trie::SyncResult { hash: keccak256(&data), data });
            }
        }
        for result in results {
            sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e:?}"));
        }
        commit_sched(&mut sched, &dst_db);

        let (nodes, paths, codes) = sched.missing(count);
        if !bypath {
            hash_queue = nodes.iter().chain(codes.iter()).copied().collect();
        } else {
            hash_queue = codes;
            path_queue = paths;
        }
    }
    // Cross check that the two states are in sync
    check_state_accounts(&dst_db, src_root, &src_accounts);
}

/// Tests that the trie scheduler can correctly reconstruct the state even if only partial
/// results are returned, and the others sent only later.
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_delayed_state_sync() {
    // Create a random state to copy
    let (_m, src_db, src_root, src_accounts) = make_test_state();

    // Create a destination state and sync with the scheduler
    let dst_db = rawdb::new_memory_database();
    let mut sched = new_sync(src_root, &dst_db);

    let (nodes, _, codes) = sched.missing(0);
    let mut queue: Vec<Hash> = nodes.into_iter().chain(codes).collect();

    while !queue.is_empty() {
        // Sync only half of the scheduled nodes
        let n = queue.len() / 2 + 1;
        let results: Vec<_> = queue[..n].iter().map(|h| quorum_trie::SyncResult { hash: *h, data: src_data(&src_db, h) }).collect();
        for result in results {
            sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e:?}"));
        }
        commit_sched(&mut sched, &dst_db);

        let (nodes, _, codes) = sched.missing(0);
        let mut rest: Vec<Hash> = queue[n..].to_vec();
        rest.extend(nodes);
        rest.extend(codes);
        queue = rest;
    }
    // Cross check that the two states are in sync
    check_state_accounts(&dst_db, src_root, &src_accounts);
}

// Tests that given a root hash, a trie can sync iteratively on a single thread, requesting
// retrieval tasks and returning all of them in one go, however in a random order.
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_random_state_sync_individual() {
    test_iterative_random_state_sync(1);
}
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_random_state_sync_batched() {
    test_iterative_random_state_sync(100);
}

fn test_iterative_random_state_sync(count: usize) {
    // Create a random state to copy
    let (_m, src_db, src_root, src_accounts) = make_test_state();

    // Create a destination state and sync with the scheduler
    let dst_db = rawdb::new_memory_database();
    let mut sched = new_sync(src_root, &dst_db);

    let mut queue: HashSet<Hash> = HashSet::new();
    let (nodes, _, codes) = sched.missing(count);
    queue.extend(nodes.into_iter().chain(codes));
    while !queue.is_empty() {
        // Fetch all the queued nodes in a random order (HashSet iteration order)
        let results: Vec<_> = queue.iter().map(|h| quorum_trie::SyncResult { hash: *h, data: src_data(&src_db, h) }).collect();
        // Feed the retrieved results back and queue new tasks
        for result in results {
            sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e:?}"));
        }
        commit_sched(&mut sched, &dst_db);

        queue.clear();
        let (nodes, _, codes) = sched.missing(count);
        queue.extend(nodes.into_iter().chain(codes));
    }
    // Cross check that the two states are in sync
    check_state_accounts(&dst_db, src_root, &src_accounts);
}

/// Tests that the trie scheduler can correctly reconstruct the state even if only partial
/// results are returned (Even those randomly), others sent only later.
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_iterative_random_delayed_state_sync() {
    // Create a random state to copy
    let (_m, src_db, src_root, src_accounts) = make_test_state();

    // Create a destination state and sync with the scheduler
    let dst_db = rawdb::new_memory_database();
    let mut sched = new_sync(src_root, &dst_db);

    let mut queue: HashSet<Hash> = HashSet::new();
    let (nodes, _, codes) = sched.missing(0);
    queue.extend(nodes.into_iter().chain(codes));
    while !queue.is_empty() {
        // Sync only half of the scheduled nodes, even those in random order
        let cap = queue.len() / 2 + 1;
        let mut results = Vec::with_capacity(cap);
        let keys: Vec<Hash> = queue.iter().copied().collect();
        for h in keys {
            queue.remove(&h);
            results.push(quorum_trie::SyncResult { hash: h, data: src_data(&src_db, &h) });
            if results.len() >= cap {
                break;
            }
        }
        // Feed the retrieved results back and queue new tasks
        let hashes: Vec<Hash> = results.iter().map(|r| r.hash).collect();
        for result in results {
            sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e:?}"));
        }
        commit_sched(&mut sched, &dst_db);
        for h in hashes {
            queue.remove(&h);
        }
        let (nodes, _, codes) = sched.missing(0);
        queue.extend(nodes.into_iter().chain(codes));
    }
    // Cross check that the two states are in sync
    check_state_accounts(&dst_db, src_root, &src_accounts);
}

/// Tests that at any point in time during a sync, only complete sub-tries are in the database.
#[test]
#[ignore = "needs a trie::TrieSync post-children hook (see crates/state/src/sync.rs); reported as a Needs item"]
fn test_incomplete_state_sync() {
    // Create a random state to copy
    let (src_mem, src_db, src_root, src_accounts) = make_test_state();

    // isCodeLookup to save some hashing
    let mut is_code: HashSet<Hash> = HashSet::new();
    for acc in &src_accounts {
        if !acc.code.is_empty() {
            is_code.insert(keccak256(&acc.code));
        }
    }
    is_code.insert(Hash(quorum_common::EMPTY_CODE_HASH.0));
    let _ = check_trie_consistency(&src_mem, src_root);

    // Create a destination state and sync with the scheduler
    let dst_db = rawdb::new_memory_database();
    let mut sched = new_sync(src_root, &dst_db);

    let mut added: Vec<Hash> = Vec::new();

    let (nodes, _, codes) = sched.missing(1);
    let mut queue: Vec<Hash> = nodes.into_iter().chain(codes).collect();

    while !queue.is_empty() {
        // Fetch a batch of state nodes
        let results: Vec<_> = queue.iter().map(|h| quorum_trie::SyncResult { hash: *h, data: src_data(&src_db, h) }).collect();
        let hashes: Vec<Hash> = results.iter().map(|r| r.hash).collect();
        // Process each of the state nodes
        for result in results {
            sched.process(result).unwrap_or_else(|e| panic!("failed to process result {e:?}"));
        }
        commit_sched(&mut sched, &dst_db);
        for h in hashes {
            added.push(h);
            // Check that all known sub-tries added so far are complete or missing entirely.
            if is_code.contains(&h) {
                continue;
            }
            // Can't use checkStateConsistency here because subtrie keys may have odd length
            // and crash in LeafKey.
            check_trie_consistency(&dst_db, h).unwrap_or_else(|e| panic!("state inconsistent: {e}"));
        }
        // Fetch the next batch to retrieve
        let (nodes, _, codes) = sched.missing(1);
        queue = nodes.into_iter().chain(codes).collect();
    }
    // Sanity check that removing any node from the database is detected
    for node in &added[1..] {
        let code = is_code.contains(node);
        let val;
        if code {
            val = rawdb::read_code(&*dst_db, node);
            rawdb::delete_code(&*dst_db, node);
        } else {
            val = rawdb::read_trie_node(&*dst_db, node);
            rawdb::delete_trie_node(&*dst_db, node);
        }
        assert!(check_state_consistency(&dst_db, added[0]).is_err(), "trie inconsistency not caught, missing: {}", hex::encode(node.0));
        if code {
            rawdb::write_code(&*dst_db, node, &val);
        } else {
            rawdb::write_trie_node(&*dst_db, node, &val);
        }
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<u8, u8>) {
    let _ = go_json_line(&1u8);
    let _ = Entry::Refund { prev: 0 };
}
