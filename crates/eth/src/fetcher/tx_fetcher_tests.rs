//! Port of `eth/fetcher/tx_fetcher_test.go`.
//!
//! Go drives the fetcher with a simulated clock (`mclock.Simulated`); here tokio's paused
//! clock plays that role (`advance`), and Go's deterministic `rand.New(rand.NewSource(0x3a29))`
//! is reproduced bit for bit by [`super::gorand::GoRand`], since several expectations
//! ("Depends on deterministic test randomizer") depend on its sequence.

use super::gorand::GoRand;
use super::tx_fetcher::*;
use quorum_common::{Address, Hash, U256};
use quorum_core::error::Error as CoreError;
use quorum_types::Transaction;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;

fn test_txs() -> &'static Vec<Arc<Transaction>> {
    static T: OnceLock<Vec<Arc<Transaction>>> = OnceLock::new();
    T.get_or_init(|| {
        let mk = |nonce: u64, b: u8| {
            let mut a = [0u8; 20];
            a[0] = b;
            Arc::new(Transaction::new_transaction(nonce, Address(a), U256::ZERO, 0, U256::ZERO, vec![]))
        };
        vec![mk(5577006791947779410, 0x0f), mk(15352856648520921629, 0xbb), mk(3916589616287113937, 0x86), mk(9828766684487745566, 0xac)]
    })
}

fn tx_hashes() -> Vec<Hash> {
    test_txs().iter().map(|t| t.hash()).collect()
}

/// `common.Hash{b}`
fn h(b: u8) -> Hash {
    let mut x = [0u8; 32];
    x[0] = b;
    Hash(x)
}

/// `common.Hash{a, byte(i / 256), byte(i % 256)}`
fn h3(a: u8, i: usize) -> Hash {
    let mut x = [0u8; 32];
    x[0] = a;
    x[1] = (i / 256) as u8;
    x[2] = (i % 256) as u8;
    Hash(x)
}

type Map = Vec<(&'static str, Vec<Hash>)>;

enum Step {
    Notify(&'static str, Vec<Hash>),
    Enqueue(&'static str, Vec<Arc<Transaction>>, bool),
    Wait(Duration, bool),
    Drop(&'static str),
    /// `proceed <- struct{}{}`: lets a blocked fetch request return its failure
    Proceed,
    Waiting(Map),
    Scheduled { tracking: Map, fetching: Map, dangling: Map },
    Underpriced(usize),
}

fn sched(tracking: Map, fetching: Map) -> Step {
    Step::Scheduled { tracking, fetching, dangling: vec![] }
}

fn none() -> Step {
    Step::Scheduled { tracking: vec![], fetching: vec![], dangling: vec![] }
}

#[derive(Clone, Copy)]
enum Init {
    /// `nil` addTxs, fetchTxs returning nil
    Plain,
    /// addTxs accepting everything
    Accepting,
    /// fetchTxs blocking until `proceed`, then failing; addTxs accepting everything
    Failing { accepting: bool },
    /// addTxs rejecting everything as underpriced (alternating Underpriced/ReplaceUnderpriced if `alternate`)
    Underpriced { alternate: bool },
}

fn contains(slice: &[Hash], hash: &Hash) -> bool {
    slice.contains(hash)
}

fn set(v: &[Hash]) -> HashSet<Hash> {
    v.iter().copied().collect()
}

async fn run(init: Init, steps: Vec<Step>) {
    run_with(init, None, steps).await
}

async fn run_with(init: Init, fetch_timeout: Option<Duration>, steps: Vec<Step>) {
    let (proceed_tx, proceed_rx) = mpsc::unbounded_channel::<()>();
    let proceed_rx = Arc::new(tokio::sync::Mutex::new(proceed_rx));
    let add_txs: AddTxsFn = match init {
        Init::Plain => Arc::new(|_| panic!("addTxs is nil in this scenario")),
        Init::Accepting | Init::Failing { accepting: true } => Arc::new(|txs| txs.iter().map(|_| Ok(())).collect()),
        Init::Failing { accepting: false } => Arc::new(|_| panic!("addTxs is nil in this scenario")),
        Init::Underpriced { alternate } => Arc::new(move |txs| {
            (0..txs.len()).map(|i| Err(if !alternate || i % 2 == 0 { CoreError::Underpriced } else { CoreError::ReplaceUnderpriced })).collect()
        }),
    };
    let failing = matches!(init, Init::Failing { .. });
    let fetch_txs: FetchTxsFn = Arc::new(move |_, _| {
        let rx = proceed_rx.clone();
        Box::pin(async move {
            if failing {
                rx.lock().await.recv().await;
                return Err("peer disconnected".to_string());
            }
            Ok(())
        })
    });
    let fetcher = TxFetcher::new(Arc::new(|_| false), add_txs, fetch_txs);
    let (step_tx, mut wait) = mpsc::unbounded_channel();
    let mut rng = GoRand::new(0x3a29);
    fetcher.set_test_hooks(step_tx, Box::new(move |n| rng.intn(n)));
    if let Some(t) = fetch_timeout {
        fetcher.set_fetch_timeout(t);
    }
    fetcher.start();

    // Crunch through all the test steps and execute them
    for (i, step) in steps.into_iter().enumerate() {
        match step {
            Step::Notify(peer, hashes) => {
                fetcher.notify(peer, &hashes).unwrap_or_else(|e| panic!("step {i}: {e}"));
                wait.recv().await.expect("step"); // Fetcher needs to process this, wait until it's done
                assert!(tokio::time::timeout(Duration::from_millis(1), wait.recv()).await.is_err(), "wtf");
            }
            Step::Enqueue(peer, txs, direct) => {
                fetcher.enqueue(peer, txs, direct).unwrap_or_else(|e| panic!("step {i}: {e}"));
                wait.recv().await.expect("step"); // Fetcher needs to process this, wait until it's done
            }
            Step::Wait(d, step) => {
                tokio::time::advance(d).await;
                if step {
                    wait.recv().await.expect("step"); // Fetcher supposed to do something, wait until it's done
                }
            }
            Step::Drop(peer) => {
                fetcher.drop_peer(peer).unwrap_or_else(|e| panic!("step {i}: {e}"));
                wait.recv().await.expect("step"); // Fetcher needs to process this, wait until it's done
            }
            Step::Proceed => {
                proceed_tx.send(()).unwrap(); // Allow the peer to return the failure
            }
            Step::Waiting(expect) => check_waiting(i, &fetcher, &expect),
            Step::Scheduled { tracking, fetching, dangling } => check_scheduled(i, &fetcher, &tracking, &fetching, &dangling),
            Step::Underpriced(n) => assert_eq!(fetcher.underpriced_len(), n, "step {i}: underpriced set size mismatch"),
        }
        // After every step, cross validate the internal uniqueness invariants between stage
        // one and stage two.
        let st = fetcher.state.lock().unwrap();
        for hash in st.waittime.keys() {
            assert!(!st.announced.contains_key(hash), "step {i}: hash {hash:x} present in both stage 1 and 2");
        }
    }
    fetcher.stop();
}

fn check_waiting(i: usize, fetcher: &TxFetcher, step: &Map) {
    let st = fetcher.state.lock().unwrap();
    // We need to check that the waiting list (stage 1) internals match with the expected set.
    // Check the peer->hash mappings first.
    for (peer, hashes) in step {
        let waiting = st.waitslots.get(*peer).unwrap_or_else(|| panic!("step {i}: peer {peer} missing from waitslots"));
        for hash in hashes {
            assert!(waiting.contains(hash), "step {i}, peer {peer}: hash {hash:x} missing from waitslots");
        }
        for hash in waiting {
            assert!(contains(hashes, hash), "step {i}, peer {peer}: hash {hash:x} extra in waitslots");
        }
    }
    for peer in st.waitslots.keys() {
        assert!(step.iter().any(|(p, _)| p == peer), "step {i}: peer {peer} extra in waitslots");
    }
    // Peer->hash sets correct, check the hash->peer and timeout sets
    for (peer, hashes) in step {
        for hash in hashes {
            assert!(st.waitlist.get(hash).map_or(false, |p| p.contains(*peer)), "step {i}, hash {hash:x}: peer {peer} missing from waitlist");
            assert!(st.waittime.contains_key(hash), "step {i}: hash {hash:x} missing from waittime");
        }
    }
    for (hash, peers) in &st.waitlist {
        assert!(!peers.is_empty(), "step {i}, hash {hash:x}: empty peerset in waitlist");
        for peer in peers {
            let expect = step.iter().find(|(p, _)| p == peer).map(|(_, h)| h.as_slice()).unwrap_or(&[]);
            assert!(contains(expect, hash), "step {i}, hash {hash:x}: peer {peer} extra in waitlist");
        }
    }
    for hash in st.waittime.keys() {
        assert!(step.iter().any(|(_, hs)| contains(hs, hash)), "step {i}: hash {hash:x} extra in waittime");
    }
}

fn find<'a>(m: &'a Map, peer: &str) -> Option<&'a Vec<Hash>> {
    m.iter().find(|(p, _)| *p == peer).map(|(_, h)| h)
}

fn check_scheduled(i: usize, fetcher: &TxFetcher, tracking: &Map, fetching: &Map, dangling: &Map) {
    let st = fetcher.state.lock().unwrap();
    // Check that all scheduled announces are accounted for and no extra ones are present.
    for (peer, hashes) in tracking {
        let Some(scheduled) = st.announces.get(*peer) else { panic!("step {i}: peer {peer} missing from announces") };
        for hash in hashes {
            assert!(scheduled.contains(hash), "step {i}, peer {peer}: hash {hash:x} missing from announces");
        }
        for hash in scheduled {
            assert!(contains(hashes, hash), "step {i}, peer {peer}: hash {hash:x} extra in announces");
        }
    }
    for peer in st.announces.keys() {
        assert!(find(tracking, peer).is_some(), "step {i}: peer {peer} extra in announces");
    }
    // Check that all announces required to be fetching are in the appropriate sets
    for (peer, hashes) in fetching {
        let Some(request) = st.requests.get(*peer) else { panic!("step {i}: peer {peer} missing from requests") };
        let rh = request.hashes.clone().unwrap_or_default();
        for hash in hashes {
            assert!(contains(&rh, hash), "step {i}, peer {peer}: hash {hash:x} missing from requests");
        }
        for hash in &rh {
            assert!(contains(hashes, hash), "step {i}, peer {peer}: hash {hash:x} extra in requests");
        }
    }
    for peer in st.requests.keys() {
        assert!(find(fetching, peer).is_some() || find(dangling, peer).is_some(), "step {i}: peer {peer} extra in requests");
    }
    for (peer, hashes) in fetching {
        for hash in hashes {
            assert!(st.fetching.contains_key(hash), "step {i}, peer {peer}: hash {hash:x} missing from fetching");
        }
    }
    for hash in st.fetching.keys() {
        let found = st.requests.values().any(|r| contains(r.hashes.as_deref().unwrap_or(&[]), hash));
        assert!(found, "step {i}: hash {hash:x} extra in fetching");
    }
    for hashes in fetching.iter().map(|(_, h)| h) {
        for hash in hashes {
            let Some(alternates) = st.alternates.get(hash) else { panic!("step {i}: hash {hash:x} missing from alternates") };
            for peer in alternates {
                let Some(a) = st.announces.get(peer) else { panic!("step {i}: peer {peer} extra in alternates") };
                assert!(a.contains(hash), "step {i}, peer {peer}: hash {hash:x} extra in alternates");
            }
            if let Some(announced) = st.announced.get(hash) {
                for p in announced {
                    assert!(alternates.contains(p), "step {i}, hash {hash:x}: peer {p} missing from alternates");
                }
            }
        }
    }
    for (peer, hashes) in dangling {
        let Some(request) = st.requests.get(*peer) else { panic!("step {i}: peer {peer} missing from requests") };
        let rh = request.hashes.clone().unwrap_or_default();
        for hash in hashes {
            assert!(contains(&rh, hash), "step {i}, peer {peer}: hash {hash:x} missing from requests");
        }
        for hash in &rh {
            assert!(contains(hashes, hash), "step {i}, peer {peer}: hash {hash:x} extra in requests");
        }
    }
    // Check that all transaction announces that are scheduled for retrieval but not actively
    // being downloaded are tracked only in the stage 2 `announced` map.
    let mut queued: Vec<Hash> = Vec::new();
    for (_, hashes) in tracking {
        for hash in hashes {
            if !fetching.iter().any(|(_, hs)| contains(hs, hash)) {
                queued.push(*hash);
            }
        }
    }
    for hash in &queued {
        assert!(st.announced.contains_key(hash), "step {i}: hash {hash:x} missing from announced");
    }
    for hash in st.announced.keys() {
        assert!(contains(&queued, hash), "step {i}: hash {hash:x} extra in announced");
    }
    let _ = set(&queued);
}

const ARRIVE: Duration = TX_ARRIVE_TIMEOUT;
const FETCH: Duration = TX_FETCH_TIMEOUT;

fn m(items: Vec<(&'static str, Vec<Hash>)>) -> Map {
    items
}

// Tests that transaction announcements are added to a waitlist, and none of them are scheduled
// for retrieval until the wait expires.
#[tokio::test(start_paused = true)]
async fn waiting() {
    run(Init::Plain, vec![
        // Initial announcement to get something into the waitlist
        Step::Notify("A", vec![h(1), h(2)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)])])),
        // Announce from a new peer to check that no overwrite happens
        Step::Notify("B", vec![h(3), h(4)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)]), ("B", vec![h(3), h(4)])])),
        // Announce clashing hashes but unique new peer
        Step::Notify("C", vec![h(1), h(4)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)]), ("B", vec![h(3), h(4)]), ("C", vec![h(1), h(4)])])),
        // Announce existing and clashing hashes from existing peer
        Step::Notify("A", vec![h(1), h(3), h(5)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2), h(3), h(5)]), ("B", vec![h(3), h(4)]), ("C", vec![h(1), h(4)])])),
        none(),
        // Wait for the arrival timeout which should move all expired items from the wait list
        // to the scheduler
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(
            m(vec![("A", vec![h(1), h(2), h(3), h(5)]), ("B", vec![h(3), h(4)]), ("C", vec![h(1), h(4)])]),
            // Depends on deterministic test randomizer
            m(vec![("A", vec![h(2), h(3), h(5)]), ("C", vec![h(1), h(4)])]),
        ),
        // Queue up a non-fetchable transaction and then trigger it with a new peer (weird case
        // to test 1 line in the fetcher)
        Step::Notify("C", vec![h(6), h(7)]),
        Step::Waiting(m(vec![("C", vec![h(6), h(7)])])),
        Step::Wait(ARRIVE, true),
        sched(
            m(vec![("A", vec![h(1), h(2), h(3), h(5)]), ("B", vec![h(3), h(4)]), ("C", vec![h(1), h(4), h(6), h(7)])]),
            m(vec![("A", vec![h(2), h(3), h(5)]), ("C", vec![h(1), h(4)])]),
        ),
        Step::Notify("D", vec![h(6), h(7)]),
        sched(
            m(vec![("A", vec![h(1), h(2), h(3), h(5)]), ("B", vec![h(3), h(4)]), ("C", vec![h(1), h(4), h(6), h(7)]), ("D", vec![h(6), h(7)])]),
            m(vec![("A", vec![h(2), h(3), h(5)]), ("C", vec![h(1), h(4)]), ("D", vec![h(6), h(7)])]),
        ),
    ])
    .await
}

// Tests that transaction announcements skip the waiting list if they are already scheduled.
#[tokio::test(start_paused = true)]
async fn skip_waiting() {
    run(Init::Plain, vec![
        // Push an initial announcement through to the scheduled stage
        Step::Notify("A", vec![h(1), h(2)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        // Announce overlaps from the same peer, ensure the new ones end up in stage one, and
        // clashing ones don't get double tracked
        Step::Notify("A", vec![h(2), h(3)]),
        Step::Waiting(m(vec![("A", vec![h(3)])])),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        // Announce overlaps from a new peer, ensure new transactions end up in stage one and
        // clashing ones get tracked for the new peer
        Step::Notify("B", vec![h(2), h(3), h(4)]),
        Step::Waiting(m(vec![("A", vec![h(3)]), ("B", vec![h(3), h(4)])])),
        sched(m(vec![("A", vec![h(1), h(2)]), ("B", vec![h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
    ])
    .await
}

// Tests that only a single transaction request gets scheduled to a peer and subsequent
// announces block or get allotted to someone else.
#[tokio::test(start_paused = true)]
async fn singleton_requesting() {
    run(Init::Plain, vec![
        // Push an initial announcement through to the scheduled stage
        Step::Notify("A", vec![h(1), h(2)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        // Announce a new set of transactions from the same peer and ensure they do not start
        // fetching since the peer is already busy
        Step::Notify("A", vec![h(3), h(4)]),
        Step::Waiting(m(vec![("A", vec![h(3), h(4)])])),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2), h(3), h(4)])]), m(vec![("A", vec![h(1), h(2)])])),
        // Announce a duplicate set of transactions from a new peer and ensure uniquely new ones
        // start downloading, even if clashing.
        Step::Notify("B", vec![h(2), h(3), h(5), h(6)]),
        Step::Waiting(m(vec![("B", vec![h(5), h(6)])])),
        sched(m(vec![("A", vec![h(1), h(2), h(3), h(4)]), ("B", vec![h(2), h(3)])]), m(vec![("A", vec![h(1), h(2)]), ("B", vec![h(3)])])),
    ])
    .await
}

// Tests that if a transaction retrieval fails, all the transactions get instantly schedule back
// to someone else or the announcements dropped if no alternate source is available.
#[tokio::test(start_paused = true)]
async fn failed_rescheduling() {
    run(Init::Failing { accepting: false }, vec![
        // Push an initial announcement through to the scheduled stage
        Step::Notify("A", vec![h(1), h(2)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        // While the original peer is stuck in the request, push in an second data source.
        Step::Notify("B", vec![h(2)]),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2)]), ("B", vec![h(2)])]), m(vec![("A", vec![h(1), h(2)])])),
        // Wait until the original request fails and check that transactions are either
        // rescheduled or dropped
        Step::Proceed, // Allow peer A to return the failure
        Step::Wait(Duration::ZERO, true),
        Step::Waiting(vec![]),
        sched(m(vec![("B", vec![h(2)])]), m(vec![("B", vec![h(2)])])),
        Step::Proceed, // Allow peer B to return the failure
        Step::Wait(Duration::ZERO, true),
        Step::Waiting(vec![]),
        none(),
    ])
    .await
}

// Tests that if a transaction retrieval succeeds, all alternate origins are cleaned up.
#[tokio::test(start_paused = true)]
async fn cleanup() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Push an initial announcement through to the scheduled stage
        Step::Notify("A", vec![hs[0]]),
        Step::Waiting(m(vec![("A", vec![hs[0]])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0]])]), m(vec![("A", vec![hs[0]])])),
        // Request should be delivered
        Step::Enqueue("A", vec![t[0].clone()], true),
        none(),
    ])
    .await
}

// Tests that if a transaction retrieval succeeds, but the response is empty (no transactions
// available, then all are nuked instead of being rescheduled (yes, this was a bug)).
#[tokio::test(start_paused = true)]
async fn cleanup_empty() {
    let hs = tx_hashes();
    run(Init::Accepting, vec![
        Step::Notify("A", vec![hs[0]]),
        Step::Waiting(m(vec![("A", vec![hs[0]])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0]])]), m(vec![("A", vec![hs[0]])])),
        // Deliver an empty response and ensure the transaction is cleared, not rescheduled
        Step::Enqueue("A", vec![], true),
        none(),
    ])
    .await
}

// Tests that non-returned transactions are either re-scheduled from a different peer, or self
// if they are after the cutoff point.
#[tokio::test(start_paused = true)]
async fn missing_rescheduling() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        Step::Notify("A", vec![hs[0], hs[1], hs[2]]),
        Step::Waiting(m(vec![("A", vec![hs[0], hs[1], hs[2]])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0], hs[1], hs[2]])]), m(vec![("A", vec![hs[0], hs[1], hs[2]])])),
        // Deliver the middle transaction requested, the one before which should be dropped and
        // the one after re-requested.
        Step::Enqueue("A", vec![t[0].clone()], true), // This depends on the deterministic random
        sched(m(vec![("A", vec![hs[2]])]), m(vec![("A", vec![hs[2]])])),
    ])
    .await
}

// Tests that out of two transactions, if one is missing and the last is delivered, the peer
// gets properly cleaned out from the internal state.
#[tokio::test(start_paused = true)]
async fn missing_cleanup() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        Step::Notify("A", vec![hs[0], hs[1]]),
        Step::Waiting(m(vec![("A", vec![hs[0], hs[1]])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0], hs[1]])]), m(vec![("A", vec![hs[0], hs[1]])])),
        // Deliver the middle transaction requested, the one before which should be dropped and
        // the one after re-requested.
        Step::Enqueue("A", vec![t[1].clone()], true), // This depends on the deterministic random
        none(),
    ])
    .await
}

// Tests that transaction broadcasts properly clean up announcements.
#[tokio::test(start_paused = true)]
async fn broadcasts() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Set up three transactions to be in different stats, waiting, queued and fetching
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![hs[1]]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![hs[2]]),
        Step::Waiting(m(vec![("A", vec![hs[2]])])),
        sched(m(vec![("A", vec![hs[0], hs[1]])]), m(vec![("A", vec![hs[0]])])),
        // Broadcast all the transactions and ensure everything gets cleaned up, but the
        // dangling request is left alone to avoid doing multiple concurrent requests.
        Step::Enqueue("A", vec![t[0].clone(), t[1].clone(), t[2].clone()], false),
        Step::Waiting(vec![]),
        Step::Scheduled { tracking: vec![], fetching: vec![], dangling: m(vec![("A", vec![hs[0]])]) },
        // Deliver the requested hashes
        Step::Enqueue("A", vec![t[0].clone(), t[1].clone(), t[2].clone()], true),
        none(),
    ])
    .await
}

// Tests that the waiting list timers properly reset and reschedule.
#[tokio::test(start_paused = true)]
async fn wait_timer_resets() {
    run(Init::Plain, vec![
        Step::Notify("A", vec![h(1)]),
        Step::Waiting(m(vec![("A", vec![h(1)])])),
        none(),
        Step::Wait(ARRIVE / 2, false),
        Step::Waiting(m(vec![("A", vec![h(1)])])),
        none(),
        Step::Notify("A", vec![h(2)]),
        Step::Waiting(m(vec![("A", vec![h(1), h(2)])])),
        none(),
        Step::Wait(ARRIVE / 2, true),
        Step::Waiting(m(vec![("A", vec![h(2)])])),
        sched(m(vec![("A", vec![h(1)])]), m(vec![("A", vec![h(1)])])),
        Step::Wait(ARRIVE / 2, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1)])])),
    ])
    .await
}

// Tests that if a transaction request is not replied to, it will time out and be re-scheduled
// for someone else.
#[tokio::test(start_paused = true)]
async fn timeout_rescheduling() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        Step::Notify("A", vec![hs[0]]),
        Step::Waiting(m(vec![("A", vec![hs[0]])])),
        none(),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0]])]), m(vec![("A", vec![hs[0]])])),
        // Wait until the delivery times out, everything should be cleaned up
        Step::Wait(FETCH, true),
        Step::Waiting(vec![]),
        Step::Scheduled { tracking: vec![], fetching: vec![], dangling: m(vec![("A", vec![])]) },
        // Ensure that followup announcements don't get scheduled
        Step::Notify("A", vec![hs[1]]),
        Step::Wait(ARRIVE, true),
        Step::Scheduled { tracking: m(vec![("A", vec![hs[1]])]), fetching: vec![], dangling: m(vec![("A", vec![])]) },
        // If the dangling request arrives a bit later, do not choke
        Step::Enqueue("A", vec![t[0].clone()], true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[1]])]), m(vec![("A", vec![hs[1]])])),
    ])
    .await
}

// Tests that the fetching timeout timers properly reset and reschedule.
#[tokio::test(start_paused = true)]
async fn timeout_timer_resets() {
    run(Init::Plain, vec![
        Step::Notify("A", vec![h(1)]),
        Step::Wait(ARRIVE, true),
        Step::Notify("B", vec![h(2)]),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1)]), ("B", vec![h(2)])]), m(vec![("A", vec![h(1)]), ("B", vec![h(2)])])),
        Step::Wait(FETCH - ARRIVE, true),
        Step::Scheduled { tracking: m(vec![("B", vec![h(2)])]), fetching: m(vec![("B", vec![h(2)])]), dangling: m(vec![("A", vec![])]) },
        Step::Wait(ARRIVE, true),
        Step::Scheduled { tracking: vec![], fetching: vec![], dangling: m(vec![("A", vec![]), ("B", vec![])]) },
    ])
    .await
}

// Tests that if thousands of transactions are announces, only a small number of them will be
// requested at a time.
#[tokio::test(start_paused = true)]
async fn rate_limiting() {
    // Create a slew of transactions and to announce them
    let hashes: Vec<Hash> = (0..MAX_TX_ANNOUNCES)
        .map(|i| {
            let mut x = [0u8; 32];
            x[0] = (i / 256) as u8;
            x[1] = (i % 256) as u8;
            Hash(x)
        })
        .collect();
    run(Init::Plain, vec![
        // Announce all the transactions, wait a bit and ensure only a small percentage gets
        // requested
        Step::Notify("A", hashes.clone()),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", hashes.clone())]), m(vec![("A", hashes[1643..1643 + MAX_TX_RETRIEVALS].to_vec())])),
    ])
    .await
}

// Tests that then number of transactions a peer is allowed to announce and/or request at the
// same time is hard capped.
#[tokio::test(start_paused = true)]
async fn dos_protection() {
    // Create a slew of transactions and to announce them
    let hashes_a: Vec<Hash> = (0..MAX_TX_ANNOUNCES + 1).map(|i| h3(1, i)).collect();
    let hashes_b: Vec<Hash> = (0..MAX_TX_ANNOUNCES + 1).map(|i| h3(2, i)).collect();
    let half = MAX_TX_ANNOUNCES / 2;
    let fetching_b: Vec<Hash> = [&hashes_b[half - 3..half - 1], &hashes_b[..MAX_TX_RETRIEVALS - 2]].concat();
    run(Init::Plain, vec![
        // Announce half of the transaction and wait for them to be scheduled
        Step::Notify("A", hashes_a[..half].to_vec()),
        Step::Notify("B", hashes_b[..half - 1].to_vec()),
        Step::Wait(ARRIVE, true),
        // Announce the second half and keep them in the wait list
        Step::Notify("A", hashes_a[half..MAX_TX_ANNOUNCES].to_vec()),
        Step::Notify("B", hashes_b[half - 1..MAX_TX_ANNOUNCES - 1].to_vec()),
        // Ensure the hashes are split half and half
        Step::Waiting(m(vec![("A", hashes_a[half..MAX_TX_ANNOUNCES].to_vec()), ("B", hashes_b[half - 1..MAX_TX_ANNOUNCES - 1].to_vec())])),
        sched(
            m(vec![("A", hashes_a[..half].to_vec()), ("B", hashes_b[..half - 1].to_vec())]),
            m(vec![("A", hashes_a[1643..1643 + MAX_TX_RETRIEVALS].to_vec()), ("B", fetching_b.clone())]),
        ),
        // Ensure that adding even one more hash results in dropping the hash
        Step::Notify("A", vec![hashes_a[MAX_TX_ANNOUNCES]]),
        Step::Notify("B", hashes_b[MAX_TX_ANNOUNCES - 1..MAX_TX_ANNOUNCES + 1].to_vec()),
        Step::Waiting(m(vec![("A", hashes_a[half..MAX_TX_ANNOUNCES].to_vec()), ("B", hashes_b[half - 1..MAX_TX_ANNOUNCES].to_vec())])),
        sched(
            m(vec![("A", hashes_a[..half].to_vec()), ("B", hashes_b[..half - 1].to_vec())]),
            m(vec![("A", hashes_a[1643..1643 + MAX_TX_RETRIEVALS].to_vec()), ("B", fetching_b)]),
        ),
    ])
    .await
}

// Tests that underpriced transactions don't get rescheduled after being rejected.
#[tokio::test(start_paused = true)]
async fn underpriced_dedup() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Underpriced { alternate: true }, vec![
        // Deliver a transaction through the fetcher, but reject as underpriced
        Step::Notify("A", vec![hs[0], hs[1]]),
        Step::Wait(ARRIVE, true),
        Step::Enqueue("A", vec![t[0].clone(), t[1].clone()], true),
        none(),
        // Try to announce the transaction again, ensure it's not scheduled back
        Step::Notify("A", vec![hs[0], hs[1], hs[2]]), // [2] is needed to force a step in the fetcher
        Step::Waiting(m(vec![("A", vec![hs[2]])])),
        none(),
    ])
    .await
}

// Tests that underpriced transactions don't get rescheduled after being rejected, but at the
// same time there's a hard cap on the number of transactions that are tracked.
#[tokio::test(start_paused = true)]
async fn underpriced_dos_protection() {
    // Create a slew of transactions to max out the underpriced set
    let mut seed = GoRand::new(7);
    let mut txs: Vec<Arc<Transaction>> = Vec::new();
    for i in 0..MAX_TX_UNDERPRICED_SET_SIZE + 1 {
        let mut a = [0u8; 20];
        a[0] = seed.intn(256) as u8;
        // (the nonce only needs to be unique and deterministic here)
        txs.push(Arc::new(Transaction::new_transaction(0x9e37_79b9_7f4a_7c15u64.wrapping_mul(i as u64 + 1), Address(a), U256::ZERO, 0, U256::ZERO, vec![])));
    }
    let hashes: Vec<Hash> = txs.iter().map(|t| t.hash()).collect();
    // Generate a set of steps to announce and deliver the entire set of transactions
    let mut steps = Vec::new();
    for i in 0..MAX_TX_UNDERPRICED_SET_SIZE / MAX_TX_RETRIEVALS {
        let r = i * MAX_TX_RETRIEVALS..(i + 1) * MAX_TX_RETRIEVALS;
        steps.push(Step::Notify("A", hashes[r.clone()].to_vec()));
        steps.push(Step::Waiting(m(vec![("A", hashes[r.clone()].to_vec())])));
        steps.push(Step::Wait(ARRIVE, true));
        steps.push(sched(m(vec![("A", hashes[r.clone()].to_vec())]), m(vec![("A", hashes[r.clone()].to_vec())])));
        steps.push(Step::Enqueue("A", txs[r].to_vec(), true));
        steps.push(Step::Waiting(vec![]));
        steps.push(none());
        steps.push(Step::Underpriced((i + 1) * MAX_TX_RETRIEVALS));
    }
    // The preparation of the test has already been done in `steps`, add the last check
    steps.push(Step::Notify("A", vec![hashes[MAX_TX_UNDERPRICED_SET_SIZE]]));
    steps.push(Step::Wait(ARRIVE, true));
    steps.push(Step::Enqueue("A", vec![txs[MAX_TX_UNDERPRICED_SET_SIZE].clone()], true));
    steps.push(Step::Underpriced(MAX_TX_UNDERPRICED_SET_SIZE));
    // Temporarily disable fetch timeouts as they massively mess up the simulated clock
    run_with(Init::Underpriced { alternate: false }, Some(Duration::from_secs(24 * 3600)), steps).await
}

// Tests that unexpected deliveries don't corrupt the internal state.
#[tokio::test(start_paused = true)]
async fn out_of_bound_deliveries() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Deliver something out of the blue
        Step::Waiting(vec![]),
        none(),
        Step::Enqueue("A", vec![t[0].clone()], false),
        Step::Waiting(vec![]),
        none(),
        // Set up a few hashes into various stages
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![hs[1]]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![hs[2]]),
        Step::Waiting(m(vec![("A", vec![hs[2]])])),
        sched(m(vec![("A", vec![hs[0], hs[1]])]), m(vec![("A", vec![hs[0]])])),
        // Deliver everything and more out of the blue
        Step::Enqueue("B", vec![t[0].clone(), t[1].clone(), t[2].clone(), t[3].clone()], true),
        Step::Waiting(vec![]),
        Step::Scheduled { tracking: vec![], fetching: vec![], dangling: m(vec![("A", vec![hs[0]])]) },
    ])
    .await
}

// Tests that dropping a peer cleans out all internal data structures in all the live or danglng
// stages.
#[tokio::test(start_paused = true)]
async fn drop_peer_cleanup() {
    let hs = tx_hashes();
    run(Init::Accepting, vec![
        // Set up a few hashes into various stages
        Step::Notify("A", vec![h(1)]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![h(2)]),
        Step::Wait(ARRIVE, true),
        Step::Notify("A", vec![h(3)]),
        Step::Waiting(m(vec![("A", vec![h(3)])])),
        sched(m(vec![("A", vec![h(1), h(2)])]), m(vec![("A", vec![h(1)])])),
        // Drop the peer and ensure everything's cleaned out
        Step::Drop("A"),
        Step::Waiting(vec![]),
        none(),
        // Push the node into a dangling (timeout) state
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![hs[0]])]), m(vec![("A", vec![hs[0]])])),
        Step::Wait(FETCH, true),
        Step::Waiting(vec![]),
        Step::Scheduled { tracking: vec![], fetching: vec![], dangling: m(vec![("A", vec![])]) },
        // Drop the peer and ensure everything's cleaned out
        Step::Drop("A"),
        Step::Waiting(vec![]),
        none(),
    ])
    .await
}

// Tests that dropping a peer instantly reschedules failed announcements to any available peer.
#[tokio::test(start_paused = true)]
async fn drop_rescheduling() {
    run(Init::Accepting, vec![
        // Set up a few hashes into various stages
        Step::Notify("A", vec![h(1)]),
        Step::Wait(ARRIVE, true),
        Step::Notify("B", vec![h(1)]),
        Step::Waiting(vec![]),
        sched(m(vec![("A", vec![h(1)]), ("B", vec![h(1)])]), m(vec![("A", vec![h(1)])])),
        // Drop the peer and ensure everything's cleaned out
        Step::Drop("A"),
        Step::Waiting(vec![]),
        sched(m(vec![("B", vec![h(1)])]), m(vec![("B", vec![h(1)])])),
    ])
    .await
}

// This test reproduces a crash caught by the fuzzer. The root cause was a dangling transaction
// timing out and clashing on readd with a concurrently announced one.
#[tokio::test(start_paused = true)]
async fn fuzz_crash_01() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Get a transaction into fetching mode and make it dangling with a broadcast
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Enqueue("A", vec![t[0].clone()], false),
        // Notify the dangling transaction once more and crash via a timeout
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(FETCH, true),
    ])
    .await
}

// This test reproduces a crash caught by the fuzzer. The root cause was a dangling transaction
// getting peer-dropped and clashing on readd with a concurrently announced one.
#[tokio::test(start_paused = true)]
async fn fuzz_crash_02() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Get a transaction into fetching mode and make it dangling with a broadcast
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Enqueue("A", vec![t[0].clone()], false),
        // Notify the dangling transaction once more, re-fetch, and crash via a drop and timeout
        Step::Notify("B", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Drop("A"),
        Step::Wait(FETCH, true),
    ])
    .await
}

// This test reproduces a crash caught by the fuzzer. The root cause was a dangling transaction
// getting rescheduled via a partial delivery, clashing with a concurrent notify.
#[tokio::test(start_paused = true)]
async fn fuzz_crash_03() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Accepting, vec![
        // Get a transaction into fetching mode and make it dangling with a broadcast
        Step::Notify("A", vec![hs[0], hs[1]]),
        Step::Wait(FETCH, true),
        Step::Enqueue("A", vec![t[0].clone(), t[1].clone()], false),
        // Notify the dangling transaction once more, partially deliver, clash&crash with a timeout
        Step::Notify("B", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Enqueue("A", vec![t[1].clone()], true),
        Step::Wait(FETCH, true),
    ])
    .await
}

// This test reproduces a crash caught by the fuzzer. The root cause was a dangling transaction
// getting rescheduled via a disconnect, clashing with a concurrent notify.
#[tokio::test(start_paused = true)]
async fn fuzz_crash_04() {
    let (t, hs) = (test_txs(), tx_hashes());
    run(Init::Failing { accepting: true }, vec![
        // Get a transaction into fetching mode and make it dangling with a broadcast
        Step::Notify("A", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Enqueue("A", vec![t[0].clone()], false),
        // Notify the dangling transaction once more, re-fetch, and crash via an in-flight disconnect
        Step::Notify("B", vec![hs[0]]),
        Step::Wait(ARRIVE, true),
        Step::Proceed, // Allow peer A to return the failure
        Step::Wait(Duration::ZERO, true),
        Step::Wait(FETCH, true),
    ])
    .await
}

#[allow(dead_code)]
fn _unused(_: HashMap<u8, u8>) {}
