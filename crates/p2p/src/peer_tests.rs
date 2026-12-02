//! Ports of `p2p/peer_test.go`.

use crate::message::*;
use crate::peer::{match_protocols, BASE_PROTOCOL_LENGTH, DISC_MSG, PING_MSG, PONG_MSG};
use crate::peer_error::{DiscReason, Error};
use crate::protocol::{run_fn, Cap, Protocol};
use crate::test_util::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn errors() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn rlp_uint_list(v: &[u8]) -> Vec<u8> {
    // RLP list of small unsigned integers
    let mut out = vec![0xc0 + v.len() as u8];
    out.extend_from_slice(v);
    out
}

#[tokio::test]
async fn peer_proto_read_msg() {
    let errs = errors();
    let e2 = errs.clone();
    let proto = Protocol::new(
        "a",
        0,
        5,
        run_fn(move |_peer, rw| {
            let errs = e2.clone();
            async move {
                for (code, v) in [(2u64, 1u8), (3, 2), (4, 3)] {
                    if let Err(e) = expect_msg_raw(&*rw, code, Some(rlp_uint_list(&[v]))).await {
                        errs.lock().unwrap().push(e.to_string());
                    }
                }
                Ok(())
            }
        }),
    );
    let (closer, rw, _, errc) = test_peer(vec![proto]).await;
    for (code, v) in [(2u64, 1u8), (3, 2), (4, 3)] {
        send_with_no_encoding(&*rw, BASE_PROTOCOL_LENGTH + code, &rlp_uint_list(&[v])).await.unwrap();
    }
    match tokio::time::timeout(Duration::from_secs(2), errc).await {
        Ok(Ok(Error::ProtocolReturned)) => {}
        Ok(Ok(e)) => panic!("peer returned error: {e}"),
        _ => panic!("receive timeout"),
    }
    assert!(errs.lock().unwrap().is_empty(), "{:?}", errs.lock().unwrap());
    closer().await;
}

#[tokio::test]
async fn peer_proto_encode_msg() {
    let errs = errors();
    let e2 = errs.clone();
    let proto = Protocol::new(
        "a",
        0,
        2,
        run_fn(move |_peer, rw| {
            let errs = e2.clone();
            async move {
                if send_items(&*rw, 2, &[]).await.is_ok() {
                    errs.lock().unwrap().push("expected error for out-of-range msg code, got nil".into());
                }
                if let Err(e) = send_items(&*rw, 1, &[rlp_item("foo"), rlp_item("bar")]).await {
                    errs.lock().unwrap().push(format!("write error: {e}"));
                }
                Ok(())
            }
        }),
    );
    let (closer, rw, _, _) = test_peer(vec![proto]).await;
    let want = rlp_list(&[rlp_item("foo"), rlp_item("bar")]);
    expect_msg_raw(&*rw, 17, Some(want)).await.unwrap();
    assert!(errs.lock().unwrap().is_empty(), "{:?}", errs.lock().unwrap());
    closer().await;
}

#[tokio::test]
async fn peer_ping() {
    let (closer, rw, _, _) = test_peer(vec![]).await;
    send_items(&*rw, PING_MSG, &[]).await.unwrap();
    expect_msg_raw(&*rw, PONG_MSG, None).await.unwrap();
    closer().await;
}

#[tokio::test]
async fn peer_disconnect() {
    let (closer, rw, _, disc) = test_peer(vec![]).await;
    send_items(&*rw, DISC_MSG, &[rlp_item(&DiscReason::DiscQuitting)]).await.unwrap();
    match tokio::time::timeout(Duration::from_millis(500), disc).await {
        Ok(Ok(Error::Disc(r))) => assert_eq!(r, DiscReason::DiscQuitting, "run returned wrong reason"),
        Ok(Ok(e)) => panic!("run returned wrong error: {e}"),
        _ => panic!("peer did not return"),
    }
    closer().await;
}

/// Tests the case when a disconnect and a protocol error arrive concurrently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_disconnect_race() {
    for _ in 0..1000 {
        let (protoclose_tx, protoclose_rx) = tokio::sync::mpsc::channel::<Error>(1);
        let (protodisc_tx, protodisc_rx) = tokio::sync::mpsc::channel::<DiscReason>(1);
        let (protoclose_rx, protodisc_rx) = (Arc::new(tokio::sync::Mutex::new(protoclose_rx)), Arc::new(tokio::sync::Mutex::new(protodisc_rx)));
        let protos = vec![
            Protocol::new(
                "closereq",
                0,
                1,
                run_fn(move |_p, _rw| {
                    let rx = protoclose_rx.clone();
                    async move { Err(rx.lock().await.recv().await.unwrap()) }
                }),
            ),
            Protocol::new(
                "disconnect",
                0,
                1,
                run_fn(move |p, _rw| {
                    let rx = protodisc_rx.clone();
                    async move {
                        let r = rx.lock().await.recv().await.unwrap();
                        p.disconnect(r).await;
                        Ok(())
                    }
                }),
            ),
        ];
        let (closer, rw, p, disc) = test_peer(protos).await;
        let rw1 = rw.clone();
        tokio::spawn(async move { send_items(&*rw1, BASE_PROTOCOL_LENGTH + 1, &[]).await });
        let rw1 = rw.clone();
        tokio::spawn(async move { send_items(&*rw1, BASE_PROTOCOL_LENGTH + 2, &[]).await });
        tokio::spawn(async move { closer().await });
        protoclose_tx.send(Error::msg("protocol closed")).await.unwrap();
        protodisc_tx.send(DiscReason::DiscAlreadyConnected).await.unwrap();
        if rand_bool() {
            let p = p.clone();
            tokio::spawn(async move { p.disconnect(DiscReason::DiscInvalidIdentity).await });
        }
        if rand_bool() {
            let rw1 = rw.clone();
            tokio::spawn(async move { send_items(&*rw1, DISC_MSG, &[rlp_item(&DiscReason::DiscQuitting)]).await });
        }
        tokio::time::timeout(Duration::from_secs(2), disc).await.expect("Peer.run took to long to return.").unwrap();
    }
}

fn rand_bool() -> bool {
    let mut b = [0u8; 1];
    getrandom::fill(&mut b).unwrap();
    b[0] & 1 == 1
}

#[tokio::test]
async fn new_peer_test() {
    let name = "nodename";
    let caps = vec![Cap { name: "foo".into(), version: 2 }, Cap { name: "bar".into(), version: 3 }];
    let id = uint_id(0x1234);
    let p = crate::new_peer(id, name, caps.clone());
    assert_eq!(p.id(), id);
    assert_eq!(p.name(), name);
    // Go sorts the caps slice in place in newPeer, so the original sees the sorted order too.
    let mut sorted = caps;
    sorted.sort();
    assert_eq!(p.caps(), sorted);
    p.disconnect(DiscReason::DiscAlreadyConnected).await; // Should not hang
}

fn protocols_of(spec: &[(&str, u64, u64)]) -> Vec<Protocol> {
    spec.iter().map(|(n, v, l)| test_protocol(n, *v, *l)).collect()
}

fn caps_from(spec: &[(&str, u64)]) -> Vec<Cap> {
    spec.iter().map(|(n, v)| Cap { name: n.to_string(), version: *v }).collect()
}

#[test]
fn match_protocols_table() {
    // (remote, local, expected: name -> (version, offset))
    #[allow(clippy::type_complexity)]
    let tests: Vec<(Vec<(&str, u64)>, Vec<(&str, u64, u64)>, Vec<(&str, u64, u64)>)> = vec![
        (vec![], vec![("a", 0, 0)], vec![]),
        (vec![("a", 0)], vec![], vec![]),
        (vec![("a", 0)], vec![("b", 0, 0)], vec![]),
        (
            vec![("local", 0), ("match1", 0), ("match2", 0)],
            vec![("match1", 0, 0), ("match2", 0, 0), ("remote", 0, 0)],
            vec![("match1", 0, 0), ("match2", 0, 0)],
        ),
        (
            vec![("aa", 0), ("ab", 0), ("bb", 0), ("ba", 0)],
            vec![("ba", 0, 0), ("bb", 0, 0), ("ab", 0, 0), ("aa", 0, 0)],
            vec![("aa", 0, 0), ("ab", 0, 0), ("ba", 0, 0), ("bb", 0, 0)],
        ),
        (vec![("", 1)], vec![("", 2, 0)], vec![]),
        (vec![("", 1), ("", 2)], vec![("", 2, 0), ("", 3, 0)], vec![("", 2, 0)]),
        (vec![("", 1), ("", 2), ("", 3), ("", 4)], vec![("", 2, 0), ("", 3, 0)], vec![("", 3, 0)]),
        (vec![("", 4), ("", 1), ("", 3), ("", 2)], vec![("", 2, 0), ("", 3, 0), ("", 1, 0)], vec![("", 3, 0)]),
        (
            vec![("", 1), ("", 2), ("", 3), ("a", 0)],
            vec![("", 1, 1), ("", 2, 2), ("", 3, 3), ("a", 0, 0)],
            vec![("", 3, 0), ("a", 0, 3)],
        ),
    ];
    for (i, (remote, local, want)) in tests.iter().enumerate() {
        let mut remote = caps_from(remote);
        let result = match_protocols(&protocols_of(local), &mut remote, None);
        assert_eq!(result.len(), want.len(), "test {i}: negotiation mismatch");
        for (name, proto) in &result {
            let m = want.iter().find(|(n, _, _)| n == name).unwrap_or_else(|| panic!("test {i}, proto '{name}': negotiated but shouldn't have"));
            assert_eq!(proto.protocol.name, m.0, "test {i}, proto '{name}': name mismatch");
            assert_eq!(proto.protocol.version, m.1, "test {i}, proto '{name}': version mismatch");
            assert_eq!(proto.offset - BASE_PROTOCOL_LENGTH, m.2, "test {i}, proto '{name}': offset mismatch");
        }
        for (name, _, _) in want {
            assert!(result.contains_key(*name), "test {i}, proto '{name}': not negotiated, should have");
        }
    }
}
