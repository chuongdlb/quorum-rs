//! Port of `node/rpcstack_test.go`.
mod common;

use common::*;
use quorum_rpc::http::DEFAULT_HTTP_TIMEOUTS;
use quorum_rpc::stack::{check_path, is_websocket, HttpConfig, HttpServer, WsConfig};
use std::sync::Arc;

/// Go `createAndStartServer`.
async fn create_and_start_server(conf: HttpConfig, ws: bool, ws_conf: WsConfig) -> Arc<HttpServer> {
    let srv = HttpServer::new(Some(DEFAULT_HTTP_TIMEOUTS));
    srv.enable_rpc(&[], conf, None).unwrap();
    if ws {
        srv.enable_ws(&[], ws_conf, None).unwrap();
    }
    srv.set_listen_addr("localhost", 0).unwrap();
    srv.start(None).await.unwrap();
    srv
}

/// TestCorsHandler makes sure CORS are properly handled on the http server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cors_handler() {
    let conf = HttpConfig { cors_allowed_origins: vec!["test".into(), "test.com".into()], ..Default::default() };
    let srv = create_and_start_server(conf, false, WsConfig::default()).await;
    let url = format!("http://{}", srv.listen_addr());

    let resp = rpc_request(&url, &[("origin", "test.com")]).await;
    assert_eq!(resp.header("Access-Control-Allow-Origin"), "test.com");

    let resp2 = rpc_request(&url, &[("origin", "bad")]).await;
    assert_eq!(resp2.header("Access-Control-Allow-Origin"), "");
    srv.stop().await;
}

/// TestVhosts makes sure vhosts are properly handled on the http server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vhosts() {
    let conf = HttpConfig { vhosts: vec!["test".into()], ..Default::default() };
    let srv = create_and_start_server(conf, false, WsConfig::default()).await;
    let url = format!("http://{}", srv.listen_addr());

    let resp = rpc_request(&url, &[("host", "test")]).await;
    assert_eq!(resp.status, 200);

    let resp2 = rpc_request(&url, &[("host", "bad")]).await;
    assert_eq!(resp2.status, 403);
    srv.stop().await;
}

struct OriginTest {
    spec: &'static str,
    exp_ok: &'static [&'static str],
    exp_fail: &'static [&'static str],
}

/// Go `splitAndTrim`: splits input separated by a comma and trims excessive white space.
fn split_and_trim(input: &str) -> Vec<String> {
    input.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect()
}

/// TestWebsocketOrigins makes sure the websocket origins are properly handled on the websocket server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_origins() {
    let tests = [
        OriginTest {
            spec: "*", // allow all
            exp_ok: &["", "http://test", "https://test", "http://test:8540", "https://test:8540", "http://test.com", "https://foo.test", "http://testa", "http://atestb:8540", "https://atestb:8540"],
            exp_fail: &[],
        },
        OriginTest {
            spec: "test",
            exp_ok: &["http://test", "https://test", "http://test:8540", "https://test:8540"],
            exp_fail: &["http://test.com", "https://foo.test", "http://testa", "http://atestb:8540", "https://atestb:8540"],
        },
        // scheme tests
        OriginTest {
            spec: "https://test",
            exp_ok: &["https://test", "https://test:9999"],
            exp_fail: &["test", "http://test", "http://test.foo", "https://a.test.x", "http://testx:8540", "https://xtest:8540"],
        },
        // ip tests
        OriginTest {
            spec: "https://12.34.56.78",
            exp_ok: &["https://12.34.56.78", "https://12.34.56.78:8540"],
            exp_fail: &["http://12.34.56.78", "http://12.34.56.78:443", "http://1.12.34.56.78", "http://12.34.56.78.a", "https://87.65.43.21", "http://87.65.43.21:8540", "https://87.65.43.21:8540"],
        },
        // port tests
        OriginTest {
            spec: "test:8540",
            exp_ok: &["http://test:8540", "https://test:8540"],
            exp_fail: &["http://test", "https://test", "http://test:8541", "https://test:8541", "http://bad", "https://bad", "http://bad:8540", "https://bad:8540"],
        },
        // scheme and port
        OriginTest {
            spec: "https://test:8540",
            exp_ok: &["https://test:8540"],
            exp_fail: &["https://test", "http://test", "http://test:8540", "http://test:8541", "https://test:8541", "http://bad", "https://bad", "http://bad:8540", "https://bad:8540"],
        },
        // several allowed origins
        OriginTest {
            spec: "localhost,http://127.0.0.1",
            exp_ok: &["localhost", "http://localhost", "https://localhost:8443", "http://127.0.0.1", "http://127.0.0.1:8080"],
            exp_fail: &["https://127.0.0.1", "http://bad", "https://bad", "http://bad:8540", "https://bad:8540"],
        },
    ];
    for tc in tests {
        let ws_conf = WsConfig { origins: split_and_trim(tc.spec), ..Default::default() };
        let srv = create_and_start_server(HttpConfig::default(), true, ws_conf).await;
        let url = format!("ws://{}", srv.listen_addr());
        for origin in tc.exp_ok {
            if let Err(e) = ws_request(&url, origin).await {
                panic!("spec '{}', origin '{}': expected ok, got {}", tc.spec, origin, e);
            }
        }
        for origin in tc.exp_fail {
            assert!(ws_request(&url, origin).await.is_err(), "spec '{}', origin '{}': expected not to allow, got ok", tc.spec, origin);
        }
        srv.stop().await;
    }
}

/// TestIsWebsocket tests if an incoming websocket upgrade request is handled properly.
#[test]
fn is_websocket_cases() {
    let mut h = http::HeaderMap::new();
    assert!(!is_websocket(&h));
    h.insert("upgrade", "websocket".parse().unwrap());
    assert!(!is_websocket(&h));
    h.insert("connection", "upgrade".parse().unwrap());
    assert!(is_websocket(&h));
    h.insert("connection", "upgrade,keep-alive".parse().unwrap());
    assert!(is_websocket(&h));
    h.insert("connection", " UPGRADE,keep-alive".parse().unwrap());
    assert!(is_websocket(&h));
}

#[test]
fn check_path_cases() {
    let tests: [(&str, &str, bool); 7] = [
        ("/test", "/test", true),
        ("/testing", "/test", true),
        ("/", "/test", false),
        ("/fail", "/test", false),
        ("/", "", true),
        ("/fail", "", false),
        ("/", "/", true),
    ];
    for (i, (path, prefix, expected)) in tests.into_iter().enumerate() {
        assert_eq!(check_path(path, prefix), expected, "case {}", i);
    }
    assert!(check_path("/testing", "/"));
}
