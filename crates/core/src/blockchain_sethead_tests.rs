//! Port of `core/blockchain_sethead_test.go`: tests that setting the chain head backwards doesn't
//! leave the database in some strange state with gaps in the chain, nor with block data dangling
//! in the future.
//!
//! The tables (one `#[test]` per Go test, with and without snapshots) were generated from the Go
//! file by `scratch/evm/gen_rewind.py` (field by field, comments kept); the driver below is a
//! manual port of `testSetHead`, `verifyNoGaps` and `verifyCutoff`. The same driver pieces are
//! used by `blockchain_repair_tests.rs` and `blockchain_snapshot_tests.rs`.

use super::*;
use crate::chain_makers::{generate_chain, BlockGen};
use crate::genesis::Genesis;
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::{self, new_memory_database, FreezerDb};
use quorum_ethdb::{AncientReader, Closer};
use quorum_params::{ALL_ETHASH_PROTOCOL_CHANGES, TEST_CHAIN_CONFIG};
use std::path::PathBuf;

/// rewindTest is a test case for chain rollback upon user request.
#[derive(Default, Clone)]
pub(super) struct RewindTest {
    pub canonical_blocks: usize,    // Number of blocks to generate for the canonical chain (heavier)
    pub sidechain_blocks: usize,    // Number of blocks to generate for the side chain (lighter)
    pub freeze_threshold: u64,      // Block number until which to move things into the freezer
    pub commit_block: u64,          // Block number for which to commit the state to disk
    pub pivot_block: Option<u64>,   // Pivot block number in case of fast sync
    pub sethead_block: u64,         // Block number to set head back to
    pub exp_canonical_blocks: usize, // Number of canonical blocks expected to remain in the database (excl. genesis)
    pub exp_sidechain_blocks: usize, // Number of sidechain blocks expected to remain in the database (excl. genesis)
    pub exp_frozen: usize,          // Number of canonical blocks expected to be in the freezer (incl. genesis)
    pub exp_head_header: u64,       // Block number of the expected head header
    pub exp_head_fast_block: u64,   // Block number of the expected head fast sync block
    pub exp_head_block: u64,        // Block number of the expected head full block
}

/// A fresh temporary datadir path (not created yet), like `ioutil.TempDir` + `os.RemoveAll`.
pub(super) fn temp_datadir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("quorum-core-rewind-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `rawdb.NewLevelDBDatabaseWithFreezer(datadir, 0, 0, datadir, "", false)`
pub(super) fn open_persistent(datadir: &std::path::Path) -> Arc<FreezerDb> {
    rawdb::new_level_db_database_with_freezer(datadir, 0, 0, datadir, "", false).expect("Failed to create persistent database")
}

fn addr_byte(b: u8) -> Address {
    let mut a = [0u8; 20];
    a[0] = b;
    Address::from(a)
}

pub(super) fn rewind_cache_config(snapshots: bool) -> CacheConfig {
    let mut config = CacheConfig {
        trie_clean_limit: 256,
        trie_dirty_limit: 256,
        trie_time_limit: std::time::Duration::from_secs(5 * 60),
        snapshot_limit: 0, // Disable snapshot
        snapshot_wait: false,
        ..CacheConfig::default()
    };
    if snapshots {
        config.snapshot_limit = 256;
        config.snapshot_wait = true;
    }
    config
}

/// The shared first half of testSetHead/testRepair: creates the persistent chain, imports the
/// side and canonical chains, commits, freezes and sets the pivot. Returns the pieces.
pub(super) struct Rewind {
    pub datadir: PathBuf,
    pub db: Arc<FreezerDb>,
    pub chain: Arc<BlockChain>,
    pub engine: Arc<dyn Engine>,
    pub sideblocks: Vec<Arc<Block>>,
    pub canonblocks: Vec<Arc<Block>>,
}

pub(super) fn rewind_prepare(tt: &RewindTest, snapshots: bool, deref_all: bool) -> Rewind {
    let datadir = temp_datadir();
    let db = open_persistent(&datadir);
    let dyn_db: Arc<dyn Database> = db.clone();

    // Initialize a fresh chain
    let genesis = Arc::new(Genesis::default().must_commit(&dyn_db));
    let engine: Arc<dyn Engine> = Ethash::new_full_faker();
    let config = rewind_cache_config(snapshots);
    let chain = BlockChain::new(dyn_db.clone(), Some(config), Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone()), engine.clone(), VmConfig::default(), None, None, None).expect("Failed to create chain");
    let test_config = Some(Arc::new(TEST_CHAIN_CONFIG.clone()));

    // If sidechain blocks are needed, make a light chain and import it
    let mut sideblocks = Vec::new();
    if tt.sidechain_blocks > 0 {
        let mut g = |_i: usize, b: &mut BlockGen| b.set_coinbase(addr_byte(0x01));
        let (blocks, _) = generate_chain(test_config.clone(), &genesis, &engine, &new_memory_database(), tt.sidechain_blocks, Some(&mut g));
        sideblocks = blocks;
        chain.insert_chain(&sideblocks).1.expect("Failed to import side chain");
    }
    let mut g = |_i: usize, b: &mut BlockGen| {
        b.set_coinbase(addr_byte(0x02));
        b.set_difficulty(U256::from(1000000u64));
    };
    let (canonblocks, _) = generate_chain(test_config, &genesis, &engine, &new_memory_database(), tt.canonical_blocks, Some(&mut g));
    chain.insert_chain(&canonblocks[..tt.commit_block as usize]).1.expect("Failed to import canonical chain start");
    if tt.commit_block > 0 {
        chain.state_cache.trie_db().commit(canonblocks[tt.commit_block as usize - 1].root(), true, None).unwrap();
        if snapshots {
            chain.snapshots().expect("snapshots").cap(&canonblocks[tt.commit_block as usize - 1].root(), 0).expect("Failed to flatten snapshots");
        }
    }
    chain.insert_chain(&canonblocks[tt.commit_block as usize..]).1.expect("Failed to import canonical chain tail");

    if deref_all {
        // Manually dereference anything not committed to not have to work with 128+ tries
        for block in &sideblocks {
            chain.state_cache.trie_db().dereference(block.root());
        }
        for block in &canonblocks {
            chain.state_cache.trie_db().dereference(block.root());
        }
    }
    // Force run a freeze cycle
    let _ = db.freeze(tt.freeze_threshold);

    // Set the simulated pivot block
    if let Some(p) = tt.pivot_block {
        rawdb::write_last_pivot_number(&*db, p);
    }
    Rewind { datadir, db, chain, engine, sideblocks, canonblocks }
}

/// The shared tail: the verification block of testSetHead/testRepair.
pub(super) fn rewind_verify(tt: &RewindTest, chain: &Arc<BlockChain>, db: &Arc<FreezerDb>, canonblocks: &[Arc<Block>], sideblocks: &[Arc<Block>]) {
    let mut errs = Vec::new();
    // Iterate over all the remaining blocks and ensure there are no gaps
    verify_no_gaps(&mut errs, chain, true, canonblocks);
    verify_no_gaps(&mut errs, chain, false, sideblocks);
    verify_cutoff(&mut errs, chain, true, canonblocks, tt.exp_canonical_blocks);
    verify_cutoff(&mut errs, chain, false, sideblocks, tt.exp_sidechain_blocks);

    let head = chain.current_header();
    if head.number.as_limbs()[0] != tt.exp_head_header {
        errs.push(format!("Head header mismatch: have {}, want {}", head.number, tt.exp_head_header));
    }
    let head = chain.current_fast_block();
    if head.number_u64() != tt.exp_head_fast_block {
        errs.push(format!("Head fast block mismatch: have {}, want {}", head.number_u64(), tt.exp_head_fast_block));
    }
    let head = chain.current_block();
    if head.number_u64() != tt.exp_head_block {
        errs.push(format!("Head block mismatch: have {}, want {}", head.number_u64(), tt.exp_head_block));
    }
    match db.ancients() {
        Err(e) => errs.push(format!("Failed to retrieve ancient count: {e}")),
        Ok(frozen) if frozen as usize != tt.exp_frozen => errs.push(format!("Frozen block count mismatch: have {frozen}, want {}", tt.exp_frozen)),
        _ => {}
    }
    assert!(errs.is_empty(), "{}", errs.join("\n"));
}

pub(super) fn test_set_head(tt: RewindTest, snapshots: bool) {
    let r = rewind_prepare(&tt, snapshots, true);
    // Set the head of the chain back to the requested number
    let _ = r.chain.set_head(tt.sethead_block);
    rewind_verify(&tt, &r.chain, &r.db, &r.canonblocks, &r.sideblocks);
    r.chain.stop();
    let _ = r.db.close();
    let _ = std::fs::remove_dir_all(&r.datadir);
}

/// verifyNoGaps checks that there are no gaps after the initial set of blocks in the database and
/// errors if found.
pub(super) fn verify_no_gaps(errs: &mut Vec<String>, chain: &Arc<BlockChain>, canonical: bool, inserted: &[Arc<Block>]) {
    let kind = if canonical { "Canonical" } else { "Sidechain" };
    let mut end = 0u64;
    for i in 0..=inserted.len() as u64 {
        let header = chain.get_header_by_number(i);
        if header.is_none() && end == 0 {
            end = i;
        }
        if header.is_some() && end > 0 {
            errs.push(format!("{kind} header gap between #{end}-#{}", i - 1));
            end = 0; // Reset for further gap detection
        }
    }
    end = 0;
    for i in 0..=inserted.len() as u64 {
        let block = chain.get_block_by_number(i);
        if block.is_none() && end == 0 {
            end = i;
        }
        if block.is_some() && end > 0 {
            errs.push(format!("{kind} block gap between #{end}-#{}", i - 1));
            end = 0; // Reset for further gap detection
        }
    }
    end = 0;
    for i in 1..=inserted.len() as u64 {
        let receipts = chain.get_receipts_by_hash(&inserted[i as usize - 1].hash());
        if receipts.is_none() && end == 0 {
            end = i;
        }
        if receipts.is_some() && end > 0 {
            errs.push(format!("{kind} receipt gap between #{end}-#{}", i - 1));
            end = 0; // Reset for further gap detection
        }
    }
}

/// verifyCutoff checks that there are no chain data available in the chain after the specified
/// limit, but that it is available before.
pub(super) fn verify_cutoff(errs: &mut Vec<String>, chain: &Arc<BlockChain>, canonical: bool, inserted: &[Arc<Block>], head: usize) {
    let kind = if canonical { "Canonical" } else { "Sidechain" };
    for i in 1..=inserted.len() {
        let b = &inserted[i - 1];
        let hash = b.hash();
        let (header, block, receipts) = (chain.get_header(&hash, i as u64).is_some(), chain.get_block(&hash, i as u64).is_some(), chain.get_receipts_by_hash(&hash).is_some());
        let short = &hash.0[..3];
        let short = format!("{:02x}{:02x}{:02x}", short[0], short[1], short[2]);
        if i <= head {
            if !header {
                errs.push(format!("{kind} header   #{:2} [{short}...] missing before cap {head}", b.number()));
            }
            if !block {
                errs.push(format!("{kind} block    #{:2} [{short}...] missing before cap {head}", b.number()));
            }
            if !receipts {
                errs.push(format!("{kind} receipts #{:2} [{short}...] missing before cap {head}", b.number()));
            }
        } else {
            if header {
                errs.push(format!("{kind} header   #{:2} [{short}...] present after cap {head}", b.number()));
            }
            if block {
                errs.push(format!("{kind} block    #{:2} [{short}...] present after cap {head}", b.number()));
            }
            if receipts {
                errs.push(format!("{kind} receipts #{:2} [{short}...] present after cap {head}", b.number()));
            }
        }
    }
}

// ---- generated tables (testSetHead) ----

/// Tests a sethead for a short canonical chain where a recent block was already
/// committed to disk and then the sethead called. In this case we expect the full
/// chain to be rolled back to the committed block. Everything above the sethead
/// point should be deleted. In between the committed block and the requested head
/// the data can remain as "fast sync" data to avoid redownloading it.
#[test]
fn test_short_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain where the fast sync pivot point was
/// already committed, after which sethead was called. In this case we expect the
/// chain to behave like in full sync mode, rolling back to the committed block
/// Everything above the sethead point should be deleted. In between the committed
/// block and the requested head the data can remain as "fast sync" data to avoid
/// redownloading it.
#[test]
fn test_short_fast_synced_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_fast_synced_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain where the fast sync pivot point was
/// not yet committed, but sethead was called. In this case we expect the chain to
/// detect that it was fast syncing and delete everything from the new head, since
/// we can just pick up fast syncing from there. The head full block should be set
/// to the genesis.
#[test]
fn test_short_fast_syncing_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_fast_syncing_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where a
/// recent block was already committed to disk and then sethead was called. In this
/// test scenario the side chain is below the committed block. In this case we expect
/// the canonical full chain to be rolled back to the committed block. Everything
/// above the sethead point should be deleted. In between the committed block and
/// the requested head the data can remain as "fast sync" data to avoid redownloading
/// it. The side chain should be left alone as it was shorter.
#[test]
fn test_short_old_forked_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was already committed to disk and then sethead was
/// called. In this test scenario the side chain is below the committed block. In
/// this case we expect the canonical full chain to be rolled back to the committed
/// block. Everything above the sethead point should be deleted. In between the
/// committed block and the requested head the data can remain as "fast sync" data
/// to avoid redownloading it. The side chain should be left alone as it was shorter.
#[test]
fn test_short_old_forked_fast_synced_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_fast_synced_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was not yet committed, but sethead was called. In this
/// test scenario the side chain is below the committed block. In this case we expect
/// the chain to detect that it was fast syncing and delete everything from the new
/// head, since we can just pick up fast syncing from there. The head full block
/// should be set to the genesis.
#[test]
fn test_short_old_forked_fast_syncing_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_fast_syncing_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where a
/// recent block was already committed to disk and then sethead was called. In this
/// test scenario the side chain reaches above the committed block. In this case we
/// expect the canonical full chain to be rolled back to the committed block. All
/// data above the sethead point should be deleted. In between the committed block
/// and the requested head the data can remain as "fast sync" data to avoid having
/// to redownload it. The side chain should be truncated to the head set.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_newly_forked_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was already committed to disk and then sethead was
/// called. In this case we expect the canonical full chain to be rolled back to
/// between the committed block and the requested head the data can remain as
/// "fast sync" data to avoid having to redownload it. The side chain should be
/// truncated to the head set.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_newly_forked_fast_synced_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_fast_synced_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was not yet committed, but sethead was called. In
/// this test scenario the side chain reaches above the committed block. In this
/// case we expect the chain to detect that it was fast syncing and delete
/// everything from the new head, since we can just pick up fast syncing from
/// there.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_newly_forked_fast_syncing_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_fast_syncing_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 10,
        sidechain_blocks: 8,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a longer side chain, where a
/// recent block was already committed to disk and then sethead was called. In this
/// case we expect the canonical full chain to be rolled back to the committed block.
/// All data above the sethead point should be deleted. In between the committed
/// block and the requested head the data can remain as "fast sync" data to avoid
/// having to redownload it. The side chain should be truncated to the head set.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_reorged_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a longer side chain, where
/// the fast sync pivot point was already committed to disk and then sethead was
/// called. In this case we expect the canonical full chain to be rolled back to
/// the committed block. All data above the sethead point should be deleted. In
/// between the committed block and the requested head the data can remain as
/// "fast sync" data to avoid having to redownload it. The side chain should be
/// truncated to the head set.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_reorged_fast_synced_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_fast_synced_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a short canonical chain and a longer side chain, where
/// the fast sync pivot point was not yet committed, but sethead was called. In
/// this case we expect the chain to detect that it was fast syncing and delete
/// everything from the new head, since we can just pick up fast syncing from
/// there.
///
/// The side chain could be left to be if the fork point was before the new head
/// we are deleting to, but it would be exceedingly hard to detect that case and
/// properly handle it, so we'll trade extra work in exchange for simpler code.
#[test]
fn test_short_reorged_fast_syncing_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_fast_syncing_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 7,
        exp_canonical_blocks: 7,
        exp_sidechain_blocks: 7,
        exp_frozen: 0,
        exp_head_header: 7,
        exp_head_fast_block: 7,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where a recent
/// block - newer than the ancient limit - was already committed to disk and then
/// sethead was called. In this case we expect the full chain to be rolled back
/// to the committed block. Everything above the sethead point should be deleted.
/// In between the committed block and the requested head the data can remain as
/// "fast sync" data to avoid redownloading it.
#[test]
fn test_long_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where a recent
/// block - older than the ancient limit - was already committed to disk and then
/// sethead was called. In this case we expect the full chain to be rolled back
/// to the committed block. Since the ancient limit was underflown, everything
/// needs to be deleted onwards to avoid creating a gap.
#[test]
fn test_long_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where the fast
/// sync pivot point - newer than the ancient limit - was already committed, after
/// which sethead was called. In this case we expect the full chain to be rolled
/// back to the committed block. Everything above the sethead point should be
/// deleted. In between the committed block and the requested head the data can
/// remain as "fast sync" data to avoid redownloading it.
#[test]
fn test_long_fast_synced_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_synced_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where the fast
/// sync pivot point - older than the ancient limit - was already committed, after
/// which sethead was called. In this case we expect the full chain to be rolled
/// back to the committed block. Since the ancient limit was underflown, everything
/// needs to be deleted onwards to avoid creating a gap.
#[test]
fn test_long_fast_synced_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_synced_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where the fast
/// sync pivot point - newer than the ancient limit - was not yet committed, but
/// sethead was called. In this case we expect the chain to detect that it was fast
/// syncing and delete everything from the new head, since we can just pick up fast
/// syncing from there.
#[test]
fn test_long_fast_syncing_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_syncing_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks where the fast
/// sync pivot point - older than the ancient limit - was not yet committed, but
/// sethead was called. In this case we expect the chain to detect that it was fast
/// syncing and delete everything from the new head, since we can just pick up fast
/// syncing from there.
#[test]
fn test_long_fast_syncing_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_syncing_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter side
/// chain, where a recent block - newer than the ancient limit - was already committed
/// to disk and then sethead was called. In this case we expect the canonical full
/// chain to be rolled back to the committed block. Everything above the sethead point
/// should be deleted. In between the committed block and the requested head the data
/// can remain as "fast sync" data to avoid redownloading it. The side chain is nuked
/// by the freezer.
#[test]
fn test_long_old_forked_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter side
/// chain, where a recent block - older than the ancient limit - was already committed
/// to disk and then sethead was called. In this case we expect the canonical full
/// chain to be rolled back to the committed block. Since the ancient limit was
/// underflown, everything needs to be deleted onwards to avoid creating a gap. The
/// side chain is nuked by the freezer.
#[test]
fn test_long_old_forked_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then sethead was called. In this test scenario
/// the side chain is below the committed block. In this case we expect the canonical
/// full chain to be rolled back to the committed block. Everything above the
/// sethead point should be deleted. In between the committed block and the
/// requested head the data can remain as "fast sync" data to avoid redownloading
/// it. The side chain is nuked by the freezer.
#[test]
fn test_long_old_forked_fast_synced_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_synced_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then sethead was called. In this test scenario
/// the side chain is below the committed block. In this case we expect the canonical
/// full chain to be rolled back to the committed block. Since the ancient limit was
/// underflown, everything needs to be deleted onwards to avoid creating a gap. The
/// side chain is nuked by the freezer.
#[test]
fn test_long_old_forked_fast_synced_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_synced_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was not yet committed, but sethead was called. In this test scenario the side
/// chain is below the committed block. In this case we expect the chain to detect
/// that it was fast syncing and delete everything from the new head, since we can
/// just pick up fast syncing from there. The side chain is completely nuked by the
/// freezer.
#[test]
fn test_long_old_forked_fast_syncing_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_syncing_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but sethead was called. In this test scenario the side
/// chain is below the committed block. In this case we expect the chain to detect
/// that it was fast syncing and delete everything from the new head, since we can
/// just pick up fast syncing from there. The side chain is completely nuked by the
/// freezer.
#[test]
fn test_long_old_forked_fast_syncing_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_syncing_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - newer than the ancient limit - was already
/// committed to disk and then sethead was called. In this test scenario the side
/// chain is above the committed block. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongShallowSetHead.
#[test]
fn test_long_newer_forked_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - older than the ancient limit - was already
/// committed to disk and then sethead was called. In this test scenario the side
/// chain is above the committed block. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongDeepSetHead.
#[test]
fn test_long_newer_forked_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then sethead was called. In this test scenario
/// the side chain is above the committed block. In this case the freezer will delete
/// the sidechain since it's dangling, reverting to TestLongFastSyncedShallowSetHead.
#[test]
fn test_long_newer_forked_fast_synced_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_synced_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then sethead was called. In this test scenario
/// the side chain is above the committed block. In this case the freezer will delete
/// the sidechain since it's dangling, reverting to TestLongFastSyncedDeepSetHead.
#[test]
fn test_long_newer_forked_fast_synced_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_synced_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was not yet committed, but sethead was called. In this test scenario the side
/// chain is above the committed block. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongFastSyncinghallowSetHead.
#[test]
fn test_long_newer_forked_fast_syncing_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_syncing_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but sethead was called. In this test scenario the side
/// chain is above the committed block. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongFastSyncingDeepSetHead.
#[test]
fn test_long_newer_forked_fast_syncing_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_syncing_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer side
/// chain, where a recent block - newer than the ancient limit - was already committed
/// to disk and then sethead was called. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongShallowSetHead.
#[test]
fn test_long_reorged_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer side
/// chain, where a recent block - older than the ancient limit - was already committed
/// to disk and then sethead was called. In this case the freezer will delete the
/// sidechain since it's dangling, reverting to TestLongDeepSetHead.
#[test]
fn test_long_reorged_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then sethead was called. In this case the
/// freezer will delete the sidechain since it's dangling, reverting to
/// TestLongFastSyncedShallowSetHead.
#[test]
fn test_long_reorged_fast_synced_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_synced_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then sethead was called. In this case the
/// freezer will delete the sidechain since it's dangling, reverting to
/// TestLongFastSyncedDeepSetHead.
#[test]
fn test_long_reorged_fast_synced_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_synced_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was not yet committed, but sethead was called. In this case we expect the
/// chain to detect that it was fast syncing and delete everything from the new
/// head, since we can just pick up fast syncing from there. The side chain is
/// completely nuked by the freezer.
#[test]
fn test_long_reorged_fast_syncing_shallow_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_syncing_shallow_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a sethead for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but sethead was called. In this case we expect the
/// chain to detect that it was fast syncing and delete everything from the new
/// head, since we can just pick up fast syncing from there. The side chain is
/// completely nuked by the freezer.
#[test]
fn test_long_reorged_fast_syncing_deep_set_head() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_syncing_deep_set_head_with_snapshots() {
    test_set_head(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        sethead_block: 6,
        exp_canonical_blocks: 6,
        exp_sidechain_blocks: 0,
        exp_frozen: 7,
        exp_head_header: 6,
        exp_head_fast_block: 6,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}
