//! Port of Go's `eth/sync_test.go`: fast sync is disabled after a successful sync cycle. Both
//! handlers run in-process, connected through a message pipe; the empty one fast syncs the
//! chain of the full one (headers, bodies, receipts, the pivot state via `GetNodeData`).

mod common;

use common::test_handler::*;
use quorum_eth::downloader::SyncMode;
use quorum_eth::protocols::eth::{ETH65, ETH66};
use std::time::Duration;

async fn fast_sync_disabling(version: u32) {
    // Create an empty handler and ensure it's in fast sync mode
    let empty = TestHandler::new();
    assert!(empty.handler.fast_sync_enabled(), "fast sync disabled on pristine blockchain");

    // Create a full handler and ensure fast sync ends up disabled
    let full = TestHandler::with_blocks(1024);
    assert!(!full.handler.fast_sync_enabled(), "fast sync not disabled on non-empty blockchain");

    // Sync up the two handlers
    let pair = PeerPair::new(version, 1, 2, empty.txpool.clone(), full.txpool.clone());
    empty.run_peer(pair.a.clone());
    full.run_peer(pair.b.clone());

    // Wait a bit for the above handlers to start
    assert!(wait_until(Duration::from_secs(5), || empty.handler.peers.len() == 1 && full.handler.peers.len() == 1).await, "peers did not register");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Check that fast sync was disabled
    tokio::time::timeout(Duration::from_secs(60), empty.handler.sync_with_best_peer(SyncMode::FAST_SYNC))
        .await
        .expect("sync timed out")
        .unwrap_or_else(|e| panic!("sync failed: {e}"));
    assert!(!empty.handler.fast_sync_enabled(), "fast sync not disabled after successful synchronisation");

    // the state came through the state sync (GetNodeData), not through block execution
    let progress = empty.handler.downloader.progress();
    assert!(progress.pulled_states > 0, "no state entries were downloaded: {progress:?}");

    // and the whole chain, with its state, arrived
    let (a, b) = (empty.chain().current_block(), full.chain().current_block());
    assert_eq!(a.hash(), b.hash(), "head differs after the sync");
    assert_eq!(a.number_u64(), 1024);
    assert!(empty.chain().has_state(&a.root()), "no state at the head after the sync");
    for n in [1u64, 500, 960, 1000, 1024] {
        let (x, y) = (empty.chain().get_block_by_number(n).unwrap(), full.chain().get_block_by_number(n).unwrap());
        assert_eq!(x.hash(), y.hash());
        assert_eq!(empty.chain().get_receipts_by_hash(&x.hash()).map(|r| r.len()), full.chain().get_receipts_by_hash(&y.hash()).map(|r| r.len()), "receipts of block {n}");
    }
    pair.close();
    empty.close().await;
    full.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_sync_disabling65() {
    fast_sync_disabling(ETH65).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_sync_disabling66() {
    fast_sync_disabling(ETH66).await
}
