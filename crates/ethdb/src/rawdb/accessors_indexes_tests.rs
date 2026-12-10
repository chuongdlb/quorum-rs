//! Port of `core/rawdb/accessors_indexes_test.go`.

use std::sync::Arc;

use quorum_common::{Hash, U256};
use quorum_params::{MAINNET_GENESIS_HASH, RINKEBY_GENESIS_HASH};
use quorum_types::{Block, Transaction};

use super::chain_test_util::*;
use super::*;
use crate::Database;

fn lookup_txs() -> Vec<Arc<Transaction>> {
    (1..=3u64)
        .map(|i| {
            let b = (i * 0x11) as u8;
            Arc::new(Transaction::new_transaction(i, addr(&[b]), U256::from(111 * i), 1111 * i, U256::from(11111 * i), vec![b, b, b]))
        })
        .collect()
}

fn run_lookup_storage(name: &str, write_lookups: &dyn Fn(&dyn Database, &Block)) {
    let db = new_memory_database();
    let txs = lookup_txs();
    let block = new_block(&header_n(314), &txs);

    // Check that no transactions entries are in a pristine database
    for (i, tx) in txs.iter().enumerate() {
        assert!(read_transaction(&*db, &tx.hash()).is_none(), "{name}: tx #{i}: non existent transaction returned");
    }
    // Insert all the transactions into the database, and verify contents
    write_canonical_hash(&*db, &block.hash(), block.number_u64());
    write_block(&*db, &block);
    write_lookups(&*db, &block);

    for (i, tx) in txs.iter().enumerate() {
        let (txn, hash, number, index) = read_transaction(&*db, &tx.hash()).unwrap_or_else(|| panic!("{name}: tx #{i}: transaction not found"));
        assert!(
            hash == block.hash() && number == block.number_u64() && index == i as u64,
            "{name}: tx #{i}: positional metadata mismatch: have {hash}/{number}/{index}"
        );
        assert_eq!(tx.hash(), txn.hash(), "{name}: tx #{i}: transaction mismatch");
    }
    // Delete the transactions and check purge
    for (i, tx) in txs.iter().enumerate() {
        delete_tx_lookup_entry(&*db, &tx.hash());
        assert!(read_transaction(&*db, &tx.hash()).is_none(), "{name}: tx #{i}: deleted transaction returned");
    }
}

/// Tests that positional lookup metadata can be stored and retrieved.
#[test]
fn lookup_storage() {
    run_lookup_storage("DatabaseV6", &|db, block| write_tx_lookup_entries_by_block(db, block));
    run_lookup_storage("DatabaseV4-V5", &|db, block| {
        for tx in block.transactions() {
            db.put(&tx_lookup_key(&tx.hash()), block.hash().as_bytes()).unwrap();
        }
    });
    run_lookup_storage("DatabaseV3", &|db, block| {
        for (index, tx) in block.transactions().iter().enumerate() {
            let entry = LegacyTxLookupEntry { block_hash: block.hash(), block_index: block.number_u64(), index: index as u64 };
            db.put(&tx_lookup_key(&tx.hash()), &quorum_rlp::encode(&entry)).unwrap();
        }
    });
}

#[test]
fn lookup_entry_formats() {
    let db = new_memory_database();
    let h = Hash([7u8; 32]);
    // v6: block number as trimmed big endian bytes, any length below 32
    write_tx_lookup_entries(&*db, 0, &[h]);
    assert_eq!(db.get(&tx_lookup_key(&h)).unwrap(), Vec::<u8>::new());
    // an empty value is "no entry"
    assert_eq!(read_tx_lookup_entry(&*db, &h), None);
    write_tx_lookup_entries(&*db, 0x0102_0304, &[h]);
    assert_eq!(db.get(&tx_lookup_key(&h)).unwrap(), vec![1, 2, 3, 4]);
    assert_eq!(read_tx_lookup_entry(&*db, &h), Some(0x0102_0304));
    // v4/v5 pointing at an unknown header yields nothing
    db.put(&tx_lookup_key(&h), &[1u8; 32]).unwrap();
    assert_eq!(read_tx_lookup_entry(&*db, &h), None);
    // garbage that is neither of the formats
    db.put(&tx_lookup_key(&h), &[0xffu8; 40]).unwrap();
    assert_eq!(read_tx_lookup_entry(&*db, &h), None);
}

#[test]
fn delete_bloom_bits() {
    // Prepare testing data
    let db = new_memory_database();
    for i in 0..2u32 {
        for s in 0..2u64 {
            write_bloom_bits(&*db, i, s, &MAINNET_GENESIS_HASH, &[0x01, 0x02]);
            write_bloom_bits(&*db, i, s, &RINKEBY_GENESIS_HASH, &[0x01, 0x02]);
        }
    }
    let check = |bit: u32, section: u64, head: &Hash, exist: bool| {
        let bits = read_bloom_bits(&*db, bit, section, head).unwrap_or_default();
        if exist {
            assert_eq!(bits, vec![0x01, 0x02], "Bloombits mismatch");
        } else {
            assert!(bits.is_empty(), "Bloombits should be removed");
        }
    };
    // Check the existence of written data.
    check(0, 0, &MAINNET_GENESIS_HASH, true);
    check(0, 0, &RINKEBY_GENESIS_HASH, true);

    // Check the existence of deleted data.
    delete_bloombits(&*db, 0, 0, 1);
    check(0, 0, &MAINNET_GENESIS_HASH, false);
    check(0, 0, &RINKEBY_GENESIS_HASH, false);
    check(0, 1, &MAINNET_GENESIS_HASH, true);
    check(0, 1, &RINKEBY_GENESIS_HASH, true);

    // Check the existence of deleted data.
    delete_bloombits(&*db, 0, 0, 2);
    check(0, 0, &MAINNET_GENESIS_HASH, false);
    check(0, 0, &RINKEBY_GENESIS_HASH, false);
    check(0, 1, &MAINNET_GENESIS_HASH, false);
    check(0, 1, &RINKEBY_GENESIS_HASH, false);

    // Bit1 shouldn't be affect.
    check(1, 0, &MAINNET_GENESIS_HASH, true);
    check(1, 0, &RINKEBY_GENESIS_HASH, true);
    check(1, 1, &MAINNET_GENESIS_HASH, true);
    check(1, 1, &RINKEBY_GENESIS_HASH, true);
}

#[test]
fn read_receipt_by_tx_hash() {
    use quorum_params::TEST_CHAIN_CONFIG;
    use quorum_types::{create_bloom, Receipt};
    let db = new_memory_database();
    let txs = lookup_txs();
    let block = new_block(&header_n(7), &txs);
    let receipts: Vec<Receipt> = txs
        .iter()
        .enumerate()
        .map(|(i, tx)| {
            let mut r = Receipt { status: 1, cumulative_gas_used: 21000 * (i as u64 + 1), tx_hash: tx.hash(), gas_used: 21000, ..Default::default() };
            r.bloom = create_bloom(std::slice::from_ref(&r));
            r
        })
        .collect();
    write_canonical_hash(&*db, &block.hash(), 7);
    write_block(&*db, &block);
    write_receipts(&*db, &block.hash(), 7, &receipts);
    write_tx_lookup_entries_by_block(&*db, &block);
    for (i, tx) in txs.iter().enumerate() {
        let (r, bh, bn, idx) = read_receipt(&*db, &tx.hash(), &TEST_CHAIN_CONFIG).expect("receipt");
        assert_eq!((bh, bn, idx), (block.hash(), 7, i as u64));
        assert_eq!(r.tx_hash, tx.hash());
        assert_eq!(r.transaction_index, i as u64);
        assert_eq!(r.block_hash, block.hash());
    }
    assert!(read_receipt(&*db, &Hash([9u8; 32]), &TEST_CHAIN_CONFIG).is_none());
}

#[test]
fn metadata_and_snapshot_accessors() {
    use quorum_params::{ChainConfig, MAINNET_CHAIN_CONFIG, TEST_CHAIN_CONFIG};
    let db = new_memory_database();
    // database version
    assert_eq!(read_database_version(&*db), None);
    write_database_version(&*db, 7);
    assert_eq!(read_database_version(&*db), Some(7));
    assert_eq!(db.get(DATABASE_VERSION_KEY).unwrap(), vec![7]);
    db.put(DATABASE_VERSION_KEY, &[0x82, 0x00]).unwrap();
    assert_eq!(read_database_version(&*db), None);
    // chain config
    let genesis = Hash([5u8; 32]);
    assert!(read_chain_config(&*db, &genesis).is_none());
    write_chain_config(&*db, &genesis, None);
    assert!(read_chain_config(&*db, &genesis).is_none());
    for cfg in [&*MAINNET_CHAIN_CONFIG, &*TEST_CHAIN_CONFIG] {
        write_chain_config(&*db, &genesis, Some(cfg));
        let back: ChainConfig = read_chain_config(&*db, &genesis).unwrap();
        assert_eq!(&back, cfg);
    }
    db.put(&config_key(&genesis), b"{not json").unwrap();
    assert!(read_chain_config(&*db, &genesis).is_none());
    // unclean shutdown markers
    let (prev, discarded) = push_unclean_shutdown_marker(&*db).unwrap();
    assert!(prev.is_empty() && discarded == 0);
    for _ in 0..12 {
        push_unclean_shutdown_marker(&*db).unwrap();
    }
    let (prev, discarded) = push_unclean_shutdown_marker(&*db).unwrap();
    assert_eq!(prev.len(), 11);
    assert_eq!(discarded, 2);
    // 14 markers pushed so far: 11 kept, 3 discarded; popping leaves 10
    pop_unclean_shutdown_marker(&*db);
    let (prev, discarded) = push_unclean_shutdown_marker(&*db).unwrap();
    assert_eq!((prev.len(), discarded), (10, 3));
    db.put(UNCLEAN_SHUTDOWN_KEY, &[0xc1, 0xff]).unwrap();
    assert!(push_unclean_shutdown_marker(&*db).is_err());

    // snapshot markers
    assert!(!read_snapshot_disabled(&*db));
    write_snapshot_disabled(&*db);
    assert!(read_snapshot_disabled(&*db));
    assert_eq!(db.get(SNAPSHOT_DISABLED_KEY).unwrap(), b"42");
    delete_snapshot_disabled(&*db);
    assert!(!read_snapshot_disabled(&*db));

    assert_eq!(read_snapshot_root(&*db), Hash::default());
    write_snapshot_root(&*db, &genesis);
    assert_eq!(read_snapshot_root(&*db), genesis);
    db.put(SNAPSHOT_ROOT_KEY, &[1, 2, 3]).unwrap();
    assert_eq!(read_snapshot_root(&*db), Hash::default());
    delete_snapshot_root(&*db);

    let (a, s) = (Hash([1u8; 32]), Hash([2u8; 32]));
    write_account_snapshot(&*db, &a, b"acc");
    write_storage_snapshot(&*db, &a, &s, b"sto");
    write_storage_snapshot(&*db, &a, &Hash([3u8; 32]), b"sto3");
    write_storage_snapshot(&*db, &Hash([9u8; 32]), &s, b"other");
    assert_eq!(read_account_snapshot(&*db, &a), b"acc");
    assert_eq!(read_storage_snapshot(&*db, &a, &s), b"sto");
    let mut it = iterate_storage_snapshots(&*db, &a);
    let mut n = 0;
    while it.next() {
        n += 1;
    }
    it.release();
    assert_eq!(n, 2);
    delete_storage_snapshot(&*db, &a, &s);
    delete_account_snapshot(&*db, &a);
    assert!(read_account_snapshot(&*db, &a).is_empty() && read_storage_snapshot(&*db, &a, &s).is_empty());

    write_snapshot_journal(&*db, b"j");
    assert_eq!(read_snapshot_journal(&*db), b"j");
    delete_snapshot_journal(&*db);
    assert!(read_snapshot_journal(&*db).is_empty());
    write_snapshot_generator(&*db, b"g");
    assert_eq!(read_snapshot_generator(&*db), b"g");
    delete_snapshot_generator(&*db);
    assert!(read_snapshot_generator(&*db).is_empty());
    write_snapshot_sync_status(&*db, b"s");
    assert_eq!(read_snapshot_sync_status(&*db), b"s");
    delete_snapshot_sync_status(&*db);
    assert!(read_snapshot_sync_status(&*db).is_empty());
    assert_eq!(read_snapshot_recovery_number(&*db), None);
    write_snapshot_recovery_number(&*db, 99);
    assert_eq!(read_snapshot_recovery_number(&*db), Some(99));
    assert_eq!(db.get(SNAPSHOT_RECOVERY_KEY).unwrap(), 99u64.to_be_bytes());
    db.put(SNAPSHOT_RECOVERY_KEY, &[1, 2]).unwrap();
    assert_eq!(read_snapshot_recovery_number(&*db), None);
    delete_snapshot_recovery_number(&*db);
}

#[test]
fn private_block_bloom() {
    use quorum_types::{Log, Receipt};
    let db = new_memory_database();
    assert_eq!(get_private_block_bloom(&*db, 5), quorum_types::Bloom::default());
    let mut r = Receipt { logs: vec![Log { address: addr(&[1]), ..Default::default() }], ..Default::default() };
    let psr = Receipt { logs: vec![Log { address: addr(&[2]), topics: vec![Hash([3u8; 32])], ..Default::default() }], ..Default::default() };
    r.ps_receipts = Some(std::collections::BTreeMap::from([(quorum_types::PrivateStateIdentifier("p".into()), psr)]));
    write_private_block_bloom(&*db, 5, std::slice::from_ref(&r)).unwrap();
    let bloom = get_private_block_bloom(&*db, 5);
    assert!(bloom.test(addr(&[1]).as_bytes()) && bloom.test(addr(&[2]).as_bytes()) && bloom.test(&[3u8; 32]));
    assert_eq!(db.get(&private_bloom_key(5)).unwrap().len(), 256);
}
