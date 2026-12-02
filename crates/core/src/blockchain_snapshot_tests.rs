//! Port of `core/blockchain_snapshot_test.go`: tests that abnormal program termination (i.e.
//! crash) and restart can recover the snapshot properly if the snapshot is enabled.

use super::blockchain_sethead_tests::{open_persistent, temp_datadir, verify_cutoff, verify_no_gaps};
use super::*;
use crate::chain_makers::generate_chain;
use crate::genesis::Genesis;
use quorum_consensus::ethash::Ethash;
use quorum_ethdb::rawdb::{new_memory_database, FreezerDb};
use quorum_ethdb::Closer;
use quorum_params::{ALL_ETHASH_PROTOCOL_CHANGES, TEST_CHAIN_CONFIG};
use std::path::PathBuf;
use std::time::Duration;

/// snapshotTestBasic wraps the common testing fields in the snapshot tests.
#[derive(Default, Clone)]
struct SnapshotTestBasic {
    chain_blocks: usize,   // Number of blocks to generate for the canonical chain
    snapshot_block: u64,   // Block number of the relevant snapshot disk layer
    commit_block: u64,     // Block number for which to commit the state to disk
    exp_canonical_blocks: usize, // Number of canonical blocks expected to remain in the database (excl. genesis)
    exp_head_header: u64,  // Block number of the expected head header
    exp_head_fast_block: u64, // Block number of the expected head fast sync block
    exp_head_block: u64,   // Block number of the expected head full block
    exp_snapshot_bottom: u64, // The block height corresponding to the snapshot disk layer
}

/// The runtime fields, set by `prepare`.
struct Env {
    datadir: PathBuf,
    db: Arc<FreezerDb>,
    gendb: Arc<dyn Database>,
    engine: Arc<dyn Engine>,
}

impl Env {
    fn dyn_db(&self) -> Arc<dyn Database> {
        self.db.clone()
    }
    fn teardown(&self) {
        let _ = self.db.close();
        let _ = self.gendb.close();
        let _ = std::fs::remove_dir_all(&self.datadir);
    }
}

fn config() -> Arc<ChainConfig> {
    Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone())
}

fn small_cache(snapshot_limit: usize, wait: bool) -> CacheConfig {
    CacheConfig { trie_clean_limit: 256, trie_dirty_limit: 256, trie_time_limit: Duration::from_secs(5 * 60), snapshot_limit, snapshot_wait: wait, ..CacheConfig::default() }
}

impl SnapshotTestBasic {
    fn prepare(&self) -> (Env, Arc<BlockChain>, Vec<Arc<Block>>) {
        // Create a temporary persistent database
        let datadir = temp_datadir();
        let db = open_persistent(&datadir);
        let dyn_db: Arc<dyn Database> = db.clone();

        // Initialize a fresh chain
        let genesis = Arc::new(Genesis::default().must_commit(&dyn_db));
        let engine: Arc<dyn Engine> = Ethash::new_full_faker();
        let gendb = new_memory_database();

        // Snapshot is enabled, the first snapshot is created from the Genesis. The snapshot
        // memory allowance is 256MB, it means no snapshot flush will happen during the block
        // insertion.
        let chain = BlockChain::new(dyn_db, Some(CacheConfig::default()), config(), engine.clone(), VmConfig::default(), None, None, None).expect("Failed to create chain");
        let (blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), &genesis, &engine, &gendb, self.chain_blocks, None);

        // Insert the blocks with configured settings.
        let breakpoints = if self.commit_block > self.snapshot_block { [self.snapshot_block, self.commit_block] } else { [self.commit_block, self.snapshot_block] };
        let mut start_point = 0usize;
        for point in breakpoints {
            let point = point as usize;
            chain.insert_chain(&blocks[start_point..point]).1.expect("Failed to import canonical chain start");
            start_point = point;

            if self.commit_block > 0 && self.commit_block as usize == point {
                chain.state_cache.trie_db().commit(blocks[point - 1].root(), true, None).unwrap();
            }
            if self.snapshot_block > 0 && self.snapshot_block as usize == point {
                // Flushing the entire snap tree into the disk, the relavant (a) snapshot root and
                // (b) snapshot generator will be persisted atomically.
                let snaps = chain.snapshots().expect("snapshots");
                snaps.cap(&blocks[point - 1].root(), 0).unwrap();
                let (disk_root, block_root) = (snaps.disk_root(), blocks[point - 1].root());
                assert_eq!(disk_root, block_root, "Failed to flush disk layer change, want {block_root:?}, got {disk_root:?}");
            }
        }
        chain.insert_chain(&blocks[start_point..]).1.expect("Failed to import canonical chain tail");

        (Env { datadir, db, gendb, engine }, chain, blocks)
    }

    fn verify(&self, chain: &Arc<BlockChain>, blocks: &[Arc<Block>]) {
        let mut errs = Vec::new();
        // Iterate over all the remaining blocks and ensure there are no gaps
        verify_no_gaps(&mut errs, chain, true, blocks);
        verify_cutoff(&mut errs, chain, true, blocks, self.exp_canonical_blocks);

        let head = chain.current_header();
        if head.number.as_limbs()[0] != self.exp_head_header {
            errs.push(format!("Head header mismatch: have {}, want {}", head.number, self.exp_head_header));
        }
        let head = chain.current_fast_block();
        if head.number_u64() != self.exp_head_fast_block {
            errs.push(format!("Head fast block mismatch: have {}, want {}", head.number_u64(), self.exp_head_fast_block));
        }
        let head = chain.current_block();
        if head.number_u64() != self.exp_head_block {
            errs.push(format!("Head block mismatch: have {}, want {}", head.number_u64(), self.exp_head_block));
        }
        // Check the disk layer, ensure they are matched
        match chain.get_block_by_number(self.exp_snapshot_bottom) {
            None => errs.push(format!("The correspnding block[{}] of snapshot disk layer is missing", self.exp_snapshot_bottom)),
            Some(block) => {
                let snaps = chain.snapshots().expect("snapshots");
                if snaps.disk_root() != block.root() {
                    errs.push(format!("The snapshot disk layer root is incorrect, want {:?}, get {:?}", block.root(), snaps.disk_root()));
                }
                // Check the snapshot, ensure it's integrated
                if let Err(e) = snaps.verify(&block.root()) {
                    errs.push(format!("The disk layer is not integrated {e}"));
                }
            }
        }
        assert!(errs.is_empty(), "{}", errs.join("\n"));
    }
}

fn recreate(env: &Env, cache: Option<CacheConfig>) -> Arc<BlockChain> {
    BlockChain::new(env.dyn_db(), cache, config(), env.engine.clone(), VmConfig::default(), None, None, None).expect("Failed to recreate chain")
}

/// snapshotTest is a test case type for normal snapshot recovery. It can be used for testing that
/// restart Geth normally.
fn snapshot_test(basic: SnapshotTestBasic) {
    let (env, chain, blocks) = basic.prepare();
    // Restart the chain normally
    chain.stop();
    let newchain = recreate(&env, None);
    basic.verify(&newchain, &blocks);
    newchain.stop();
    env.teardown();
}

/// crashSnapshotTest is a test case type for innormal snapshot recovery. It can be used for
/// testing that restart Geth after the crash.
fn crash_snapshot_test(basic: SnapshotTestBasic) {
    let (env, chain, blocks) = basic.prepare();

    // Pull the plug on the database, simulating a hard crash
    chain.db.close().unwrap();

    // Start a new blockchain back up and see where the repair leads us
    let newdb = open_persistent(&env.datadir);
    let env2 = Env { datadir: env.datadir.clone(), db: newdb, gendb: env.gendb.clone(), engine: env.engine.clone() };

    // The interesting thing is: instead of starting the blockchain after the crash, we do restart
    // twice here: one after the crash and one after the normal stop. It's used to ensure the
    // broken snapshot can be detected all the time.
    let newchain = recreate(&env2, None);
    newchain.stop();

    let newchain = recreate(&env2, None);
    basic.verify(&newchain, &blocks);
    newchain.stop();
    env2.teardown();
}

/// gappedSnapshotTest is a test type used to test this scenario:
/// - have a complete snapshot
/// - restart without enabling the snapshot
/// - insert a few blocks
/// - restart with enabling the snapshot again
fn gapped_snapshot_test(basic: SnapshotTestBasic, gapped: usize) {
    let (env, chain, blocks) = basic.prepare();

    // Insert blocks without enabling snapshot if gapping is required.
    chain.stop();
    let (gapped_blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), blocks.last().unwrap(), &env.engine, &env.gendb, gapped, None);

    // Insert a few more blocks without enabling snapshot
    let newchain = recreate(&env, Some(small_cache(0, false)));
    let _ = newchain.insert_chain(&gapped_blocks);
    newchain.stop();

    // Restart the chain with enabling the snapshot
    let newchain = recreate(&env, None);
    basic.verify(&newchain, &blocks);
    newchain.stop();
    env.teardown();
}

/// setHeadSnapshotTest is the test type used to test this scenario:
/// - have a complete snapshot
/// - set the head to a lower point
/// - restart
fn set_head_snapshot_test(basic: SnapshotTestBasic, set_head: u64) {
    let (env, chain, blocks) = basic.prepare();

    // Rewind the chain if setHead operation is required.
    let _ = chain.set_head(set_head);
    chain.stop();

    let newchain = recreate(&env, None);
    basic.verify(&newchain, &blocks);
    newchain.stop();
    env.teardown();
}

/// wipeCrashSnapshotTest is the test type used to test this scenario:
/// - have a complete snapshot
/// - restart, insert more blocks without enabling the snapshot
/// - restart again with enabling the snapshot
/// - crash
fn wipe_crash_snapshot_test(basic: SnapshotTestBasic, new_blocks: usize) {
    let (env, chain, blocks) = basic.prepare();

    // Firstly, stop the chain properly, with all snapshot journal and state committed.
    chain.stop();

    let newchain = recreate(&env, Some(small_cache(0, false)));
    let (new_blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), blocks.last().unwrap(), &env.engine, &env.gendb, new_blocks, None);
    let _ = newchain.insert_chain(&new_blocks);
    newchain.stop();

    // Restart the chain, the wiper should starts working
    let _crashed = recreate(&env, Some(small_cache(256, false))); // Don't wait rebuild
    // Simulate the blockchain crash.

    let newchain = recreate(&env, None);
    basic.verify(&newchain, &blocks);
    // The Go test never stops these chains.
    newchain.stop();
    env.teardown();
}

/// Tests a Geth restart with valid snapshot. Before the shutdown, all snapshot journal will be
/// persisted correctly. In this case no snapshot recovery is required.
#[test]
fn test_restart_with_new_snapshot() {
    // Chain:    G->C1->C2->C3->C4->C5->C6->C7->C8 (HEAD)
    // Commit:   G
    // Snapshot: G
    // Expected head header C8, fast block C8, block C8, snapshot disk G
    snapshot_test(SnapshotTestBasic {
        chain_blocks: 8,
        snapshot_block: 0,
        commit_block: 0,
        exp_canonical_blocks: 8,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 8,
        exp_snapshot_bottom: 0, // Initial disk layer built from genesis
    });
}

/// Tests a Geth was crashed and restarts with a broken snapshot. In this case the chain head
/// should be rewound to the point with available state. And also the new head should must be
/// lower than disk layer. But there is no committed point so the chain should be rewound to
/// genesis and the disk layer should be left for recovery.
#[test]
fn test_no_commit_crash_with_new_snapshot() {
    // Commit: G; Snapshot: G, C4; CRASH
    // Expected head header C8, fast block C8, block G, snapshot disk C4
    crash_snapshot_test(SnapshotTestBasic {
        chain_blocks: 8,
        snapshot_block: 4,
        commit_block: 0,
        exp_canonical_blocks: 8,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        exp_snapshot_bottom: 4, // Last committed disk layer, wait recovery
    });
}

/// Tests a Geth was crashed and restarts with a broken snapshot. In this case the chain head
/// should be rewound to the point with available state. And also the new head should must be
/// lower than disk layer. But there is only a low committed point so the chain should be rewound
/// to committed point and the disk layer should be left for recovery.
#[test]
fn test_low_commit_crash_with_new_snapshot() {
    // Commit: G, C2; Snapshot: G, C4; CRASH
    // Expected head header C8, fast block C8, block C2, snapshot disk C4
    crash_snapshot_test(SnapshotTestBasic {
        chain_blocks: 8,
        snapshot_block: 4,
        commit_block: 2,
        exp_canonical_blocks: 8,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 2,
        exp_snapshot_bottom: 4, // Last committed disk layer, wait recovery
    });
}

/// Tests a Geth was crashed and restarts with a broken snapshot. In this case the chain head
/// should be rewound to the point with available state. And also the new head should must be
/// lower than disk layer. But there is only a high committed point so the chain should be rewound
/// to genesis and the disk layer should be left for recovery.
#[test]
fn test_high_commit_crash_with_new_snapshot() {
    // Commit: G, C6; Snapshot: G, C4; CRASH
    // Expected head header C8, fast block C8, block G, snapshot disk C4
    crash_snapshot_test(SnapshotTestBasic {
        chain_blocks: 8,
        snapshot_block: 4,
        commit_block: 6,
        exp_canonical_blocks: 8,
        exp_head_header: 8,
        exp_head_fast_block: 8,
        exp_head_block: 0,
        exp_snapshot_bottom: 4, // Last committed disk layer, wait recovery
    });
}

/// Tests a Geth was running with snapshot enabled. Then restarts without enabling snapshot and
/// after that re-enable the snapshot again. In this case the snapshot should be rebuilt with
/// latest chain head.
#[test]
fn test_gapped_new_snapshot() {
    // Commit: G; Snapshot: G
    // Expected in leveldb G->C1...->C10; head header/fast block/block C10; snapshot disk C10
    gapped_snapshot_test(
        SnapshotTestBasic {
            chain_blocks: 8,
            snapshot_block: 0,
            commit_block: 0,
            exp_canonical_blocks: 10,
            exp_head_header: 10,
            exp_head_fast_block: 10,
            exp_head_block: 10,
            exp_snapshot_bottom: 10, // Rebuilt snapshot from the latest HEAD
        },
        2,
    );
}

/// Tests the Geth was running with snapshot enabled and resetHead is applied. In this case the
/// head is rewound to the target(with state available). After that the chain is restarted and the
/// original disk layer is kept.
#[test]
fn test_set_head_with_new_snapshot() {
    // Commit: G; Snapshot: G; SetHead(4)
    // Expected in leveldb G->C1->C2->C3->C4; head header/fast block/block C4; snapshot disk G
    set_head_snapshot_test(
        SnapshotTestBasic {
            chain_blocks: 8,
            snapshot_block: 0,
            commit_block: 0,
            exp_canonical_blocks: 4,
            exp_head_header: 4,
            exp_head_fast_block: 4,
            exp_head_block: 4,
            exp_snapshot_bottom: 0, // The initial disk layer is built from the genesis
        },
        4,
    );
}

/// Tests the Geth was running with a complete snapshot and then imports a few more new blocks on
/// top without enabling the snapshot. After the restart, crash happens. Check everything is ok
/// after the restart.
#[test]
fn test_recover_snapshot_from_wiping_crash() {
    // Commit: G; Snapshot: G
    // Expected in leveldb G->C1...->C10; head header/fast block/block C10; snapshot disk C10
    wipe_crash_snapshot_test(
        SnapshotTestBasic {
            chain_blocks: 8,
            snapshot_block: 4,
            commit_block: 0,
            exp_canonical_blocks: 10,
            exp_head_header: 10,
            exp_head_fast_block: 10,
            exp_head_block: 10,
            exp_snapshot_bottom: 10,
        },
        2,
    );
}
