//! Port of `eth/fetcher/block_fetcher_test.go`.
//!
//! The Go tests build their chains with `core.GenerateChain` (ethash faker); the fetcher only
//! looks at hashes, numbers, parent links, the transaction/uncle roots and the bodies, so the
//! chains here are synthetic: linked headers with an uncle in every 5th block. (Go also adds a
//! signed transaction to every 3rd block of the genesis chain; blocks with only uncles cover
//! the same "non-empty body" path.)

use super::block_fetcher::*;
use quorum_common::{Address, Hash, EMPTY_ROOT_HASH, U256};
use quorum_types::{calc_uncle_hash, Block, Header, EMPTY_UNCLE_HASH};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn plain_block(number: u64, parent: Hash, seed: u8, uncles: Vec<Header>) -> Arc<Block> {
    let mut a = [0u8; 20];
    a[0] = seed;
    let header = Header {
        parent_hash: parent,
        number: U256::from(number),
        coinbase: Address(a),
        gas_limit: 4_712_388,
        uncle_hash: if uncles.is_empty() { EMPTY_UNCLE_HASH } else { calc_uncle_hash(&uncles) },
        tx_hash: EMPTY_ROOT_HASH,
        receipt_hash: EMPTY_ROOT_HASH,
        ..Default::default()
    };
    Arc::new(Block::new_with_header(&header).with_body(&[], &uncles))
}

fn genesis() -> Arc<Block> {
    plain_block(0, Hash::default(), 0, vec![])
}

fn unknown_block() -> Arc<Block> {
    // Go: `types.NewBlock(&types.Header{GasLimit: params.GenesisGasLimit}, ...)`
    let header = Header { gas_limit: 4_712_388, uncle_hash: EMPTY_UNCLE_HASH, tx_hash: EMPTY_ROOT_HASH, receipt_hash: EMPTY_ROOT_HASH, extra: b"unknown".to_vec(), ..Default::default() };
    Arc::new(Block::new_with_header(&header))
}

/// Go `makeChain`: a chain of n blocks starting at (and excluding) parent; the returned hash
/// chain is ordered head->parent.
fn make_chain(n: usize, seed: u8, parent: &Arc<Block>) -> (Vec<Hash>, HashMap<Hash, Arc<Block>>) {
    let mut blocks = Vec::new();
    let mut prev = parent.clone();
    for i in 0..n {
        // If the block number is a multiple of 5, add a bonus uncle to the block
        let uncles = if i % 5 == 0 {
            vec![Header { parent_hash: prev.hash(), number: U256::from(i.saturating_sub(1) as u64), ..Default::default() }]
        } else {
            vec![]
        };
        let b = plain_block(prev.number_u64() + 1, prev.hash(), seed, uncles);
        prev = b.clone();
        blocks.push(b);
    }
    let mut hashes = vec![Hash::default(); n + 1];
    let last = hashes.len() - 1;
    hashes[last] = parent.hash();
    let mut blockm = HashMap::new();
    blockm.insert(parent.hash(), parent.clone());
    for (i, b) in blocks.iter().enumerate() {
        let idx = hashes.len() - i - 2;
        hashes[idx] = b.hash();
        blockm.insert(b.hash(), b.clone());
    }
    (hashes, blockm)
}

#[derive(Default)]
struct ChainState {
    hashes: Vec<Hash>,
    headers: HashMap<Hash, Arc<Header>>,
    blocks: HashMap<Hash, Arc<Block>>,
    drops: HashMap<String, bool>,
}

struct Tester {
    fetcher: Arc<BlockFetcher>,
    light: bool,
    state: Arc<Mutex<ChainState>>,
    insert_chain_calls: Arc<AtomicU32>,
    imported: mpsc::UnboundedReceiver<()>,
    fetching: mpsc::UnboundedReceiver<Vec<Hash>>,
    completing: mpsc::UnboundedReceiver<Vec<Hash>>,
    announces: Arc<AtomicI64>,
    enqueued: Arc<AtomicI64>,
}

impl Tester {
    fn new(light: bool) -> Tester {
        let g = genesis();
        let mut st = ChainState::default();
        st.hashes = vec![g.hash()];
        st.headers.insert(g.hash(), Arc::new(g.header()));
        st.blocks.insert(g.hash(), g.clone());
        Self::with_state(light, st)
    }

    fn with_state(light: bool, st: ChainState) -> Tester {
        let state = Arc::new(Mutex::new(st));
        let calls = Arc::new(AtomicU32::new(0));
        let (imported_tx, imported) = mpsc::unbounded_channel();
        let (fetching_tx, fetching) = mpsc::unbounded_channel();
        let (completing_tx, completing) = mpsc::unbounded_channel();
        let announces = Arc::new(AtomicI64::new(0));
        let enqueued = Arc::new(AtomicI64::new(0));

        let s = state.clone();
        let get_header: HeaderRetrievalFn = Arc::new(move |h| s.lock().unwrap().headers.get(h).cloned());
        let s = state.clone();
        let get_block: BlockRetrievalFn = Arc::new(move |h| s.lock().unwrap().blocks.get(h).cloned());
        let s = state.clone();
        let chain_height: ChainHeightFn = Arc::new(move || {
            let s = s.lock().unwrap();
            let last = s.hashes.last().unwrap();
            if light {
                s.headers[last].number.as_limbs()[0]
            } else {
                s.blocks[last].number_u64()
            }
        });
        let s = state.clone();
        let insert_headers: HeadersInsertFn = Arc::new(move |headers| {
            let mut s = s.lock().unwrap();
            for (i, header) in headers.iter().enumerate() {
                // Make sure the parent in known
                if !s.headers.contains_key(&header.parent_hash) {
                    return (i, Err("unknown parent".into()));
                }
                // Discard any new blocks if the same height already exists
                let last = *s.hashes.last().unwrap();
                if header.number.as_limbs()[0] <= s.headers[&last].number.as_limbs()[0] {
                    return (i, Ok(()));
                }
                // Otherwise build our current chain
                s.hashes.push(header.hash());
                s.headers.insert(header.hash(), header.clone());
            }
            (0, Ok(()))
        });
        let s = state.clone();
        let c = calls.clone();
        let insert_chain: ChainInsertFn = Arc::new(move |blocks| {
            c.fetch_add(blocks.len() as u32, Ordering::SeqCst);
            let mut s = s.lock().unwrap();
            for (i, block) in blocks.iter().enumerate() {
                // Make sure the parent in known
                if !s.blocks.contains_key(&block.parent_hash()) {
                    return (i, Err("unknown parent".into()));
                }
                // Discard any new blocks if the same height already exists
                let last = *s.hashes.last().unwrap();
                if block.number_u64() <= s.blocks[&last].number_u64() {
                    return (i, Ok(()));
                }
                // Otherwise build our current chain
                s.hashes.push(block.hash());
                s.blocks.insert(block.hash(), block.clone());
            }
            (0, Ok(()))
        });
        let s = state.clone();
        let drop_peer: PeerDropFn = Arc::new(move |peer: &str| {
            s.lock().unwrap().drops.insert(peer.to_string(), true);
        });

        let cb = BlockFetcherCallbacks {
            get_header,
            get_block,
            verify_header: Arc::new(|_| Ok(())),
            broadcast_block: Arc::new(|_, _| {}),
            chain_height,
            insert_headers,
            insert_chain,
            drop_peer,
        };
        let (a, e) = (announces.clone(), enqueued.clone());
        let hooks = BlockFetcherHooks {
            announce_change: Some(Arc::new(move |_, added| {
                a.fetch_add(if added { 1 } else { -1 }, Ordering::SeqCst);
            })),
            queue_change: Some(Arc::new(move |_, added| {
                e.fetch_add(if added { 1 } else { -1 }, Ordering::SeqCst);
            })),
            fetching: Some(Arc::new(move |h| {
                let _ = fetching_tx.send(h.to_vec());
            })),
            completing: Some(Arc::new(move |h| {
                let _ = completing_tx.send(h.to_vec());
            })),
            imported: Some(Arc::new(move |header, block| {
                if light {
                    assert!(header.is_some(), "Fetcher try to import empty header");
                } else {
                    assert!(block.is_some(), "Fetcher try to import empty block");
                }
                let _ = imported_tx.send(());
            })),
        };
        let fetcher = BlockFetcher::new_with_hooks(light, cb, hooks);
        fetcher.start();
        Tester { fetcher, light, state, insert_chain_calls: calls, imported, fetching, completing, announces, enqueued }
    }

    fn get_block(&self, h: &Hash) -> Option<Arc<Block>> {
        self.state.lock().unwrap().blocks.get(h).cloned()
    }

    fn get_header(&self, h: &Hash) -> Option<Arc<Header>> {
        self.state.lock().unwrap().headers.get(h).cloned()
    }

    fn chain_height(&self) -> u64 {
        let s = self.state.lock().unwrap();
        let last = s.hashes.last().unwrap();
        if self.light {
            s.headers[last].number.as_limbs()[0]
        } else {
            s.blocks[last].number_u64()
        }
    }

    fn dropped(&self, peer: &str) -> bool {
        self.state.lock().unwrap().drops.get(peer).copied().unwrap_or(false)
    }

    /// Go `makeHeaderFetcher`: a block header fetcher associated with a simulated peer.
    fn make_header_fetcher(&self, peer: &str, blocks: &HashMap<Hash, Arc<Block>>, drift_back: Duration) -> HeaderRequesterFn {
        let closure = blocks.clone();
        let fetcher = self.fetcher.clone();
        let peer = peer.to_string();
        Arc::new(move |hash| {
            // Gather the blocks to return
            let headers: Vec<Arc<Header>> = closure.get(&hash).map(|b| Arc::new(b.header())).into_iter().collect();
            // Return on a new thread
            let (fetcher, peer) = (fetcher.clone(), peer.clone());
            let time = Instant::now().checked_sub(drift_back).unwrap_or_else(Instant::now);
            tokio::spawn(async move {
                fetcher.filter_headers(&peer, headers, time).await;
            });
            Box::pin(async { Ok(()) })
        })
    }

    /// Go `makeBodyFetcher`: a block body fetcher associated with a simulated peer.
    fn make_body_fetcher(&self, peer: &str, blocks: &HashMap<Hash, Arc<Block>>) -> BodyRequesterFn {
        let closure = blocks.clone();
        let fetcher = self.fetcher.clone();
        let peer = peer.to_string();
        Arc::new(move |hashes| {
            // Gather the block bodies to return
            let mut transactions = Vec::new();
            let mut uncles = Vec::new();
            for hash in &hashes {
                if let Some(block) = closure.get(hash) {
                    transactions.push(block.transactions().to_vec());
                    uncles.push(block.uncles().to_vec());
                }
            }
            let (fetcher, peer) = (fetcher.clone(), peer.clone());
            tokio::spawn(async move {
                fetcher.filter_bodies(&peer, transactions, uncles, Instant::now()).await;
            });
            Box::pin(async { Ok(()) })
        })
    }

    fn notify(&self, peer: &str, hash: Hash, number: u64, ago: Duration, hf: &HeaderRequesterFn, bf: &BodyRequesterFn) {
        let time = Instant::now().checked_sub(ago).unwrap_or_else(Instant::now);
        self.fetcher.notify(peer, hash, number, time, hf.clone(), bf.clone()).unwrap();
    }

    async fn verify_import_event(&mut self, arrive: bool) {
        if arrive {
            tokio::time::timeout(Duration::from_secs(1), self.imported.recv()).await.expect("import timeout");
        } else {
            assert!(tokio::time::timeout(Duration::from_millis(20), self.imported.recv()).await.is_err(), "import invoked");
        }
    }

    async fn verify_import_done(&mut self) {
        assert!(tokio::time::timeout(Duration::from_millis(50), self.imported.recv()).await.is_err(), "extra block imported");
    }

    async fn verify_import_count(&mut self, count: usize) {
        for i in 0..count {
            tokio::time::timeout(Duration::from_secs(1), self.imported.recv()).await.unwrap_or_else(|_| panic!("block {}: import timeout", i + 1));
        }
        self.verify_import_done().await;
    }

    async fn verify_fetching_event(&mut self, arrive: bool) {
        if arrive {
            tokio::time::timeout(Duration::from_secs(1), self.fetching.recv()).await.expect("fetching timeout");
        } else {
            assert!(tokio::time::timeout(Duration::from_millis(10), self.fetching.recv()).await.is_err(), "fetching invoked");
        }
    }

    async fn verify_completing_event(&mut self, arrive: bool) {
        if arrive {
            tokio::time::timeout(Duration::from_secs(1), self.completing.recv()).await.expect("completing timeout");
        } else {
            assert!(tokio::time::timeout(Duration::from_millis(10), self.completing.recv()).await.is_err(), "completing invoked");
        }
    }

    fn verify_chain_height(&self, height: u64) {
        assert_eq!(self.chain_height(), height, "chain height mismatch");
    }
}

/// A one-shot announce-time offset: `time.Now().Add(-arriveTimeout)`.
const ARRIVED: Duration = ARRIVE_TIMEOUT;

// Tests that a fetcher accepts block/header announcements and initiates retrievals for them,
// successfully importing into the local chain.
async fn sequential_announcements(light: bool) {
    // Create a chain of blocks to import
    let target_blocks = 4 * HASH_LIMIT;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());

    let mut tester = Tester::new(light);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Iteratively announce blocks until all are imported
    for i in (0..=hashes.len() - 2).rev() {
        tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &hf, &bf);
        tester.verify_import_event(true).await;
    }
    tester.verify_import_done().await;
    tester.verify_chain_height((hashes.len() - 1) as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn full_sequential_announcements() {
    sequential_announcements(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_sequential_announcements() {
    sequential_announcements(true).await
}

// Tests that if blocks are announced by multiple peers (or even the same buggy peer), they
// will only get downloaded at most once.
async fn concurrent_announcements(light: bool) {
    // Create a chain of blocks to import
    let target_blocks = 4 * HASH_LIMIT;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());

    // Assemble a tester with a built in counter for the requests
    let mut tester = Tester::new(light);
    let first_hf = tester.make_header_fetcher("first", &blocks, GATHER_SLACK);
    let first_bf = tester.make_body_fetcher("first", &blocks);
    let second_hf = tester.make_header_fetcher("second", &blocks, GATHER_SLACK);
    let second_bf = tester.make_body_fetcher("second", &blocks);

    let counter = Arc::new(AtomicU32::new(0));
    let wrap = |hf: HeaderRequesterFn| -> HeaderRequesterFn {
        let c = counter.clone();
        Arc::new(move |h| {
            c.fetch_add(1, Ordering::SeqCst);
            hf(h)
        })
    };
    let first_wrap = wrap(first_hf);
    let second_wrap = wrap(second_hf);
    // Iteratively announce blocks until all are imported
    for i in (0..=hashes.len() - 2).rev() {
        let n = (hashes.len() - i - 1) as u64;
        tester.notify("first", hashes[i], n, ARRIVED, &first_wrap, &first_bf);
        tester.notify("second", hashes[i], n, ARRIVED.saturating_sub(Duration::from_millis(1)), &second_wrap, &second_bf);
        tester.notify("second", hashes[i], n, ARRIVED + Duration::from_millis(1), &second_wrap, &second_bf);
        tester.verify_import_event(true).await;
    }
    tester.verify_import_done().await;

    // Make sure no blocks were retrieved twice
    assert_eq!(counter.load(Ordering::SeqCst) as usize, target_blocks, "retrieval count mismatch");
    tester.verify_chain_height((hashes.len() - 1) as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn full_concurrent_announcements() {
    concurrent_announcements(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_concurrent_announcements() {
    concurrent_announcements(true).await
}

// Tests that announcements arriving while a previous is being fetched still results in a
// valid import.
async fn overlapping_announcements(light: bool) {
    // Create a chain of blocks to import
    let target_blocks = 4 * HASH_LIMIT;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());

    let mut tester = Tester::new(light);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Iteratively announce blocks, but overlap them continuously
    let overlap = 16;
    let mut credit = overlap;
    for i in (0..=hashes.len() - 2).rev() {
        tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &hf, &bf);
        if credit > 0 {
            // Go pre-fills the imported channel with `overlap` entries
            credit -= 1;
            continue;
        }
        tester.verify_import_event(true).await;
    }
    // Wait for all the imports to complete and check count
    tester.verify_import_count(overlap).await;
    tester.verify_chain_height((hashes.len() - 1) as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn full_overlapping_announcements() {
    overlapping_announcements(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_overlapping_announcements() {
    overlapping_announcements(true).await
}

// Tests that announces already being retrieved will not be duplicated.
async fn pending_deduplication(light: bool) {
    // Create a hash and corresponding block
    let (hashes, blocks) = make_chain(1, 0, &genesis());

    // Assemble a tester with a built in counter and delayed fetcher
    let tester = Tester::new(light);
    let hf = tester.make_header_fetcher("repeater", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("repeater", &blocks);

    let delay = Duration::from_millis(50);
    let counter = Arc::new(AtomicU32::new(0));
    let c = counter.clone();
    let header_wrapper: HeaderRequesterFn = Arc::new(move |hash| {
        c.fetch_add(1, Ordering::SeqCst);

        // Simulate a long running fetch
        let hf = hf.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = hf(hash).await;
        });
        Box::pin(async { Ok(()) })
    });
    let non_exist = |t: &Tester| if light { t.get_header(&hashes[0]).is_none() } else { t.get_block(&hashes[0]).is_none() };
    // Announce the same block many times until it's fetched (wait for any pending ops)
    while non_exist(&tester) {
        tester.notify("repeater", hashes[0], 1, ARRIVED, &header_wrapper, &bf);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    tokio::time::sleep(delay).await;

    // Check that all blocks were imported and none fetched twice
    assert_eq!(counter.load(Ordering::SeqCst), 1, "retrieval count mismatch");
    tester.verify_chain_height(1);
}

#[tokio::test(flavor = "multi_thread")]
async fn full_pending_deduplication() {
    pending_deduplication(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_pending_deduplication() {
    pending_deduplication(true).await
}

// Tests that announcements retrieved in a random order are cached and eventually imported when
// all the gaps are filled in.
async fn random_arrival_import(light: bool) {
    // Create a chain of blocks to import, and choose one to delay
    let target_blocks = MAX_QUEUE_DIST as usize;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());
    let skip = target_blocks / 2;

    let mut tester = Tester::new(light);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Iteratively announce blocks, skipping one entry
    for i in (0..hashes.len()).rev() {
        if i != skip {
            tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &hf, &bf);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    // Finally announce the skipped entry and check full import
    tester.notify("valid", hashes[skip], (hashes.len() - skip - 1) as u64, ARRIVED, &hf, &bf);
    tester.verify_import_count(hashes.len() - 1).await;
    tester.verify_chain_height((hashes.len() - 1) as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn full_random_arrival_import() {
    random_arrival_import(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_random_arrival_import() {
    random_arrival_import(true).await
}

// Tests that direct block enqueues (due to block propagation vs. hash announce) are correctly
// schedule, filling and import queue gaps.
#[tokio::test(flavor = "multi_thread")]
async fn queue_gap_fill() {
    // Create a chain of blocks to import, and choose one to not announce at all
    let target_blocks = MAX_QUEUE_DIST as usize;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());
    let skip = target_blocks / 2;

    let mut tester = Tester::new(false);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Iteratively announce blocks, skipping one entry
    for i in (0..hashes.len()).rev() {
        if i != skip {
            tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &hf, &bf);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    // Fill the missing block directly as if propagated
    tester.fetcher.enqueue("valid", blocks[&hashes[skip]].clone()).unwrap();
    tester.verify_import_count(hashes.len() - 1).await;
    tester.verify_chain_height((hashes.len() - 1) as u64);
}

// Tests that blocks arriving from various sources (multiple propagations, hash announces, etc)
// do not get scheduled for import multiple times.
#[tokio::test(flavor = "multi_thread")]
async fn import_deduplication() {
    // Create two blocks to import (one for duplication, the other for stalling)
    let (hashes, blocks) = make_chain(2, 0, &genesis());

    // Create the tester (its insert_chain counts the imported blocks)
    let mut tester = Tester::new(false);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Announce the duplicating block, wait for retrieval, and also propagate directly
    tester.notify("valid", hashes[0], 1, ARRIVED, &hf, &bf);
    tester.fetching.recv().await.unwrap();

    tester.fetcher.enqueue("valid", blocks[&hashes[0]].clone()).unwrap();
    tester.fetcher.enqueue("valid", blocks[&hashes[0]].clone()).unwrap();
    tester.fetcher.enqueue("valid", blocks[&hashes[0]].clone()).unwrap();

    // Fill the missing block directly as if propagated, and check import uniqueness
    tester.fetcher.enqueue("valid", blocks[&hashes[1]].clone()).unwrap();
    tester.verify_import_count(2).await;

    assert_eq!(tester.insert_chain_calls.load(Ordering::SeqCst), 2, "import invocation count mismatch");
}

fn middle_state(blocks: &HashMap<Hash, Arc<Block>>, head: Hash) -> ChainState {
    let mut st = ChainState::default();
    st.hashes = vec![head];
    st.headers.insert(head, Arc::new(blocks[&head].header()));
    st.blocks.insert(head, blocks[&head].clone());
    st
}

// Tests that blocks with numbers much lower or higher than out current head get discarded to
// prevent wasting resources on useless blocks from faulty peers.
#[tokio::test(flavor = "multi_thread")]
async fn distant_propagation_discarding() {
    // Create a long chain to import and define the discard boundaries
    let (hashes, blocks) = make_chain(3 * MAX_QUEUE_DIST as usize, 0, &genesis());
    let head = hashes[hashes.len() / 2];

    let low = hashes.len() / 2 + MAX_UNCLE_DIST as usize + 1;
    let high = hashes.len() / 2 - MAX_QUEUE_DIST as usize - 1;

    // Create a tester and simulate a head block being the middle of the above chain
    let tester = Tester::with_state(false, middle_state(&blocks, head));

    // Ensure that a block with a lower number than the threshold is discarded
    tester.fetcher.enqueue("lower", blocks[&hashes[low]].clone()).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(tester.enqueued.load(Ordering::SeqCst), 0, "fetcher queued stale block");
    // Ensure that a block with a higher number than the threshold is discarded
    tester.fetcher.enqueue("higher", blocks[&hashes[high]].clone()).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(tester.enqueued.load(Ordering::SeqCst), 0, "fetcher queued future block");
}

// Tests that announcements with numbers much lower or higher than out current head get
// discarded to prevent wasting resources on useless blocks from faulty peers.
async fn distant_announcement_discarding(light: bool) {
    // Create a long chain to import and define the discard boundaries
    let (hashes, blocks) = make_chain(3 * MAX_QUEUE_DIST as usize, 0, &genesis());
    let head = hashes[hashes.len() / 2];

    let low = hashes.len() / 2 + MAX_UNCLE_DIST as usize + 1;
    let high = hashes.len() / 2 - MAX_QUEUE_DIST as usize - 1;

    // Create a tester and simulate a head block being the middle of the above chain
    let mut tester = Tester::with_state(light, middle_state(&blocks, head));

    let hf = tester.make_header_fetcher("lower", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("lower", &blocks);

    // Ensure that a block with a lower number than the threshold is discarded
    tester.notify("lower", hashes[low], blocks[&hashes[low]].number_u64(), ARRIVED, &hf, &bf);
    tester.verify_fetching_event(false).await;
    // Ensure that a block with a higher number than the threshold is discarded
    tester.notify("higher", hashes[high], blocks[&hashes[high]].number_u64(), ARRIVED, &hf, &bf);
    tester.verify_fetching_event(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn full_distant_announcement_discarding() {
    distant_announcement_discarding(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_distant_announcement_discarding() {
    distant_announcement_discarding(true).await
}

// Tests that peers announcing blocks with invalid numbers (i.e. not matching the headers
// provided afterwards) get dropped as malicious.
async fn invalid_number_announcement(light: bool) {
    // Create a single block to import and check numbers against
    let (hashes, blocks) = make_chain(1, 0, &genesis());

    let mut tester = Tester::new(light);
    let bad_hf = tester.make_header_fetcher("bad", &blocks, GATHER_SLACK);
    let bad_bf = tester.make_body_fetcher("bad", &blocks);

    // Announce a block with a bad number, check for immediate drop
    tester.notify("bad", hashes[0], 2, ARRIVED, &bad_hf, &bad_bf);
    tester.verify_import_event(false).await;
    assert!(tester.dropped("bad"), "peer with invalid numbered announcement not dropped");

    let good_hf = tester.make_header_fetcher("good", &blocks, GATHER_SLACK);
    let good_bf = tester.make_body_fetcher("good", &blocks);
    // Make sure a good announcement passes without a drop
    tester.notify("good", hashes[0], 1, ARRIVED, &good_hf, &good_bf);
    tester.verify_import_event(true).await;
    assert!(!tester.dropped("good"), "peer with valid numbered announcement dropped");
    tester.verify_import_done().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn full_invalid_number_announcement() {
    invalid_number_announcement(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn light_invalid_number_announcement() {
    invalid_number_announcement(true).await
}

// Tests that if a block is empty (i.e. header only), no body request should be made, and
// instead the header should be assembled into a whole block in itself.
#[tokio::test(flavor = "multi_thread")]
async fn empty_block_short_circuit() {
    // Create a chain of blocks to import
    let (hashes, blocks) = make_chain(32, 0, &genesis());

    let mut tester = Tester::new(false);
    let hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let bf = tester.make_body_fetcher("valid", &blocks);

    // Iteratively announce blocks until all are imported
    let mut with_body = 0;
    for i in (0..=hashes.len() - 2).rev() {
        tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &hf, &bf);

        // All announces should fetch the header
        tester.verify_fetching_event(true).await;

        // Only blocks with data contents should request bodies
        let b = &blocks[&hashes[i]];
        let has_body = !b.transactions().is_empty() || !b.uncles().is_empty();
        with_body += has_body as usize;
        tester.verify_completing_event(has_body).await;

        // Irrelevant of the construct, import should succeed
        tester.verify_import_event(true).await;
    }
    assert!(with_body > 0 && with_body < 32, "the chain must mix empty and non-empty blocks");
    tester.verify_import_done().await;
}

// Tests that a peer is unable to use unbounded memory with sending infinite block
// announcements to a node, but that even in the face of such an attack, the fetcher remains
// operational.
#[tokio::test(flavor = "multi_thread")]
async fn hash_memory_exhaustion_attack() {
    // Create a tester with instrumented import hooks
    let mut tester = Tester::new(false);

    // Create a valid chain and an infinite junk chain
    let target_blocks = HASH_LIMIT + 2 * MAX_QUEUE_DIST as usize;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());
    let valid_hf = tester.make_header_fetcher("valid", &blocks, GATHER_SLACK);
    let valid_bf = tester.make_body_fetcher("valid", &blocks);

    let (attack, _) = make_chain(target_blocks, 0, &unknown_block());
    let attacker_hf = tester.make_header_fetcher("attacker", &HashMap::new(), GATHER_SLACK);
    let attacker_bf = tester.make_body_fetcher("attacker", &HashMap::new());

    // Feed the tester a huge hashset from the attacker, and a limited from the valid peer
    for i in 0..attack.len() {
        if i < MAX_QUEUE_DIST as usize {
            tester.notify("valid", hashes[hashes.len() - 2 - i], (i + 1) as u64, Duration::ZERO, &valid_hf, &valid_bf);
        }
        // number 1: don't distance drop
        tester.notify("attacker", attack[i], 1, Duration::ZERO, &attacker_hf, &attacker_bf);
    }
    // The notifications are processed asynchronously: wait for the loop to catch up.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let want = (HASH_LIMIT + MAX_QUEUE_DIST as usize) as i64;
    // (Go's hook is only incremented on the first announce of a hash.)
    assert_eq!(tester.announces.load(Ordering::SeqCst), want, "queued announce count mismatch");

    // Wait for fetches to complete
    tester.verify_import_count(MAX_QUEUE_DIST as usize).await;

    // Feed the remaining valid hashes to ensure DOS protection state remains clean
    for i in (0..=hashes.len() - MAX_QUEUE_DIST as usize - 2).rev() {
        tester.notify("valid", hashes[i], (hashes.len() - i - 1) as u64, ARRIVED, &valid_hf, &valid_bf);
        tester.verify_import_event(true).await;
    }
    tester.verify_import_done().await;
}

// Tests that blocks sent to the fetcher (either through propagation or via hash announces and
// retrievals) don't pile up indefinitely, exhausting available system memory.
#[tokio::test(flavor = "multi_thread")]
async fn block_memory_exhaustion_attack() {
    // Create a tester with instrumented import hooks
    let mut tester = Tester::new(false);

    // Create a valid chain and a batch of dangling (but in range) blocks
    let target_blocks = HASH_LIMIT + 2 * MAX_QUEUE_DIST as usize;
    let (hashes, blocks) = make_chain(target_blocks, 0, &genesis());
    let mut attack: HashMap<Hash, Arc<Block>> = HashMap::new();
    let mut i = 0u8;
    while attack.len() < BLOCK_LIMIT + 2 * MAX_QUEUE_DIST as usize {
        let (hashes, blocks) = make_chain(MAX_QUEUE_DIST as usize - 1, i, &unknown_block());
        for hash in &hashes[..MAX_QUEUE_DIST as usize - 2] {
            attack.insert(*hash, blocks[hash].clone());
        }
        i += 1;
    }
    // Try to feed all the attacker blocks make sure only a limited batch is accepted
    for block in attack.values() {
        tester.fetcher.enqueue("attacker", block.clone()).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(tester.enqueued.load(Ordering::SeqCst), BLOCK_LIMIT as i64, "queued block count mismatch");

    // Queue up a batch of valid blocks, and check that a new peer is allowed to do so
    for i in 0..MAX_QUEUE_DIST as usize - 1 {
        tester.fetcher.enqueue("valid", blocks[&hashes[hashes.len() - 3 - i]].clone()).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(tester.enqueued.load(Ordering::SeqCst), (BLOCK_LIMIT + MAX_QUEUE_DIST as usize - 1) as i64, "queued block count mismatch");

    // Insert the missing piece (and sanity check the import)
    tester.fetcher.enqueue("valid", blocks[&hashes[hashes.len() - 2]].clone()).unwrap();
    tester.verify_import_count(MAX_QUEUE_DIST as usize).await;

    // Insert the remaining blocks in chunks to ensure clean DOS protection
    for i in MAX_QUEUE_DIST as usize..hashes.len() - 1 {
        tester.fetcher.enqueue("valid", blocks[&hashes[hashes.len() - 2 - i]].clone()).unwrap();
        tester.verify_import_event(true).await;
    }
    tester.verify_import_done().await;
}
