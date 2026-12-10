//! Ports of `p2p/transport_test.go`.

use crate::message::{expect_msg_raw, msg_pipe, send_with_no_encoding, Msg, MsgWriter};
use crate::peer::{BASE_PROTOCOL_MAX_MSG_SIZE, DISC_MSG, HANDSHAKE_MSG};
use crate::peer_error::{DiscReason, Error, PeerError, ERR_INVALID_MSG};
use crate::protocol::Cap;
use crate::test_util::newkey;
use crate::transport::{new_rlpx, read_protocol_handshake, BoxStream, ProtoHandshake, Transport};

fn cap(n: &str, v: u64) -> Cap {
    Cap { name: n.into(), version: v }
}

#[tokio::test]
async fn protocol_handshake() {
    let (prv0, prv1) = (newkey(), newkey());
    let pub0 = prv0.public_key().to_uncompressed()[1..].to_vec();
    let pub1 = prv1.public_key().to_uncompressed()[1..].to_vec();
    let hs0 = ProtoHandshake { version: 3, id: pub0, caps: vec![cap("a", 0), cap("b", 2)], ..Default::default() };
    let hs1 = ProtoHandshake { version: 3, id: pub1, caps: vec![cap("c", 1), cap("d", 3)], ..Default::default() };

    let (fd0, fd1) = tokio::io::duplex(1 << 16);
    let (hs0c, hs1c) = (hs0.clone(), hs1.clone());
    let (pk0, pk1) = (prv0.public_key(), prv1.public_key());
    let dial = tokio::spawn(async move {
        let frame = new_rlpx(Box::new(fd0) as BoxStream, Some(pk1));
        let rpubkey = frame.do_enc_handshake(&prv0).await.expect("dial side enc handshake failed");
        assert_eq!(rpubkey, pk1, "dial side remote pubkey mismatch");
        let mut phs = frame.do_proto_handshake(&hs0c).await.expect("dial side proto handshake error");
        phs.rest = vec![];
        assert_eq!(phs, hs1c, "dial side proto handshake mismatch");
        frame.close(&Error::Disc(DiscReason::DiscQuitting)).await;
    });
    let listen = tokio::spawn(async move {
        let rlpx = new_rlpx(Box::new(fd1) as BoxStream, None);
        let rpubkey = rlpx.do_enc_handshake(&prv1).await.expect("listen side enc handshake failed");
        assert_eq!(rpubkey, pk0, "listen side remote pubkey mismatch");
        let mut phs = rlpx.do_proto_handshake(&hs1).await.expect("listen side proto handshake error");
        phs.rest = vec![];
        assert_eq!(phs, hs0, "listen side proto handshake mismatch");
        // ExpectMsg(rlpx, discMsg, []DiscReason{DiscQuitting})
        expect_msg_raw(&rlpx, DISC_MSG, Some(vec![0xc1, 0x08])).await.expect("error receiving disconnect");
    });
    dial.await.unwrap();
    listen.await.unwrap();
}

#[tokio::test]
async fn protocol_handshake_errors() {
    struct T {
        code: u64,
        payload: Vec<u8>,
        err: Error,
    }
    // msg: make([]byte, baseProtocolMaxMsgSize+2) encodes to 2051 bytes; []byte{1,2,3} to 0x83 01 02 03
    let mut big = vec![0xb9, 0x08, 0x02];
    big.extend(vec![0u8; BASE_PROTOCOL_MAX_MSG_SIZE as usize + 2]);
    let tests = vec![
        T { code: DISC_MSG, payload: vec![0xc1, 0x08], err: Error::Disc(DiscReason::DiscQuitting) },
        T { code: 0x989898, payload: vec![0x01], err: Error::msg("expected handshake, got 989898") },
        T { code: HANDSHAKE_MSG, payload: big, err: Error::msg("message too big") },
        T {
            code: HANDSHAKE_MSG,
            payload: vec![0x83, 1, 2, 3],
            err: Error::Peer(PeerError::new(ERR_INVALID_MSG, "(code 0) (size 4) rlp: expected input list for p2p.protoHandshake")),
        },
        // &protoHandshake{Version: 3}
        T {
            code: HANDSHAKE_MSG,
            payload: quorum_rlp::encode(&ProtoHandshake { version: 3, ..Default::default() }),
            err: Error::Disc(DiscReason::DiscInvalidIdentity),
        },
    ];
    for (i, test) in tests.into_iter().enumerate() {
        let (p1, p2) = msg_pipe();
        let (code, payload) = (test.code, test.payload);
        tokio::spawn(async move {
            let _ = p1.write_msg(Msg::new(code, payload)).await;
        });
        let err = read_protocol_handshake(&p2).await.unwrap_err();
        assert_eq!(err.to_string(), test.err.to_string(), "test {i}: error mismatch");
        let _ = send_with_no_encoding;
    }
}
