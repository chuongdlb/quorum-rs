//! Paths of the fast sync that a plain run does not reach: the pivot that goes stale while its
//! state is still being downloaded (the source keeps growing, the state answers are held back),
//! peers that answer the state request with garbage or nothing, and a source that cannot serve
//! the pivot state. The handlers run in process; a relay between the two ends of the connection
//! delays or rewrites the `NodeData` answers.

mod common;

use common::test_handler::*;
use quorum_common::Hash;
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::chain_makers::generate_chain;
use quorum_eth::downloader::SyncMode;
use quorum_eth::protocols::eth::*;
use quorum_ethdb::rawdb;
use quorum_p2p::message::{Msg, MsgReader, MsgWriter};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// What the relay does with the `NodeData` answers on their way from the source to the sink.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Hold every answer back until the gate opens, then deliver it.
    Gate,
    /// Replace every answer by its first entry with a flipped byte (valid RLP, wrong hash).
    Corrupt,
    Pass,
}
const MODE_GATE: usize = 0;
const MODE_CORRUPT: usize = 1;
const MODE_EMPTY: usize = 2;
const MODE_PASS: usize = 3;

struct Relay {
    gate: Arc<AtomicBool>,
    node_data_seen: Arc<AtomicUsize>,
    /// every message that went from the source to the sink (a settled connection sees none)
    from_source: Arc<AtomicUsize>,
    /// one of the `MODE_` values, switchable while the sync runs
    mode: Arc<AtomicUsize>,
}

/// Connects `sink` (end a of the first pipe) and `source` (end b of the second) through a relay.
fn connect(sink: &TestHandler, source: &TestHandler, version: u32, mode: Mode) -> (PeerPair, PeerPair, Relay) {
    // node ids unique within the process: the request tracker is a process-wide singleton keyed
    // by them, and the tests of this file run concurrently
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    let base = NEXT_ID.fetch_add(4, Ordering::SeqCst) as u8;
    let p1 = PeerPair::new(version, base, base + 1, sink.txpool.clone(), sink.txpool.clone());
    let p2 = PeerPair::new(version, base + 2, base + 3, source.txpool.clone(), source.txpool.clone());
    let m0 = match mode {
        Mode::Gate => MODE_GATE,
        Mode::Corrupt => MODE_CORRUPT,
        Mode::Pass => MODE_PASS,
    };
    let relay = Relay { gate: Arc::new(AtomicBool::new(mode != Mode::Gate)), node_data_seen: Arc::new(AtomicUsize::new(0)), from_source: Arc::new(AtomicUsize::new(0)), mode: Arc::new(AtomicUsize::new(m0)) };
    // sink -> source
    let (r1, w2) = (p1.b_rw.clone(), p2.a_rw.clone());
    tokio::spawn(async move {
        while let Ok(m) = r1.read_msg().await {
            if w2.write_msg(m).await.is_err() {
                break;
            }
        }
    });
    // source -> sink
    let (r2, w1) = (p2.a_rw.clone(), p1.b_rw.clone());
    let (gate, seen, mode_now, all) = (relay.gate.clone(), relay.node_data_seen.clone(), relay.mode.clone(), relay.from_source.clone());
    tokio::spawn(async move {
        while let Ok(mut m) = r2.read_msg().await {
            all.fetch_add(1, Ordering::SeqCst);
            if m.code == NODE_DATA_MSG {
                seen.fetch_add(1, Ordering::SeqCst);
                match mode_now.load(Ordering::SeqCst) {
                    x @ (MODE_CORRUPT | MODE_EMPTY) => {
                        // eth/66: [request id, [entries]]
                        let pkt: Packet66<NodeDataPacket> = quorum_rlp::decode(&m.payload).unwrap();
                        let mut entries = pkt.packet.0;
                        if x == MODE_EMPTY {
                            entries.clear();
                        } else if let Some(e) = entries.first_mut() {
                            let last = e.len() - 1;
                            e[last] ^= 0xff;
                            entries.truncate(1);
                        }
                        let re = Packet66 { request_id: pkt.request_id, packet: NodeDataPacket(entries) };
                        m = Msg::new(NODE_DATA_MSG, quorum_rlp::encode(&re));
                    }
                    MODE_GATE => {
                        // held back in its own task, the other messages overtake it
                        let (w1, gate) = (w1.clone(), gate.clone());
                        tokio::spawn(async move {
                            while !gate.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            let _ = w1.write_msg(m).await;
                        });
                        continue;
                    }
                    _ => {}
                }
            }
            if w1.write_msg(m).await.is_err() {
                break;
            }
        }
    });
    sink.run_peer(p1.a.clone());
    source.run_peer(p2.b.clone());
    (p1, p2, relay)
}

/// Grows the chain of `h` by `n` blocks.
fn extend(h: &TestHandler, n: usize) {
    let engine: Arc<dyn Engine> = Ethash::new_faker();
    let chain = h.chain();
    let (bs, _) = generate_chain(Some(chain.config().clone()), &chain.current_block(), &engine, &h.backend.db, n, None);
    let (_, r) = chain.insert_chain(&bs);
    r.expect("extend the source chain");
}

/// Waits until nothing came from the source for 300 ms: answers to the requests of a finished
/// sync cycle are still on their way right after it, and a new cycle would take them for its own
/// (Go's downloader has the same window; the cycles are normally seconds apart).
async fn settled(relay: &Relay) {
    let mut last = relay.from_source.load(Ordering::SeqCst);
    let mut quiet = 0;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = relay.from_source.load(Ordering::SeqCst);
        quiet = if now == last { quiet + 1 } else { 0 };
        last = now;
        if quiet >= 6 {
            return;
        }
    }
    panic!("the connection did not settle");
}

fn init_log() {
    // A panicking test does not end: the runtime waits for the blocking broadcast loops of the
    // handlers, which only stop when the handler is closed. End the process instead of hanging.
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            prev(info);
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(3));
                eprintln!("the test panicked and the runtime does not shut down, exiting");
                std::process::exit(101);
            });
        }));
    });
    if std::env::var("FSP_LOG").is_ok() {
        quorum_log::root().set_handler(quorum_log::stream_handler(std::io::stderr(), quorum_log::terminal_format(false)));
    }
}

async fn both_registered(a: &TestHandler, b: &TestHandler) {
    assert!(wait_until(Duration::from_secs(5), || a.handler.peers.len() == 1 && b.handler.peers.len() == 1).await, "peers did not register");
    tokio::time::sleep(Duration::from_millis(250)).await;
}

/// The pivot goes stale (the chain grows by 200 blocks) while its state download is held back:
/// the downloader moves the pivot, restarts the state sync on the new root, records the new pivot
/// number, and ends with the complete chain and the state of the new pivot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pivot_moves_while_state_is_pending() {
    init_log();
    let sink = TestHandler::new();
    let source = TestHandler::with_blocks(300);
    let (pair1, pair2, relay) = connect(&sink, &source, 66, Mode::Gate);
    both_registered(&sink, &source).await;

    let handler = sink.handler.clone();
    let sync = tokio::spawn(async move { handler.sync_with_best_peer(SyncMode::FAST_SYNC).await });

    // the first pivot is 64 blocks below the head the source had when the cycle started
    assert!(wait_until(Duration::from_secs(20), || rawdb::read_last_pivot_number(&*sink.backend.db) == Some(236)).await, "the pivot 236 is recorded");
    // the source grows by 200 blocks, the sink sees them through the header fetcher; wait for the
    // pivot to move (the state answers are still held back)
    extend(&source, 200);
    let started = sink.handler.downloader.state_syncs_started();
    assert!(
        wait_until(Duration::from_secs(60), || rawdb::read_last_pivot_number(&*sink.backend.db).map_or(false, |p| p > 236)).await,
        "the pivot did not move; recorded {:?}",
        rawdb::read_last_pivot_number(&*sink.backend.db)
    );
    let moved = rawdb::read_last_pivot_number(&*sink.backend.db).unwrap();
    assert!(!sync.is_finished(), "the sync finished while its state was held back");
    // the old state sync is cancelled when the content loop reaches the new pivot (a state sync
    // for the new root is requested then): only then release the answers, or the old sync may
    // still finish with them (the state of these chains is a handful of nodes)
    assert!(
        wait_until(Duration::from_secs(60), || sink.handler.downloader.state_syncs_started() > started).await,
        "the state sync was not restarted for the new pivot"
    );
    relay.gate.store(true, Ordering::SeqCst);

    let r = tokio::time::timeout(Duration::from_secs(90), sync).await.expect("sync timed out").expect("sync task");
    r.unwrap_or_else(|e| panic!("sync failed: {e}"));
    let (a, b) = (sink.chain().current_block(), source.chain().current_block());
    assert_eq!(a.number_u64(), 500);
    assert_eq!(a.hash(), b.hash());
    assert!(sink.chain().has_state(&a.root()), "no state at the head");
    assert!(sink.chain().has_state(&sink.chain().get_block_by_number(moved).unwrap().root()), "no state at the moved pivot {moved}");
    assert!(!sink.chain().has_state(&sink.chain().get_block_by_number(236).unwrap().root()), "the old pivot's state was downloaded");
    println!("pivot 236 moved to {moved}; head {}", a.number_u64());
    pair1.close();
    pair2.close();
    sink.close().await;
    source.close().await;
}

/// The only peer answers state requests with a corrupted node (right size, wrong hash): as in
/// Go the single-peer sync never accepts the data and keeps asking. When the peer then answers
/// with empty lists, the task has been tried with every peer and the cycle fails ("failed with
/// all peers"); fast sync stays enabled and the next cycle against the now honest peer
/// completes with the right state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_state_answers_are_never_accepted() {
    init_log();
    let sink = TestHandler::new();
    let source = TestHandler::with_blocks(200);
    let (pair1, pair2, relay) = connect(&sink, &source, 66, Mode::Corrupt);
    both_registered(&sink, &source).await;

    let handler = sink.handler.clone();
    let sync = tokio::spawn(async move { handler.sync_with_best_peer(SyncMode::FAST_SYNC).await });
    // several corrupted answers arrive; the sync keeps asking
    assert!(wait_until(Duration::from_secs(60), || relay.node_data_seen.load(Ordering::SeqCst) >= 4).await, "the state is requested again after a corrupt answer");
    if sync.is_finished() {
        panic!("the sync accepted corrupt state or gave up: {:?}", sync.await);
    }
    // empty answers: nothing to retry with
    relay.mode.store(MODE_EMPTY, Ordering::SeqCst);
    let r = tokio::time::timeout(Duration::from_secs(60), sync).await.expect("the sync did not end after empty answers").expect("sync task");
    let err = r.expect_err("a sync with empty state answers must fail");
    assert!(err.contains("failed with all peers"), "unexpected error: {err}");
    let pivot = sink.chain().get_block_by_number(136);
    assert!(pivot.map_or(true, |b| !sink.chain().has_state(&b.root())), "state of the pivot exists although nothing valid was delivered");
    assert!(sink.handler.fast_sync_enabled(), "fast sync must stay enabled after a failed cycle");
    assert!(sink.handler.peers.len() == 1, "the peer is still connected (the error is no reason to drop it)");

    // the peer starts to answer properly: the next cycle completes
    settled(&relay).await;
    relay.mode.store(MODE_PASS, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(90), sink.handler.sync_with_best_peer(SyncMode::FAST_SYNC)).await.expect("sync timed out").unwrap_or_else(|e| panic!("sync failed: {e}"));
    let (a, b) = (sink.chain().current_block(), source.chain().current_block());
    assert_eq!(a.hash(), b.hash());
    assert!(sink.chain().has_state(&a.root()));
    assert!(!sink.handler.fast_sync_enabled());
    pair1.close();
    pair2.close();
    sink.close().await;
    source.close().await;
}

/// A fast sync of a chain shorter than the pivot distance is a full sync in disguise (Go:
/// `height <= fsMinFullBlocks` → origin 0, pivot = current block): no state download.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_chain_fast_sync_downloads_no_state() {
    init_log();
    let sink = TestHandler::new();
    let source = TestHandler::with_blocks(40);
    let (pair1, pair2, relay) = connect(&sink, &source, 66, Mode::Pass);
    both_registered(&sink, &source).await;
    tokio::time::timeout(Duration::from_secs(60), sink.handler.sync_with_best_peer(SyncMode::FAST_SYNC)).await.expect("sync timed out").unwrap_or_else(|e| panic!("sync failed: {e}"));
    assert_eq!(sink.chain().current_block().hash(), source.chain().current_block().hash());
    assert_eq!(relay.node_data_seen.load(Ordering::SeqCst), 0, "state was downloaded for a 40 block chain");
    assert_eq!(sink.handler.downloader.progress().pulled_states, 0);
    pair1.close();
    pair2.close();
    sink.close().await;
    source.close().await;
}

#[allow(dead_code)]
fn _unused(_: Hash) {}
