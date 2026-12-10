//! Port of Go `eth/handler_eth_test.go`: the protocol manager against simulated peers (message
//! pipes), with every Go test and parameterisation, plus the Quorum test
//! (`TestQuorumTransactionPropagation`).

mod common;

use common::test_handler::*;
use common::*;
use quorum_common::{Address, Hash, U256};
use quorum_core::forkid;
use quorum_eth::downloader::SyncMode;
use quorum_eth::protocols::eth::{self as ethp, *};
use quorum_p2p::message::{MsgPipeRW, MsgReader};
use quorum_params::ChainConfig;
use quorum_types::{Block, Header, Transaction};
use std::sync::Arc;
use std::time::Duration;

/// How long the Go tests wait for an event that must come (their 250 ms / 1 s / 2 s timeouts are
/// tight for a debug build under load).
const WAIT: Duration = Duration::from_secs(5);

// --- TestForkIDSplit -------------------------------------------------------------------------

struct ForkChain {
    chain: Arc<quorum_core::blockchain::BlockChain>,
    blocks: Vec<Arc<Block>>,
    handler: Arc<quorum_eth::handler::Handler>,
}

fn fork_chain(config: ChainConfig) -> ForkChain {
    let config = Arc::new(config);
    let db = quorum_ethdb::rawdb::new_memory_database();
    let genesis = quorum_core::genesis::Genesis { config: Some((*config).clone()), ..Default::default() }.must_commit(&db);
    let engine: Arc<dyn quorum_consensus::Engine> = quorum_consensus::ethash::Ethash::new_faker();
    let chain = quorum_core::blockchain::BlockChain::new(db.clone(), None, config.clone(), engine.clone(), Default::default(), None, None, None).expect("chain");
    let (blocks, _) = quorum_core::chain_makers::generate_chain(Some(config), &Arc::new(genesis), &engine, &db, 2, None);
    let handler = quorum_eth::handler::Handler::new(quorum_eth::handler::HandlerConfig {
        database: db,
        chain: chain.clone(),
        tx_pool: MockTxPool::new(),
        network: 1,
        sync: SyncMode::FULL_SYNC,
        checkpoint: None,
        authorization_list: Default::default(),
        raft_mode: false,
        consensus_handler: None,
        consensus_algorithm: Default::default(),
        quorum_protocol: None,
        mined_blocks: None,
        sync_status_hook: None,
    })
    .expect("handler");
    handler.start(1000);
    ForkChain { chain, blocks, handler }
}

/// One pairing of the two handlers: each runs the peer that sits on the other chain's end of a
/// pipe, with a handler that returns at once.
async fn pair_forks(protocol: u32, no_fork: &ForkChain, pro_fork: &ForkChain, results: usize) -> Vec<Result<(), String>> {
    let pool = MockTxPool::new();
    let pair = PeerPair::new(protocol, 1, 2, pool.clone(), pool);
    let (peer_no_fork, peer_pro_fork) = (pair.a.clone(), pair.b.clone());
    let done: ethp::Handler = Arc::new(|_| Box::pin(async { Ok(()) }));
    let (h1, h2) = (no_fork.handler.clone(), pro_fork.handler.clone());
    let (d1, d2) = (done.clone(), done);
    let t1 = tokio::spawn(async move { h1.run_eth_peer(peer_pro_fork, d1).await });
    let t2 = tokio::spawn(async move { h2.run_eth_peer(peer_no_fork, d2).await });
    let mut out = vec![];
    for t in [t1, t2].into_iter().take(results.max(2)) {
        out.push(match tokio::time::timeout(WAIT, t).await {
            Ok(r) => r.unwrap().map_err(|e| e.to_string()),
            Err(_) => Err("handler timeout".to_string()),
        });
    }
    pair.close();
    out
}

async fn fork_id_split(protocol: u32) {
    let config_no_fork = ChainConfig { homestead_block: Some(U256::from(1u64)), ..Default::default() };
    let config_pro_fork = ChainConfig {
        homestead_block: Some(U256::from(1u64)),
        eip150_block: Some(U256::from(2u64)),
        eip155_block: Some(U256::from(2u64)),
        eip158_block: Some(U256::from(2u64)),
        byzantium_block: Some(U256::from(3u64)),
        ..Default::default()
    };
    let (no_fork, pro_fork) = (fork_chain(config_no_fork), fork_chain(config_pro_fork));

    // Both nodes should allow the other to connect (same genesis, next fork is the same)
    for r in pair_forks(protocol, &no_fork, &pro_fork, 2).await {
        r.unwrap_or_else(|e| panic!("frontier nofork <-> profork failed: {e}"));
    }
    // Progress into Homestead. Fork's match, so we don't care what the future holds
    no_fork.chain.insert_chain(&no_fork.blocks[..1]).1.expect("insert");
    pro_fork.chain.insert_chain(&pro_fork.blocks[..1]).1.expect("insert");
    for r in pair_forks(protocol, &no_fork, &pro_fork, 2).await {
        r.unwrap_or_else(|e| panic!("homestead nofork <-> profork failed: {e}"));
    }
    // Progress into Spurious. Forks mismatch, signalling differing chains, reject
    no_fork.chain.insert_chain(&no_fork.blocks[1..2]).1.expect("insert");
    pro_fork.chain.insert_chain(&pro_fork.blocks[1..2]).1.expect("insert");
    let results = pair_forks(protocol, &no_fork, &pro_fork, 2).await;
    for r in &results {
        assert_ne!(r.as_ref().err().map(|e| e.as_str()), Some("handler timeout"), "split peers not rejected");
    }
    let successes = results.iter().filter(|r| r.is_ok()).count();
    assert!(successes < 2, "fork ID rejection didn't happen");

    no_fork.handler.stop().await;
    pro_fork.handler.stop().await;
    no_fork.chain.stop();
    pro_fork.chain.stop();
}

/// Tests that peers are correctly accepted (or rejected) based on the advertised fork IDs in the
/// protocol handshake.
#[tokio::test(flavor = "multi_thread")]
async fn fork_id_split65() {
    fork_id_split(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn fork_id_split66() {
    fork_id_split(ETH66).await
}

// --- TestRecvTransactions --------------------------------------------------------------------

/// Tests that received transactions are added to the local pool.
async fn recv_transactions(protocol: u32) {
    // Create a message handler, configure it to accept transactions and watch them
    let handler = TestHandler::new();
    handler.handler.set_accept_txs(); // mark synced to accept transactions
    let (txs, _sub) = handler.txpool.feed.subscribe();

    // Create a source peer to send messages through and a sink handler to receive them
    let pair = PeerPair::new(protocol, 1, 2, handler.txpool.clone(), handler.txpool.clone());
    let (src, sink) = (pair.a.clone(), pair.b.clone());
    handler.run_peer(sink);
    // Run the handshake locally to avoid spinning up a source handler
    handler.handshake_remote(&src).await.expect("failed to run protocol handshake");

    // Send the transaction to the sink and verify that it's added to the tx pool
    let tx = test_tx(0, vec![]);
    src.send_transactions(&[tx.clone()]).await.expect("failed to send transaction");
    match recv_timeout(&txs, WAIT).await {
        Some(event) => {
            assert_eq!(event.txs.len(), 1, "wrong number of added transactions");
            assert_eq!(event.txs[0].hash(), tx.hash(), "added wrong tx hash");
        }
        None => panic!("no NewTxsEvent received within {WAIT:?}"),
    }
    pair.close();
    handler.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recv_transactions65() {
    recv_transactions(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn recv_transactions66() {
    recv_transactions(ETH66).await
}

// --- TestSendTransactions --------------------------------------------------------------------

/// This test checks that pending transactions are sent.
async fn send_transactions(protocol: u32) {
    // Create a message handler and fill the pool with big transactions
    let handler = TestHandler::new();
    let insert: Vec<Arc<Transaction>> = (0..100u64).map(|nonce| test_tx(nonce, vec![0; (quorum_eth::sync::TXSYNC_PACK_SIZE / 10) as usize])).collect();
    handler.txpool.add_remotes_dyn(insert.clone());
    tokio::time::sleep(Duration::from_millis(250)).await; // Wait until tx events get out of the system

    // Create a source handler to send messages through and a sink peer to receive them
    let pair = PeerPair::new(protocol, 1, 2, handler.txpool.clone(), handler.txpool.clone());
    let (src, sink) = (pair.a.clone(), pair.b.clone());
    handler.run_peer(src);
    // Run the handshake locally to avoid spinning up a source handler
    handler.handshake_remote(&sink).await.expect("failed to run protocol handshake");

    // After the handshake completes, the source handler should stream the sink the
    // transactions, subscribe to all inbound network events
    let backend = TestEthHandler::new();
    let mut anns = backend.tx_announces.subscribe();
    let mut bcasts = backend.tx_broadcasts.subscribe();
    backend.handle_peer(sink);

    // Make sure we get all the transactions on the correct channels
    let mut seen = std::collections::HashSet::new();
    while seen.len() < insert.len() {
        tokio::select! {
            hashes = anns.recv() => {
                for hash in hashes.expect("announcements") {
                    assert!(seen.insert(hash), "duplicate transaction announced: {hash:x}");
                }
            }
            _ = bcasts.recv() => panic!("initial tx broadcast received on post eth/65"),
            _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("announcements timed out: have {}, want {}", seen.len(), insert.len()),
        }
    }
    for tx in &insert {
        assert!(seen.contains(&tx.hash()), "missing transaction: {:x}", tx.hash());
    }
    pair.close();
    handler.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn send_transactions65() {
    send_transactions(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn send_transactions66() {
    send_transactions(ETH66).await
}

// --- TestTransactionPropagation --------------------------------------------------------------

/// Tests that transactions get propagated to all attached peers, either via direct broadcasts or
/// via announcements/retrievals.
async fn transaction_propagation(protocol: u32) {
    // Create a source handler to send transactions from and a number of sinks to receive them.
    // We need multiple sinks since a one-to-one peering would broadcast all transactions without
    // announcement.
    let source = TestHandler::new();
    let mut sinks = vec![];
    for _ in 0..10 {
        let sink = TestHandler::new();
        sink.handler.set_accept_txs(); // mark synced to accept transactions
        sinks.push(sink);
    }
    // Interconnect all the sink handlers with the source handler
    let mut pairs = vec![];
    for (i, sink) in sinks.iter().enumerate() {
        let pair = PeerPair::new(protocol, i as u8, 0, source.txpool.clone(), sink.txpool.clone());
        source.run_peer(pair.a.clone());
        sink.run_peer(pair.b.clone());
        pairs.push(pair);
    }
    // Subscribe to all the transaction pools
    let rxs: Vec<_> = sinks.iter().map(|s| s.txpool.feed.subscribe()).collect();

    // Fill the source pool with transactions and wait for them at the sinks
    let txs: Vec<Arc<Transaction>> = (0..1024u64).map(|nonce| test_tx(nonce, vec![])).collect();
    source.txpool.add_remotes_dyn(txs.clone());

    // Iterate through all the sinks and ensure they all got the transactions
    for (i, (rx, _)) in rxs.iter().enumerate() {
        let mut arrived = 0;
        while arrived < txs.len() {
            match recv_timeout(rx, WAIT).await {
                Some(event) => arrived += event.txs.len(),
                None => panic!("sink {i}: transaction propagation timed out: have {arrived}, want {}", txs.len()),
            }
        }
    }
    for p in &pairs {
        p.close();
    }
    source.close().await;
    for s in &sinks {
        s.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn transaction_propagation65() {
    transaction_propagation(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn transaction_propagation66() {
    transaction_propagation(ETH66).await
}

// --- TestQuorumTransactionPropagation --------------------------------------------------------

/// Quorum: tests that transactions get propagated to all peers using TransactionMessages and not
/// PooledTransactionHashesMsg.
async fn quorum_transaction_propagation(protocol: u32) {
    let number_of_peers = 10;
    let source = TestHandler::new();
    let mut sinks = vec![];
    for _ in 0..number_of_peers {
        let sink = TestHandler::new();
        sink.handler.set_accept_txs(); // mark synced to accept transactions
        sinks.push(sink);
    }
    // create transactions
    let txs: Vec<Arc<Transaction>> = (0..1024u64).map(|nonce| test_tx(nonce, vec![])).collect();
    let want = quorum_rlp::encode(&TransactionsPacket(txs.clone()));

    // Counters to make sure peers are registered before adding transactions to pool and that
    // the messages were shared to all peers
    let registered = Arc::new(tokio::sync::Semaphore::new(0));
    let expected = Arc::new(tokio::sync::Semaphore::new(0));
    let errors: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let mut pairs = vec![];
    // Interconnect all the sink handlers with the source handler
    for (i, sink) in sinks.iter().enumerate() {
        let pair = PeerPair::new(protocol, i as u8, 0, source.txpool.clone(), sink.txpool.clone());
        let (source_peer, sink_peer) = (pair.a.clone(), pair.b.clone());
        let (h, reg, eh) = (source.handler.clone(), registered.clone(), eth_handler_of(&source.handler));
        tokio::spawn(async move {
            let handler: ethp::Handler = Arc::new(move |peer| {
                reg.add_permits(1);
                // handle using the normal way
                eh(peer)
            });
            let _ = h.run_eth_peer(source_peer, handler).await;
        });
        let (h, reg, exp, errs, rw, want) = (sink.handler.clone(), registered.clone(), expected.clone(), errors.clone(), pair.b_rw.clone(), want.clone());
        tokio::spawn(async move {
            let handler: ethp::Handler = Arc::new(move |_peer| {
                reg.add_permits(1);
                let (exp, errs, rw, want) = (exp.clone(), errs.clone(), rw.clone(), want.clone());
                Box::pin(async move {
                    // intercept the received messages to make sure is the p2p type we are looking for
                    let msg = rw.read_msg().await?;
                    if msg.code != TRANSACTIONS_MSG || msg.payload != want {
                        let e = format!("message mismatch: code {} (want {}), payload equal: {}", msg.code, TRANSACTIONS_MSG, msg.payload == want);
                        errs.lock().unwrap().push(format!("tx announce received on pre eth/65. error: {e}"));
                        return Err(quorum_p2p::peer_error::Error::msg(e));
                    }
                    exp.add_permits(1);
                    Ok(())
                })
            });
            let _ = h.run_eth_peer(sink_peer, handler).await;
        });
        pairs.push(pair);
    }
    tokio::time::timeout(WAIT, registered.acquire_many((number_of_peers * 2) as u32)).await.expect("peers registered").unwrap().forget();

    // add txs to pool
    source.txpool.add_remotes_dyn(txs);

    // wait until all messages are handled
    let r = tokio::time::timeout(WAIT, expected.acquire_many(number_of_peers as u32)).await;
    assert!(errors.lock().unwrap().is_empty(), "{:?}", errors.lock().unwrap());
    r.expect("every peer got the transactions message").unwrap().forget();
    for p in &pairs {
        p.close();
    }
    source.close().await;
    for s in &sinks {
        s.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn quorum_transaction_propagation64() {
    quorum_transaction_propagation(64).await
}
#[tokio::test(flavor = "multi_thread")]
async fn quorum_transaction_propagation65() {
    quorum_transaction_propagation(65).await
}

// --- TestCheckpointChallenge -----------------------------------------------------------------

/// Tests that post eth protocol handshake, clients perform a mutual checkpoint challenge to
/// validate each other's chains. Hash mismatches, or missing ones during a fast sync should lead
/// to the peer getting dropped.
async fn checkpoint_challenge(syncmode: SyncMode, checkpoint: bool, timeout: bool, empty: bool, matching: bool, drop: bool) {
    // Create a test handler and inject a CHT into it.
    let mut response: Option<Header> = None;
    let handler = TestHandler::with_config(0, syncmode, |config| {
        if checkpoint {
            let section = (rand_u64() % 500) + 1; // (rand(500)+1)*CHTFrequency - 1 is the number
            let number = section * quorum_params::CHT_FREQUENCY - 1;
            let header = Header { number: U256::from(number), extra: b"valid".to_vec(), ..Default::default() };
            config.checkpoint = Some(quorum_params::TrustedCheckpoint { section_index: section - 1, section_head: header.hash(), ..Default::default() });
            response = Some(header);
        }
    });
    // Reduce the checkpoint handshake challenge timeout
    let challenge_timeout = Duration::from_millis(250);
    handler.handler.set_sync_challenge_timeout(challenge_timeout);

    // Create a challenger peer and a challenged one
    let pair = PeerPair::new(ETH65, 1, 2, handler.txpool.clone(), handler.txpool.clone());
    let (local, remote) = (pair.a.clone(), pair.b.clone());
    handler.run_peer(local);
    // Run the handshake locally to avoid spinning up a remote handler
    handler.handshake_remote(&remote).await.expect("failed to run protocol handshake");

    // Connect a new peer and check that we receive the checkpoint challenge
    if checkpoint {
        let response = response.clone().unwrap();
        let number = ethp::header_number(&Arc::new(response.clone()));
        let want = GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number }, amount: 1, skip: 0, reverse: false };
        tokio::time::timeout(WAIT, expect_msg(&pair.b_rw, GET_BLOCK_HEADERS_MSG, &want)).await.expect("challenge arrives").unwrap_or_else(|e| panic!("challenge mismatch: {e}"));
        // Create a block to reply to the challenge if no timeout is simulated
        if !timeout {
            let answer: Vec<Arc<Header>> = if empty {
                vec![]
            } else if matching {
                vec![Arc::new(response.clone())]
            } else {
                vec![Arc::new(Header { number: response.number, ..Default::default() })]
            };
            remote.send_block_headers(&answer).await.expect("failed to answer challenge");
        }
    }
    // Wait until the test timeout passes to ensure proper cleanup
    tokio::time::sleep(challenge_timeout + Duration::from_millis(300)).await;

    // Verify that the remote peer is maintained or dropped
    let want = if drop { 0 } else { 1 };
    assert_eq!(handler.handler.peers.len(), want, "peer count mismatch");
    pair.close();
    handler.close().await;
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    u64::from_le_bytes(b)
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_challenge_table() {
    const FULL: SyncMode = SyncMode::FULL_SYNC;
    const FAST: SyncMode = SyncMode::FAST_SYNC;
    #[rustfmt::skip]
    let tests = [
        // If checkpointing is not enabled locally, don't challenge and don't drop
        (FULL, false, false, false, false, false),
        (FAST, false, false, false, false, false),
        // If checkpointing is enabled locally and remote response is empty, only drop during fast sync
        (FULL, true, false, true, false, false),
        (FAST, true, false, true, false, true), // Special case, fast sync, unsynced peer
        // If checkpointing is enabled locally and remote response mismatches, always drop
        (FULL, true, false, false, false, true),
        (FAST, true, false, false, false, true),
        // If checkpointing is enabled locally and remote response matches, never drop
        (FULL, true, false, false, true, false),
        (FAST, true, false, false, true, false),
        // If checkpointing is enabled locally and remote times out, always drop
        (FULL, true, true, false, true, true),
        (FAST, true, true, false, true, true),
    ];
    for (syncmode, checkpoint, timeout, empty, matching, drop) in tests {
        eprintln!("sync {syncmode:?} checkpoint {checkpoint} timeout {timeout} empty {empty} match {matching}");
        checkpoint_challenge(syncmode, checkpoint, timeout, empty, matching, drop).await;
    }
}

// --- TestBroadcastBlock ----------------------------------------------------------------------

/// Tests that blocks are broadcast to a sqrt number of peers only.
async fn broadcast_block(peers: usize, bcasts: usize) {
    // Create a source handler to broadcast blocks from and a number of sinks to receive them.
    let source = TestHandler::with_blocks(1);
    let sinks: Vec<_> = (0..peers).map(|_| TestEthHandler::new()).collect();

    // Interconnect all the sink handlers with the source handler
    let chain = source.chain().clone();
    let genesis = chain.genesis();
    let td = chain.get_td(&genesis.hash(), genesis.number_u64()).unwrap_or_default();
    let (fork_id, fork_filter) = (forkid::new_id_with_chain(&*chain), forkid::new_filter(chain.clone()));
    let mut pairs = vec![];
    let mut rxs = vec![];
    for (i, sink) in sinks.iter().enumerate() {
        let pair = PeerPair::new(ETH65, i as u8, 0, source.txpool.clone(), source.txpool.clone());
        source.run_peer(pair.a.clone());
        pair.b.handshake(1, td, genesis.hash(), genesis.hash(), fork_id.clone(), &fork_filter).await.expect("failed to run protocol handshake");
        rxs.push(sink.block_broadcasts.subscribe());
        sink.handle_peer(pair.b.clone());
        pairs.push(pair);
    }
    // Initiate a block propagation across the peers
    tokio::time::sleep(Duration::from_millis(100)).await;
    source.handler.broadcast_block(&chain.current_block(), true);

    // Iterate through all the sinks and ensure the correct number got the block
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    for mut rx in rxs {
        let done = done_tx.clone();
        tokio::spawn(async move {
            if rx.recv().await.is_ok() {
                let _ = done.send(());
            }
        });
    }
    let mut received = 0;
    loop {
        match tokio::time::timeout(Duration::from_millis(300), done_rx.recv()).await {
            Ok(Some(())) => received += 1,
            _ => break,
        }
    }
    assert_eq!(received, bcasts, "broadcast count mismatch (peers {peers})");
    for p in &pairs {
        p.close();
    }
    source.close().await;
}

macro_rules! broadcast_tests {
    ($($name:ident: $peers:expr, $bcasts:expr;)*) => {$(
        #[tokio::test(flavor = "multi_thread")]
        async fn $name() {
            broadcast_block($peers, $bcasts).await
        }
    )*};
}

broadcast_tests! {
    broadcast_block_1_peer: 1, 1;
    broadcast_block_2_peers: 2, 1;
    broadcast_block_3_peers: 3, 1;
    broadcast_block_4_peers: 4, 2;
    broadcast_block_5_peers: 5, 2;
    broadcast_block_9_peers: 9, 3;
    broadcast_block_12_peers: 12, 3;
    broadcast_block_16_peers: 16, 4;
    broadcast_block_26_peers: 26, 5;
    broadcast_block_100_peers: 100, 10;
}

// --- TestBroadcastMalformedBlock -------------------------------------------------------------

/// Tests that a propagated malformed block (uncles or transactions don't match with the hashes
/// in the header) gets discarded and not broadcast forward.
async fn broadcast_malformed_block(protocol: u32) {
    // Create a source handler to broadcast blocks from and a number of sinks to receive them.
    let source = TestHandler::with_blocks(1);

    // Create a source handler to send messages through and a sink peer to receive them
    let pair = PeerPair::new(protocol, 1, 2, source.txpool.clone(), source.txpool.clone());
    let (src, sink) = (pair.a.clone(), pair.b.clone());
    source.run_peer(src.clone());
    // Run the handshake locally to avoid spinning up a sink handler
    let chain = source.chain().clone();
    let genesis = chain.genesis();
    let td = chain.get_td(&genesis.hash(), genesis.number_u64()).unwrap_or_default();
    sink.handshake(1, td, genesis.hash(), genesis.hash(), forkid::new_id_with_chain(&*chain), &forkid::new_filter(chain.clone())).await.expect("failed to run protocol handshake");

    // After the handshake completes, the source handler should stream the sink the blocks,
    // subscribe to inbound network events
    let backend = TestEthHandler::new();
    let mut blocks = backend.block_broadcasts.subscribe();
    backend.handle_peer(sink);

    // Create various combinations of malformed blocks
    let head = chain.current_block();
    let mut malformed_uncles = head.header();
    malformed_uncles.uncle_hash.0[0] += 1;
    let mut malformed_transactions = head.header();
    malformed_transactions.tx_hash.0[0] += 1;
    let mut malformed_everything = head.header();
    malformed_everything.uncle_hash.0[0] += 1;
    malformed_everything.tx_hash.0[0] += 1;

    // Try to broadcast all malformations and ensure they all get discarded
    for header in [malformed_uncles, malformed_transactions, malformed_everything] {
        let block = Arc::new(Block::new_with_header(&header).with_body(&head.transactions(), &head.uncles()));
        src.send_new_block(&block, U256::from(131136u64)).await.expect("failed to broadcast block");
        if tokio::time::timeout(Duration::from_millis(100), blocks.recv()).await.is_ok() {
            panic!("malformed block forwarded");
        }
    }
    pair.close();
    source.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn broadcast_malformed_block65() {
    broadcast_malformed_block(ETH65).await
}
#[tokio::test(flavor = "multi_thread")]
async fn broadcast_malformed_block66() {
    broadcast_malformed_block(ETH66).await
}

/// Go `p2p.ExpectMsg`: reads one message and checks its code and RLP payload.
async fn expect_msg<T: quorum_rlp::Encodable + ?Sized>(rw: &Arc<MsgPipeRW>, code: u64, content: &T) -> Result<(), String> {
    let msg = rw.read_msg().await.map_err(|e| e.to_string())?;
    if msg.code != code {
        return Err(format!("message code mismatch: got {}, expected {}", msg.code, code));
    }
    if msg.payload != quorum_rlp::encode(content) {
        return Err("message payload mismatch".to_string());
    }
    Ok(())
}
