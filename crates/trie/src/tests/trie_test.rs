//! Port of `trie/trie_test.go`.
use std::sync::Arc;

use quorum_common::Hash;
use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::KeyValueWriter;
use tiny_keccak::{Hasher as _, Keccak};

use super::gorand::Rand;
use super::*;
use crate::database::Database;
use crate::iterator::Iterator as TrieIterator;
use crate::stacktrie::{StackDb, StackTrie};
use crate::trie::{Trie, EMPTY_ROOT};

#[test]
fn test_empty_trie() {
    let mut trie = Trie::default();
    assert_eq!(trie.hash(), EMPTY_ROOT);
}

#[test]
fn test_null() {
    let mut trie = Trie::default();
    let key = [0u8; 32];
    let value = b"test";
    trie.update(&key, value);
    assert_eq!(trie.get(&key).as_deref(), Some(&value[..]), "wrong value");
}

#[test]
fn test_missing_root() {
    let r = Trie::new(hash_hex("0beec7b5ea3f0fdbc95d0dd47f3c5bc275da8a33"), mem_db());
    assert!(r.is_err(), "New returned non-nil trie for invalid root");
}

#[test]
fn test_missing_node_disk() {
    test_missing_node(false);
}

#[test]
fn test_missing_node_memonly() {
    test_missing_node(true);
}

fn test_missing_node(memonly: bool) {
    let diskdb = Arc::new(MemoryDb::new());
    let triedb = Database::new(diskdb.clone());

    let mut trie = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    update_string(&mut trie, "120000", "qwerqwerqwerqwerqwerqwerqwerqwer");
    update_string(&mut trie, "123456", "asdfasdfasdfasdfasdfasdfasdfasdf");
    let root = trie.commit(None);
    if !memonly {
        triedb.commit(root, true, None).unwrap();
    }

    let fresh = || Trie::new(root, triedb.clone()).unwrap();
    fresh().try_get(b"120000").unwrap();
    fresh().try_get(b"120099").unwrap();
    fresh().try_get(b"123456").unwrap();
    fresh().try_update(b"120099", b"zxcvzxcvzxcvzxcvzxcvzxcvzxcvzxcv").unwrap();
    fresh().try_delete(b"123456").unwrap();

    let hash = hash_hex("0xe1d943cc8f061a0c0b98162830b970395ac9315654824bf21b73b891365262f9");
    if memonly {
        triedb.test_delete_dirty(&hash);
    } else {
        diskdb.delete(&hash.0).unwrap();
    }

    assert!(fresh().try_get(b"120000").is_err(), "Wrong error");
    assert!(fresh().try_get(b"120099").is_err(), "Wrong error");
    fresh().try_get(b"123456").unwrap();
    assert!(fresh().try_update(b"120099", b"zxcv").is_err(), "Wrong error");
    assert!(fresh().try_delete(b"123456").is_err(), "Wrong error");
}

#[test]
fn test_insert() {
    let mut trie = new_empty();

    update_string(&mut trie, "doe", "reindeer");
    update_string(&mut trie, "dog", "puppy");
    update_string(&mut trie, "dogglesworth", "cat");

    let exp = hash_hex("8aad789dff2f538bca5d8ea56e8abe10f4c7ba3a5dea95fea4cd6e7c3a1168d3");
    assert_eq!(trie.hash(), exp, "case 1");

    let mut trie = new_empty();
    update_string(&mut trie, "A", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");

    let exp = hash_hex("d23786fb4a010da3ce639d66d5e904a11dbc02746d1ce25029e53290cabf28ab");
    assert_eq!(trie.commit(None), exp, "case 2");
}

#[test]
fn test_get() {
    let mut trie = new_empty();
    update_string(&mut trie, "doe", "reindeer");
    update_string(&mut trie, "dog", "puppy");
    update_string(&mut trie, "dogglesworth", "cat");

    for i in 0..2 {
        let res = get_string(&mut trie, "dog");
        assert_eq!(res.as_deref(), Some(&b"puppy"[..]), "expected puppy got {:x?}", res);
        let unknown = get_string(&mut trie, "unknown");
        assert!(unknown.is_none(), "expected nil got {:x?}", unknown);
        if i == 1 {
            return;
        }
        trie.commit(None);
    }
}

#[test]
fn test_delete() {
    let mut trie = new_empty();
    let vals = [
        ("do", "verb"),
        ("ether", "wookiedoo"),
        ("horse", "stallion"),
        ("shaman", "horse"),
        ("doge", "coin"),
        ("ether", ""),
        ("dog", "puppy"),
        ("shaman", ""),
    ];
    for (k, v) in vals {
        if !v.is_empty() {
            update_string(&mut trie, k, v);
        } else {
            delete_string(&mut trie, k);
        }
    }
    let hash = trie.hash();
    let exp = hash_hex("5991bb8c6514148a29db676a14ac506cd2cd5775ace63c30a4fe457715e9ac84");
    assert_eq!(hash, exp);
}

#[test]
fn test_empty_values() {
    let mut trie = new_empty();
    let vals = [
        ("do", "verb"),
        ("ether", "wookiedoo"),
        ("horse", "stallion"),
        ("shaman", "horse"),
        ("doge", "coin"),
        ("ether", ""),
        ("dog", "puppy"),
        ("shaman", ""),
    ];
    for (k, v) in vals {
        update_string(&mut trie, k, v);
    }
    let hash = trie.hash();
    let exp = hash_hex("5991bb8c6514148a29db676a14ac506cd2cd5775ace63c30a4fe457715e9ac84");
    assert_eq!(hash, exp);
}

#[test]
fn test_replication() {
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
    for (k, v) in vals {
        update_string(&mut trie, k, v);
    }
    let exp = trie.commit(None);

    // create a new trie on top of the database and check that lookups work.
    let mut trie2 = Trie::new(exp, trie.db().clone()).unwrap_or_else(|e| panic!("can't recreate trie at {:x?}: {e}", exp));
    for (k, v) in vals {
        assert_eq!(get_string(&mut trie2, k).as_deref(), Some(v.as_bytes()), "trie2 doesn't have {k:?} => {v:?}");
    }
    let hash = trie2.commit(None);
    assert_eq!(hash, exp, "root failure");

    // perform some insertions on the new trie.
    for (k, v) in [("do", "verb"), ("ether", "wookiedoo"), ("horse", "stallion")] {
        update_string(&mut trie2, k, v);
    }
    assert_eq!(trie2.hash(), exp, "root failure");
}

#[test]
fn test_large_value() {
    let mut trie = new_empty();
    trie.update(b"key1", &[99, 99, 99, 99]);
    trie.update(b"key2", &[1u8; 32]);
    trie.hash();
}

#[derive(Clone, Default)]
struct RandTestStep {
    op: i32,
    key: Vec<u8>,
    value: Vec<u8>,
    err: Option<String>,
}

const OP_UPDATE: i32 = 0;
const OP_DELETE: i32 = 1;
const OP_GET: i32 = 2;
const OP_COMMIT: i32 = 3;
const OP_HASH: i32 = 4;
const OP_RESET: i32 = 5;
const OP_ITERCHECKHASH: i32 = 6;
const OP_MAX: i32 = 7;

/// Go `randTest.Generate`.
fn generate(r: &mut Rand, size: usize) -> Vec<RandTestStep> {
    let mut all_keys: Vec<Vec<u8>> = Vec::new();
    let mut steps = Vec::new();
    for i in 0..size {
        let mut step = RandTestStep { op: r.intn(OP_MAX as usize) as i32, ..Default::default() };
        if matches!(step.op, OP_UPDATE | OP_GET | OP_DELETE) {
            // genKey
            step.key = if all_keys.len() < 2 || r.intn(100) < 10 {
                // new key
                let n = r.intn(50);
                let key = r.bytes(n);
                all_keys.push(key.clone());
                key
            } else {
                // use existing key
                all_keys[r.intn(all_keys.len())].clone()
            };
        }
        if step.op == OP_UPDATE {
            step.value = (i as u64).to_be_bytes().to_vec();
        }
        steps.push(step);
    }
    steps
}

/// Go `runRandTest`.
fn run_rand_test(rt: &mut [RandTestStep]) -> bool {
    let triedb = mem_db();
    let mut tr = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
    let mut values: std::collections::HashMap<Vec<u8>, Vec<u8>> = Default::default();

    for i in 0..rt.len() {
        let step = rt[i].clone();
        match step.op {
            OP_UPDATE => {
                tr.update(&step.key, &step.value);
                values.insert(step.key.clone(), step.value.clone());
            }
            OP_DELETE => {
                tr.delete_key(&step.key);
                values.remove(&step.key);
            }
            OP_GET => {
                let v = tr.get(&step.key).unwrap_or_default();
                let want = values.get(&step.key).cloned().unwrap_or_default();
                if v != want {
                    rt[i].err = Some(format!(
                        "mismatch for key 0x{}, got 0x{} want 0x{}",
                        hex::encode(&step.key),
                        hex::encode(&v),
                        hex::encode(&want)
                    ));
                }
            }
            OP_COMMIT => {
                tr.commit(None);
            }
            OP_HASH => {
                tr.hash();
            }
            OP_RESET => {
                let hash = tr.commit(None);
                match Trie::new(hash, triedb.clone()) {
                    Ok(newtr) => tr = newtr,
                    Err(e) => {
                        rt[i].err = Some(e.to_string());
                        return false;
                    }
                }
            }
            OP_ITERCHECKHASH => {
                let mut checktr = Trie::new(Hash::ZERO, triedb.clone()).unwrap();
                let mut it = TrieIterator::new(tr.node_iterator(&[]));
                while it.next() {
                    checktr.update(&it.key, &it.value);
                }
                if tr.hash() != checktr.hash() {
                    rt[i].err = Some("hash mismatch in opItercheckhash".into());
                }
            }
            _ => {}
        }
        // Abort the test on error.
        if rt[i].err.is_some() {
            return false;
        }
    }
    true
}

fn step(op: i32, key: &str, value: &str) -> RandTestStep {
    RandTestStep { op, key: hex::decode(key).unwrap(), value: hex::decode(value).unwrap(), err: None }
}

/// TestRandomCases tests some cases that were found via random fuzzing
#[test]
fn test_random_cases() {
    let k1 = "d51b182b95d677e5f1c82508c0228de96b73092d78ce78b2230cd948674f66fd1483bd";
    let k2 = "c2a38512b83107d665c65235b0250002882ac2022eb00711552354832c5f1d030d0e408e";
    let k3 = "980c393656413a15c8da01978ed9f89feb80b502f58f2d640e3a2f5f7a99a7018f1b573befd92053ac6f78fca4a87268";
    let mut rt = vec![
        step(6, "", ""),
        step(6, "", ""),
        step(0, k1, "0000000000000002"),
        step(2, k2, ""),
        step(3, "", ""),
        step(3, "", ""),
        step(6, "", ""),
        step(3, "", ""),
        step(0, k2, "0000000000000008"),
        step(0, k1, "0000000000000009"),
        step(2, "fd", ""),
        step(6, "", ""),
        step(6, "", ""),
        step(0, "fd", "000000000000000d"),
        step(6, "", ""),
        step(1, k2, ""),
        step(3, "", ""),
        step(0, k2, "0000000000000011"),
        step(5, "", ""),
        step(3, "", ""),
        step(0, k1, "0000000000000014"),
        step(0, k1, "0000000000000015"),
        step(0, k2, "0000000000000016"),
        step(5, "", ""),
        step(1, k3, ""),
        step(1, "fd", ""),
    ];
    assert!(run_rand_test(&mut rt));
}

/// Go `TestRandom` (`testing/quick.Check`, 100 iterations by default); here 500 iterations whose
/// random streams come from the Go `math/rand` port.
#[test]
fn test_random() {
    let mut r = Rand::new(20240401);
    for n in 0..500 {
        let size = 1 + r.intn(if n < 400 { 50 } else { 400 });
        let mut rt = generate(&mut r, size);
        let ok = run_rand_test(&mut rt);
        assert!(
            ok,
            "random test iteration {n} failed: {:?}",
            rt.iter().find(|s| s.err.is_some()).map(|s| s.err.clone())
        );
    }
}

#[test]
fn test_tiny_trie() {
    // Create a realistic account trie to hash
    let (_, accounts) = make_accounts(5);
    let mut trie = new_empty();
    let k = |n: u16| {
        let mut key = [0u8; 32];
        key[30..].copy_from_slice(&n.to_be_bytes());
        key
    };
    trie.update(&k(0x1337), &accounts[3]);
    assert_eq!(trie.hash(), hash_hex("8c6a85a4d9fda98feff88450299e574e5378e32391f75a055d470ac0653f1005"), "1");
    trie.update(&k(0x1338), &accounts[4]);
    assert_eq!(trie.hash(), hash_hex("ec63b967e98a5720e7f720482151963982890d82c9093c0d486b7eb8883a66b1"), "2");
    trie.update(&k(0x1339), &accounts[4]);
    assert_eq!(trie.hash(), hash_hex("0608c1d1dc3905fa22204c7a0e43644831c3b6d3def0f274be623a948197e64a"), "3");
    let mut checktr = Trie::new(Hash::ZERO, trie.db().clone()).unwrap();
    let mut it = TrieIterator::new(trie.node_iterator(&[]));
    while it.next() {
        checktr.update(&it.key, &it.value);
    }
    assert_eq!(trie.hash(), checktr.hash(), "hash mismatch in opItercheckhash");
}

#[test]
fn test_commit_after_hash() {
    // Create a realistic account trie to hash
    let (addresses, accounts) = make_accounts(1000);
    let mut trie = new_empty();
    for i in 0..addresses.len() {
        trie.update(&keccak(&addresses[i]), &accounts[i]);
    }
    // Insert the accounts into the trie and hash it
    trie.hash();
    trie.commit(None);
    let root = trie.hash();
    let exp = hash_hex("72f9d3f3fe1e1dd7b8936442e7642aef76371472d94319900790053c493f3fe6");
    assert_eq!(root, exp);
    let root = trie.commit(None);
    assert_eq!(root, exp);
}

fn finish(k: Keccak) -> String {
    let mut got = [0u8; 32];
    k.finalize(&mut got);
    hex::encode(got)
}

/// TestCommitSequence tests that the trie.Commit operation writes the elements of the trie in
/// the expected order, and calls the callbacks in the expected order.
#[test]
fn test_commit_sequence() {
    for (i, (count, exp_write, exp_cb)) in [
        (
            20usize,
            "873c78df73d60e59d4a2bcf3716e8bfe14554549fea2fc147cb54129382a8066",
            "ff00f91ac05df53b82d7f178d77ada54fd0dca64526f537034a5dbe41b17df2a",
        ),
        (
            200,
            "ba03d891bb15408c940eea5ee3d54d419595102648d02774a0268d892add9c8e",
            "f3cd509064c8d319bbdd1c68f511850a902ad275e6ed5bea11547e23d492a926",
        ),
        (
            2000,
            "f7a184f20df01c94f09537401d11e68d97ad0c00115233107f51b9c287ce60c7",
            "ff795ea898ba1e4cfed4a33b4cf5535a347a02cf931f88d88719faf810f9a1c9",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (addresses, accounts) = make_accounts(count);
        // This spongeDb is used to check the sequence of disk-db-writes
        let s = SpongeDb::new("");
        let db = sponge_database(&s);
        let mut trie = Trie::new(Hash::ZERO, db.clone()).unwrap();
        // Another sponge is used to check the callback-sequence
        let mut callback_sponge = Keccak::v256();
        for i in 0..count {
            trie.update(&keccak(&addresses[i]), &accounts[i]);
        }
        // Flush trie -> database
        let root = trie.commit(None);
        // Flush memdb -> disk (sponge)
        db.commit(root, false, Some(&mut |c: Hash| callback_sponge.update(&c.0))).unwrap();
        assert_eq!(hex::encode(s.sum()), exp_write, "test {i}, disk write sequence wrong");
        assert_eq!(finish(callback_sponge), exp_cb, "test {i}, call back sequence wrong");
    }
}

/// TestCommitSequenceRandomBlobs is identical to TestCommitSequence but uses random blobs
/// instead of 'accounts'.
#[test]
fn test_commit_sequence_random_blobs() {
    for (i, (count, exp_write, exp_cb)) in [
        (
            20usize,
            "8e4a01548551d139fa9e833ebc4e66fc1ba40a4b9b7259d80db32cff7b64ebbc",
            "450238d73bc36dc6cc6f926987e5428535e64be403877c4560e238a52749ba24",
        ),
        (
            200,
            "6869b4e7b95f3097a19ddb30ff735f922b915314047e041614df06958fc50554",
            "0ace0b03d6cb8c0b82f6289ef5b1a1838306b455a62dafc63cada8e2924f2550",
        ),
        (
            2000,
            "444200e6f4e2df49f77752f629a96ccf7445d4698c164f962bbd85a0526ef424",
            "117d30dafaa62a1eed498c3dfd70982b377ba2b46dd3e725ed6120c80829e518",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut prng = Rand::new(i as i64);
        let s = SpongeDb::new("");
        let db = sponge_database(&s);
        let mut trie = Trie::new(Hash::ZERO, db.clone()).unwrap();
        let mut callback_sponge = Keccak::v256();
        for _ in 0..count {
            let mut key = vec![0u8; 32];
            // 50% short elements, 50% large elements
            let n = if prng.intn(2) == 0 { 1 + prng.intn(32) } else { 1 + prng.intn(4096) };
            let mut val = vec![0u8; n];
            prng.read(&mut key);
            prng.read(&mut val);
            trie.update(&key, &val);
        }
        let root = trie.commit(None);
        db.commit(root, false, Some(&mut |c: Hash| callback_sponge.update(&c.0))).unwrap();
        assert_eq!(hex::encode(s.sum()), exp_write, "test {i}, disk write sequence wrong");
        assert_eq!(finish(callback_sponge), exp_cb, "test {i}, call back sequence wrong");
    }
}

#[test]
fn test_commit_sequence_stack_trie() {
    for count in 1usize..200 {
        let mut prng = Rand::new(count as i64);
        // This spongeDb is used to check the sequence of disk-db-writes
        let s = SpongeDb::new("a");
        let db = sponge_database(&s);
        let mut trie = Trie::new(Hash::ZERO, db.clone()).unwrap();
        // Another sponge is used for the stacktrie commits
        let stack_sponge = SpongeDb::new("b");
        let sdb: StackDb = stack_sponge.clone();
        let mut st_trie = StackTrie::new(Some(sdb));
        // Fill the trie with elements
        for i in 1..count {
            // For the stack trie, we need to do inserts in proper order
            let mut key = vec![0u8; 32];
            key[..8].copy_from_slice(&(i as u64).to_be_bytes());
            // 50% short elements, 50% large elements
            let n = if prng.intn(2) == 0 { 1 + prng.intn(32) } else { 1 + prng.intn(1024) };
            let mut val = vec![0u8; n];
            prng.read(&mut val);
            trie.try_update(&key, &val).unwrap();
            st_trie.try_update(&key, &val);
        }
        // Flush trie -> database
        let root = trie.commit(None);
        // Flush memdb -> disk (sponge)
        db.commit(root, false, None).unwrap();
        // And flush stacktrie -> disk
        let st_root = st_trie.commit().expect("Failed to commit stack trie");
        assert_eq!(st_root, root, "root wrong");
        assert_eq!(
            stack_sponge.sum(),
            s.sum(),
            "test {count}, disk write sequence wrong\nexpected: {:#?}\nstacktrie: {:#?}",
            s.journal.lock().unwrap(),
            stack_sponge.journal.lock().unwrap()
        );
    }
}

/// TestCommitSequenceSmallRoot tests that a trie which is essentially only a small (<32 byte)
/// shortnode with an included value is properly committed to a database.
#[test]
fn test_commit_sequence_small_root() {
    let s = SpongeDb::new("a");
    let db = sponge_database(&s);
    let mut trie = Trie::new(Hash::ZERO, db.clone()).unwrap();
    let stack_sponge = SpongeDb::new("b");
    let sdb: StackDb = stack_sponge.clone();
    let mut st_trie = StackTrie::new(Some(sdb));
    // Add a single small-element to the trie(s)
    let mut key = vec![0u8; 5];
    key[0] = 1;
    trie.try_update(&key, &[0x1]).unwrap();
    st_trie.try_update(&key, &[0x1]);
    let root = trie.commit(None);
    db.commit(root, false, None).unwrap();
    let st_root = st_trie.commit().expect("Failed to commit stack trie");
    assert_eq!(st_root, root, "root wrong");
    assert_eq!(stack_sponge.sum(), s.sum(), "disk write sequence wrong");
}
