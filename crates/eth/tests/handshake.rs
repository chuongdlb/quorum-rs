//! Port of `eth/protocols/eth/handshake_test.go`.

mod common;

use common::*;
use quorum_common::Hash;
use quorum_core::forkid;
use quorum_eth::protocols::eth::*;
use quorum_p2p::enode::ID;
use quorum_p2p::message::msg_pipe;
use std::sync::Arc;

async fn run_handshake(version: u32) {
    // Create a test backend only to have some valid genesis chain
    let backend = TestBackend::new(3);
    let genesis = backend.chain.genesis();
    let head = backend.chain.current_block();
    let td = backend.chain.get_td(&head.hash(), head.number_u64()).unwrap();
    let fork_id = forkid::new_id(backend.chain.config(), &genesis.hash(), backend.chain.current_header().number.as_limbs()[0]);
    let status = |v: u32, net: u64, gen: Hash, fid: forkid::ID| StatusPacket { protocol_version: v, network_id: net, td, head: head.hash(), genesis: gen, fork_id: ForkId(fid) };

    enum Data {
        Txs,
        Status(StatusPacket),
    }
    let tests: Vec<(u64, Data, &str)> = vec![
        (TRANSACTIONS_MSG, Data::Txs, ERR_NO_STATUS_MSG),
        (STATUS_MSG, Data::Status(status(10, 1, genesis.hash(), fork_id)), ERR_PROTOCOL_VERSION_MISMATCH),
        (STATUS_MSG, Data::Status(status(version, 999, genesis.hash(), fork_id)), ERR_NETWORK_ID_MISMATCH),
        (STATUS_MSG, Data::Status(status(version, 1, Hash([3; 32]).tap_first(), fork_id)), ERR_GENESIS_MISMATCH),
        (STATUS_MSG, Data::Status(status(version, 1, genesis.hash(), forkid::ID { hash: [0, 1, 2, 3], next: 0 })), ERR_FORK_ID_REJECTED),
    ];
    for (i, (code, data, want)) in tests.into_iter().enumerate() {
        // Create the two peers to shake with each other
        let (app, net) = msg_pipe();
        let (app, net) = (Arc::new(app), Arc::new(net));
        let p = quorum_p2p::peer::new_peer(ID::default(), "peer", vec![]);
        let (peer, _q) = Peer::new_no_broadcast(version, p, net.clone(), backend.tx_pool());

        // Send the junk test with one peer, check the handshake failure
        let a = app.clone();
        tokio::spawn(async move {
            let _ = match data {
                Data::Txs => quorum_p2p::message::send(&*a, code, &TransactionsPacket(vec![])).await,
                Data::Status(s) => quorum_p2p::message::send(&*a, code, &s).await,
            };
        });
        let filter = forkid::new_filter(backend.chain.clone());
        let err = peer.handshake(1, td, head.hash(), genesis.hash(), fork_id, &filter).await;
        match err {
            Ok(()) => panic!("test {i}: protocol returned nil error, want {want:?}"),
            Err(e) => assert!(e.to_string().starts_with(want), "test {i}: wrong error: got {e:?}, want {want:?}"),
        }
        peer.close();
        app.close();
        net.close();
    }
    backend.close();
}

/// Go `common.Hash{3}`: first byte 3, rest zero.
trait TapFirst {
    fn tap_first(self) -> Hash;
}
impl TapFirst for Hash {
    fn tap_first(self) -> Hash {
        let mut h = Hash::default();
        h.0[0] = 3;
        h
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake65() {
    run_handshake(ETH65).await
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake66() {
    run_handshake(ETH66).await
}
