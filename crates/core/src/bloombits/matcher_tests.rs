//! Port of `core/bloombits/matcher_test.go`.

use super::*;
use crate::bloombits::generator_tests::rand_u64;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{channel, sync_channel, Receiver};

const TEST_SECTION_SIZE: u64 = 4096;

fn key(b: &[u8]) -> Option<Vec<u8>> {
    Some(b.to_vec())
}

fn addr(first: u8) -> Vec<u8> {
    let mut a = vec![0u8; 20];
    a[0] = first;
    a
}

fn hash(first: u8) -> Vec<u8> {
    let mut a = vec![0u8; 32];
    a[0] = first;
    a
}

/// Tests that wildcard filter rules (nil) can be specified and are handled well.
#[test]
fn test_matcher_wildcards() {
    let matcher = Matcher::new(
        TEST_SECTION_SIZE,
        &[
            vec![key(&addr(0)), key(&addr(1))], // Default address is not a wildcard
            vec![key(&hash(0)), key(&hash(1))], // Default hash is not a wildcard
            vec![key(&hash(1))],                // Plain rule, sanity check
            vec![key(&hash(1)), None],          // Wildcard suffix, drop rule
            vec![None, key(&hash(1))],          // Wildcard prefix, drop rule
            vec![None, None],                   // Wildcard combo, drop rule
            vec![],                             // Inited wildcard rule, drop rule
        ],
    );
    assert_eq!(matcher.filters.len(), 3, "filter system size mismatch");
    assert_eq!(matcher.filters[0].len(), 2, "address clause size mismatch");
    assert_eq!(matcher.filters[1].len(), 2, "combo topic clause size mismatch");
    assert_eq!(matcher.filters[2].len(), 1, "singletone topic clause size mismatch");
}

type Filter = Vec<Vec<BloomIndexes>>;

/// Tests the matcher pipeline on a single continuous workflow without interrupts.
#[test]
fn test_matcher_continuous() {
    test_matcher_diff_batches(&vec![vec![[10, 20, 30]]], 0, 100000, false, 75);
    test_matcher_diff_batches(&vec![vec![[32, 3125, 100]], vec![[40, 50, 10]]], 0, 100000, false, 81);
    test_matcher_diff_batches(&vec![vec![[4, 8, 11], [7, 8, 17]], vec![[9, 9, 12], [15, 20, 13]], vec![[18, 15, 15], [12, 10, 4]]], 0, 10000, false, 36);
}

/// Tests the matcher pipeline on a constantly interrupted and resumed work pattern with the aim
/// of ensuring data items are requested only once.
#[test]
fn test_matcher_intermittent() {
    test_matcher_diff_batches(&vec![vec![[10, 20, 30]]], 0, 100000, true, 75);
    test_matcher_diff_batches(&vec![vec![[32, 3125, 100]], vec![[40, 50, 10]]], 0, 100000, true, 81);
    test_matcher_diff_batches(&vec![vec![[4, 8, 11], [7, 8, 17]], vec![[9, 9, 12], [15, 20, 13]], vec![[18, 15, 15], [12, 10, 4]]], 0, 10000, true, 36);
}

/// Tests the matcher pipeline on random input to hopefully catch anomalies.
#[test]
fn test_matcher_random() {
    for _ in 0..10 {
        test_matcher_both_modes(&make_random_indexes(&[1], 50), 0, 10000, 0);
        test_matcher_both_modes(&make_random_indexes(&[3], 50), 0, 10000, 0);
        test_matcher_both_modes(&make_random_indexes(&[2, 2, 2], 20), 0, 10000, 0);
        test_matcher_both_modes(&make_random_indexes(&[5, 5, 5], 50), 0, 10000, 0);
        test_matcher_both_modes(&make_random_indexes(&[4, 4, 4], 20), 0, 10000, 0);
    }
}

/// Tests that the matcher can properly find matches if the starting block is shifter from a
/// multiple of 8. This is needed to cover an optimisation with bitset matching
/// https://github.com/ethereum/go-ethereum/issues/15309.
#[test]
fn test_matcher_shifted() {
    // Block 0 always matches in the tests, skip ahead of first 8 blocks with the start to get a
    // potential zero byte in the matcher bitset.

    // To keep the second bitset byte zero, the filter must only match for the first time in
    // block 16, so doing an all-16 bit filter should suffice.

    // To keep the starting block non divisible by 8, block number 9 is the first that would
    // introduce a shift and not match block 0.
    test_matcher_both_modes(&vec![vec![[16, 16, 16]]], 9, 64, 0);
}

/// Tests that matching on everything doesn't crash (special case internally).
#[test]
fn test_wildcard_matcher() {
    test_matcher_both_modes(&vec![], 0, 10000, 0);
}

/// makeRandomIndexes generates a random filter system, composed on multiple filter criteria,
/// each having one bloom list component for the address and arbitrarily many topic bloom list
/// components.
fn make_random_indexes(lengths: &[usize], max: u64) -> Filter {
    lengths
        .iter()
        .map(|&topics| {
            (0..topics)
                .map(|_| {
                    let mut idx = [0usize; 3];
                    for k in idx.iter_mut() {
                        *k = (rand_u64() % (max - 1) + 2) as usize;
                    }
                    idx
                })
                .collect()
        })
        .collect()
}

/// testMatcherDiffBatches runs the given matches test in single-delivery and also in batches
/// delivery mode, verifying that all kinds of deliveries are handled correctly withn.
fn test_matcher_diff_batches(filter: &Filter, start: u64, blocks: u64, intermittent: bool, retrievals: u32) {
    let singleton = test_matcher(filter, start, blocks, intermittent, retrievals, 1);
    let batched = test_matcher(filter, start, blocks, intermittent, retrievals, 16);
    assert_eq!(singleton, batched, "filter = {filter:?} blocks = {blocks} intermittent = {intermittent}: request count mismatch, {singleton} in signleton vs. {batched} in batched mode");
}

/// testMatcherBothModes runs the given matcher test in both continuous as well as in
/// intermittent mode, verifying that the request counts match each other.
fn test_matcher_both_modes(filter: &Filter, start: u64, blocks: u64, retrievals: u32) {
    let continuous = test_matcher(filter, start, blocks, false, retrievals, 16);
    let intermittent = test_matcher(filter, start, blocks, true, retrievals, 16);
    assert_eq!(continuous, intermittent, "filter = {filter:?} blocks = {blocks}: request count mismatch, {continuous} in continuous vs. {intermittent} in intermittent mode");
}

/// testMatcher is a generic tester to run the given matcher test and return the number of
/// requests made for cross validation between different modes.
fn test_matcher(filter: &Filter, start: u64, blocks: u64, intermittent: bool, retrievals: u32, max_req_count: usize) -> u32 {
    // Create a new matcher an simulate our explicit random bitsets
    let matcher = Matcher::new(TEST_SECTION_SIZE, &[]);
    let matcher = Arc::new(Matcher {
        section_size: matcher.section_size,
        filters: filter.clone(),
        state: Mutex::new(State::default()),
        cv: Condvar::new(),
        running: AtomicBool::new(false),
    });
    // Track the number of retrieval requests made
    let requested = Arc::new(AtomicU32::new(0));

    // Start the matching session for the filter and the retriever goroutines
    let mut quit = Arc::new(AtomicBool::new(false));
    let (mut tx, mut matches) = sync_channel::<u64>(16);

    let mut session = matcher.start(None, start, blocks - 1, tx, 16).expect("failed to stat matcher session");
    start_retrievers(&session, &quit, &requested, max_req_count);

    // Iterate over all the blocks and verify that the pipeline produces the correct matches
    for i in start..blocks {
        if exp_match3(filter, i) {
            let m = match matches.recv() {
                Ok(m) => m,
                Err(_) => panic!("filter = {filter:?}  blocks = {blocks}  intermittent = {intermittent}: expected #{i}, results channel closed"),
            };
            assert_eq!(m, i, "filter = {filter:?}  blocks = {blocks}  intermittent = {intermittent}: expected #{i}, got #{m}");
            // If we're testing intermittent mode, abort and restart the pipeline
            if intermittent {
                session.close();
                quit.store(true, Ordering::SeqCst);

                quit = Arc::new(AtomicBool::new(false));
                (tx, matches) = sync_channel::<u64>(16);

                session = matcher.start(None, i + 1, blocks - 1, tx, 16).expect("failed to stat matcher session");
                start_retrievers(&session, &quit, &requested, max_req_count);
            }
        }
    }
    // Ensure the result channel is torn down after the last block
    if let Ok(m) = matches.recv() {
        panic!("filter = {filter:?}  blocks = {blocks}  intermittent = {intermittent}: expected closed channel, got #{m}");
    }
    // Clean up the session and ensure we match the expected retrieval count
    session.close();
    quit.store(true, Ordering::SeqCst);

    let requested = requested.load(Ordering::SeqCst);
    assert!(retrievals == 0 || requested == retrievals, "filter = {filter:?}  blocks = {blocks}  intermittent = {intermittent}: request count mismatch, have #{requested}, want #{retrievals}");
    requested
}

/// startRetrievers starts a batch of threads listening for section requests and serving them.
fn start_retrievers(session: &Arc<MatcherSession>, quit: &Arc<AtomicBool>, retrievals: &Arc<AtomicU32>, batch: usize) {
    let (mux, requests) = channel::<(Retrieval, Sender<Retrieval>)>();
    let requests: Arc<Mutex<Receiver<(Retrieval, Sender<Retrieval>)>>> = Arc::new(Mutex::new(requests));

    for _ in 0..10 {
        // Start a multiplexer to test multiple threaded execution
        let (s, m) = (session.clone(), mux.clone());
        std::thread::spawn(move || s.multiplex(batch, Duration::from_micros(100), &m));

        // Start a services to match the above multiplexer
        let (quit, requests, retrievals) = (quit.clone(), requests.clone(), retrievals.clone());
        std::thread::spawn(move || loop {
            // Wait for a service request or a shutdown
            if quit.load(Ordering::SeqCst) {
                return;
            }
            let got = requests.lock().unwrap().recv_timeout(Duration::from_millis(1));
            if let Ok((mut task, reply)) = got {
                task.bitsets = vec![Vec::new(); task.sections.len()];
                for (i, section) in task.sections.clone().into_iter().enumerate() {
                    if rand_u64() >> 11 & 3 != 0 {
                        // Handle occasional missing deliveries
                        task.bitsets[i] = generate_bitset(task.bit, section);
                        retrievals.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let _ = reply.send(task);
            }
        });
    }
}

/// generateBitset generates the rotated bitset for the given bloom bit and section numbers.
fn generate_bitset(bit: usize, section: u64) -> Vec<u8> {
    let mut bitset = vec![0u8; (TEST_SECTION_SIZE / 8) as usize];
    for i in 0..bitset.len() {
        for b in 0..8 {
            let block_idx = section * TEST_SECTION_SIZE + (i * 8 + b) as u64;
            bitset[i] = bitset[i].wrapping_add(bitset[i]);
            if block_idx % bit as u64 == 0 {
                bitset[i] += 1;
            }
        }
    }
    bitset
}

fn exp_match1(filter: &BloomIndexes, i: u64) -> bool {
    filter.iter().all(|&ii| i % ii as u64 == 0)
}

fn exp_match2(filter: &[BloomIndexes], i: u64) -> bool {
    filter.iter().any(|ii| exp_match1(ii, i))
}

fn exp_match3(filter: &Filter, i: u64) -> bool {
    filter.iter().all(|ii| exp_match2(ii, i))
}
