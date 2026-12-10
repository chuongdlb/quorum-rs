//! Tests of `core/bloom_indexer.go` (there is no Go test for it): the sections the indexer
//! writes hold exactly the rotated header blooms under the keys Go's `rawdb.WriteBloomBits`
//! uses, the section count and heads are those of the `iB` table, and a reorg below a stored
//! section invalidates it.

use super::*;
use quorum_common::bitutil::decompress_bytes;
use quorum_ethdb::rawdb::new_memory_database;
use quorum_types::Bloom;
use std::time::Instant;

const SIZE: u64 = 16;
const CONFIRMS: u64 = 2;

/// The bloom of block `n`: a few addresses/topics depending on the number.
fn bloom_of(n: u64) -> Bloom {
    let mut b = Bloom::default();
    if n % 3 == 0 {
        b.add(&[n as u8; 20]);
    }
    if n % 5 == 0 {
        b.add(&[0xaa; 32]);
    }
    if n % 7 == 0 {
        b.add(&[(n >> 1) as u8, 1, 2, 3]);
    }
    b
}

/// Writes the canonical headers `0..count` with the given tweak, returns their hashes.
fn write_chain(db: &Arc<dyn Database>, count: u64, extra: &[u8]) -> Vec<Hash> {
    let mut hashes = Vec::new();
    let mut parent = Hash::ZERO;
    for n in 0..count {
        let mut h = Header::default();
        h.number = quorum_common::U256::from(n);
        h.parent_hash = parent;
        h.bloom = bloom_of(n);
        h.extra = extra.to_vec().into();
        rawdb::write_header(&**db, &h);
        rawdb::write_canonical_hash(&**db, &h.hash(), n);
        parent = h.hash();
        hashes.push(parent);
    }
    hashes
}

fn wait_sections(idx: &Arc<ChainIndexer>, want: u64) {
    let t = Instant::now();
    while idx.sections().0 != want {
        assert!(t.elapsed() < Duration::from_secs(20), "indexer stuck at {} sections, want {}", idx.sections().0, want);
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Checks that section `section` of the database holds the rotated blooms of its blocks.
fn check_section(db: &Arc<dyn Database>, section: u64, head: &Hash) {
    for bit in 0..BLOOM_BIT_LENGTH as u32 {
        let comp = rawdb::read_bloom_bits(&**db, bit, section, head).unwrap_or_else(|e| panic!("bit {bit} of section {section}: {e}"));
        let set = decompress_bytes(&comp, (SIZE / 8) as usize).unwrap();
        for j in 0..SIZE {
            let n = section * SIZE + j;
            let want = bloom_of(n).0[quorum_types::BLOOM_BYTE_LENGTH - 1 - bit as usize / 8] & (1 << (bit % 8)) != 0;
            let got = set[(j / 8) as usize] & (1 << (7 - j % 8)) != 0;
            assert_eq!(got, want, "section {section} block {n} bloom bit {bit}");
        }
    }
}

#[test]
fn indexer_writes_go_layout() {
    let db = new_memory_database();
    let hashes = write_chain(&db, 40, b"a");
    let idx = new_bloom_indexer(db.clone(), SIZE, CONFIRMS);
    assert_eq!(idx.sections().0, 0);

    // 40 blocks, 2 confirmations: sections 0 and 1 (blocks 0..32) are complete
    idx.new_head(39, false);
    wait_sections(&idx, 2);
    let (n, last, head) = idx.sections();
    assert_eq!((n, last, head), (2, 31, hashes[31]));
    for s in 0..2 {
        check_section(&db, s, &hashes[(s * SIZE + SIZE - 1) as usize]);
    }
    // the metadata lives in the `iB` table: "count" (big endian) and "shead"+section
    assert_eq!(db.get(b"iBcount").unwrap(), 2u64.to_be_bytes().to_vec());
    let mut key = b"iBshead".to_vec();
    key.extend_from_slice(&1u64.to_be_bytes());
    assert_eq!(db.get(&key).unwrap(), hashes[31].0.to_vec());
    // the bits: "B" + bit (2 bytes) + section (8 bytes) + head
    let mut bk = vec![b'B', 0, 5];
    bk.extend_from_slice(&1u64.to_be_bytes());
    bk.extend_from_slice(&hashes[31].0);
    assert!(db.get(&bk).is_ok());

    // a restart (a new indexer over the same database) finds the stored sections
    idx.close().unwrap();
    let idx2 = new_bloom_indexer(db.clone(), SIZE, CONFIRMS);
    assert_eq!(idx2.sections(), (2, 31, hashes[31]));
    idx2.close().unwrap();
}

#[test]
fn reorg_invalidates_sections() {
    let db = new_memory_database();
    let hashes = write_chain(&db, 40, b"a");
    let idx = new_bloom_indexer(db.clone(), SIZE, CONFIRMS);
    idx.new_head(39, false);
    wait_sections(&idx, 2);

    // a different chain from block 20 on: section 1 (16..32) is no longer canonical
    let mut parent = hashes[19];
    for n in 20..40u64 {
        let mut h = Header::default();
        h.number = quorum_common::U256::from(n);
        h.parent_hash = parent;
        h.bloom = bloom_of(n);
        h.extra = b"b".to_vec().into();
        rawdb::write_header(&*db, &h);
        rawdb::write_canonical_hash(&*db, &h.hash(), n);
        parent = h.hash();
    }
    // the stored head of section 1 no longer matches: sections() rolls it back
    assert_eq!(idx.sections().0, 1);
    // new head event with the reorg to the common ancestor, then the new blocks: reindexed
    idx.new_head(19, true);
    idx.new_head(39, false);
    wait_sections(&idx, 2);
    let (_, _, head) = idx.sections();
    assert_eq!(head, rawdb::read_canonical_hash(&*db, 31));
    check_section(&db, 1, &head);
    idx.close().unwrap();
}
