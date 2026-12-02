//! Port of `trie/proof_test.go`.
use std::collections::HashMap;

use quorum_ethdb::memorydb::MemoryDb;
use quorum_ethdb::{Iteratee, KeyValueReader, KeyValueWriter};

use super::gorand::Rand;
use super::*;
use crate::iterator::Iterator as TrieIterator;
use crate::proof::{verify_proof, verify_range_proof};
use crate::trie::Trie;

#[derive(Clone)]
struct Kv {
    k: Vec<u8>,
    v: Vec<u8>,
}

type Prover = Box<dyn Fn(&mut Trie, &[u8]) -> MemoryDb>;

/// Go `makeProvers`: creates Merkle trie provers based on different implementations to test all
/// variations.
fn make_provers() -> Vec<Prover> {
    vec![
        // Create a direct trie based Merkle prover
        Box::new(|trie: &mut Trie, key: &[u8]| {
            let proof = MemoryDb::new();
            trie.prove(key, 0, &proof).unwrap();
            proof
        }),
        // Create a leaf iterator based Merkle prover
        Box::new(|trie: &mut Trie, key: &[u8]| {
            let proof = MemoryDb::new();
            let mut it = TrieIterator::new(trie.node_iterator(key));
            if it.next() && key == &it.key[..] {
                for p in it.prove() {
                    proof.put(&keccak(&p), &p).unwrap();
                }
            }
            proof
        }),
    ]
}

fn left_pad(b: &[u8], n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n.saturating_sub(b.len())];
    out.extend_from_slice(b);
    out
}

fn rand_bytes(r: &mut Rand, n: usize) -> Vec<u8> {
    r.bytes(n)
}

/// Go `randomTrie`.
fn random_trie(r: &mut Rand, n: usize) -> (Trie, Vec<Kv>) {
    let mut trie = Trie::default();
    let mut vals: HashMap<Vec<u8>, Kv> = HashMap::new();
    for i in 0u8..100 {
        let value = Kv { k: left_pad(&[i], 32), v: vec![i] };
        let value2 = Kv { k: left_pad(&[i + 10], 32), v: vec![i] };
        trie.update(&value.k, &value.v);
        trie.update(&value2.k, &value2.v);
        vals.insert(value.k.clone(), value);
        vals.insert(value2.k.clone(), value2);
    }
    for _ in 0..n {
        let value = Kv { k: rand_bytes(r, 32), v: rand_bytes(r, 20) };
        trie.update(&value.k, &value.v);
        vals.insert(value.k.clone(), value);
    }
    (trie, vals.into_values().collect())
}

fn sorted(mut v: Vec<Kv>) -> Vec<Kv> {
    v.sort_by(|a, b| a.k.cmp(&b.k));
    v
}

/// Go `nonRandomTrie`.
fn non_random_trie(n: usize) -> (Trie, Vec<Kv>) {
    let mut trie = Trie::default();
    let mut vals = Vec::new();
    for i in 0..n as u64 {
        let mut value = vec![0u8; 32];
        let mut key = vec![0u8; 32];
        key[..8].copy_from_slice(&i.to_le_bytes());
        value[..8].copy_from_slice(&i.wrapping_sub(u64::MAX).to_le_bytes());
        trie.update(&key, &value);
        vals.push(Kv { k: key, v: value });
    }
    (trie, vals)
}

/// Go `mutateByte`: changes one byte in b.
fn mutate_byte(r: &mut Rand, b: &mut [u8]) {
    let i = r.intn(b.len());
    loop {
        let new = r.intn(255) as u8;
        if new != b[i] {
            b[i] = new;
            break;
        }
    }
}

fn increse_key(mut key: Vec<u8>) -> Vec<u8> {
    for i in (0..key.len()).rev() {
        key[i] = key[i].wrapping_add(1);
        if key[i] != 0 {
            break;
        }
    }
    key
}

fn decrese_key(mut key: Vec<u8>) -> Vec<u8> {
    for i in (0..key.len()).rev() {
        key[i] = key[i].wrapping_sub(1);
        if key[i] != 0xff {
            break;
        }
    }
    key
}

fn kvs(entries: &[Kv]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    (entries.iter().map(|e| e.k.clone()).collect(), entries.iter().map(|e| e.v.clone()).collect())
}

fn vrp(
    trie: &mut Trie,
    first: &[u8],
    last: &[u8],
    k: &[Vec<u8>],
    v: &[Vec<u8>],
    proof: Option<&MemoryDb>,
) -> Result<bool, crate::ProofError> {
    verify_range_proof(trie.hash(), first, last, k, v, proof.map(|p| p as &dyn KeyValueReader))
}

const ZERO32: [u8; 32] = [0u8; 32];
const FF32: [u8; 32] = [0xffu8; 32];

#[test]
fn test_proof() {
    let mut r = Rand::new(1);
    let (mut trie, vals) = random_trie(&mut r, 500);
    let root = trie.hash();
    for (i, prover) in make_provers().iter().enumerate() {
        for kv in &vals {
            let proof = prover(&mut trie, &kv.k);
            let val = verify_proof(root, &kv.k, &proof)
                .unwrap_or_else(|e| panic!("prover {i}: failed to verify proof for key {}: {e}", hex::encode(&kv.k)));
            assert_eq!(val.as_deref(), Some(&kv.v[..]), "prover {i}: verified value mismatch for key {}", hex::encode(&kv.k));
        }
    }
}

#[test]
fn test_one_element_proof() {
    let mut trie = Trie::default();
    update_string(&mut trie, "k", "v");
    for (i, prover) in make_provers().iter().enumerate() {
        let proof = prover(&mut trie, b"k");
        assert_eq!(proof.len(), 1, "prover {i}: proof should have one element");
        let val = verify_proof(trie.hash(), b"k", &proof).unwrap_or_else(|e| panic!("prover {i}: failed to verify proof: {e}"));
        assert_eq!(val.as_deref(), Some(&b"v"[..]), "prover {i}: verified value mismatch");
    }
}

#[test]
fn test_bad_proof() {
    let mut r = Rand::new(2);
    let (mut trie, vals) = random_trie(&mut r, 800);
    let root = trie.hash();
    for (i, prover) in make_provers().iter().enumerate() {
        for kv in &vals {
            let proof = prover(&mut trie, &kv.k);
            assert!(proof.len() > 0, "prover {i}: nil proof");
            let mut it = proof.new_iterator(&[], &[]);
            let d = r.intn(proof.len());
            for _ in 0..=d {
                it.next();
            }
            let key = it.key().to_vec();
            let mut val = proof.get(&key).unwrap();
            proof.delete(&key).unwrap();
            it.release();

            mutate_byte(&mut r, &mut val);
            proof.put(&keccak(&val), &val).unwrap();

            assert!(verify_proof(root, &kv.k, &proof).is_err(), "prover {i}: expected proof to fail for key {}", hex::encode(&kv.k));
        }
    }
}

/// Tests that missing keys can also be proven. The test explicitly uses a single entry trie and
/// checks for missing keys both before and after the single entry.
#[test]
fn test_missing_key_proof() {
    let mut trie = Trie::default();
    update_string(&mut trie, "k", "v");

    for (i, key) in ["a", "j", "l", "z"].iter().enumerate() {
        let proof = MemoryDb::new();
        trie.prove(key.as_bytes(), 0, &proof).unwrap();
        assert_eq!(proof.len(), 1, "test {i}: proof should have one element");
        let val = verify_proof(trie.hash(), key.as_bytes(), &proof).unwrap_or_else(|e| panic!("test {i}: failed to verify proof: {e}"));
        assert!(val.is_none(), "test {i}: verified value mismatch: have {val:?}, want nil");
    }
}

/// TestRangeProof tests normal range proof with both edge proofs as the existent proof. The
/// test cases are generated randomly.
#[test]
fn test_range_proof() {
    let mut r = Rand::new(3);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);
    for i in 0..500 {
        let start = r.intn(entries.len());
        let end = r.intn(entries.len() - start) + start + 1;

        let proof = MemoryDb::new();
        trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the first node");
        trie.prove(&entries[end - 1].k, 0, &proof).expect("Failed to prove the last node");
        let (keys, vals) = kvs(&entries[start..end]);
        vrp(&mut trie, &keys[0], &keys[keys.len() - 1], &keys, &vals, Some(&proof))
            .unwrap_or_else(|e| panic!("Case {i}({start}->{}) expect no error, got {e}", end - 1));
    }
}

/// TestRangeProof tests normal range proof with two non-existent proofs. The test cases are
/// generated randomly.
#[test]
fn test_range_proof_with_non_existent_proof() {
    let mut r = Rand::new(4);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);
    for i in 0..500 {
        let start = r.intn(entries.len());
        let end = r.intn(entries.len() - start) + start + 1;
        let proof = MemoryDb::new();

        // Short circuit if the decreased key is same with the previous key
        let first = decrese_key(entries[start].k.clone());
        if start != 0 && first == entries[start - 1].k {
            continue;
        }
        // Short circuit if the decreased key is underflow
        if first > entries[start].k {
            continue;
        }
        // Short circuit if the increased key is same with the next key
        let last = increse_key(entries[end - 1].k.clone());
        if end != entries.len() && last == entries[end].k {
            continue;
        }
        // Short circuit if the increased key is overflow
        if last < entries[end - 1].k {
            continue;
        }
        trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
        trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
        let (keys, vals) = kvs(&entries[start..end]);
        vrp(&mut trie, &first, &last, &keys, &vals, Some(&proof))
            .unwrap_or_else(|e| panic!("Case {i}({start}->{}) expect no error, got {e}", end - 1));
    }
    // Special case, two edge proofs for two edge key.
    let proof = MemoryDb::new();
    trie.prove(&ZERO32, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&FF32, 0, &proof).expect("Failed to prove the last node");
    let (k, v) = kvs(&entries);
    vrp(&mut trie, &ZERO32, &FF32, &k, &v, Some(&proof)).expect("Failed to verify whole rang with non-existent edges");
}

/// TestRangeProofWithInvalidNonExistentProof tests such scenarios:
/// - There exists a gap between the first element and the left edge proof
/// - There exists a gap between the last element and the right edge proof
#[test]
fn test_range_proof_with_invalid_non_existent_proof() {
    let mut r = Rand::new(5);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);

    // Case 1
    let (mut start, mut end) = (100usize, 200usize);
    let first = decrese_key(entries[start].k.clone());

    let proof = MemoryDb::new();
    trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&entries[end - 1].k, 0, &proof).expect("Failed to prove the last node");
    start = 105; // Gap created
    let (k, v) = kvs(&entries[start..end]);
    assert!(vrp(&mut trie, &first, &k[k.len() - 1], &k, &v, Some(&proof)).is_err(), "Expected to detect the error, got nil");

    // Case 2
    start = 100;
    end = 200;
    let last = increse_key(entries[end - 1].k.clone());
    let proof = MemoryDb::new();
    trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
    end = 195; // Capped slice
    let (k, v) = kvs(&entries[start..end]);
    assert!(vrp(&mut trie, &k[0], &last, &k, &v, Some(&proof)).is_err(), "Expected to detect the error, got nil");
}

/// TestOneElementRangeProof tests the proof with only one element. The first edge proof can be
/// existent one or non-existent one.
#[test]
fn test_one_element_range_proof() {
    let mut r = Rand::new(6);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);

    // One element with existent edge proof, both edge proofs point to the SAME key.
    let start = 1000;
    let proof = MemoryDb::new();
    trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the first node");
    let one = (vec![entries[start].k.clone()], vec![entries[start].v.clone()]);
    vrp(&mut trie, &entries[start].k, &entries[start].k, &one.0, &one.1, Some(&proof)).expect("Expected no error");

    // One element with left non-existent edge proof
    let first = decrese_key(entries[start].k.clone());
    let proof = MemoryDb::new();
    trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut trie, &first, &entries[start].k, &one.0, &one.1, Some(&proof)).expect("Expected no error");

    // One element with right non-existent edge proof
    let last = increse_key(entries[start].k.clone());
    let proof = MemoryDb::new();
    trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut trie, &entries[start].k, &last, &one.0, &one.1, Some(&proof)).expect("Expected no error");

    // One element with two non-existent edge proofs
    let first = decrese_key(entries[start].k.clone());
    let last = increse_key(entries[start].k.clone());
    let proof = MemoryDb::new();
    trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut trie, &first, &last, &one.0, &one.1, Some(&proof)).expect("Expected no error");

    // Test the mini trie with only a single element.
    let mut tiny_trie = Trie::default();
    let entry = Kv { k: rand_bytes(&mut r, 32), v: rand_bytes(&mut r, 20) };
    tiny_trie.update(&entry.k, &entry.v);

    let proof = MemoryDb::new();
    tiny_trie.prove(&ZERO32, 0, &proof).expect("Failed to prove the first node");
    tiny_trie.prove(&entry.k, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut tiny_trie, &ZERO32, &entry.k, &[entry.k.clone()], &[entry.v.clone()], Some(&proof)).expect("Expected no error");
}

/// TestAllElementsProof tests the range proof with all elements. The edge proofs can be nil.
#[test]
fn test_all_elements_proof() {
    let mut r = Rand::new(7);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);
    let (k, v) = kvs(&entries);
    vrp(&mut trie, &[], &[], &k, &v, None).expect("Expected no error");

    // With edge proofs, it should still work.
    let proof = MemoryDb::new();
    trie.prove(&entries[0].k, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&entries[entries.len() - 1].k, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut trie, &k[0], &k[k.len() - 1], &k, &v, Some(&proof)).expect("Expected no error");

    // Even with non-existent edge proofs, it should still work.
    let proof = MemoryDb::new();
    trie.prove(&ZERO32, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&FF32, 0, &proof).expect("Failed to prove the last node");
    vrp(&mut trie, &ZERO32, &FF32, &k, &v, Some(&proof)).expect("Expected no error");
}

fn random_entries(r: &mut Rand, trie: &mut Trie, n: usize) -> Vec<Kv> {
    let mut entries = Vec::new();
    for _ in 0..n {
        let value = Kv { k: rand_bytes(r, 32), v: rand_bytes(r, 20) };
        trie.update(&value.k, &value.v);
        entries.push(value);
    }
    sorted(entries)
}

/// TestSingleSideRangeProof tests the range starts from zero.
#[test]
fn test_single_side_range_proof() {
    let mut r = Rand::new(8);
    for _ in 0..64 {
        let mut trie = Trie::default();
        let entries = random_entries(&mut r, &mut trie, 4096);

        for pos in [0, 1, 50, 100, 1000, 2000, entries.len() - 1] {
            let proof = MemoryDb::new();
            trie.prove(&ZERO32, 0, &proof).expect("Failed to prove the first node");
            trie.prove(&entries[pos].k, 0, &proof).expect("Failed to prove the first node");
            let (k, v) = kvs(&entries[..=pos]);
            vrp(&mut trie, &ZERO32, &k[k.len() - 1], &k, &v, Some(&proof)).expect("Expected no error");
        }
    }
}

/// TestReverseSingleSideRangeProof tests the range ends with 0xffff...fff.
#[test]
fn test_reverse_single_side_range_proof() {
    let mut r = Rand::new(9);
    for _ in 0..64 {
        let mut trie = Trie::default();
        let entries = random_entries(&mut r, &mut trie, 4096);

        for pos in [0, 1, 50, 100, 1000, 2000, entries.len() - 1] {
            let proof = MemoryDb::new();
            trie.prove(&entries[pos].k, 0, &proof).expect("Failed to prove the first node");
            trie.prove(&FF32, 0, &proof).expect("Failed to prove the last node");
            let (k, v) = kvs(&entries[pos..]);
            vrp(&mut trie, &k[0], &FF32, &k, &v, Some(&proof)).expect("Expected no error");
        }
    }
}

/// TestBadRangeProof tests a few cases which the proof is wrong. The prover is expected to
/// detect the error.
#[test]
fn test_bad_range_proof() {
    let mut r = Rand::new(10);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);

    for i in 0..500 {
        let start = r.intn(entries.len());
        let end = r.intn(entries.len() - start) + start + 1;
        let proof = MemoryDb::new();
        trie.prove(&entries[start].k, 0, &proof).expect("Failed to prove the first node");
        trie.prove(&entries[end - 1].k, 0, &proof).expect("Failed to prove the last node");
        let (mut keys, mut vals) = kvs(&entries[start..end]);
        let (first, last) = (keys[0].clone(), keys[keys.len() - 1].clone());
        let testcase = r.intn(6);
        let mut index = 0;
        match testcase {
            0 => {
                // Modified key
                index = r.intn(end - start);
                keys[index] = rand_bytes(&mut r, 32); // In theory it can't be same
            }
            1 => {
                // Modified val
                index = r.intn(end - start);
                vals[index] = rand_bytes(&mut r, 20); // In theory it can't be same
            }
            2 => {
                // Gapped entry slice
                index = r.intn(end - start);
                if (index == 0 && start < 100) || (index == end - start - 1 && end <= 100) {
                    continue;
                }
                keys.remove(index);
                vals.remove(index);
            }
            3 => {
                // Out of order
                let index1 = r.intn(end - start);
                let index2 = r.intn(end - start);
                if index1 == index2 {
                    continue;
                }
                keys.swap(index1, index2);
                vals.swap(index1, index2);
            }
            4 => {
                // Set random key to nil, do nothing
                index = r.intn(end - start);
                keys[index] = vec![];
            }
            _ => {
                // Set random value to nil, deletion
                index = r.intn(end - start);
                vals[index] = vec![];
            }
        }
        assert!(
            vrp(&mut trie, &first, &last, &keys, &vals, Some(&proof)).is_err(),
            "{i} Case {testcase} index {index} range: ({start}->{}) expect error, got nil",
            end - 1
        );
    }
}

/// TestGappedRangeProof focuses on the small trie with embedded nodes. If the gapped node is
/// embedded in the trie, it should be detected too.
#[test]
fn test_gapped_range_proof() {
    let mut trie = Trie::default();
    let mut entries = Vec::new(); // Sorted entries
    for i in 0u8..10 {
        let value = Kv { k: left_pad(&[i], 32), v: vec![i] };
        trie.update(&value.k, &value.v);
        entries.push(value);
    }
    let (first, last) = (2usize, 8usize);
    let proof = MemoryDb::new();
    trie.prove(&entries[first].k, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&entries[last - 1].k, 0, &proof).expect("Failed to prove the last node");
    let (mut keys, mut vals) = (vec![], vec![]);
    for i in first..last {
        if i == (first + last) / 2 {
            continue;
        }
        keys.push(entries[i].k.clone());
        vals.push(entries[i].v.clone());
    }
    assert!(vrp(&mut trie, &keys[0], &keys[keys.len() - 1], &keys, &vals, Some(&proof)).is_err(), "expect error, got nil");
}

/// TestSameSideProofs tests the element is not in the range covered by proofs
#[test]
fn test_same_side_proofs() {
    let mut r = Rand::new(11);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);

    let pos = 1000;
    let first = decrese_key(decrese_key(entries[pos].k.clone()));
    let last = decrese_key(entries[pos].k.clone());

    let proof = MemoryDb::new();
    trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
    let one = ([entries[pos].k.clone()], [entries[pos].v.clone()]);
    assert!(vrp(&mut trie, &first, &last, &one.0, &one.1, Some(&proof)).is_err(), "Expected error, got nil");

    let first = increse_key(entries[pos].k.clone());
    let last = increse_key(increse_key(entries[pos].k.clone()));

    let proof = MemoryDb::new();
    trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
    trie.prove(&last, 0, &proof).expect("Failed to prove the last node");
    assert!(vrp(&mut trie, &first, &last, &one.0, &one.1, Some(&proof)).is_err(), "Expected error, got nil");
}

#[test]
fn test_has_right_element() {
    let mut r = Rand::new(12);
    let mut trie = Trie::default();
    let entries = random_entries(&mut r, &mut trie, 4096);
    let n = entries.len() as i64;

    let cases: [(i64, i64, bool); 10] = [
        (-1, 1, true), // single element with non-existent left proof
        (0, 1, true),  // single element with existent left proof
        (0, 10, true),
        (50, 100, true),
        (50, n, false),     // No more element expected
        (n - 1, n, false),  // Single last element with two existent proofs(point to same key)
        (n - 1, -1, false), // Single last element with non-existent right proof
        (0, n, false),      // The whole set with existent left proof
        (-1, n, false),     // The whole set with non-existent left proof
        (-1, -1, false),    // The whole set with non-existent left/right proof
    ];
    for (c_start, c_end, has_more) in cases {
        let (mut start, mut end) = (c_start, c_end);
        let proof = MemoryDb::new();
        let first_key: Vec<u8>;
        let last_key: Vec<u8>;
        if c_start == -1 {
            first_key = ZERO32.to_vec();
            start = 0;
            trie.prove(&first_key, 0, &proof).expect("Failed to prove the first node");
        } else {
            first_key = entries[c_start as usize].k.clone();
            trie.prove(&first_key, 0, &proof).expect("Failed to prove the first node");
        }
        if c_end == -1 {
            last_key = FF32.to_vec();
            end = n;
            trie.prove(&last_key, 0, &proof).expect("Failed to prove the first node");
        } else {
            last_key = entries[c_end as usize - 1].k.clone();
            trie.prove(&last_key, 0, &proof).expect("Failed to prove the first node");
        }
        let (k, v) = kvs(&entries[start as usize..end as usize]);
        let got = vrp(&mut trie, &first_key, &last_key, &k, &v, Some(&proof)).expect("Expected no error");
        assert_eq!(got, has_more, "Wrong hasMore indicator for case {c_start}..{c_end}");
    }
}

/// TestEmptyRangeProof tests the range proof with "no" element. The first edge proof must be a
/// non-existent proof.
#[test]
fn test_empty_range_proof() {
    let mut r = Rand::new(13);
    let (mut trie, vals) = random_trie(&mut r, 4096);
    let entries = sorted(vals);

    for (pos, err) in [(entries.len() - 1, false), (500, true)] {
        let proof = MemoryDb::new();
        let first = increse_key(entries[pos].k.clone());
        trie.prove(&first, 0, &proof).expect("Failed to prove the first node");
        let res = vrp(&mut trie, &first, &[], &[], &[], Some(&proof));
        if err {
            assert!(res.is_err(), "Expected error, got nil");
        } else {
            res.expect("Expected no error");
        }
    }
}

/// TestBloatedProof tests a malicious proof, where the proof is more or less the whole trie.
/// Previously we didn't accept such packets, but the new APIs do, so lets leave this test as a
/// bit weird, but present.
#[test]
fn test_bloated_proof() {
    // Use a small trie
    let (mut trie, kvs_) = non_random_trie(100);
    let entries = sorted(kvs_);
    let (mut keys, mut vals) = (vec![], vec![]);

    let proof = MemoryDb::new();
    // In the 'malicious' case, we add proofs for every single item (but only one key/value pair
    // used as leaf)
    for (i, entry) in entries.iter().enumerate() {
        let _ = trie.prove(&entry.k, 0, &proof);
        if i == 50 {
            keys.push(entry.k.clone());
            vals.push(entry.v.clone());
        }
    }
    // For reference, we use the same function, but _only_ prove the first and last element
    let want = MemoryDb::new();
    let _ = trie.prove(&keys[0], 0, &want);
    let _ = trie.prove(&keys[keys.len() - 1], 0, &want);

    vrp(&mut trie, &keys[0], &keys[keys.len() - 1], &keys, &vals, Some(&proof))
        .unwrap_or_else(|e| panic!("expected bloated proof to succeed, got {e}"));
}
