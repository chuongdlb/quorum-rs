//! Port of Go `rpc/http_test.go` and `rpc/websocket_test.go`.

mod common;

use common::*;
use futures_util::{SinkExt, StreamExt};
use hyper::http::{HeaderMap, HeaderValue, Method, StatusCode};
use quorum_rpc::http::{http_error, validate_request, MAX_REQUEST_CONTENT_LENGTH};
use quorum_rpc::websocket::{dial_websocket, ws_client_headers, WS_MESSAGE_SIZE_LIMIT};
use quorum_rpc::{Context, Error, Server};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const CONTENT_TYPE: &str = "application/json";

fn confirm_request_validation_code(method: Method, content_type: &str, body_len: usize, expected: u16) {
    let mut h = HeaderMap::new();
    if !content_type.is_empty() {
        h.insert("content-type", HeaderValue::from_str(content_type).unwrap());
    }
    h.insert("content-length", HeaderValue::from_str(&body_len.to_string()).unwrap());
    let res = validate_request(&method, &h);
    let code = match &res {
        Ok(()) => 0,
        Err((c, _)) => *c,
    };
    assert_eq!(code, expected, "response status code");
}

#[test]
fn http_error_response_with_delete() {
    confirm_request_validation_code(Method::DELETE, CONTENT_TYPE, 0, 405);
}

#[test]
fn http_error_response_with_put() {
    confirm_request_validation_code(Method::PUT, CONTENT_TYPE, 0, 405);
}

#[test]
fn http_error_response_with_max_content_length() {
    // Go builds a []rune body, which Go's httptest encodes as 4 bytes per rune; the length
    // check only needs the size to exceed the limit.
    confirm_request_validation_code(Method::POST, CONTENT_TYPE, MAX_REQUEST_CONTENT_LENGTH + 1, 413);
}

#[test]
fn http_error_response_with_empty_content_type() {
    confirm_request_validation_code(Method::POST, "", 0, 415);
}

#[test]
fn http_error_response_with_valid_request() {
    confirm_request_validation_code(Method::POST, CONTENT_TYPE, 0, 0);
}

async fn raw_status(addr: std::net::SocketAddr, request: &str) -> u16 {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    within(10, "http response", async {
        let mut b = [0u8; 4096];
        loop {
            let n = s.read(&mut b).await.unwrap();
            buf.extend_from_slice(&b[..n]);
            if n == 0 || buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
    })
    .await;
    let line = String::from_utf8_lossy(&buf);
    line.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_response_with_empty_get() {
    let s = Arc::new(Server::new());
    let hs = http_test_server(rpc_http_handler(&s)).await;
    let code = raw_status(hs.addr(), "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    assert_eq!(code, 200, "response status code");
}

/// This checks that `MAX_REQUEST_CONTENT_LENGTH` is not applied to the response of a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_resp_body_unlimited() {
    let resp_length = MAX_REQUEST_CONTENT_LENGTH * 3;
    let s = Arc::new(Server::new());
    s.register_name("test", &large_resp_service(resp_length)).unwrap();
    let hs = http_test_server(rpc_http_handler(&s)).await;
    let c = quorum_rpc::dial_http(&format!("http://{}", hs.addr())).await.unwrap();
    let r: String = c.call("test_largeResp", ()).await.unwrap();
    assert_eq!(r.len(), resp_length, "response has wrong length");
    c.close().await;
    s.stop();
}

/// An HTTP error results in an `HttpError` with the expected attributes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_error_response() {
    let hs = http_test_server(Arc::new(|_req| Box::pin(async { http_error(StatusCode::IM_A_TEAPOT, "error has occurred!") }))).await;
    let c = quorum_rpc::dial_http(&format!("http://{}", hs.addr())).await.unwrap();
    let err = c.call::<String, _>("test_method", ()).await.expect_err("error was expected");
    match &err {
        Error::Http(e) => {
            assert_eq!(e.status_code, 418);
            assert_eq!(e.status, "418 I'm a teapot");
            assert_eq!(String::from_utf8_lossy(&e.body), "error has occurred!\n");
        }
        other => panic!("unexpected error type {other:?}"),
    }
    assert_eq!(err.to_string(), "418 I'm a teapot: error has occurred!\n");
}

// ----- websocket -----

#[test]
fn websocket_client_headers() {
    let (endpoint, header) = ws_client_headers("wss://testuser:test-PASS_01@example.com:1234", "https://example.com").unwrap();
    assert_eq!(endpoint, "wss://example.com:1234", "User should have been stripped from the URL");
    let get = |k: &str| header.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    assert_eq!(get("authorization").as_deref(), Some("Basic dGVzdHVzZXI6dGVzdC1QQVNTXzAx"), "Basic auth header is incorrect");
    assert_eq!(get("origin").as_deref(), Some("https://example.com"), "Origin not set");
}

/// The server rejects connections from disallowed origins.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_origin_check() {
    let srv = new_test_server();
    let hs = http_test_server(srv.websocket_handler(&["http://example.com".to_string()])).await;
    let ws_url = format!("ws://{}", hs.addr());

    let err = match dial_websocket(&Context::background(), &ws_url, "http://ekzample.com").await {
        Ok(c) => {
            c.close().await;
            panic!("no error for wrong origin");
        }
        Err(e) => e,
    };
    assert_eq!(err, Error::WsHandshake { err: "websocket: bad handshake".into(), status: "403 Forbidden".into() }, "wrong error for wrong origin: {err}");

    // Connections without origin header should work.
    let client = dial_websocket(&Context::background(), &ws_url, "").await.expect("error for empty origin");
    client.close().await;
    srv.stop();
}

/// Calls exceeding the request size limit are rejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_large_call() {
    let srv = new_test_server();
    let hs = http_test_server(srv.websocket_handler(&["*".to_string()])).await;
    let client = dial_websocket(&Context::background(), &format!("ws://{}", hs.addr()), "").await.expect("can't dial");

    // This call sends slightly less than the limit and should work.
    let arg = "x".repeat(MAX_REQUEST_CONTENT_LENGTH - 200);
    let result: EchoResult = client.call("test_echo", (&arg, 1)).await.expect("valid call didn't work");
    assert_eq!(result.string, arg, "wrong string echoed");

    // This call sends twice the allowed size and shouldn't work.
    let arg = "x".repeat(MAX_REQUEST_CONTENT_LENGTH * 2);
    let r: Result<EchoResult, Error> = client.call("test_echo", (&arg,)).await;
    assert!(r.is_err(), "no error for too large call");
    client.close().await;
    srv.stop();
}

/// The client handles WebSocket ping frames correctly (go-ethereum issue 19798).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_websocket_ping() {
    const SUB_RESP: &str = r#"{"jsonrpc":"2.0","id":1,"result":"0x00"}"#;
    const SUB_NOTIFY: &str = r#"{"jsonrpc":"2.0","method":"eth_subscription","params":{"subscription":"0x00","result":1}}"#;
    let (send_ping_tx, mut send_ping_rx) = mpsc::unbounded_channel::<()>();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.expect("server WS upgrade error");
        // Handle subscribe request.
        ws.next().await.expect("server read error").unwrap();
        ws.send(Message::Text(SUB_RESP.into())).await.expect("server write error");

        let mut want_pong: Option<Vec<u8>> = None;
        let mut notify_at: Option<tokio::time::Instant> = None;
        let mut ping_open = true;
        loop {
            let timer = async {
                match notify_at {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                p = send_ping_rx.recv(), if ping_open => {
                    if p.is_none() {
                        ping_open = false;
                    }
                    let _ = ws.send(Message::Ping(b"ping".to_vec().into())).await;
                    want_pong = Some(b"ping".to_vec());
                }
                m = ws.next() => match m {
                    Some(Ok(Message::Pong(d))) => {
                        assert_eq!(want_pong.take().as_deref(), Some(&d[..]), "unexpected pong or wrong data");
                        notify_at = Some(tokio::time::Instant::now() + Duration::from_millis(200));
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                },
                _ = timer => {
                    notify_at = None;
                    let _ = ws.send(Message::Text(SUB_NOTIFY.into())).await;
                }
            }
        }
    });

    let (ctx, cancel) = Context::background().with_timeout(Duration::from_secs(1));
    let client = quorum_rpc::dial_context(&ctx, &format!("ws://{}", addr)).await.expect("client dial error");
    let (tx, mut rx) = mpsc::channel::<i64>(1);
    let sub = client.eth_subscribe(&ctx, tx, ("foo",)).await.expect("client subscribe error");

    // Wait for the context's deadline to be reached before proceeding. This is important for
    // reproducing go-ethereum issue 19798.
    ctx.done().await;
    drop(send_ping_tx);

    // Wait for the subscription result.
    tokio::select! {
        e = sub.err() => panic!("client subscription error: {e:?}"),
        r = rx.recv() => assert_eq!(r, Some(1)),
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("didn't get any result within the test timeout"),
    }
    cancel.cancel();
    client.close().await;
}

/// The websocket transport can deal with large messages.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_websocket_large_message() {
    let srv = Arc::new(Server::new());
    let hs = http_test_server(srv.websocket_handler(&[])).await;
    let resp_length = WS_MESSAGE_SIZE_LIMIT - 50;
    srv.register_name("test", &large_resp_service(resp_length)).unwrap();
    let c = dial_websocket(&Context::background(), &format!("ws://{}", hs.addr()), "").await.unwrap();
    let r: String = c.call("test_largeResp", ()).await.expect("call failed");
    assert_eq!(r.len(), resp_length, "response has wrong length");
    c.close().await;
    srv.stop();
}
