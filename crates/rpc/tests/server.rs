//! Port of Go `rpc/server_test.go` including the JSON transcripts of `rpc/testdata`.

mod common;

use common::*;
use quorum_rpc::codec::{Codec, StreamCodec};
use quorum_rpc::security::{
    AuthenticationManager, GrantedAuthority, PreAuthenticatedToken, SecurityContext, Timestamp, HTTP_AUTHORIZATION_HEADER,
    HTTP_PRIVATE_STATE_IDENTIFIER_HEADER, QUERY_PRIVATE_STATE_IDENTIFIER_PARAM_NAME,
};
use quorum_rpc::{Error, Server};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[test]
fn server_register_name() {
    let server = Server::new();
    server.register_name("test", &test_service()).unwrap();
    assert_eq!(server.services().service_count(), 2, "Expected 2 service entries");
    // 9 callbacks of the Go testService + 2 Quorum ones (EchoCtxId and EchoCtxPSI)
    assert_eq!(server.services().callback_count("test"), Some(11));
}

/// Go `runTestScript`.
async fn run_test_script(file: &str) {
    let server = new_test_server();
    let content = std::fs::read_to_string(file).unwrap();
    let (client, srv_side) = tokio::io::duplex(1 << 16);
    let codec = Arc::new(StreamCodec::from_stream(srv_side, ""));
    let s = server.clone();
    tokio::spawn(async move { s.serve_codec(codec).await });
    let (rd, mut wr) = tokio::io::split(client);
    let mut rd = BufReader::new(rd);
    for line in content.split('\n') {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        } else if let Some(req) = line.strip_prefix("--> ") {
            tokio::time::timeout(Duration::from_secs(5), wr.write_all(format!("{}\n", req).as_bytes()))
                .await
                .expect("write timeout")
                .expect("write error");
        } else if let Some(want) = line.strip_prefix("<-- ") {
            let mut sent = String::new();
            tokio::time::timeout(Duration::from_secs(5), rd.read_line(&mut sent)).await.expect("read timeout").expect("read error");
            let sent = sent.trim_end_matches(['\r', '\n']);
            assert_eq!(sent, want, "wrong line from server ({file})");
        } else {
            panic!("invalid line in test script: {line}");
        }
    }
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_transcripts() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/testdata");
    let mut n = 0;
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    for path in files {
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        if name.starts_with('.') {
            continue;
        }
        eprintln!("transcript {name}");
        run_test_script(path.to_str().unwrap()).await;
        n += 1;
    }
    assert_eq!(n, 15, "all transcripts of rpc/testdata run");
}

/// This test checks that responses are delivered for very short-lived connections that only
/// carry a single request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_short_lived_conn() {
    let server = new_test_server();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let s = server.clone();
    tokio::spawn(async move {
        let _ = s.serve_listener(&listener).await;
    });
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"rpc_modules\"}\n";
    let want = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"nftest\":\"1.0\",\"rpc\":\"1.0\",\"test\":\"1.0\"}}\n";
    for _ in 0..20 {
        let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
        conn.write_all(request.as_bytes()).await.unwrap();
        // half-close the connection so the server stops reading
        conn.shutdown().await.unwrap();
        let mut buf = vec![0u8; 2000];
        let n = within(10, "read", conn.read(&mut buf)).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&buf[..n]), want);
    }
    server.stop();
}

/// Quorum: the `ID` of the RPC call is passed to the handler method.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_context_id_captured() {
    let server = new_test_server();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let s = server.clone();
    tokio::spawn(async move {
        let _ = s.serve_listener(&listener).await;
    });
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"test_echoCtxId\"}\n").await.unwrap();
    conn.shutdown().await.unwrap();
    let mut buf = vec![0u8; 2000];
    let n = within(10, "read", conn.read(&mut buf)).await.unwrap();
    assert_eq!(&buf[..n], b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":1}\n");
    server.stop();
}

// ----- authenticateHttpRequest -----

struct StubAuthenticationManager {
    is_enabled: bool,
    stub_err: Option<&'static str>,
}

#[async_trait]
impl AuthenticationManager for StubAuthenticationManager {
    async fn authenticate(&self, _token: &str) -> Result<PreAuthenticatedToken, Error> {
        let now = Timestamp::from_system_time(SystemTime::now() + Duration::from_secs(3600));
        Ok(PreAuthenticatedToken { raw_token: vec![], expired_at: Some(now), authorities: Vec::<GrantedAuthority>::new() })
    }

    async fn is_enabled(&self) -> Result<bool, Error> {
        match self.stub_err {
            Some(e) => Err(Error::Other(e.into())),
            None => Ok(self.is_enabled),
        }
    }
}

fn protected(enabled: bool, err: Option<&'static str>) -> Server {
    Server::new_protected(Some(Arc::new(StubAuthenticationManager { is_enabled: enabled, stub_err: err })), false)
}

/// The security context a request produces (Go `securityContextConfigurerCaptor`).
async fn authenticate(srv: &Server, query: Option<&str>, headers: &[(&str, &str)]) -> SecurityContext {
    let mut h = hyper::http::HeaderMap::new();
    for (k, v) in headers {
        h.insert(hyper::http::header::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
    }
    let codec = StreamCodec::from_stream(tokio::io::duplex(64).0, "");
    srv.authenticate_http_request(&h, query, &codec).await;
    codec.resolve()
}

#[tokio::test]
async fn authenticate_http_request_when_authentication_manager_fails() {
    let sc = authenticate(&protected(false, Some("arbitrary error")), None, &[]).await;
    assert_eq!(sc.authentication_error.unwrap().to_string(), "internal error");
    assert!(sc.preauthenticated_token.is_none());
}

#[tokio::test]
async fn authenticate_http_request_when_typical() {
    let sc = authenticate(&protected(true, None), None, &[(HTTP_AUTHORIZATION_HEADER, "arbitrary value")]).await;
    assert!(sc.authentication_error.is_none());
    assert!(sc.preauthenticated_token.is_some());
}

#[tokio::test]
async fn authenticate_http_request_when_authentication_manager_is_disabled() {
    let sc = authenticate(&protected(false, None), None, &[]).await;
    assert!(sc.authentication_error.is_none());
    assert!(sc.preauthenticated_token.is_none());
}

#[tokio::test]
async fn authenticate_http_request_when_missing_access_token() {
    let sc = authenticate(&protected(true, None), None, &[]).await;
    assert_eq!(sc.authentication_error.unwrap().to_string(), "missing access token");
    assert!(sc.preauthenticated_token.is_none());
}

#[tokio::test]
async fn authenticate_http_request_multitenancy_when_user_does_not_provide_psi() {
    let sc = authenticate(&protected(true, None), None, &[]).await;
    assert!(sc.request_psi.is_none());
    assert!(sc.psi.is_none());
}

#[tokio::test]
async fn authenticate_http_request_multitenancy_when_psi_in_url() {
    let q = format!("{}=arbitrary", QUERY_PRIVATE_STATE_IDENTIFIER_PARAM_NAME);
    let sc = authenticate(&protected(true, None), Some(&q), &[]).await;
    assert_eq!(sc.request_psi.unwrap().0, "arbitrary");
    assert!(sc.psi.is_none());
}

#[tokio::test]
async fn authenticate_http_request_multitenancy_when_psi_in_http_header() {
    let sc = authenticate(&protected(true, None), None, &[(HTTP_PRIVATE_STATE_IDENTIFIER_HEADER, "arbitrary")]).await;
    assert_eq!(sc.request_psi.unwrap().0, "arbitrary");
    assert!(sc.psi.is_none());
}

#[tokio::test]
async fn authenticate_http_request_mps_when_typical() {
    let sc = authenticate(&protected(false, None), None, &[]).await;
    assert!(sc.request_psi.is_none());
    assert_eq!(sc.psi.unwrap().0, "private");
}
