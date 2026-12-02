//! Port of `eth/protocols/eth/protocol_test.go`.

use quorum_common::{Address, Hash};
use quorum_eth::protocols::eth::*;
use quorum_types::{Body, Header, Log, Receipt, Transaction};
use quorum_common::U256;
use std::sync::Arc;

fn from_hex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

fn hash_from_u(n: u64) -> Hash {
    let mut h = Hash::default();
    h.0[24..].copy_from_slice(&n.to_be_bytes());
    h
}

#[test]
fn get_block_headers_data_encode_decode() {
    let mut hash = Hash::default();
    for (i, b) in hash.0.iter_mut().enumerate() {
        *b = i as u8;
    }
    let num = |n: u64| HashOrNumber { hash: Hash::default(), number: n };
    let tests: Vec<(GetBlockHeadersPacket, bool)> = vec![
        (GetBlockHeadersPacket { origin: num(314), ..Default::default() }, false),
        (GetBlockHeadersPacket { origin: HashOrNumber { hash, number: 0 }, ..Default::default() }, false),
        (GetBlockHeadersPacket { origin: num(314), amount: 314, skip: 1, reverse: true }, false),
        (GetBlockHeadersPacket { origin: HashOrNumber { hash, number: 0 }, amount: 314, skip: 1, reverse: true }, false),
        // Providing both the origin hash and origin number must fail
        (GetBlockHeadersPacket { origin: HashOrNumber { hash, number: 314 }, ..Default::default() }, true),
    ];
    for (i, (packet, fail)) in tests.into_iter().enumerate() {
        let enc = std::panic::catch_unwind(|| quorum_rlp::encode(&packet));
        if fail {
            // Go's EncodeRLP returns an error; the Rust encoder must not silently accept it
            assert!(packet.origin.check().is_err(), "test {i}: encode should have failed");
            continue;
        }
        let bytes = enc.unwrap_or_else(|_| panic!("test {i}: failed to encode packet"));
        let dec: GetBlockHeadersPacket = quorum_rlp::decode(&bytes).unwrap_or_else(|e| panic!("test {i}: failed to decode packet: {e}"));
        assert_eq!(dec, packet, "test {i}: encode decode mismatch");
    }
}

#[test]
fn eth66_empty_messages() {
    // All empty messages encodes to the same format
    let want = from_hex("c4820457c0");
    let id = 1111u64;
    let msgs: Vec<(&str, Vec<u8>)> = vec![
        ("GetBlockHeadersPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: BlockHeadersPacket(vec![]) })),
        ("BlockHeadersPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: BlockHeadersPacket(vec![]) })),
        ("GetBlockBodiesPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetBlockBodiesPacket(vec![]) })),
        ("BlockBodiesPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: BlockBodiesPacket(vec![]) })),
        ("BlockBodiesRLPPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: RawList(vec![]) })),
        ("GetNodeDataPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetNodeDataPacket(vec![]) })),
        ("NodeDataPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: NodeDataPacket(vec![]) })),
        ("GetReceiptsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetReceiptsPacket(vec![]) })),
        ("ReceiptsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: ReceiptsPacket(vec![]) })),
        ("GetPooledTransactionsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetPooledTransactionsPacket(vec![]) })),
        ("PooledTransactionsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: TransactionsPacket(vec![]) })),
        ("PooledTransactionsRLPPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: RawList(vec![]) })),
    ];
    for (name, have) in msgs {
        assert_eq!(hex::encode(&have), hex::encode(&want), "type {name}");
    }
}

#[test]
fn eth66_messages() {
    let header = Header { difficulty: U256::from(2222u64), number: U256::from(3333u64), gas_limit: 4444, gas_used: 5555, time: 6666, extra: vec![0x77, 0x88], ..Default::default() };
    let mut txs: Vec<Arc<Transaction>> = Vec::new();
    let mut tx_rlps: Vec<Vec<u8>> = Vec::new();
    for hexrlp in [
        "f867088504a817c8088302e2489435353535353535353535353535353535353535358202008025a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c12a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c10",
        "f867098504a817c809830334509435353535353535353535353535353535353535358202d98025a052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afba052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afb",
    ] {
        let rlpdata = from_hex(hexrlp);
        let tx: Transaction = quorum_rlp::decode(&rlpdata).unwrap();
        txs.push(Arc::new(tx));
        tx_rlps.push(rlpdata);
    }
    let body = Body { transactions: txs.clone(), uncles: vec![header.clone()] };
    let body_rlp = quorum_rlp::encode(&body);

    let hashes = vec![hash_from_u(0xdeadc0de), hash_from_u(0xfeedbeef)];
    let byte_slices = vec![from_hex("deadc0de"), from_hex("feedbeef")];
    let receipts = vec![Receipt {
        status: 0,
        cumulative_gas_used: 1,
        logs: vec![Log { address: Address::from_slice(&[0x11]), topics: vec![hash_from_u(0xdead), hash_from_u(0xbeef)], data: vec![0x01, 0x00, 0xff], ..Default::default() }],
        tx_hash: hashes[0],
        contract_address: Address::from_slice(&[0x01, 0x11, 0x11]),
        gas_used: 111111,
        ..Default::default()
    }];
    let mut receipts_rlp = Vec::new();
    quorum_rlp::encode_slice(&mut receipts_rlp, &receipts);
    let id = 1111u64;

    let bodies_want = "f902dc820457f902d6f902d3f8d2f867088504a817c8088302e2489435353535353535353535353535353535353535358202008025a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c12a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c10f867098504a817c809830334509435353535353535353535353535353535353535358202d98025a052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afba052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afbf901fcf901f9a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000940000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000b90100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008208ae820d0582115c8215b3821a0a827788a00000000000000000000000000000000000000000000000000000000000000000880000000000000000";
    let headers_want = "f90202820457f901fcf901f9a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000940000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000b90100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008208ae820d0582115c8215b3821a0a827788a00000000000000000000000000000000000000000000000000000000000000000880000000000000000";
    let hash_list = "f847820457f842a000000000000000000000000000000000000000000000000000000000deadc0dea000000000000000000000000000000000000000000000000000000000feedbeef";
    let receipts_want = "f90172820457f9016cf90169f901668001b9010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000f85ff85d940000000000000000000000000000000000000011f842a0000000000000000000000000000000000000000000000000000000000000deada0000000000000000000000000000000000000000000000000000000000000beef830100ff";
    let txs_want = "f8d7820457f8d2f867088504a817c8088302e2489435353535353535353535353535353535353535358202008025a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c12a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c10f867098504a817c809830334509435353535353535353535353535353535353535358202d98025a052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afba052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afb";

    let cases: Vec<(&str, Vec<u8>, String)> = vec![
        ("GetBlockHeadersPacket66 hash", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetBlockHeadersPacket { origin: HashOrNumber { hash: hashes[0], number: 0 }, amount: 5, skip: 5, reverse: false } }), "e8820457e4a000000000000000000000000000000000000000000000000000000000deadc0de050580".into()),
        ("GetBlockHeadersPacket66 number", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number: 9999 }, amount: 5, skip: 5, reverse: false } }), "ca820457c682270f050580".into()),
        ("BlockHeadersPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: BlockHeadersPacket(vec![header.clone()]) }), headers_want.into()),
        ("GetBlockBodiesPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetBlockBodiesPacket(hashes.clone()) }), hash_list.into()),
        ("BlockBodiesPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: BlockBodiesPacket(vec![body]) }), bodies_want.into()),
        ("BlockBodiesRLPPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: RawList(vec![body_rlp]) }), bodies_want.into()),
        ("GetNodeDataPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetNodeDataPacket(hashes.clone()) }), hash_list.into()),
        ("NodeDataPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: NodeDataPacket(byte_slices) }), "ce820457ca84deadc0de84feedbeef".into()),
        ("GetReceiptsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetReceiptsPacket(hashes.clone()) }), hash_list.into()),
        ("ReceiptsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: ReceiptsPacket(vec![receipts]) }), receipts_want.into()),
        ("ReceiptsRLPPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: RawList(vec![receipts_rlp]) }), receipts_want.into()),
        ("GetPooledTransactionsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: GetPooledTransactionsPacket(hashes.clone()) }), hash_list.into()),
        ("PooledTransactionsPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: TransactionsPacket(txs) }), txs_want.into()),
        ("PooledTransactionsRLPPacket66", quorum_rlp::encode(&Packet66 { request_id: id, packet: RawList(tx_rlps) }), txs_want.into()),
    ];
    for (name, have, want) in cases {
        assert_eq!(hex::encode(&have), want, "type {name}");
    }
}
