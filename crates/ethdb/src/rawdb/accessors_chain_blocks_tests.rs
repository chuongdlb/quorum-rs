//! Port of `core/rawdb/accessors_chain_test.go`.

use std::collections::BTreeMap;
use std::sync::Arc;

use quorum_common::{keccak256, Address, Hash, U256};
use quorum_params::TEST_CHAIN_CONFIG;
use quorum_types::{
    create_bloom, derive_sha, Block, Body, Header, Log, PrivateStateIdentifier, QuorumReceiptExtraData, Receipt, ReceiptForStorageMPSV1,
    Transaction, EMPTY_UNCLE_HASH,
};

use super::chain_test_util::*;
use super::*;
use crate::memorydb::MemoryDb;
use crate::{Database, KeyValueWriter};

fn new_db() -> Arc<dyn Database> {
    new_memory_database()
}

fn log_at(a: &[u8]) -> Log {
    Log { address: addr(a), ..Default::default() }
}

fn hash_of_u8(b: u8) -> Hash {
    let mut h = Hash::default();
    h.0[0] = b;
    h
}

/// Tests block header storage and retrieval operations.
#[test]
fn header_storage() {
    let db = new_db();
    // Create a test header to move around the database and make sure it's really new
    let header = Header { number: U256::from(42u64), extra: b"test header".to_vec(), ..Default::default() };
    assert!(read_header(&*db, &header.hash(), 42).is_none(), "Non existent header returned");
    // Write and verify the header in the database
    write_header(&*db, &header);
    let entry = read_header(&*db, &header.hash(), 42).expect("Stored header not found");
    assert_eq!(entry.hash(), header.hash(), "Retrieved header mismatch");
    let entry = read_header_rlp(&*db, &header.hash(), 42);
    assert!(!entry.is_empty(), "Stored header RLP not found");
    assert_eq!(keccak256(&entry), header.hash(), "Retrieved RLP header mismatch");
    // Delete the header and verify the execution
    delete_header(&*db, &header.hash(), 42);
    assert!(read_header(&*db, &header.hash(), 42).is_none(), "Deleted header returned");
}

fn tx_root(txs: &[Arc<Transaction>]) -> Hash {
    derive_sha(txs, &mut TestHasher::default())
}

/// Tests block body storage and retrieval operations.
#[test]
fn body_storage() {
    let db = new_db();
    // Create a test body to move around the database and make sure it's really new
    let body = Body { transactions: vec![], uncles: vec![Header { extra: b"test header".to_vec(), ..Default::default() }] };
    let hash = keccak256(&quorum_rlp::encode(&body));

    assert!(read_body(&*db, &hash, 0).is_none(), "Non existent body returned");
    // Write and verify the body in the database
    write_body(&*db, &hash, 0, &body);
    let entry = read_body(&*db, &hash, 0).expect("Stored body not found");
    assert!(
        tx_root(&entry.transactions) == tx_root(&body.transactions)
            && quorum_types::calc_uncle_hash(&entry.uncles) == quorum_types::calc_uncle_hash(&body.uncles),
        "Retrieved body mismatch"
    );
    let entry = read_body_rlp(&*db, &hash, 0);
    assert!(!entry.is_empty(), "Stored body RLP not found");
    assert_eq!(keccak256(&entry), hash, "Retrieved RLP body mismatch");
    // Delete the body and verify the execution
    delete_body(&*db, &hash, 0);
    assert!(read_body(&*db, &hash, 0).is_none(), "Deleted body returned");
}

/// Tests block storage and retrieval operations.
#[test]
fn block_storage() {
    let db = new_db();
    // Create a test block to move around the database and make sure it's really new
    let block = Block::new_with_header(&empty_block_header(0, b"test block"));
    let (hash, number) = (block.hash(), block.number_u64());
    assert!(read_block(&*db, &hash, number).is_none(), "Non existent block returned");
    assert!(read_header(&*db, &hash, number).is_none(), "Non existent header returned");
    assert!(read_body(&*db, &hash, number).is_none(), "Non existent body returned");
    // Write and verify the block in the database
    write_block(&*db, &block);
    let entry = read_block(&*db, &hash, number).expect("Stored block not found");
    assert_eq!(entry.hash(), block.hash(), "Retrieved block mismatch");
    let entry = read_header(&*db, &hash, number).expect("Stored header not found");
    assert_eq!(entry.hash(), block.header().hash(), "Retrieved header mismatch");
    let entry = read_body(&*db, &hash, number).expect("Stored body not found");
    assert!(
        tx_root(&entry.transactions) == tx_root(block.transactions())
            && quorum_types::calc_uncle_hash(&entry.uncles) == quorum_types::calc_uncle_hash(block.uncles()),
        "Retrieved body mismatch"
    );
    // Delete the block and verify the execution
    delete_block(&*db, &hash, number);
    assert!(read_block(&*db, &hash, number).is_none(), "Deleted block returned");
    assert!(read_header(&*db, &hash, number).is_none(), "Deleted header returned");
    assert!(read_body(&*db, &hash, number).is_none(), "Deleted body returned");
}

/// Tests that partial block contents don't get reassembled into full blocks.
#[test]
fn partial_block_storage() {
    let db = new_db();
    let block = Block::new_with_header(&empty_block_header(0, b"test block"));
    let (hash, number) = (block.hash(), block.number_u64());
    // Store a header and check that it's not recognized as a block
    write_header(&*db, &block.header());
    assert!(read_block(&*db, &hash, number).is_none(), "Non existent block returned");
    delete_header(&*db, &hash, number);

    // Store a body and check that it's not recognized as a block
    write_body(&*db, &hash, number, &block.body());
    assert!(read_block(&*db, &hash, number).is_none(), "Non existent block returned");
    delete_body(&*db, &hash, number);

    // Store a header and a body separately and check reassembly
    write_header(&*db, &block.header());
    write_body(&*db, &hash, number, &block.body());
    let entry = read_block(&*db, &hash, number).expect("Stored block not found");
    assert_eq!(entry.hash(), block.hash(), "Retrieved block mismatch");
}

fn bad_header(n: u64, extra: &[u8]) -> Block {
    Block::new_with_header(&empty_block_header(n, extra))
}

/// Tests block storage and retrieval operations.
#[test]
fn bad_block_storage() {
    let db = new_db();
    // Create a test block to move around the database and make sure it's really new
    let block = bad_header(1, b"bad block");
    assert!(read_bad_block(&*db, &block.hash()).is_none(), "Non existent block returned");
    assert!(!has_bad_block(&*db, &block.hash()));
    // Write and verify the block in the database
    write_bad_block(&*db, &block);
    let entry = read_bad_block(&*db, &block.hash()).expect("Stored block not found");
    assert_eq!(entry.hash(), block.hash(), "Retrieved block mismatch");
    assert!(has_bad_block(&*db, &block.hash()));
    // Write one more bad block
    let block_two = bad_header(2, b"bad block two");
    write_bad_block(&*db, &block_two);

    // Write the block one again, should be filtered out.
    write_bad_block(&*db, &block);
    let bad_blocks = read_all_bad_blocks(&*db);
    assert_eq!(bad_blocks.len(), 2, "Failed to load all bad blocks");

    // Write a bunch of bad blocks, all the blocks should be sorted in reverse order. The
    // extra blocks should be truncated. (`rand.Perm(100)` replaced by a fixed permutation.)
    let mut order: Vec<u64> = (0..100).collect();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..order.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    for n in order {
        write_bad_block(&*db, &bad_header(n, b"bad block"));
    }
    let bad_blocks = read_all_bad_blocks(&*db);
    assert_eq!(bad_blocks.len(), BAD_BLOCK_TO_KEEP, "The number of persisted bad blocks is incorrect");
    for i in 0..bad_blocks.len() - 1 {
        assert!(
            bad_blocks[i].number_u64() >= bad_blocks[i + 1].number_u64(),
            "The bad blocks are not sorted #[{i}]({}) < #[{}]({})",
            i + 1,
            bad_blocks[i].number_u64(),
            bad_blocks[i + 1].number_u64()
        );
    }
    // Delete all bad blocks
    delete_bad_blocks(&*db);
    assert_eq!(read_all_bad_blocks(&*db).len(), 0, "Failed to delete bad blocks");
}

/// Tests block total difficulty storage and retrieval operations.
#[test]
fn td_storage() {
    let db = new_db();
    // Create a test TD to move around the database and make sure it's really new
    let (hash, td) = (Hash::default(), U256::from(314u64));
    assert!(read_td(&*db, &hash, 0).is_none(), "Non existent TD returned");
    // Write and verify the TD in the database
    write_td(&*db, &hash, 0, &td);
    assert_eq!(read_td(&*db, &hash, 0), Some(td), "Retrieved TD mismatch");
    // Delete the TD and verify the execution
    delete_td(&*db, &hash, 0);
    assert!(read_td(&*db, &hash, 0).is_none(), "Deleted TD returned");
}

/// Tests that canonical numbers can be mapped to hashes and retrieved.
#[test]
fn canonical_mapping_storage() {
    let db = new_db();
    // Create a test canonical number and assigned hash to move around
    let (hash, number) = (hash_of_u8(0xff), 314u64);
    assert_eq!(read_canonical_hash(&*db, number), Hash::default(), "Non existent canonical mapping returned");
    // Write and verify the mapping in the database
    write_canonical_hash(&*db, &hash, number);
    assert_eq!(read_canonical_hash(&*db, number), hash, "Retrieved canonical mapping mismatch");
    // Delete the mapping and verify the execution
    delete_canonical_hash(&*db, number);
    assert_eq!(read_canonical_hash(&*db, number), Hash::default(), "Deleted canonical mapping returned");
}

/// Tests that head headers and head blocks can be assigned, individually.
#[test]
fn head_storage() {
    let db = new_db();
    let block_head = Block::new_with_header(&Header { extra: b"test block header".to_vec(), ..Default::default() });
    let block_full = Block::new_with_header(&Header { extra: b"test block full".to_vec(), ..Default::default() });
    let block_fast = Block::new_with_header(&Header { extra: b"test block fast".to_vec(), ..Default::default() });

    // Check that no head entries are in a pristine database
    assert_eq!(read_head_header_hash(&*db), Hash::default());
    assert_eq!(read_head_block_hash(&*db), Hash::default());
    assert_eq!(read_head_fast_block_hash(&*db), Hash::default());
    // Assign separate entries for the head header and block
    write_head_header_hash(&*db, &block_head.hash());
    write_head_block_hash(&*db, &block_full.hash());
    write_head_fast_block_hash(&*db, &block_fast.hash());

    // Check that both heads are present, and different (i.e. two heads maintained)
    assert_eq!(read_head_header_hash(&*db), block_head.hash(), "Head header hash mismatch");
    assert_eq!(read_head_block_hash(&*db), block_full.hash(), "Head block hash mismatch");
    assert_eq!(read_head_fast_block_hash(&*db), block_fast.hash(), "Fast head block hash mismatch");

    // ReadHeadHeader / ReadHeadBlock resolve the pointers through the number mapping
    assert!(read_head_header(&*db).is_none());
    assert!(read_head_block(&*db).is_none());
    write_block(&*db, &block_head);
    write_block(&*db, &block_full);
    assert_eq!(read_head_header(&*db).unwrap().hash(), block_head.hash());
    assert_eq!(read_head_block(&*db).unwrap().hash(), block_full.hash());
}

fn two_txs(private_second: bool) -> (Vec<Arc<Transaction>>, Body) {
    let tx1 = Transaction::new_transaction(1, Address::from_slice(&[1]), U256::from(1u64), 1, U256::from(1u64), vec![]);
    let mut tx2 = Transaction::new_transaction(2, Address::from_slice(&[2]), U256::from(2u64), 2, U256::from(2u64), vec![]);
    if private_second {
        tx2.set_private();
    }
    let txs = vec![Arc::new(tx1), Arc::new(tx2)];
    let body = Body { transactions: txs.clone(), uncles: vec![] };
    (txs, body)
}

fn receipt1(tx: &Transaction) -> Receipt {
    let mut r = Receipt {
        status: 0, // ReceiptStatusFailed
        cumulative_gas_used: 1,
        logs: vec![log_at(&[0x11]), log_at(&[0x01, 0x11])],
        tx_hash: tx.hash(),
        contract_address: addr(&[0x01, 0x11, 0x11]),
        gas_used: 111111,
        ..Default::default()
    };
    r.bloom = create_bloom(std::slice::from_ref(&r));
    r
}

fn receipt2_base(tx: &Transaction) -> Receipt {
    Receipt {
        post_state: hash_of_u8(2).0.to_vec(),
        cumulative_gas_used: 2,
        logs: vec![log_at(&[0x22]), log_at(&[0x02, 0x22])],
        tx_hash: tx.hash(),
        contract_address: addr(&[0x02, 0x22, 0x22]),
        gas_used: 222222,
        ..Default::default()
    }
}

/// Tests that receipts associated with a single block can be stored and retrieved.
#[test]
fn block_receipt_storage() {
    let db = new_db();
    // Create a live block since we need metadata to reconstruct the receipt
    let (txs, body) = two_txs(false);
    // Create the two receipts to manage afterwards
    let r1 = receipt1(&txs[0]);
    let mut r2 = receipt2_base(&txs[1]);
    r2.bloom = create_bloom(std::slice::from_ref(&r2));
    let receipts = vec![r1, r2];

    // Check that no receipt entries are in a pristine database
    let hash = bytes_to_hash(&[0x03, 0x14]);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "non existent receipts returned");
    // Insert the body that corresponds to the receipts
    write_body(&*db, &hash, 0, &body);

    // Insert the receipt slice into the database and check presence
    write_receipts(&*db, &hash, 0, &receipts);
    let rs = read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).filter(|r| !r.is_empty()).expect("no receipts returned");
    check_receipts_rlp(&rs, &receipts).unwrap();
    // check that the raw data does not contain the quorumExtraData array (since the prepared
    // receipts do not have any quorumExtraData)
    let receipt_data = read_receipts_rlp(&*db, &hash, 0);
    let (_, extra_data) = quorum_rlp::split_list(&receipt_data).unwrap();
    assert!(extra_data.is_empty());
    // Delete the body and ensure that the receipts are no longer returned (metadata can't be
    // recomputed)
    delete_body(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).is_none(), "receipts returned when body was deleted");
    // Ensure that receipts without metadata can be returned without the block body too
    check_receipts_rlp(&read_raw_receipts(&*db, &hash, 0).unwrap(), &receipts).unwrap();
    // Sanity check that body alone without the receipt is a full purge
    write_body(&*db, &hash, 0, &body);

    delete_receipts(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "deleted receipts returned");
}

fn write_receipts_mps_v1(db: &dyn KeyValueWriter, hash: &Hash, number: u64, receipts: &[Receipt]) {
    // Convert the receipts into their storage form and serialize them
    let mut bytes = Vec::new();
    quorum_rlp::encode_list(&mut bytes, |o| {
        for r in receipts {
            quorum_rlp::Encodable::rlp_append(&ReceiptForStorageMPSV1(r.clone()), o);
        }
    });
    // Store the flattened receipt slice
    db.put(&block_receipts_key(number, hash), &bytes).unwrap();
}

fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

#[test]
fn block_receipt_storage_with_legacy_mps_v1_encoding_with_mps_data() {
    let db = new_db();
    let (txs, body) = two_txs(true);
    let r1 = receipt1(&txs[0]);
    let psi_receipt2 = receipt2_base(&txs[1]);
    let mut r2 = receipt2_base(&txs[1]);
    r2.ps_receipts = Some(BTreeMap::from([(psi("psi1"), psi_receipt2)]));
    r2.bloom = create_bloom(std::slice::from_ref(&r2));
    let receipts = vec![r1, r2];

    let hash = bytes_to_hash(&[0x03, 0x14]);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "non existent receipts returned");
    write_body(&*db, &hash, 0, &body);

    write_receipts_mps_v1(&*db, &hash, 0, &receipts);
    let rs = read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).filter(|r| !r.is_empty()).expect("no receipts returned");
    check_receipts_rlp(&rs, &receipts).unwrap();
    let rec2 = &rs[1];
    let ps = rec2.ps_receipts.as_ref().unwrap();
    assert_eq!(ps.len(), 1);
    assert!(ps.contains_key(&psi("psi1")));

    delete_body(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).is_none(), "receipts returned when body was deleted");
    check_receipts_rlp(&read_raw_receipts(&*db, &hash, 0).unwrap(), &receipts).unwrap();
}

#[test]
fn block_receipt_storage_with_legacy_mps_v1_encoding_without_mps_data() {
    let db = new_db();
    let (txs, body) = two_txs(true);
    let r1 = receipt1(&txs[0]);
    let mut r2 = receipt2_base(&txs[1]);
    r2.bloom = create_bloom(std::slice::from_ref(&r2));
    let receipts = vec![r1, r2];

    let hash = bytes_to_hash(&[0x03, 0x14]);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "non existent receipts returned");
    write_body(&*db, &hash, 0, &body);

    write_receipts_mps_v1(&*db, &hash, 0, &receipts);
    let rs = read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).filter(|r| !r.is_empty()).expect("no receipts returned");
    check_receipts_rlp(&rs, &receipts).unwrap();
    assert_eq!(rs[1].ps_receipts.as_ref().map_or(0, |m| m.len()), 0);

    delete_body(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).is_none(), "receipts returned when body was deleted");
    check_receipts_rlp(&read_raw_receipts(&*db, &hash, 0).unwrap(), &receipts).unwrap();
}

/// Tests that receipts associated with a single block can be stored and retrieved.
#[test]
fn block_receipt_storage_with_quorum_extra_data() {
    let db = new_db();
    let (txs, body) = two_txs(true);
    let r1 = receipt1(&txs[0]);
    let mut psi_receipt2 = receipt2_base(&txs[1]);
    psi_receipt2.revert_reason = Some(b"arbitraryvalue".to_vec());
    let mut r2 = receipt2_base(&txs[1]);
    r2.revert_reason = Some(b"arbitraryvalue".to_vec());
    r2.ps_receipts = Some(BTreeMap::from([(psi("psi1"), psi_receipt2)]));
    r2.bloom = create_bloom(std::slice::from_ref(&r2));
    let receipts = vec![r1, r2];

    let hash = bytes_to_hash(&[0x03, 0x14]);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "non existent receipts returned");
    write_body(&*db, &hash, 0, &body);

    write_receipts(&*db, &hash, 0, &receipts);
    let rs = read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).filter(|r| !r.is_empty()).expect("no receipts returned");
    check_receipts_rlp(&rs, &receipts).unwrap();
    let rec2 = &rs[1];
    let ps = rec2.ps_receipts.as_ref().unwrap();
    assert_eq!(ps.len(), 1);
    assert_eq!(rec2.revert_reason.as_deref(), Some(&b"arbitraryvalue"[..]));
    assert_eq!(ps[&psi("psi1")].revert_reason.as_deref(), Some(&b"arbitraryvalue"[..]));

    delete_body(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).is_none(), "receipts returned when body was deleted");
    check_receipts_rlp(&read_raw_receipts(&*db, &hash, 0).unwrap(), &receipts).unwrap();
    write_body(&*db, &hash, 0, &body);

    delete_receipts(&*db, &hash, 0);
    assert!(read_receipts(&*db, &hash, 0, &TEST_CHAIN_CONFIG).map_or(true, |r| r.is_empty()), "deleted receipts returned");

    // the extra data also survives the quorum-only variants (no PSReceipts, only a reason)
    let mut r3 = receipt1(&txs[0]);
    r3.revert_reason = Some(b"x".to_vec());
    write_receipts(&*db, &hash, 1, std::slice::from_ref(&r3));
    let back = read_raw_receipts(&*db, &hash, 1).unwrap();
    assert_eq!(back[0].revert_reason.as_deref(), Some(&b"x"[..]));
    let extra = QuorumReceiptExtraData { ps_receipts: None, revert_reason: Some(b"x".to_vec()) };
    assert!(!extra.is_empty());
}

#[test]
fn ancient_storage() {
    // Freezer style fast import the chain.
    let frdir = tempdir("ancient");
    let db = new_database_with_freezer(Arc::new(MemoryDb::new()), &frdir, "", false).expect("failed to create database with ancient backend");
    // Create a test block
    let block = Block::new_with_header(&empty_block_header(0, b"test block"));
    // Ensure nothing non-existent will be read
    let (hash, number) = (block.hash(), block.number_u64());
    assert!(read_header_rlp(&*db, &hash, number).is_empty(), "non existent header returned");
    assert!(read_body_rlp(&*db, &hash, number).is_empty(), "non existent body returned");
    assert!(read_receipts_rlp(&*db, &hash, number).is_empty(), "non existent receipts returned");
    assert!(read_td_rlp(&*db, &hash, number).is_empty(), "non existent td returned");
    // Write and verify the header in the database
    write_ancient_block(&*db, &block, &[], &U256::from(100u64));
    assert!(!read_header_rlp(&*db, &hash, number).is_empty(), "no header returned");
    assert!(!read_body_rlp(&*db, &hash, number).is_empty(), "no body returned");
    assert!(!read_receipts_rlp(&*db, &hash, number).is_empty(), "no receipts returned");
    assert!(!read_td_rlp(&*db, &hash, number).is_empty(), "no td returned");
    // Typed readers go through the freezer too
    assert_eq!(read_canonical_hash(&*db, 0), hash);
    assert_eq!(read_header(&*db, &hash, 0).unwrap().hash(), hash);
    assert!(has_header(&*db, &hash, 0) && has_body(&*db, &hash, 0) && has_receipts(&*db, &hash, 0));
    assert_eq!(read_td(&*db, &hash, 0), Some(U256::from(100u64)));
    assert_eq!(read_block(&*db, &hash, 0).unwrap().hash(), hash);
    assert_eq!(read_raw_receipts(&*db, &hash, 0).unwrap().len(), 0);
    assert!(!read_canonical_body_rlp(&*db, 0).is_empty());
    // Use a fake hash for data retrieval, nothing should be returned.
    let fake_hash = bytes_to_hash(&[0x01, 0x02, 0x03]);
    assert!(read_header_rlp(&*db, &fake_hash, number).is_empty(), "invalid header returned");
    assert!(read_body_rlp(&*db, &fake_hash, number).is_empty(), "invalid body returned");
    assert!(read_receipts_rlp(&*db, &fake_hash, number).is_empty(), "invalid receipts returned");
    assert!(read_td_rlp(&*db, &fake_hash, number).is_empty(), "invalid td returned");
    assert!(!has_header(&*db, &fake_hash, 0));
    let _ = std::fs::remove_dir_all(&frdir);
}

#[test]
fn canonical_hash_iteration() {
    let cases: [(u64, u64, usize, Vec<u64>); 6] = [
        (1, 8, 0, vec![]),
        (1, 8, 1, vec![1]),
        (1, 8, 10, vec![1, 2, 3, 4, 5, 6, 7]),
        (1, 9, 10, vec![1, 2, 3, 4, 5, 6, 7, 8]),
        (2, 9, 10, vec![2, 3, 4, 5, 6, 7, 8]),
        (9, 10, 10, vec![]),
    ];
    // Test empty db iteration
    let db = new_db();
    let (numbers, _) = read_all_canonical_hashes(&*db, 0, 10, 10);
    assert_eq!(numbers.len(), 0, "No entry should be returned to iterate an empty db");
    // Fill database with testing data.
    for i in 1..=8u64 {
        write_canonical_hash(&*db, &Hash::default(), i);
        write_td(&*db, &Hash::default(), i, &U256::from(10u64)); // Write some interferential data
    }
    for (i, (from, to, limit, expect)) in cases.iter().enumerate() {
        let (numbers, _) = read_all_canonical_hashes(&*db, *from, *to, *limit);
        assert_eq!(&numbers, expect, "Case {i} failed");
    }
}

#[test]
fn find_common_ancestor_and_all_hashes() {
    let db = new_db();
    // chain a: 0 <- 1 <- 2 <- 3; chain b forks at 1: 1 <- 2' <- 3' <- 4'
    let mk = |n: u64, parent: Hash, tag: &[u8]| -> Header {
        let h = Header { number: U256::from(n), parent_hash: parent, extra: tag.to_vec(), ..Default::default() };
        write_header(&*db, &h);
        h
    };
    let g = mk(0, Hash::default(), b"g");
    let a1 = mk(1, g.hash(), b"a1");
    let a2 = mk(2, a1.hash(), b"a2");
    let a3 = mk(3, a2.hash(), b"a3");
    let b2 = mk(2, a1.hash(), b"b2");
    let b3 = mk(3, b2.hash(), b"b3");
    let b4 = mk(4, b3.hash(), b"b4");
    assert_eq!(find_common_ancestor(&*db, &a3, &b4).unwrap().hash(), a1.hash());
    assert_eq!(find_common_ancestor(&*db, &b4, &a3).unwrap().hash(), a1.hash());
    assert_eq!(find_common_ancestor(&*db, &a3, &a3).unwrap().hash(), a3.hash());
    assert_eq!(find_common_ancestor(&*db, &a2, &a3).unwrap().hash(), a2.hash());
    // a missing parent yields None
    let orphan = Header { number: U256::from(5u64), parent_hash: hash_of_u8(9), ..Default::default() };
    assert!(find_common_ancestor(&*db, &orphan, &a3).is_none());
    // both forks are listed at height 2
    let mut hashes = read_all_hashes(&*db, 2);
    hashes.sort();
    let mut want = vec![a2.hash(), b2.hash()];
    want.sort();
    assert_eq!(hashes, want);
    let _ = EMPTY_UNCLE_HASH;
}
