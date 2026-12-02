//! Ports of Go `core/headerchain_test.go` (and further small core tests).

use crate::chain_makers::make_header_chain;
use crate::genesis::Genesis;
use crate::headerchain::{HeaderChain, WriteStatus};
use quorum_consensus::{Engine, ERR_UNKNOWN_ANCESTOR};
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::{self, new_memory_database};
use quorum_ethdb::Database;
use quorum_params::ALL_ETHASH_PROTOCOL_CHANGES;
use quorum_types::Header;
use std::sync::Arc;
use std::time::Instant;

fn verify_unbroken_canonchain(hc: &HeaderChain, db: &Arc<dyn Database>) -> Result<(), String> {
    let mut h = hc.current_header();
    loop {
        let canon_hash = rawdb::read_canonical_hash(&**db, h.number.as_limbs()[0]);
        let exp = h.hash();
        if canon_hash != exp {
            return Err(format!("Canon hash chain broken, block {} got {:x?}, expected {:x?}", h.number, &canon_hash.0[..8], &exp.0[..8]));
        }
        // Verify that we have the TD
        if rawdb::read_td(&**db, &canon_hash, h.number.as_limbs()[0]).is_none() {
            return Err(format!("Canon TD missing at block {}", h.number));
        }
        if h.number.as_limbs()[0] == 0 {
            break;
        }
        h = hc.get_header(&h.parent_hash, h.number.as_limbs()[0] - 1).expect("parent header");
    }
    Ok(())
}

fn test_insert(hc: &HeaderChain, db: &Arc<dyn Database>, chain: &[Arc<Header>], want_status: WriteStatus, want_err: Option<&quorum_consensus::Error>) {
    let res = hc.insert_header_chain(chain, Instant::now());
    let (status, err) = match res {
        Ok(s) => (s, None),
        Err(e) => (WriteStatus::NonStatTy, Some(e)),
    };
    assert_eq!(status, want_status, "wrong write status from InsertHeaderChain");
    // Always verify that the header chain is unbroken
    verify_unbroken_canonchain(hc, db).unwrap();
    match (err, want_err) {
        (None, None) => {}
        (Some(e), Some(w)) => assert!(format!("{e:?}").contains(&format!("{w:?}")) || e.to_string() == w.to_string(), "unexpected error from InsertHeaderChain: {e} (want {w})"),
        (e, w) => panic!("unexpected error from InsertHeaderChain: {e:?}, want {w:?}"),
    }
}

/// This test checks status reporting of InsertHeaderChain.
#[test]
fn test_header_insertion() {
    let db = new_memory_database();
    let genesis = Genesis::default().must_commit(&db);
    let faker: Arc<dyn Engine> = Ethash::new_faker();
    let hc = HeaderChain::new(db.clone(), Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone()), faker.clone(), Arc::new(|| false)).unwrap();
    // chain A: G->A1->A2...A128
    let chain_a = make_header_chain(&genesis.header(), 128, &faker, &db, 10);
    // chain B: G->A1->B2...B128
    let chain_b = make_header_chain(&chain_a[0], 128, &faker, &db, 10);

    // Inserting 64 headers on an empty chain, expecting 1 canon-status
    test_insert(&hc, &db, &chain_a[..64], WriteStatus::CanonStatTy, None);
    // Inserting 64 identical headers, expecting nothing
    test_insert(&hc, &db, &chain_a[..64], WriteStatus::NonStatTy, None);
    // Inserting the same some old, some new headers
    test_insert(&hc, &db, &chain_a[32..96], WriteStatus::CanonStatTy, None);
    // Inserting side blocks, but not overtaking the canon chain
    test_insert(&hc, &db, &chain_b[0..32], WriteStatus::SideStatTy, None);
    // Inserting more side blocks, but we don't have the parent
    test_insert(&hc, &db, &chain_b[34..36], WriteStatus::NonStatTy, Some(&ERR_UNKNOWN_ANCESTOR));
    // Inserting more sideblocks, overtaking the canon chain
    test_insert(&hc, &db, &chain_b[32..97], WriteStatus::CanonStatTy, None);
    // Inserting more A-headers, taking back the canonicality
    test_insert(&hc, &db, &chain_a[90..100], WriteStatus::CanonStatTy, None);
    // And B becomes canon again
    test_insert(&hc, &db, &chain_b[97..107], WriteStatus::CanonStatTy, None);
    // And B becomes even longer
    test_insert(&hc, &db, &chain_b[107..128], WriteStatus::CanonStatTy, None);
}
