//! Port of `core/rawdb/chain_iterator_test.go`.

use std::sync::Arc;

use quorum_common::{Address, Hash, U256};
use quorum_types::{AccessList, AccessListTx, LegacyTx, Transaction};

use super::chain_test_util::*;
use super::*;
use crate::Database;

/// The deterministic chain of the Go tests: an empty genesis and ten one-transaction blocks
/// alternating legacy and access-list transactions. Returns the database and the txs
/// (block `n` holds `txs[n-1]`).
fn test_chain() -> (Arc<dyn Database>, Vec<Arc<Transaction>>) {
    let chain_db = new_memory_database();
    let to = addr(&[0x11]);
    // Empty genesis block
    let block = new_block(&header_n(0), &[]);
    write_block(&*chain_db, &block);
    write_canonical_hash(&*chain_db, &block.hash(), block.number_u64());
    let mut txs = Vec::new();
    for i in 1..=10u64 {
        let tx = if i % 2 == 0 {
            Transaction::new(LegacyTx {
                nonce: i,
                gas_price: U256::from(11111u64),
                gas: 1111,
                to: Some(to),
                value: U256::from(111u64),
                data: vec![0x11, 0x11, 0x11],
                ..Default::default()
            })
        } else {
            Transaction::new(AccessListTx {
                chain_id: U256::from(1337u64),
                nonce: i,
                gas_price: U256::from(11111u64),
                gas: 1111,
                to: Some(to),
                value: U256::from(111u64),
                data: vec![0x11, 0x11, 0x11],
                access_list: AccessList::default(),
                ..Default::default()
            })
        };
        let tx = Arc::new(tx);
        txs.push(tx.clone());
        let block = new_block(&header_n(i), &[tx]);
        write_block(&*chain_db, &block);
        write_canonical_hash(&*chain_db, &block.hash(), block.number_u64());
    }
    let _: Option<Address> = None;
    (chain_db, txs)
}

#[test]
fn chain_iterator() {
    let (chain_db, txs) = test_chain();
    let cases: Vec<(u64, u64, bool, Vec<i64>)> = vec![
        (0, 11, true, vec![10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0]),
        (0, 0, true, vec![]),
        (0, 5, true, vec![4, 3, 2, 1, 0]),
        (10, 11, true, vec![10]),
        (0, 11, false, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
        (0, 0, false, vec![]),
        (10, 11, false, vec![10]),
    ];
    for (i, (from, to, reverse, expect)) in cases.iter().enumerate() {
        let mut numbers: Vec<i64> = Vec::new();
        if let Some(hash_ch) = iterate_transactions(&chain_db, *from, *to, *reverse, None) {
            for h in hash_ch {
                numbers.push(h.number as i64);
                if !h.hashes.is_empty() {
                    assert_eq!(h.hashes[0], txs[h.number as usize - 1].hash(), "block {}: hash wrong", h.number);
                }
            }
        }
        if !*reverse {
            numbers.sort();
        } else {
            numbers.sort_by(|a, b| b.cmp(a));
        }
        assert_eq!(&numbers, expect, "Case {i} failed, visit element mismatch");
    }
}

#[test]
fn index_transactions_range() {
    let (chain_db, txs) = test_chain();
    // verify checks whether the tx indices in the range [from, to) is expected.
    let verify = |from: usize, to: usize, exist: bool, tail: u64| {
        for i in from..to {
            if i == 0 {
                continue;
            }
            let number = read_tx_lookup_entry(&*chain_db, &txs[i - 1].hash());
            if exist {
                assert!(number.is_some(), "Transaction index {i} missing");
            } else {
                assert!(number.is_none(), "Transaction index {i} is not deleted");
            }
        }
        assert_eq!(read_tx_index_tail(&*chain_db), Some(tail), "Transaction tail mismatch");
    };
    index_transactions(&chain_db, 5, 11, None);
    verify(5, 11, true, 5);
    verify(0, 5, false, 5);

    index_transactions(&chain_db, 0, 5, None);
    verify(0, 11, true, 0);

    unindex_transactions(&chain_db, 0, 5, None);
    verify(5, 11, true, 5);
    verify(0, 5, false, 5);

    unindex_transactions(&chain_db, 5, 11, None);
    verify(0, 11, false, 11);

    // Testing corner cases
    let signal = Interrupt::new();
    let sig = signal.clone();
    index_transactions_for_testing(&chain_db, 5, 11, Some(signal), &move |n| {
        if n <= 8 {
            sig.close();
            return false;
        }
        true
    });
    verify(9, 11, true, 9);
    verify(0, 9, false, 9);
    index_transactions(&chain_db, 0, 9, None);

    let signal = Interrupt::new();
    let sig = signal.clone();
    unindex_transactions_for_testing(&chain_db, 0, 11, Some(signal), &move |n| {
        if n >= 8 {
            sig.close();
            return false;
        }
        true
    });
    verify(8, 11, true, 8);
    verify(0, 8, false, 8);
}

#[test]
fn index_transactions_empty_and_inverted_ranges_are_noops() {
    let (chain_db, _) = test_chain();
    index_transactions(&chain_db, 5, 5, None);
    index_transactions(&chain_db, 6, 5, None);
    unindex_transactions(&chain_db, 5, 5, None);
    assert_eq!(read_tx_index_tail(&*chain_db), None);
}

#[test]
fn index_transactions_interrupted_before_start_writes_consistent_tail() {
    let (chain_db, txs) = test_chain();
    let signal = Interrupt::new();
    signal.close();
    index_transactions(&chain_db, 1, 11, Some(signal));
    // whatever was indexed must be contiguous from the top and match the tail
    let tail = read_tx_index_tail(&*chain_db).unwrap();
    assert!((1..=11).contains(&tail));
    for n in 1..=10u64 {
        let have = read_tx_lookup_entry(&*chain_db, &txs[n as usize - 1].hash()).is_some();
        assert_eq!(have, n >= tail, "block {n} tail {tail}");
    }
    let _: Hash = Hash::default();
}

#[test]
fn init_database_from_freezer_rebuilds_numbers() {
    use crate::memorydb::MemoryDb;
    let dir = tempdir("initfreezer");
    let db = new_database_with_freezer(Arc::new(MemoryDb::new()), &dir, "", false).unwrap();
    let mut hashes = Vec::new();
    for n in 0..5u64 {
        let b = new_block(&Header_with(n), &[]);
        write_ancient_block(&*db, &b, &[], &U256::from(n + 1));
        hashes.push(b.hash());
    }
    // the key-value store knows nothing yet
    assert_eq!(read_header_number(&*db, &hashes[3]), None);
    init_database_from_freezer(&*db);
    for (n, h) in hashes.iter().enumerate() {
        assert_eq!(read_header_number(&*db, h), Some(n as u64));
    }
    assert_eq!(read_head_header_hash(&*db), hashes[4]);
    assert_eq!(read_head_fast_block_hash(&*db), hashes[4]);
    // an empty freezer is a no-op
    let dir2 = tempdir("initfreezer2");
    let empty = new_database_with_freezer(Arc::new(MemoryDb::new()), &dir2, "", false).unwrap();
    init_database_from_freezer(&*empty);
    assert_eq!(read_head_header_hash(&*empty), Hash::default());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[allow(non_snake_case)]
fn Header_with(n: u64) -> quorum_types::Header {
    empty_block_header(n, b"frozen")
}
