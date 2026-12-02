//! The Quorum parts of Go's `eth/handler.go` / `quorum_protocol.go` with a mock engine: the
//! protocol list (`quorumConsensusProtocols`), the consensus message dispatch
//! (`handleConsensusLoop`: engine first, legacy fall-through to the eth handlers), the
//! `consensus.Peer` / `consensus.Broadcaster` implementation over the eth peer (`SendConsensus`,
//! `SendQBFTConsensus`, `FindPeers`) and the `makeQuorumConsensusProtocol` wiring on
//! `EthPeerRegistered` / `EthPeerDisconnected`.

mod common;

use common::*;
use quorum_common::{Address, Hash};
use quorum_consensus::{Broadcaster, Handler as ConsensusHandler};
use quorum_eth::handler::{is_legacy_protocol, ConsensusAlgorithm, ConsensusPeer, EthBackend, Handler as EthManager, HandlerBroadcaster, HandlerConfig, PROTOCOL_MAX_MSG_SIZE};
use quorum_eth::protocols::eth::{self as ethp, *};
use quorum_p2p::enode::{new_v4, ID};
use quorum_p2p::message::{Msg, MsgReadWriter, MsgReader, MsgWriter};
use quorum_p2p::peer_error::DiscReason;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A recording `consensus.Handler`.
#[derive(Default)]
struct MockEngine {
    seen: Mutex<Vec<(Address, u64, Vec<u8>)>>,
    /// codes the engine consumes
    handles: Vec<u64>,
    /// the error returned for the code 0x13 (handled)
    fail: Option<quorum_consensus::Error>,
    broadcaster: Mutex<Option<Arc<dyn Broadcaster>>>,
}

impl ConsensusHandler for MockEngine {
    fn new_chain_head(&self) -> Result<(), quorum_consensus::Error> {
        Ok(())
    }
    fn handle_msg(&self, address: Address, data: Msg) -> Result<bool, quorum_consensus::Error> {
        self.seen.lock().unwrap().push((address, data.code, data.payload.clone()));
        if data.code == 0x13 {
            if let Some(e) = &self.fail {
                return Err(e.clone());
            }
        }
        Ok(self.handles.contains(&data.code))
    }
    fn set_broadcaster(&self, b: Arc<dyn Broadcaster>) {
        *self.broadcaster.lock().unwrap() = Some(b);
    }
}

fn manager(backend: &TestBackend, engine: Option<Arc<MockEngine>>, proto: Option<quorum_consensus::Protocol>) -> Arc<EthManager> {
    EthManager::new(HandlerConfig {
        database: backend.db.clone(),
        chain: backend.chain.clone(),
        tx_pool: backend.txpool.clone(),
        network: 1337,
        sync: quorum_eth::downloader::SyncMode::FULL_SYNC,
        checkpoint: None,
        authorization_list: HashMap::new(),
        raft_mode: false,
        consensus_handler: engine.map(|e| e as Arc<dyn ConsensusHandler>),
        consensus_algorithm: ConsensusAlgorithm::Istanbul,
        quorum_protocol: proto,
        mined_blocks: None,
        sync_status_hook: None,
    })
    .expect("handler")
}

/// A p2p peer whose node carries a public key (as every real peer's does) and the address Go
/// derives from it.
fn keyed_peer(name: &str) -> (Arc<quorum_p2p::peer::Peer>, Address) {
    let key = quorum_crypto::generate_key();
    let node = new_v4(&key.public_key(), None, 0, 0);
    (quorum_p2p::peer::new_peer_with_node(node, name, vec![]), quorum_crypto::pubkey_to_address(&key.public_key()))
}

/// Go's `quorumConsensusProtocols` for istanbul: the versions in `IstanbulProtocol` order.
#[tokio::test]
async fn istanbul_protocol_list_matches_go() {
    let backend = TestBackend::new(2);
    let h = manager(&backend, None, Some(quorum_consensus::istanbul_protocol()));
    let list: Vec<(String, u64, u64)> = h.protocols(None, None, false).unwrap().iter().map(|p| (p.name.clone(), p.version, p.length)).collect();
    let want: Vec<(String, u64, u64)> = [("eth", 66, 17), ("eth", 65, 17), ("istanbul", 100, 22), ("istanbul", 99, 18), ("istanbul", 64, 18)].iter().map(|(n, v, l)| (n.to_string(), *v, *l)).collect();
    assert_eq!(list, want);

    // a clique/ethash engine (protocol name "eth") adds nothing
    let h = manager(&backend, None, Some(quorum_consensus::clique_protocol()));
    assert_eq!(h.protocols(None, None, false).unwrap().len(), 2);
    let h = manager(&backend, None, None);
    assert_eq!(h.protocols(None, None, true).unwrap().len(), 3, "eth/66, eth/65 and snap/1");
}

#[tokio::test]
async fn missing_length_fails_where_go_panics() {
    let backend = TestBackend::new(1);
    let proto = quorum_consensus::Protocol { name: "istanbul".into(), versions: vec![100, 99], lengths: [(100u64, 22u64)].into_iter().collect() };
    let h = manager(&backend, None, Some(proto));
    let err = h.protocols(None, None, false).err().expect("error").to_string();
    assert_eq!(err, "makeProtocol for unknown version");
    let proto = quorum_consensus::Protocol { name: "istanbul".into(), versions: vec![100], lengths: HashMap::new() };
    let h = manager(&backend, None, Some(proto));
    assert_eq!(h.protocols(None, None, false).err().expect("error").to_string(), "makeQuorumConsensusProtocol for unknown version");
}

#[test]
fn legacy_protocol_table_matches_go() {
    for (name, v, want) in [("istanbul", 64, true), ("istanbul", 99, true), ("istanbul", 100, false), ("clique", 63, true), ("clique", 64, true), ("clique", 65, false), ("eth", 64, false), ("raft", 99, false)] {
        assert_eq!(is_legacy_protocol(name, v), want, "{name}/{v}");
    }
}

/// The engine sees every message first (with the address of the peer's public key); a message
/// it does not consume is dropped on a pure consensus sub-protocol; an engine error ends the
/// loop; an oversized message ends it with Go's error.
#[tokio::test]
async fn engine_gets_the_message_first() {
    let backend = TestBackend::new(2);
    let engine = Arc::new(MockEngine { handles: vec![0x11], fail: Some(quorum_istanbul::errors::ERR_UNAUTHORIZED_ADDRESS()), ..Default::default() });
    let h = manager(&backend, Some(engine.clone()), Some(quorum_consensus::istanbul_protocol()));
    let (p2p, addr) = keyed_peer("validator");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = ethp::Peer::new(100, p2p, net.clone(), backend.txpool.clone());
    let task = tokio::spawn({
        let h = h.clone();
        async move { h.handle_consensus_loop(peer, net, None).await }
    });
    // consumed
    app.write_msg(Msg::new(0x11, vec![0xc1, 0x01])).await.unwrap();
    // not consumed, no fall-through backend: ignored, the loop continues
    app.write_msg(Msg::new(0x07, vec![0xc0])).await.unwrap();
    app.write_msg(Msg::new(0x11, vec![0xc1, 0x02])).await.unwrap();
    // an error always ends the loop with that error
    app.write_msg(Msg::new(0x13, vec![0xc0])).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), task).await.expect("loop ends").unwrap();
    assert_eq!(r.unwrap_err().to_string(), "unauthorized address");
    let seen = engine.seen.lock().unwrap().clone();
    assert_eq!(seen.iter().map(|(_, c, p)| (*c, p.clone())).collect::<Vec<_>>(), vec![(0x11, vec![0xc1, 0x01]), (0x07, vec![0xc0]), (0x11, vec![0xc1, 0x02]), (0x13, vec![0xc0])]);
    assert!(seen.iter().all(|(a, _, _)| *a == addr), "the address is derived from the peer's public key");
    // the engine was given the broadcaster at construction (Go `SetBroadcaster(h)`)
    assert!(engine.broadcaster.lock().unwrap().is_some());
}

#[tokio::test]
async fn oversized_message_ends_the_loop_with_go_error() {
    let backend = TestBackend::new(1);
    let h = manager(&backend, None, None);
    let (p2p, _) = keyed_peer("p");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = ethp::Peer::new(100, p2p, net.clone(), backend.txpool.clone());
    let task = tokio::spawn({
        let h = h.clone();
        async move { h.handle_consensus_loop(peer, net, None).await }
    });
    let mut m = Msg::new(0x11, vec![]);
    m.size = PROTOCOL_MAX_MSG_SIZE + 1;
    app.write_msg(m).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), task).await.expect("loop ends").unwrap();
    assert_eq!(r.unwrap_err().to_string(), format!("message too long: {} > {}", PROTOCOL_MAX_MSG_SIZE + 1, PROTOCOL_MAX_MSG_SIZE));
}

/// A legacy protocol (istanbul/99) hands what the engine does not consume to the `eth/65` message
/// handlers, answered on the same connection without request ids; codes without an eth handler
/// are dropped.
#[tokio::test]
async fn legacy_protocol_falls_through_to_eth65_handlers() {
    let backend = TestBackend::new(10);
    let engine = Arc::new(MockEngine { handles: vec![0x11], ..Default::default() });
    let h = manager(&backend, Some(engine.clone()), Some(quorum_consensus::istanbul_protocol()));
    let (p2p, _) = keyed_peer("legacy");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = ethp::Peer::new(99, p2p, net.clone(), backend.txpool.clone());
    let eth_backend: Arc<dyn ethp::Backend> = Arc::new(EthBackend(h.clone()));
    let task = tokio::spawn({
        let h = h.clone();
        async move { h.handle_consensus_loop(peer, net, Some(eth_backend)).await }
    });
    let q = GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number: 3 }, amount: 2, skip: 0, reverse: false };
    let want = BlockHeadersPacket(vec![backend.chain.get_header_by_number(3).unwrap().as_ref().clone(), backend.chain.get_header_by_number(4).unwrap().as_ref().clone()]);
    quorum_p2p::message::send(&*app, GET_BLOCK_HEADERS_MSG, &q).await.unwrap();
    let m = tokio::time::timeout(Duration::from_secs(5), app.read_msg()).await.expect("reply").unwrap();
    assert_eq!(m.code, BLOCK_HEADERS_MSG);
    assert_eq!(m.payload, quorum_rlp::encode(&want), "eth/65 style reply: no request id although the version is 99");
    // consumed by the engine: nothing is answered
    quorum_p2p::message::send(&*app, 0x11, &vec![1u8, 2]).await.unwrap();
    // the status message code has no handler in the table: dropped
    quorum_p2p::message::send(&*app, STATUS_MSG, &vec![1u8]).await.unwrap();
    // and the loop is still alive: another request is answered
    quorum_p2p::message::send(&*app, GET_BLOCK_HEADERS_MSG, &q).await.unwrap();
    let m = tokio::time::timeout(Duration::from_secs(5), app.read_msg()).await.expect("second reply").unwrap();
    assert_eq!(m.code, BLOCK_HEADERS_MSG);
    assert_eq!(engine.seen.lock().unwrap().iter().filter(|(_, c, _)| *c == 0x11).count(), 1);
    task.abort();
}

/// `SendConsensus` / `SendQBFTConsensus` of the engine's `consensus.Peer` write exactly what Go's
/// `p2p.Send` / `p2p.SendWithNoEncoding` write to the consensus sub-protocol, from a plain thread
/// (the engine calls them from its own threads), and nothing when there is no consensus rw.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consensus_peer_writes_go_bytes() {
    let backend = TestBackend::new(1);
    let (p2p, _) = keyed_peer("v");
    let (eth_app, eth_net) = quorum_p2p::message::msg_pipe();
    let (cons_app, cons_net) = quorum_p2p::message::msg_pipe();
    let (_eth_app, cons_app) = (Arc::new(eth_app), Arc::new(cons_app));
    let peer = ethp::Peer::new(66, p2p, Arc::new(eth_net), backend.txpool.clone());
    let cp = Arc::new(ConsensusPeer::new(peer.clone(), tokio::runtime::Handle::current()));

    // without a consensus rw: Go returns nil, nothing is sent
    let c = cp.clone();
    tokio::task::spawn_blocking(move || {
        use quorum_consensus::Peer;
        c.send_consensus(0x11, &vec![1u8, 2, 3]).expect("no rw is not an error");
        c.send_qbft_consensus(0x12, &[9, 9]).expect("no rw is not an error");
    })
    .await
    .unwrap();

    peer.add_consensus_proto_rw(Arc::new(cons_net));
    // from a plain std thread, like the engine's
    let c = cp.clone();
    let t = std::thread::spawn(move || {
        use quorum_consensus::Peer;
        c.send_consensus(0x11, &vec![0xaau8, 0xbb]).unwrap();
        c.send_qbft_consensus(0x13, &[0xc2, 0x01, 0x02]).unwrap();
        // Go: `panic("implement me")`
        assert!(c.send(0x01, &vec![1u8]).is_err());
    });
    let m1 = tokio::time::timeout(Duration::from_secs(5), cons_app.read_msg()).await.expect("first").unwrap();
    let m2 = tokio::time::timeout(Duration::from_secs(5), cons_app.read_msg()).await.expect("second").unwrap();
    assert_eq!((m1.code, m1.payload), (0x11, quorum_rlp::encode(&vec![0xaau8, 0xbb])));
    assert_eq!((m2.code, m2.payload), (0x13, vec![0xc2, 0x01, 0x02]), "SendQBFTConsensus writes the payload as is");
    t.join().unwrap();
}

/// `FindPeers` returns the registered peers whose public key's address is a target with value
/// true; `Enqueue` is the block fetcher's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_peers_selects_by_address() {
    let backend = TestBackend::new(1);
    let h = manager(&backend, None, None);
    let mut addrs = vec![];
    for i in 0..3 {
        let (p2p, addr) = keyed_peer(&format!("v{i}"));
        let (_app, net) = quorum_p2p::message::msg_pipe();
        let peer = ethp::Peer::new(66, p2p, Arc::new(net), backend.txpool.clone());
        h.peers.register_peer(peer, None).unwrap();
        addrs.push(addr);
    }
    let b = HandlerBroadcaster::new(&h);
    let targets: HashMap<Address, bool> = [(addrs[0], true), (addrs[1], false), (Address::default(), true)].into_iter().collect();
    let found = b.find_peers(&targets);
    assert_eq!(found.keys().copied().collect::<Vec<_>>(), vec![addrs[0]], "only true targets of connected peers");
    let all: HashMap<Address, bool> = addrs.iter().map(|a| (*a, true)).collect();
    assert_eq!(b.find_peers(&all).len(), 3);
    // the engine can use the peers from any thread
    let p = found.get(&addrs[0]).unwrap().clone();
    let r = std::thread::spawn(move || p.send_consensus(0x11, &vec![1u8])).join().unwrap();
    assert!(r.is_ok(), "no consensus rw yet: nothing to send, no error");
}

/// `makeQuorumConsensusProtocol`'s `Run`: waits for the eth side, then attaches the consensus
/// rw to the registered eth peer; a failed eth handshake (`EthPeerDisconnected`) and a missing
/// eth peer give Go's two errors.
#[tokio::test]
async fn consensus_protocol_run_waits_for_the_eth_peer() {
    let backend = TestBackend::new(1);
    let engine = Arc::new(MockEngine { handles: vec![0x11], ..Default::default() });
    let h = manager(&backend, Some(engine.clone()), Some(quorum_consensus::istanbul_protocol()));
    let protos = h.protocols(None, None, false).unwrap();
    let istanbul100 = protos.iter().find(|p| p.name == "istanbul" && p.version == 100).unwrap().clone();

    // the eth handshake failed: the consensus protocol must exit
    let (p2p, _) = keyed_peer("a");
    let (_a, net) = quorum_p2p::message::msg_pipe();
    p2p.eth_peer_disconnected.try_send();
    let r = (istanbul100.run)(p2p, Arc::new(net)).await;
    assert_eq!(r.unwrap_err().to_string(), "eth peer was not registered");

    // registered signal without a registered peer
    let (p2p, _) = keyed_peer("b");
    let (_a, net) = quorum_p2p::message::msg_pipe();
    p2p.eth_peer_registered.try_send();
    let r = (istanbul100.run)(p2p, Arc::new(net)).await;
    assert_eq!(r.unwrap_err().to_string(), "eth peer was nil");

    // the normal path: the eth peer is in the peer set (under its full id, the first lookup by
    // the 8 byte prefix fails like in Go), the consensus rw is attached, messages reach the engine
    let (p2p, addr) = keyed_peer("c");
    let (eth_app, eth_net) = quorum_p2p::message::msg_pipe();
    let eth_app = Arc::new(eth_app);
    let eth_peer = ethp::Peer::new(66, p2p.clone(), Arc::new(eth_net), backend.txpool.clone());
    h.peers.register_peer(eth_peer.clone(), None).unwrap();
    let (cons_app, cons_net) = quorum_p2p::message::msg_pipe();
    let cons_app = Arc::new(cons_app);
    p2p.eth_peer_registered.try_send();
    let run = tokio::spawn((istanbul100.run)(p2p.clone(), Arc::new(cons_net)));
    quorum_p2p::message::send(&*cons_app, 0x11, &vec![7u8]).await.unwrap();
    for _ in 0..100 {
        if !engine.seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let seen = engine.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].0, seen[0].1), (addr, 0x11));
    // the eth peer now writes consensus messages on that rw
    // (a pipe write completes when the other side reads)
    let ep = eth_peer.clone();
    let writer = tokio::spawn(async move { ep.send_consensus(0x11, &vec![1u8, 2]).await });
    let m = tokio::time::timeout(Duration::from_secs(5), cons_app.read_msg()).await.expect("consensus message").unwrap();
    assert_eq!((m.code, m.payload), (0x11, quorum_rlp::encode(&vec![1u8, 2])));
    tokio::time::timeout(Duration::from_secs(5), writer).await.expect("write completes").unwrap().unwrap();
    let _ = eth_app;
    run.abort();
}

/// A handshake failure of `runEthPeer` signals the consensus sub-protocol through
/// `EthPeerDisconnected` and returns the handshake's error.
#[tokio::test]
async fn failed_handshake_signals_the_consensus_protocol() {
    let backend = TestBackend::new(1);
    let h = manager(&backend, None, None);
    let (p2p, _) = keyed_peer("hs");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let peer = ethp::Peer::new(66, p2p.clone(), Arc::new(net), backend.txpool.clone());
    let handler: Handler = Arc::new(|_| Box::pin(async { Ok(()) }));
    // the remote side vanishes before answering the status
    app.close();
    let r = tokio::time::timeout(Duration::from_secs(10), h.run_eth_peer(peer, handler)).await.expect("run_eth_peer returns");
    assert!(r.is_err());
    tokio::time::timeout(Duration::from_secs(1), p2p.eth_peer_disconnected.recv()).await.expect("EthPeerDisconnected was signalled");
    assert!(h.peers.is_empty());
    let _ = (DiscReason::DiscQuitting, ID::default());
}

/// Go's `ethHandler.Handle`: `Transactions` and `PooledTransactions` both go to the tx fetcher
/// (the latter as the direct reply to a request) and end up in the pool; anything else is an
/// error; `Stop` finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tx_packets_reach_the_pool_and_stop_finishes() {
    use quorum_types::{sign_tx, HomesteadSigner, Transaction};
    let backend = TestBackend::new(2);
    let h = manager(&backend, None, None);
    h.start(10);
    let key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
    let to = addr_of(ACC1_KEY);
    let mk = |nonce: u64| {
        let t = Transaction::new_transaction(nonce, to, quorum_common::U256::from(100u64), quorum_params::TX_GAS, quorum_common::U256::from(1u64), vec![]);
        Arc::new(sign_tx(&t, &HomesteadSigner, &key).unwrap())
    };
    let (direct, pooled) = (mk(0), mk(1));
    let (p2p, _) = keyed_peer("tx");
    let (_app, net) = quorum_p2p::message::msg_pipe();
    let peer = ethp::Peer::new(66, p2p, Arc::new(net), backend.txpool.clone());
    h.peers.register_peer(peer.clone(), None).unwrap();
    let b = EthBackend(h.clone());
    let wait_for = |hash: Hash| {
        let pool = backend.txpool.clone();
        async move {
            for _ in 0..200 {
                if pool.get(&hash).is_some() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            false
        }
    };
    use quorum_eth::protocols::eth::Backend as _;
    b.handle(peer.clone(), Packet::Transactions(TransactionsPacket(vec![direct.clone()]))).await.expect("Transactions");
    assert!(wait_for(direct.hash()).await, "a broadcast transaction reaches the pool");
    b.handle(peer.clone(), Packet::PooledTransactions(TransactionsPacket(vec![pooled.clone()]))).await.expect("PooledTransactions must not drop the peer");
    assert!(wait_for(pooled.hash()).await, "a pooled-transactions reply reaches the pool");
    let err = b.handle(peer.clone(), Packet::GetBlockHeaders(GetBlockHeadersPacket { origin: HashOrNumber::default(), amount: 1, skip: 0, reverse: false })).await.unwrap_err();
    assert!(err.to_string().starts_with("unexpected eth packet type"), "{err}");
    tokio::time::timeout(Duration::from_secs(15), h.stop()).await.expect("Handler::stop finishes");
}

/// `Ethereum.StartMining` marks the handler synchronised (`atomic.StoreUint32(&h.acceptTxs, 1)`):
/// until then a `Transactions` packet is dropped by the protocol handler, afterwards it reaches
/// the pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_accept_txs_enables_incoming_transactions() {
    use quorum_types::{sign_tx, HomesteadSigner, Transaction};
    let backend = TestBackend::new(2);
    let h = manager(&backend, None, None);
    h.start(10);
    assert!(!h.accept_txs(), "a fresh handler does not accept transactions");
    let key = quorum_crypto::hex_to_ecdsa(TEST_KEY).unwrap();
    let mk = |nonce: u64| {
        let t = Transaction::new_transaction(nonce, addr_of(ACC1_KEY), quorum_common::U256::from(100u64), quorum_params::TX_GAS, quorum_common::U256::from(1u64), vec![]);
        Arc::new(sign_tx(&t, &HomesteadSigner, &key).unwrap())
    };
    let (dropped, accepted) = (mk(0), mk(1));
    let (p2p, _) = keyed_peer("tx");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = ethp::Peer::new(66, p2p, net, backend.txpool.clone());
    let eb: Arc<dyn quorum_eth::protocols::eth::Backend> = Arc::new(EthBackend(h.clone()));
    let task = tokio::spawn(async move { ethp::handle(&eb, peer).await });
    let send = |tx: Arc<Transaction>| {
        let app = app.clone();
        async move { quorum_p2p::message::send(&*app, TRANSACTIONS_MSG, &TransactionsPacket(vec![tx])).await.expect("send") }
    };
    send(dropped.clone()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(backend.txpool.get(&dropped.hash()).is_none(), "a transaction received before accept_txs is dropped");

    h.set_accept_txs();
    assert!(h.accept_txs());
    send(accepted.clone()).await;
    for _ in 0..200 {
        if backend.txpool.get(&accepted.hash()).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(backend.txpool.get(&accepted.hash()).is_some(), "a transaction received after set_accept_txs reaches the pool");
    assert!(backend.txpool.get(&dropped.hash()).is_none(), "the dropped one stays dropped");
    assert!(!task.is_finished(), "the peer was not dropped for it");
    tokio::time::timeout(Duration::from_secs(15), h.stop()).await.expect("stop");
}

/// A downloader peer that accepts every request and never answers: the sync against it stays
/// active until it is cancelled.
struct StallPeer;

impl quorum_eth::downloader::peer::LightPeer for StallPeer {
    fn head(&self) -> (Hash, quorum_common::U256) {
        (Hash([1; 32]), quorum_common::U256::from(1000u64))
    }
    fn request_headers_by_hash(&self, _hash: Hash, _amount: usize, _skip: usize, _reverse: bool) -> quorum_p2p::util::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn request_headers_by_number(&self, _number: u64, _amount: usize, _skip: usize, _reverse: bool) -> quorum_p2p::util::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

impl quorum_eth::downloader::peer::Peer for StallPeer {
    fn request_bodies(&self, _hashes: Vec<Hash>) -> quorum_p2p::util::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn request_receipts(&self, _hashes: Vec<Hash>) -> quorum_p2p::util::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn request_node_data(&self, _hashes: Vec<Hash>) -> quorum_p2p::util::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Go `handleConsensusLoop`: "allow the P2P connection to remain active during sync (when the
/// engine is stopped)". An `ErrStoppedEngine` from the engine is ignored while the downloader is
/// synchronising and ends the loop otherwise; any other error always ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_engine_is_ignored_only_while_synchronising() {
    let backend = TestBackend::new(2);
    let engine = Arc::new(MockEngine { fail: Some(quorum_istanbul::errors::ERR_STOPPED_ENGINE()), ..Default::default() });
    let h = manager(&backend, Some(engine.clone()), Some(quorum_consensus::istanbul_protocol()));
    h.downloader.register_peer("stall", 66, Arc::new(StallPeer)).expect("register");
    let sync = tokio::spawn({
        let h = h.clone();
        async move { h.downloader.synchronise("stall", Hash([1; 32]), quorum_common::U256::from(1000u64), quorum_eth::downloader::SyncMode::FULL_SYNC).await }
    });
    let mut waited = 0;
    while !h.downloader.synchronising() {
        tokio::time::sleep(Duration::from_millis(10)).await;
        waited += 1;
        assert!(waited < 500, "the downloader never started synchronising");
    }

    let (p2p, _) = keyed_peer("validator");
    let (app, net) = quorum_p2p::message::msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = ethp::Peer::new(100, p2p, net.clone(), backend.txpool.clone());
    let task = tokio::spawn({
        let h = h.clone();
        async move { h.handle_consensus_loop(peer, net, None).await }
    });
    // while a sync is active the engine's stopped error is ignored, however often it comes
    for _ in 0..3 {
        app.write_msg(Msg::new(0x13, vec![0xc0])).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "the loop ended on a stopped engine during a sync");
    assert_eq!(engine.seen.lock().unwrap().len(), 3, "the engine was offered all three messages");

    // once the sync is over the same error ends the loop
    h.downloader.cancel_sync().await;
    let _ = tokio::time::timeout(Duration::from_secs(10), sync).await.expect("the sync ends after cancel");
    assert!(!h.downloader.synchronising());
    app.write_msg(Msg::new(0x13, vec![0xc0])).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), task).await.expect("loop ends").unwrap();
    assert_eq!(r.unwrap_err().to_string(), "stopped engine");
}
