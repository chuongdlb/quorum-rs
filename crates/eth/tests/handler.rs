//! Port of `eth/protocols/eth/handler_test.go`: serving header, body and receipt queries.

mod common;

use common::*;
use quorum_common::{Hash, U256};
use quorum_eth::protocols::eth::*;
use quorum_types::{Body, Header};
use std::sync::Arc;

fn mk_hash(i: u8) -> Hash {
    Hash([i; 32])
}

fn fixture_headers(chain: &quorum_core::blockchain::BlockChain, hashes: &[Hash]) -> Vec<Header> {
    hashes.iter().map(|h| chain.get_block_by_hash(h).unwrap().header().clone()).collect()
}

async fn run_get_block_headers(version: u32) {
    let limit = MAX_HEADERS_SERVE as u64;
    let backend = TestBackend::new(MAX_HEADERS_SERVE + 15);
    let peer = TestPeer::new("peer", version, backend.clone());
    let c = backend.chain.clone();
    let hash_at = |n: u64| c.get_block_by_number(n).unwrap().hash();
    let head = c.current_block().number_u64();
    let mut unknown = Hash::default();
    for (i, b) in unknown.0.iter_mut().enumerate() {
        *b = i as u8;
    }
    let q = |origin: HashOrNumber, amount, skip, reverse| GetBlockHeadersPacket { origin, amount, skip, reverse };
    let num = |n: u64| HashOrNumber { hash: Hash::default(), number: n };
    let hsh = |h: Hash| HashOrNumber { hash: h, number: 0 };

    let tests: Vec<(GetBlockHeadersPacket, Vec<Hash>)> = vec![
        // A single random block should be retrievable by hash and number too
        (q(hsh(hash_at(limit / 2)), 1, 0, false), vec![hash_at(limit / 2)]),
        (q(num(limit / 2), 1, 0, false), vec![hash_at(limit / 2)]),
        // Multiple headers should be retrievable in both directions
        (q(num(limit / 2), 3, 0, false), vec![hash_at(limit / 2), hash_at(limit / 2 + 1), hash_at(limit / 2 + 2)]),
        (q(num(limit / 2), 3, 0, true), vec![hash_at(limit / 2), hash_at(limit / 2 - 1), hash_at(limit / 2 - 2)]),
        // Multiple headers with skip lists should be retrievable
        (q(num(limit / 2), 3, 3, false), vec![hash_at(limit / 2), hash_at(limit / 2 + 4), hash_at(limit / 2 + 8)]),
        (q(num(limit / 2), 3, 3, true), vec![hash_at(limit / 2), hash_at(limit / 2 - 4), hash_at(limit / 2 - 8)]),
        // The chain endpoints should be retrievable
        (q(num(0), 1, 0, false), vec![hash_at(0)]),
        (q(num(head), 1, 0, false), vec![c.current_block().hash()]),
        // Ensure protocol limits are honored
        (q(num(head - 1), limit + 10, 0, true), c.get_block_hashes_from_hash(&c.current_block().hash(), limit)),
        // Check that requesting more than available is handled gracefully
        (q(num(head - 4), 3, 3, false), vec![hash_at(head - 4), hash_at(head)]),
        (q(num(4), 3, 3, true), vec![hash_at(4), hash_at(0)]),
        // Check that requesting more than available is handled gracefully, even if mid skip
        (q(num(head - 4), 3, 2, false), vec![hash_at(head - 4), hash_at(head - 1)]),
        (q(num(4), 3, 2, true), vec![hash_at(4), hash_at(1)]),
        // Check a corner case where requesting more can iterate past the endpoints
        (q(num(2), 5, 0, true), vec![hash_at(2), hash_at(1), hash_at(0)]),
        // Check a corner case where skipping overflow loops back into the chain start
        (q(hsh(hash_at(3)), 2, u64::MAX - 1, false), vec![hash_at(3)]),
        // Check a corner case where skipping overflow loops back to the same header
        (q(hsh(hash_at(1)), 2, u64::MAX, false), vec![hash_at(1)]),
        // Check that non existing headers aren't returned
        (q(hsh(unknown), 1, 0, false), vec![]),
        (q(num(head + 1), 1, 0, false), vec![]),
    ];
    for (i, (mut query, expect)) in tests.into_iter().enumerate() {
        let headers = BlockHeadersPacket(fixture_headers(&c, &expect));
        let send_and_expect = |query: GetBlockHeadersPacket, id: u64| {
            let (peer, headers) = (&peer, headers.clone());
            async move {
                if version <= ETH65 {
                    peer.send(GET_BLOCK_HEADERS_MSG, &query).await;
                    peer.expect(BLOCK_HEADERS_MSG, &headers).await
                } else {
                    peer.send(GET_BLOCK_HEADERS_MSG, &Packet66 { request_id: id, packet: query }).await;
                    peer.expect(BLOCK_HEADERS_MSG, &Packet66 { request_id: id, packet: headers }).await
                }
            }
        };
        if let Err(e) = send_and_expect(query, 123).await {
            panic!("test {i}: headers mismatch: {e}");
        }
        // If the test used number origins, repeat with hashes as the too
        if query.origin.hash == Hash::default() {
            if let Some(origin) = c.get_block_by_number(query.origin.number) {
                query.origin = HashOrNumber { hash: origin.hash(), number: 0 };
                if let Err(e) = send_and_expect(query, 456).await {
                    panic!("test {i}: headers mismatch (hash origin): {e}");
                }
            }
        }
    }
    peer.close();
    backend.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_headers65() {
    run_get_block_headers(ETH65).await
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_headers66() {
    run_get_block_headers(ETH66).await
}

async fn run_get_block_bodies(version: u32) {
    let limit = MAX_BODIES_SERVE;
    let backend = TestBackend::new(MAX_BODIES_SERVE + 15);
    let peer = TestPeer::new("peer", version, backend.clone());
    let c = backend.chain.clone();
    // (random, explicit, available, expected)
    let genesis = c.genesis().hash();
    let current = c.current_block().hash();
    let h1 = c.get_block_by_number(1).unwrap().hash();
    let h10 = c.get_block_by_number(10).unwrap().hash();
    let h100 = c.get_block_by_number(100).unwrap().hash();
    let z = Hash::default();
    let tests: Vec<(usize, Vec<Hash>, Vec<bool>, usize)> = vec![
        (1, vec![], vec![], 1),
        (10, vec![], vec![], 10),
        (limit, vec![], vec![], limit),
        (limit + 1, vec![], vec![], limit),
        (0, vec![genesis], vec![true], 1),
        (0, vec![current], vec![true], 1),
        (0, vec![z], vec![false], 0),
        (0, vec![z, h1, z, h10, z, h100, z], vec![false, true, false, true, false, true, false], 3),
    ];
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for (i, (random, explicit, available, expected)) in tests.into_iter().enumerate() {
        let mut hashes = Vec::new();
        let mut bodies: Vec<Body> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..random {
            loop {
                let n = rnd(c.current_block().number_u64());
                if seen.insert(n) {
                    let block = c.get_block_by_number(n).unwrap();
                    hashes.push(block.hash());
                    if bodies.len() < expected {
                        bodies.push(Body { transactions: block.transactions().to_vec(), uncles: block.uncles().to_vec() });
                    }
                    break;
                }
            }
        }
        for (j, hash) in explicit.iter().enumerate() {
            hashes.push(*hash);
            if available[j] && bodies.len() < expected {
                let block = c.get_block_by_hash(hash).unwrap();
                bodies.push(Body { transactions: block.transactions().to_vec(), uncles: block.uncles().to_vec() });
            }
        }
        let r = if version <= ETH65 {
            peer.send(GET_BLOCK_BODIES_MSG, &GetBlockBodiesPacket(hashes)).await;
            peer.expect(BLOCK_BODIES_MSG, &BlockBodiesPacket(bodies)).await
        } else {
            peer.send(GET_BLOCK_BODIES_MSG, &Packet66 { request_id: 123, packet: GetBlockBodiesPacket(hashes) }).await;
            peer.expect(BLOCK_BODIES_MSG, &Packet66 { request_id: 123, packet: BlockBodiesPacket(bodies) }).await
        };
        if let Err(e) = r {
            panic!("test {i}: bodies mismatch: {e}");
        }
    }
    peer.close();
    backend.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_bodies65() {
    run_get_block_bodies(ETH65).await
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_bodies66() {
    run_get_block_bodies(ETH66).await
}

async fn run_get_block_receipts(version: u32) {
    let mut gen = tx_generator();
    let backend = TestBackend::with_generator(4, Some(&mut gen));
    let peer = TestPeer::new("peer", version, backend.clone());
    let c = backend.chain.clone();
    let mut hashes = Vec::new();
    let mut receipts = Vec::new();
    for i in 0..=c.current_block().number_u64() {
        let block = c.get_block_by_number(i).unwrap();
        hashes.push(block.hash());
        receipts.push(c.get_receipts_by_hash(&block.hash()).map(|r| (*r).clone()).unwrap_or_default());
    }
    let r = if version <= ETH65 {
        peer.send(GET_RECEIPTS_MSG, &GetReceiptsPacket(hashes)).await;
        peer.expect(RECEIPTS_MSG, &ReceiptsPacket(receipts)).await
    } else {
        peer.send(GET_RECEIPTS_MSG, &Packet66 { request_id: 123, packet: GetReceiptsPacket(hashes) }).await;
        peer.expect(RECEIPTS_MSG, &Packet66 { request_id: 123, packet: ReceiptsPacket(receipts) }).await
    };
    r.expect("receipts mismatch");
    // the generator made blocks with transactions: the receipts are not all empty (not vacuous)
    assert!(c.get_receipts_by_hash(&c.get_block_by_number(2).unwrap().hash()).map(|r| r.len()).unwrap_or(0) == 2);
    peer.close();
    backend.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_receipts65() {
    run_get_block_receipts(ETH65).await
}

#[tokio::test(flavor = "multi_thread")]
async fn get_block_receipts66() {
    run_get_block_receipts(ETH66).await
}

/// Go `testGetNodeData`: every hash key of the chain database is served, the nodes hash to their
/// keys and rebuild the state of every block (checked against the chain's own state).
async fn run_get_node_data(version: u32) {
    let mut gen = tx_generator();
    let backend = TestBackend::with_generator(4, Some(&mut gen));
    let peer = TestPeer::new("peer", version, backend.clone());
    // Fetch for now the entire chain db
    let mut hashes = Vec::new();
    let mut it = backend.db.new_iterator(&[], &[]);
    while it.next() {
        let key = it.key();
        if key.len() == 32 {
            hashes.push(Hash::from_slice(key));
        }
    }
    drop(it);
    assert!(hashes.len() > 10, "too few trie nodes in the test database: {}", hashes.len());
    if version <= ETH65 {
        peer.send(GET_NODE_DATA_MSG, &GetNodeDataPacket(hashes.clone())).await;
    } else {
        peer.send(GET_NODE_DATA_MSG, &Packet66 { request_id: 123, packet: GetNodeDataPacket(hashes.clone()) }).await;
    }
    use quorum_p2p::message::MsgReader;
    let msg = peer.app.read_msg().await.expect("failed to read node data response");
    assert_eq!(msg.code, NODE_DATA_MSG, "response packet code mismatch");
    let data: Vec<Vec<u8>> = if version <= ETH65 { msg.decode::<NodeDataPacket>().unwrap().0 } else { msg.decode::<Packet66<NodeDataPacket>>().unwrap().packet.0 };
    assert_eq!(data.len(), hashes.len(), "every requested node must be served");
    // Verify that all hashes correspond to the requested data, and reconstruct a state tree
    let statedb = quorum_ethdb::rawdb::new_memory_database();
    for (i, want) in hashes.iter().enumerate() {
        assert_eq!(quorum_common::keccak256(&data[i]), *want, "data hash mismatch at {i}");
        statedb.put(&want.0, &data[i]).unwrap();
    }
    let accounts = [test_addr(), addr_of(ACC1_KEY), addr_of(ACC2_KEY)];
    let mut nonzero = 0;
    for n in 0..=backend.chain.current_block().number_u64() {
        let root = backend.chain.get_block_by_number(n).unwrap().root();
        let rebuilt = quorum_state::StateDb::new(root, quorum_state::StateDatabase::new(statedb.clone())).unwrap_or_else(|e| panic!("block {n}: rebuilding the state failed: {e}"));
        let (want, _) = backend.chain.state_at(&root).unwrap();
        for (j, acc) in accounts.iter().enumerate() {
            assert_eq!(rebuilt.get_balance(acc), want.get_balance(acc), "block {n}, account {j}: balance mismatch");
            if !want.get_balance(acc).is_zero() {
                nonzero += 1;
            }
        }
    }
    assert!(nonzero > 5, "the rebuilt states must hold balances (non-vacuous)");
    peer.close();
    backend.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn get_node_data65() {
    run_get_node_data(ETH65).await
}

#[tokio::test(flavor = "multi_thread")]
async fn get_node_data66() {
    run_get_node_data(ETH66).await
}

/// Go `msg.Decode` is a stream decode: bytes after the first value are tolerated, so a request
/// with trailing bytes is served; Go's `int(query.Amount)` turns amounts >= 2^63 negative, which
/// serves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn trailing_bytes_and_huge_amount() {
    let backend = TestBackend::new(20);
    let peer = TestPeer::new("peer", ETH65, backend.clone());
    let q = GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number: 3 }, amount: 2, skip: 0, reverse: false };
    let want = BlockHeadersPacket(vec![backend.chain.get_header_by_number(3).unwrap().as_ref().clone(), backend.chain.get_header_by_number(4).unwrap().as_ref().clone()]);
    let mut payload = quorum_rlp::encode(&q);
    payload.extend_from_slice(&[0xde, 0xad]);
    quorum_p2p::message::MsgWriter::write_msg(&*peer.app, quorum_p2p::message::Msg::new(GET_BLOCK_HEADERS_MSG, payload)).await.unwrap();
    peer.expect(BLOCK_HEADERS_MSG, &want).await.expect("request with trailing bytes must be served");
    let huge = GetBlockHeadersPacket { amount: 1 << 63, ..q.clone() };
    peer.send(GET_BLOCK_HEADERS_MSG, &huge).await;
    peer.expect(BLOCK_HEADERS_MSG, &BlockHeadersPacket(vec![])).await.expect("amount >= 2^63 is negative in Go");
    let max = GetBlockHeadersPacket { amount: u64::MAX, ..q };
    peer.send(GET_BLOCK_HEADERS_MSG, &max).await;
    peer.expect(BLOCK_HEADERS_MSG, &BlockHeadersPacket(vec![])).await.expect("amount u64::MAX is -1 in Go");
    peer.close();
    backend.close();
}
