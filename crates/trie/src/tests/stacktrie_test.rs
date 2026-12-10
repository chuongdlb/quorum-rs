//! Port of `trie/stacktrie_test.go`.
use quorum_common::Hash;

use super::*;
use crate::stacktrie::StackTrie;
use crate::trie::Trie;

fn from_hex(s: &str) -> Vec<u8> {
    hex::decode(s.trim_start_matches("0x")).unwrap()
}

fn check(kvs: &[(&str, &str)]) {
    let mut st = StackTrie::new(None);
    let mut nt = Trie::new(Hash::ZERO, mem_db()).unwrap();
    for (k, v) in kvs {
        nt.try_update(&from_hex(k), &from_hex(v)).unwrap();
        st.try_update(&from_hex(k), &from_hex(v));
    }
    assert_eq!(nt.hash(), st.hash(), "error stacktrie != trie");
}

#[test]
fn test_size_bug() {
    check(&[("290decd9548b62a8d60345a988386fc84ba6bc95484008f6362f93160ef3e563", "94cf40d0d2b44f2b66e07cace1372ca42b73cf21a3")]);
}

#[test]
fn test_empty_bug() {
    check(&[
        ("405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ace", "9496f4ec2bf9dab484cac6be589e8417d84781be08"),
        ("40edb63a35fcf86c08022722aa3287cdd36440d671b4918131b2514795fefa9c", "01"),
        ("b10e2d527612073b26eecdfd717e6a320cf44b4afac2b0732d9fcbe2b7fa0cf6", "947a30f7736e48d6599356464ba4c150d8da0302ff"),
        ("c2575a0e9e593c00f959f8c92f12db2869c3395a3b0502d05e2516446f71f85b", "02"),
    ]);
}

#[test]
fn test_val_length_56() {
    check(&[(
        "405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ace",
        "1111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111",
    )]);
}

/// TestUpdateSmallNodes tests a case where the leaves are small (both key and value), which
/// causes a lot of node-within-node. This case was found via fuzzing.
#[test]
fn test_update_small_nodes() {
    check(&[("63303030", "3041"), ("65", "3000")]);
}

/// Go `TestUpdateVariableKeys` is skipped upstream (`t.SkipNow()`): the StackTrie is unable to
/// 'expand' an already added leaf when keys of different sizes are used. The test documents the
/// behaviour; it is kept here as ignored for the same reason.
#[test]
#[ignore = "skipped upstream (t.SkipNow): stacktrie does not support variable length keys"]
fn test_update_variable_keys() {
    check(&[("0x33303534636532393561313031676174", "303030"), ("0x3330353463653239356131303167617430", "313131")]);
}

fn be_bytes(i: u64) -> Vec<u8> {
    let b = i.to_be_bytes();
    let skip = b.iter().take_while(|x| **x == 0).count();
    b[skip..].to_vec()
}

fn get_value(i: u64) -> Vec<u8> {
    if i % 2 == 0 {
        // large
        keccak(&be_bytes(i))
    } else {
        // small
        be_bytes(i)
    }
}

fn big_to_hash(v: u64) -> Vec<u8> {
    let mut k = vec![0u8; 32];
    k[24..].copy_from_slice(&v.to_be_bytes());
    k
}

/// TestStacktrieNotModifyValues checks that inserting blobs of data into the stacktrie does not
/// mutate the blobs
#[test]
fn test_stacktrie_not_modify_values() {
    let mut st = StackTrie::new(None);
    {
        // Test a very small trie
        let mut value = Vec::with_capacity(100);
        value.push(0x2u8);
        let want = value.clone();
        st.try_update(&[0x01], &value);
        st.hash();
        assert_eq!(value, want, "tiny trie");
        st = StackTrie::new(None);
    }
    // Test with a larger trie
    let (mut key_b, mut key_delta) = (1u64, 1u64);
    let mut vals: Vec<Vec<u8>> = Vec::new();
    for i in 0..1000u64 {
        let key = big_to_hash(key_b);
        let value = get_value(i);
        st.try_update(&key, &value);
        vals.push(value);
        key_b += key_delta;
        key_delta += 1;
    }
    st.hash();
    for i in 0..1000u64 {
        assert_eq!(vals[i as usize], get_value(i), "item {i}");
    }
}

/// TestStacktrieSerialization tests that the stacktrie works well if we serialize/unserialize
/// it a lot
#[test]
fn test_stacktrie_serialization() {
    let mut st = StackTrie::new(None);
    let mut nt = Trie::new(Hash::ZERO, mem_db()).unwrap();
    let (mut key_b, mut key_delta) = (1u64, 1u64);
    let (mut vals, mut keys): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (vec![], vec![]);
    for i in 0..10u64 {
        vals.push(get_value(i));
        keys.push(big_to_hash(key_b));
        key_b += key_delta;
        key_delta += 1;
    }
    for (i, k) in keys.iter().enumerate() {
        nt.try_update(k, &vals[i]).unwrap();
    }
    for (i, k) in keys.iter().enumerate() {
        let blob = st.marshal_binary();
        st = StackTrie::new_from_binary(&blob, None).unwrap();
        st.try_update(k, &vals[i]);
    }
    assert_eq!(st.hash(), nt.hash());
}

/// Not in Go: `StackTrie` implements `types.TrieHasher`, so `types.derive_sha` (Go `DeriveSha`)
/// and `Block::new` can take it directly. The root must equal that of a regular trie holding
/// `rlp(index) -> item`, across the 0x7f/0x80 index boundary where DeriveSha reorders inserts.
#[test]
fn test_stacktrie_as_trie_hasher() {
    struct List(Vec<Vec<u8>>);
    impl quorum_types::DerivableList for List {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
            w.extend_from_slice(&self.0[i]);
        }
    }
    for n in [0usize, 1, 2, 127, 128, 129, 300] {
        let list = List((0..n).map(|i| format!("item-{i}").repeat(1 + i % 7).into_bytes()).collect());
        let mut st = StackTrie::new(None);
        let h: &mut dyn quorum_types::TrieHasher = &mut st;
        let got = quorum_types::derive_sha(&list, h);

        let mut reference = Trie::new(Hash::ZERO, mem_db()).unwrap();
        for (i, item) in list.0.iter().enumerate() {
            let mut key = Vec::new();
            quorum_rlp::append_uint_be(&mut key, &(i as u64).to_be_bytes());
            reference.try_update(&key, item).unwrap();
        }
        assert_eq!(got, reference.hash(), "n={n}");
    }
}
