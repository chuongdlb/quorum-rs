//! Paths of the protocol manager that Go's own tests do not reach: the transaction broadcast
//! loop (Quorum sends every transaction to every peer, twice), the mined block loop with a real
//! `mined_blocks` feed, raft mode, the authorization list ("whitelist") challenge and the
//! eth/64 initial transaction sync (`txsyncLoop64`).

mod common;

use common::test_handler::*;
use common::*;
use quorum_common::{Hash, U256};
use quorum_core::events::NewMinedBlockEvent;
use quorum_core::feed::Feed;
use quorum_eth::downloader::SyncMode;
use quorum_eth::protocols::eth::*;
use quorum_p2p::message::MsgReader;
use quorum_types::{sign_tx, QuorumPrivateTxSigner, Transaction};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Connects `n` sinks (a recording backend each) to the handler, `(pair, sink backend)`.
async fn connect_sinks(source: &TestHandler, version: u32, n: usize) -> Vec<(PeerPair, Arc<TestEthHandler>)> {
    let mut out = vec![];
    for i in 0..n {
        let pair = PeerPair::new(version, i as u8 + 1, 100, source.txpool.clone(), source.txpool.clone());
        source.run_peer(pair.a.clone());
        source.handshake_remote(&pair.b).await.expect("failed to run protocol handshake");
        let sink = TestEthHandler::new();
        out.push((pair, sink));
    }
    out
}

/// Starts the sinks' message loops after the subscriptions are in place.
fn start_sinks(sinks: &[(PeerPair, Arc<TestEthHandler>)]) {
    for (pair, sink) in sinks {
        sink.handle_peer(pair.b.clone());
    }
}

async fn drain<T: Clone>(rx: &mut tokio::sync::broadcast::Receiver<T>, quiet: Duration) -> Vec<T> {
    let mut out = vec![];
    while let Ok(Ok(v)) = tokio::time::timeout(quiet, rx.recv()).await {
        out.push(v);
    }
    out
}

fn private_tx(nonce: u64) -> Arc<Transaction> {
    let key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
    let mut t = Transaction::new_transaction(nonce, quorum_common::Address::default(), U256::ZERO, 100000, U256::ZERO, vec![0x12, 0x34]);
    t.set_private();
    Arc::new(sign_tx(&t, &QuorumPrivateTxSigner, &key).unwrap())
}

/// `BroadcastTransactions` with Quorum's changes: every peer that does not know a transaction
/// gets it as a full `Transactions` message (never an announcement) and, because of the
/// duplicated loop in Go's `handler.go`, every such transaction is queued to the peer twice.
/// A peer that already knows a transaction is skipped. Private transactions travel like any
/// other (the eth layer has no private-transaction rule).
async fn tx_broadcast(version: u32) {
    let source = TestHandler::new();
    let sinks = connect_sinks(&source, version, 4).await;
    let mut bcasts: Vec<_> = sinks.iter().map(|(_, s)| s.tx_broadcasts.subscribe()).collect();
    let mut anns: Vec<_> = sinks.iter().map(|(_, s)| s.tx_announces.subscribe()).collect();
    start_sinks(&sinks);
    assert!(wait_until(Duration::from_secs(5), || source.handler.peers.len() == 4).await, "peers registered");

    let mut txs: Vec<Arc<Transaction>> = (0..10u64).map(|n| test_tx(n, vec![])).collect();
    txs.push(private_tx(10));
    // sink 0 already knows the first transaction (and the private one)
    sinks[0].0.a.mark_transaction(txs[0].hash());
    sinks[0].0.a.mark_transaction(txs[10].hash());
    source.txpool.add_remotes_dyn(txs.clone());

    for (i, rx) in bcasts.iter_mut().enumerate() {
        let mut got: HashMap<Hash, Vec<Arc<Transaction>>> = HashMap::new();
        for batch in drain(rx, Duration::from_millis(700)).await {
            for tx in batch {
                got.entry(tx.hash()).or_default().push(tx);
            }
        }
        for (n, tx) in txs.iter().enumerate() {
            let want = if i == 0 && (n == 0 || n == 10) { 0 } else { 2 };
            let have = got.get(&tx.hash()).map(|v| v.len()).unwrap_or(0);
            assert_eq!(have, want, "sink {i}: tx {n} delivered {have} times, want {want}");
            if want > 0 {
                for t in &got[&tx.hash()] {
                    assert_eq!(quorum_rlp::encode(&**t), quorum_rlp::encode(&**tx), "the transaction arrives byte for byte");
                    assert_eq!(t.is_private(), tx.is_private());
                }
            }
        }
        assert!(txs[10].is_private() && got.get(&txs[10].hash()).map_or(true, |v| v.iter().all(|t| t.is_private())));
    }
    for (i, rx) in anns.iter_mut().enumerate() {
        assert!(drain(rx, Duration::from_millis(100)).await.is_empty(), "sink {i}: Quorum does not announce transactions");
    }
    for (p, _) in &sinks {
        p.close();
    }
    source.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tx_broadcast_goes_to_every_peer_twice65() {
    tx_broadcast(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn tx_broadcast_goes_to_every_peer_twice66() {
    tx_broadcast(ETH66).await
}

/// Go `minedBroadcastLoop`: a `NewMinedBlockEvent` first propagates the block (with its total
/// difficulty) to sqrt(peers) peers, then announces the hash to the rest; a peer that already
/// has the block gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn mined_block_loop_propagates_then_announces() {
    let feed: Feed<NewMinedBlockEvent> = Feed::new();
    let source = TestHandler::with_config(1, SyncMode::FULL_SYNC, |c| c.mined_blocks = Some(feed.subscribe()));
    let sinks = connect_sinks(&source, ETH65, 10).await;
    let mut blocks: Vec<_> = sinks.iter().map(|(_, s)| s.block_broadcasts.subscribe()).collect();
    let mut anns: Vec<_> = sinks.iter().map(|(_, s)| s.block_announces.subscribe()).collect();
    start_sinks(&sinks);
    assert!(wait_until(Duration::from_secs(5), || source.handler.peers.len() == 10).await);

    // a block on top of the head, inserted like the miner does before it posts the event (the
    // announcement is only sent for blocks that are in the local chain)
    let chain = source.chain().clone();
    let parent = chain.current_block();
    let engine = chain.engine().clone();
    let (mined, _) = quorum_core::chain_makers::generate_chain(Some(chain.config().clone()), &parent, &engine, &source.backend.db, 1, None);
    let block = mined[0].clone();
    chain.insert_chain(&[block.clone()]).1.expect("insert the mined block");
    // sink 9 already has the block
    sinks[9].0.a.mark_block(block.hash());
    let parent_td = chain.get_td(&parent.hash(), parent.number_u64()).unwrap();
    let want_td = parent_td + block.difficulty();

    feed.send(NewMinedBlockEvent { block: block.clone() });

    let (mut propagated, mut announced) = (vec![], vec![]);
    for i in 0..10 {
        for p in drain(&mut blocks[i], Duration::from_millis(500)).await {
            assert_eq!(p.block.hash(), block.hash());
            assert_eq!(p.td, want_td, "the propagated total difficulty is the parent's plus the block's");
            propagated.push(i);
        }
        for a in drain(&mut anns[i], Duration::from_millis(50)).await {
            assert_eq!(a, vec![NewBlockHash { hash: block.hash(), number: block.number_u64() }]);
            announced.push(i);
        }
    }
    // 9 peers without the block: sqrt = 3 get it in full, the other 6 an announcement
    assert_eq!(propagated.len(), 3, "propagated to {propagated:?}");
    assert_eq!(announced.len(), 6, "announced to {announced:?}");
    let mut all: Vec<usize> = propagated.iter().chain(announced.iter()).copied().collect();
    all.sort();
    assert_eq!(all, (0..9).collect::<Vec<_>>(), "every peer without the block hears of it exactly once, the peer with it never");

    for (p, _) in &sinks {
        p.close();
    }
    source.close().await;
}

/// Raft mode: `acceptTxs` is set at start (the miner must never drop incoming txs), and the
/// mined-block loop is not started (raft does its own block distribution).
#[tokio::test(flavor = "multi_thread")]
async fn raft_mode_accepts_txs_and_has_no_mined_block_loop() {
    let normal = TestHandler::with_config(1, SyncMode::FULL_SYNC, |_| {});
    assert!(!normal.handler.accept_txs(), "a normal handler waits for a sync cycle");
    normal.close().await;

    let feed: Feed<NewMinedBlockEvent> = Feed::new();
    let source = TestHandler::with_config(1, SyncMode::FULL_SYNC, |c| {
        c.raft_mode = true;
        c.mined_blocks = Some(feed.subscribe());
    });
    assert!(source.handler.accept_txs(), "raft mode accepts transactions from the start");
    let sinks = connect_sinks(&source, ETH65, 3).await;
    let mut blocks: Vec<_> = sinks.iter().map(|(_, s)| s.block_broadcasts.subscribe()).collect();
    let mut anns: Vec<_> = sinks.iter().map(|(_, s)| s.block_announces.subscribe()).collect();
    start_sinks(&sinks);
    assert!(wait_until(Duration::from_secs(5), || source.handler.peers.len() == 3).await);
    let chain = source.chain().clone();
    let (mined, _) = quorum_core::chain_makers::generate_chain(Some(chain.config().clone()), &chain.current_block(), chain.engine(), &source.backend.db, 1, None);
    feed.send(NewMinedBlockEvent { block: mined[0].clone() });
    for i in 0..3 {
        assert!(drain(&mut blocks[i], Duration::from_millis(300)).await.is_empty(), "raft mode: no block propagation by the eth handler");
        assert!(drain(&mut anns[i], Duration::from_millis(50)).await.is_empty(), "raft mode: no block announcement by the eth handler");
    }
    for (p, _) in &sinks {
        p.close();
    }
    source.close().await;
}

/// Quorum's authorization list: after the handshake the handler asks the peer for each listed
/// header; a header with another hash drops the peer ("whitelist block mismatch"), the right one
/// keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn authorization_list_challenge() {
    let probe = TestHandler::with_blocks(8);
    let (h3, h5) = (probe.chain().get_header_by_number(3).unwrap().hash(), probe.chain().get_header_by_number(5).unwrap().hash());
    probe.close().await;
    // (the chain is deterministic: the same 8 blocks come out of every TestBackend)
    let want_list: HashMap<u64, Hash> = [(3, h3), (5, h5)].into_iter().collect();

    for good in [true, false] {
        let list = want_list.clone();
        let handler = TestHandler::with_config(8, SyncMode::FULL_SYNC, move |c| c.authorization_list = list);
        assert_eq!(handler.chain().get_header_by_number(5).unwrap().hash(), h5, "deterministic test chain");
        let pair = PeerPair::new(ETH65, 1, 2, handler.txpool.clone(), handler.txpool.clone());
        let run = handler.run_peer(pair.a.clone());
        handler.handshake_remote(&pair.b).await.expect("handshake");

        // the handler asks for both listed blocks (in either order: it iterates a map)
        let mut asked = vec![];
        for _ in 0..2 {
            let msg = tokio::time::timeout(Duration::from_secs(5), pair.b_rw.read_msg()).await.expect("challenge arrives").unwrap();
            assert_eq!(msg.code, GET_BLOCK_HEADERS_MSG);
            let req: GetBlockHeadersPacket = quorum_rlp::decode(&msg.payload).unwrap();
            assert_eq!((req.amount, req.skip, req.reverse), (1, 0, false));
            asked.push(req.origin.number);
        }
        asked.sort();
        assert_eq!(asked, vec![3, 5]);

        // answer both; the one for block 5 is wrong when `good` is false
        for n in [3u64, 5] {
            let mut header = (*handler.chain().get_header_by_number(n).unwrap()).clone();
            if n == 5 && !good {
                header.extra = b"not the whitelisted block".to_vec();
            }
            pair.b.send_block_headers(&[Arc::new(header)]).await.expect("answer");
        }
        if good {
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(handler.handler.peers.len(), 1, "a peer with the whitelisted blocks stays");
            assert!(!run.is_finished());
        } else {
            let r = tokio::time::timeout(Duration::from_secs(5), run).await.expect("the peer is dropped").unwrap();
            assert_eq!(r.unwrap_err().to_string(), "whitelist block mismatch");
            assert!(wait_until(Duration::from_secs(2), || handler.handler.peers.len() == 0).await);
        }
        pair.close();
        handler.close().await;
    }
}

/// Go `txsyncLoop64`: eth/64 peers (no announcements) get the pending transactions pushed in
/// packs of about `txsyncPackSize`, one pack at a time; a peer whose send fails is forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn txsync_loop64_sends_packs_and_forgets_failed_peers() {
    use quorum_eth::sync::TXSYNC_PACK_SIZE;
    let handler = TestHandler::new();
    // 100 transactions of about 10 KiB: a pack holds ten
    let txs: Vec<Arc<Transaction>> = (0..100u64).map(|n| test_tx(n, vec![n as u8; (TXSYNC_PACK_SIZE / 10) as usize])).collect();
    handler.txpool.add_remotes_dyn(txs.clone());
    tokio::time::sleep(Duration::from_millis(250)).await;

    // a peer whose connection is dead: its send fails and it must not hold the loop up
    let dead = PeerPair::new(64, 1, 100, handler.txpool.clone(), handler.txpool.clone());
    let live = PeerPair::new(64, 2, 101, handler.txpool.clone(), handler.txpool.clone());
    handler.run_peer(dead.a.clone());
    handler.handshake_remote(&dead.b).await.expect("handshake");
    dead.b_rw.close();
    handler.run_peer(live.a.clone());
    handler.handshake_remote(&live.b).await.expect("handshake");

    let mut seen: HashMap<Hash, usize> = HashMap::new();
    let mut packs = vec![];
    while seen.len() < txs.len() {
        let msg = tokio::time::timeout(Duration::from_secs(10), live.b_rw.read_msg()).await.unwrap_or_else(|_| panic!("txsync stalled with {} of {} transactions", seen.len(), txs.len())).expect("read");
        assert_eq!(msg.code, TRANSACTIONS_MSG, "eth/64 peers get full transactions, not announcements");
        let pack: TransactionsPacket = quorum_rlp::decode(&msg.payload).unwrap();
        let size: u64 = pack.0.iter().map(|t| t.size() as u64).sum();
        assert!(size < TXSYNC_PACK_SIZE + TXSYNC_PACK_SIZE / 10 + 1024, "a pack is cut at txsyncPackSize (got {size} bytes)");
        for t in &pack.0 {
            *seen.entry(t.hash()).or_default() += 1;
        }
        packs.push(pack.0.len());
    }
    assert!(seen.values().all(|&n| n == 1), "every transaction exactly once");
    assert!(packs.len() >= 9, "the pending set is split into packs: {packs:?}");
    for tx in &txs {
        assert!(seen.contains_key(&tx.hash()));
    }
    dead.close();
    live.close();
    handler.close().await;
}
