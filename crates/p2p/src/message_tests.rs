//! Ports of `p2p/message_test.go`.
//!
//! `TestEOFSignal` has no counterpart: message payloads are owned buffers here, so there is no
//! `eofSignal` reader.

use crate::message::*;
use crate::peer_error::Error;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn example_msg_pipe() {
    let (rw1, rw2) = msg_pipe();
    tokio::spawn(async move {
        // Send(rw1, 8, [][]byte{{0, 0}}) and Send(rw1, 5, [][]byte{{1, 1}})
        send_with_no_encoding(&rw1, 8, &[0xc4, 0x82, 0, 0]).await.unwrap();
        send_with_no_encoding(&rw1, 5, &[0xc4, 0x82, 1, 1]).await.unwrap();
        rw1.close();
    });
    let mut out = Vec::new();
    while let Ok(msg) = rw2.read_msg().await {
        out.push((msg.code, msg.payload.clone()));
    }
    assert_eq!(out, vec![(8, vec![0xc4, 0x82, 0, 0]), (5, vec![0xc4, 0x82, 1, 1])]);
}

#[tokio::test]
async fn msg_pipe_unblock_write() {
    for _ in 0..100 {
        let (rw1, rw2) = msg_pipe();
        let rw1 = Arc::new(rw1);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let w = rw1.clone();
        tokio::spawn(async move {
            let r = send_items(&*w, 1, &[]).await;
            let _ = tx.send(r);
        });
        tokio::task::yield_now().await;
        rw2.close();
        let r = tokio::time::timeout(Duration::from_millis(200), rx).await.expect("write didn't unblock").unwrap();
        match r {
            Err(Error::PipeClosed) => {}
            Err(e) => panic!("EncodeMsg returned wrong error: got {e}, want {}", Error::PipeClosed),
            Ok(()) => panic!("EncodeMsg returned nil error"),
        }
    }
}

/// This test should panic if concurrent close isn't implemented correctly.
#[tokio::test]
async fn msg_pipe_concurrent_close() {
    let (rw1, _rw2) = msg_pipe();
    let rw1 = Arc::new(rw1);
    let hs: Vec<_> = (0..10)
        .map(|_| {
            let r = rw1.clone();
            tokio::spawn(async move { r.close() })
        })
        .collect();
    for h in hs {
        h.await.unwrap();
    }
}

#[tokio::test]
async fn expect_msg_errors() {
    let (rw1, rw2) = msg_pipe();
    let (rw1, rw2) = (Arc::new(rw1), Arc::new(rw2));
    let w = rw1.clone();
    tokio::spawn(async move { send_with_no_encoding(&*w, 4, &[0xc1, 0x01]).await });
    let e = expect_msg_raw(&*rw2, 5, None).await.unwrap_err();
    assert_eq!(e.to_string(), "message code mismatch: got 4, expected 5");
    let w = rw1.clone();
    tokio::spawn(async move { send_with_no_encoding(&*w, 4, &[0xc1, 0x01]).await });
    let e = expect_msg_raw(&*rw2, 4, Some(vec![0xc2, 1, 2])).await.unwrap_err();
    assert_eq!(e.to_string(), "message size mismatch: got 2, want 3");
    let w = rw1.clone();
    tokio::spawn(async move { send_with_no_encoding(&*w, 4, &[0xc1, 0x01]).await });
    let e = expect_msg_raw(&*rw2, 4, Some(vec![0xc1, 2])).await.unwrap_err();
    assert_eq!(e.to_string(), "message payload mismatch:\ngot:  c101\nwant: c102");
}
