//! Port of `core/blockchain_repair_test.go`: tests that abnormal program termination (i.e. crash)
//! and restart doesn't leave the database in some strange state with gaps in the chain, nor with
//! block data dangling in the future.
//!
//! The tables were generated from the Go file by `scratch/evm/gen_rewind.py`; the driver
//! (`testRepair`) is below, the helpers are shared with `blockchain_sethead_tests.rs`.

use super::blockchain_sethead_tests::{open_persistent, rewind_prepare, rewind_verify, RewindTest};
use super::*;
use quorum_ethdb::Closer;

fn test_repair(tt: RewindTest, snapshots: bool) {
    let r = rewind_prepare(&tt, snapshots, false);
    // Pull the plug on the database, simulating a hard crash
    r.db.close().unwrap();

    // Start a new blockchain back up and see where the repair leads us
    let db = open_persistent(&r.datadir);
    let dyn_db: Arc<dyn Database> = db.clone();
    let chain = BlockChain::new(dyn_db, None, Arc::new(quorum_params::ALL_ETHASH_PROTOCOL_CHANGES.clone()), r.engine.clone(), VmConfig::default(), None, None, None).expect("Failed to recreate chain");

    rewind_verify(&tt, &chain, &db, &r.canonblocks, &r.sideblocks);
    chain.stop();
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&r.datadir);
}

// ---- generated tables (testRepair) ----

/// Tests a recovery for a short canonical chain where a recent block was already
/// committed to disk and then the process crashed. In this case we expect the full
/// chain to be rolled back to the committed block, but the chain data itself left
/// in the database for replaying.
#[test]
fn test_short_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain where the fast sync pivot point was
/// already committed, after which the process crashed. In this case we expect the full
/// chain to be rolled back to the committed block, but the chain data itself left in
/// the database for replaying.
#[test]
fn test_short_fast_synced_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_fast_synced_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain where the fast sync pivot point was
/// not yet committed, but the process crashed. In this case we expect the chain to
/// detect that it was fast syncing and not delete anything, since we can just pick
/// up directly where we left off.
#[test]
fn test_short_fast_syncing_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_fast_syncing_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 0,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where a
/// recent block was already committed to disk and then the process crashed. In this
/// test scenario the side chain is below the committed block. In this case we expect
/// the canonical chain to be rolled back to the committed block, but the chain data
/// itself left in the database for replaying.
#[test]
fn test_short_old_forked_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was already committed to disk and then the process
/// crashed. In this test scenario the side chain is below the committed block. In
/// this case we expect the canonical chain to be rolled back to the committed block,
/// but the chain data itself left in the database for replaying.
#[test]
fn test_short_old_forked_fast_synced_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_fast_synced_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was not yet committed, but the process crashed. In this
/// test scenario the side chain is below the committed block. In this case we expect
/// the chain to detect that it was fast syncing and not delete anything, since we
/// can just pick up directly where we left off.
#[test]
fn test_short_old_forked_fast_syncing_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_old_forked_fast_syncing_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 3,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where a
/// recent block was already committed to disk and then the process crashed. In this
/// test scenario the side chain reaches above the committed block. In this case we
/// expect the canonical chain to be rolled back to the committed block, but the
/// chain data itself left in the database for replaying.
#[test]
fn test_short_newly_forked_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was already committed to disk and then the process
/// crashed. In this test scenario the side chain reaches above the committed block.
/// In this case we expect the canonical chain to be rolled back to the committed
/// block, but the chain data itself left in the database for replaying.
#[test]
fn test_short_newly_forked_fast_synced_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_fast_synced_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a shorter side chain, where
/// the fast sync pivot point was not yet committed, but the process crashed. In
/// this test scenario the side chain reaches above the committed block. In this
/// case we expect the chain to detect that it was fast syncing and not delete
/// anything, since we can just pick up directly where we left off.
#[test]
fn test_short_newly_forked_fast_syncing_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_newly_forked_fast_syncing_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 6,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 6,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a longer side chain, where a
/// recent block was already committed to disk and then the process crashed. In this
/// case we expect the canonical chain to be rolled back to the committed block, but
/// the chain data itself left in the database for replaying.
#[test]
fn test_short_reorged_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a longer side chain, where
/// the fast sync pivot point was already committed to disk and then the process
/// crashed. In this case we expect the canonical chain to be rolled back to the
/// committed block, but the chain data itself left in the database for replaying.
#[test]
fn test_short_reorged_fast_synced_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_fast_synced_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a short canonical chain and a longer side chain, where
/// the fast sync pivot point was not yet committed, but the process crashed. In
/// this case we expect the chain to detect that it was fast syncing and not delete
/// anything, since we can just pick up directly where we left off.
#[test]
fn test_short_reorged_fast_syncing_repair() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_short_reorged_fast_syncing_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 8,
        sidechain_blocks: 10,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 8,
        exp_sidechain_blocks: 10,
        exp_frozen: 0,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where a recent
/// block - newer than the ancient limit - was already committed to disk and then
/// the process crashed. In this case we expect the chain to be rolled back to the
/// committed block, with everything afterwads kept as fast sync data.
#[test]
fn test_long_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where a recent
/// block - older than the ancient limit - was already committed to disk and then
/// the process crashed. In this case we expect the chain to be rolled back to the
/// committed block, with everything afterwads deleted.
#[test]
fn test_long_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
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
fn test_long_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where the fast
/// sync pivot point - newer than the ancient limit - was already committed, after
/// which the process crashed. In this case we expect the chain to be rolled back
/// to the committed block, with everything afterwads kept as fast sync data.
#[test]
fn test_long_fast_synced_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_synced_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where the fast
/// sync pivot point - older than the ancient limit - was already committed, after
/// which the process crashed. In this case we expect the chain to be rolled back
/// to the committed block, with everything afterwads deleted.
#[test]
fn test_long_fast_synced_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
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
fn test_long_fast_synced_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where the fast
/// sync pivot point - older than the ancient limit - was not yet committed, but the
/// process crashed. In this case we expect the chain to detect that it was fast
/// syncing and not delete anything, since we can just pick up directly where we
/// left off.
#[test]
fn test_long_fast_syncing_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_syncing_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks where the fast
/// sync pivot point - newer than the ancient limit - was not yet committed, but the
/// process crashed. In this case we expect the chain to detect that it was fast
/// syncing and not delete anything, since we can just pick up directly where we
/// left off.
#[test]
fn test_long_fast_syncing_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_fast_syncing_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 0,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - newer than the ancient limit - was already
/// committed to disk and then the process crashed. In this test scenario the side
/// chain is below the committed block. In this case we expect the chain to be
/// rolled back to the committed block, with everything afterwads kept as fast
/// sync data; the side chain completely nuked by the freezer.
#[test]
fn test_long_old_forked_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - older than the ancient limit - was already
/// committed to disk and then the process crashed. In this test scenario the side
/// chain is below the committed block. In this case we expect the canonical chain
/// to be rolled back to the committed block, with everything afterwads deleted;
/// the side chain completely nuked by the freezer.
#[test]
fn test_long_old_forked_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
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
fn test_long_old_forked_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then the process crashed. In this test scenario
/// the side chain is below the committed block. In this case we expect the chain
/// to be rolled back to the committed block, with everything afterwads kept as
/// fast sync data; the side chain completely nuked by the freezer.
#[test]
fn test_long_old_forked_fast_synced_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_synced_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then the process crashed. In this test scenario
/// the side chain is below the committed block. In this case we expect the canonical
/// chain to be rolled back to the committed block, with everything afterwads deleted;
/// the side chain completely nuked by the freezer.
#[test]
fn test_long_old_forked_fast_synced_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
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
fn test_long_old_forked_fast_synced_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but the process crashed. In this test scenario the side
/// chain is below the committed block. In this case we expect the chain to detect
/// that it was fast syncing and not delete anything. The side chain is completely
/// nuked by the freezer.
#[test]
fn test_long_old_forked_fast_syncing_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_syncing_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but the process crashed. In this test scenario the side
/// chain is below the committed block. In this case we expect the chain to detect
/// that it was fast syncing and not delete anything. The side chain is completely
/// nuked by the freezer.
#[test]
fn test_long_old_forked_fast_syncing_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_old_forked_fast_syncing_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 3,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - newer than the ancient limit - was already
/// committed to disk and then the process crashed. In this test scenario the side
/// chain is above the committed block. In this case we expect the chain to be
/// rolled back to the committed block, with everything afterwads kept as fast
/// sync data; the side chain completely nuked by the freezer.
#[test]
fn test_long_newer_forked_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where a recent block - older than the ancient limit - was already
/// committed to disk and then the process crashed. In this test scenario the side
/// chain is above the committed block. In this case we expect the canonical chain
/// to be rolled back to the committed block, with everything afterwads deleted;
/// the side chain completely nuked by the freezer.
#[test]
fn test_long_newer_forked_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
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
fn test_long_newer_forked_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then the process crashed. In this test scenario
/// the side chain is above the committed block. In this case we expect the chain
/// to be rolled back to the committed block, with everything afterwads kept as fast
/// sync data; the side chain completely nuked by the freezer.
#[test]
fn test_long_newer_forked_fast_synced_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_synced_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then the process crashed. In this test scenario
/// the side chain is above the committed block. In this case we expect the canonical
/// chain to be rolled back to the committed block, with everything afterwads deleted;
/// the side chain completely nuked by the freezer.
#[test]
fn test_long_newer_forked_fast_synced_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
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
fn test_long_newer_forked_fast_synced_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but the process crashed. In this test scenario the side
/// chain is above the committed block. In this case we expect the chain to detect
/// that it was fast syncing and not delete anything. The side chain is completely
/// nuked by the freezer.
#[test]
fn test_long_newer_forked_fast_syncing_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_syncing_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a shorter
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but the process crashed. In this test scenario the side
/// chain is above the committed block. In this case we expect the chain to detect
/// that it was fast syncing and not delete anything. The side chain is completely
/// nuked by the freezer.
#[test]
fn test_long_newer_forked_fast_syncing_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_newer_forked_fast_syncing_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 12,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer side
/// chain, where a recent block - newer than the ancient limit - was already committed
/// to disk and then the process crashed. In this case we expect the chain to be
/// rolled back to the committed block, with everything afterwads kept as fast sync
/// data. The side chain completely nuked by the freezer.
#[test]
fn test_long_reorged_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer side
/// chain, where a recent block - older than the ancient limit - was already committed
/// to disk and then the process crashed. In this case we expect the canonical chains
/// to be rolled back to the committed block, with everything afterwads deleted. The
/// side chain completely nuked by the freezer.
#[test]
fn test_long_reorged_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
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
fn test_long_reorged_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: None,
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was already committed to disk and then the process crashed. In this case we
/// expect the chain to be rolled back to the committed block, with everything
/// afterwads kept as fast sync data. The side chain completely nuked by the
/// freezer.
#[test]
fn test_long_reorged_fast_synced_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_synced_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was already committed to disk and then the process crashed. In this case we
/// expect the canonical chains to be rolled back to the committed block, with
/// everything afterwads deleted. The side chain completely nuked by the freezer.
#[test]
fn test_long_reorged_fast_synced_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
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
fn test_long_reorged_fast_synced_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 4,
        pivot_block: Some(4),
        exp_canonical_blocks: 4,
        exp_sidechain_blocks: 0,
        exp_frozen: 5,
        exp_head_header: 4,
        exp_head_fast_block: 4,
        exp_head_block: 4,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - newer than the ancient limit -
/// was not yet committed, but the process crashed. In this case we expect the
/// chain to detect that it was fast syncing and not delete anything, since we
/// can just pick up directly where we left off.
#[test]
fn test_long_reorged_fast_syncing_shallow_repair() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_syncing_shallow_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 18,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 18,
        exp_sidechain_blocks: 0,
        exp_frozen: 3,
        exp_head_header: 18,
        exp_head_fast_block: 18,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}

/// Tests a recovery for a long canonical chain with frozen blocks and a longer
/// side chain, where the fast sync pivot point - older than the ancient limit -
/// was not yet committed, but the process crashed. In this case we expect the
/// chain to detect that it was fast syncing and not delete anything, since we
/// can just pick up directly where we left off.
#[test]
fn test_long_reorged_fast_syncing_deep_repair() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, false);
}

#[test]
fn test_long_reorged_fast_syncing_deep_repair_with_snapshots() {
    test_repair(RewindTest {
        canonical_blocks: 24,
        sidechain_blocks: 26,
        freeze_threshold: 16,
        commit_block: 0,
        pivot_block: Some(4),
        exp_canonical_blocks: 24,
        exp_sidechain_blocks: 0,
        exp_frozen: 9,
        exp_head_header: 24,
        exp_head_fast_block: 24,
        exp_head_block: 0,
        ..Default::default()
    }, true);
}
