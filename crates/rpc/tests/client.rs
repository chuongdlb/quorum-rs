//! Port of Go `rpc/client_test.go` (including the Quorum credential and PSI tests).
//! `TestClientSubscribeInvalidArg` and the "result must be a pointer" half of
//! `TestClientResponseType` check Go runtime type errors that the typed Rust API rules out at
//! compile time; `TestClientSubscriptionChannelClose` relies on closing a Go channel.

mod common;

use async_trait::async_trait;
use common::*;
use quorum_rpc::codec::{Codec, StreamCodec};
use quorum_rpc::security::{AuthenticationManager, GrantedAuthority, PreAuthenticatedToken, SecurityContext, Timestamp};
use quorum_rpc::subscription::MAX_CLIENT_SUBSCRIPTION_BUFFER;
use quorum_rpc::{BatchElem, Client, Context, Error, JsonError, Server};
use serde::de::IgnoredAny;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc;

fn hello() -> (&'static str, i64, EchoArgs) {
    ("hello", 10, EchoArgs { s: "world".into() })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_request() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    let resp: EchoResult = client.call("test_echo", hello()).await.unwrap();
    assert_eq!(resp, EchoResult { string: "hello".into(), int: 10, args: Some(EchoArgs { s: "world".into() }) });
    client.close().await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_response_type() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    // Passing "nil" as result should be fine
    let r: Result<IgnoredAny, Error> = client.call("test_echo", hello()).await;
    assert!(r.is_ok(), "Passing nil as result should be fine, but got an error: {:?}", r.err());
    client.close().await;
    server.stop();
}

/// Server-returned errors with code and data come out of `Client::call`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_error_data() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    let err = client.call::<serde_json::Value, _>("test_returnError", ()).await.unwrap_err();
    assert_eq!(err.error_code(), Some(444), "wrong error code");
    assert_eq!(err.error_data(), Some(&serde_json::Value::String("testError data".into())), "wrong error data");
    client.close().await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_batch_request() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    let mut batch = vec![
        BatchElem::new("test_echo", hello()).unwrap(),
        BatchElem::new("test_echo", ("hello2", 11, EchoArgs { s: "world".into() })).unwrap(),
        BatchElem::new("no_such_method", (1, 2, 3)).unwrap(),
    ];
    client.batch_call(&mut batch).await.unwrap();
    assert_eq!(
        batch[0].result_as::<EchoResult>().unwrap(),
        EchoResult { string: "hello".into(), int: 10, args: Some(EchoArgs { s: "world".into() }) }
    );
    assert!(batch[0].error.is_none());
    assert_eq!(
        batch[1].result_as::<EchoResult>().unwrap(),
        EchoResult { string: "hello2".into(), int: 11, args: Some(EchoArgs { s: "world".into() }) }
    );
    assert!(batch[2].result.is_none());
    assert_eq!(
        batch[2].error,
        Some(Error::Rpc(JsonError {
            code: -32601,
            message: "the method no_such_method does not exist/is not available".into(),
            data: None
        }))
    );
    client.close().await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_notify() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    client.notify(&Context::background(), "test_echo", hello()).await.unwrap();
    client.close().await;
    server.stop();
}

/// Requests made through `call_context` can be canceled by canceling the context.
async fn test_client_cancel(transport: &'static str) {
    let server = new_test_server();
    // The context gets canceled at various stages of request processing; connections are
    // killed within the deadline for every other call.
    let max_context_cancel_timeout = Duration::from_millis(300);
    let flakey = Some((Duration::from_millis(600), Duration::from_secs(1)));
    let (client, _keep): (Client, Box<dyn std::any::Any + Send>) = match transport {
        "ws" | "http" => {
            let (c, hs) = http_test_client(&server, transport, flakey).await;
            (c, Box::new(hs))
        }
        "ipc" => {
            let (c, l) = ipc_test_client(&server, flakey).await;
            (c, Box::new(l))
        }
        _ => panic!("unknown transport: {transport}"),
    };
    let (nreqs, ncallers) = (10, 10);
    let mut tasks = Vec::new();
    for index in 0..ncallers {
        let client = client.clone();
        tasks.push(tokio::spawn(async move {
            for _ in 0..nreqs {
                let timeout = Duration::from_nanos(rand_below(max_context_cancel_timeout.as_nanos() as u64));
                let (ctx, cancel) = if index < ncallers / 2 {
                    // a context without deadline that is canceled later
                    let (ctx, cancel) = Context::background().with_cancel();
                    let c2 = cancel.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(timeout).await;
                        c2.cancel();
                    });
                    (ctx, cancel)
                } else {
                    // a context with a deadline: it is used to set the socket write deadline
                    Context::background().with_timeout(timeout)
                };
                let r = client.call_raw(&ctx, "test_block", None).await;
                assert!(r.is_err(), "no error for call with {timeout:?} wait time");
                cancel.cancel();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_cancel_websocket() {
    test_client_cancel("ws").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_cancel_http() {
    test_client_cancel("http").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_cancel_ipc() {
    test_client_cancel("ipc").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_subscribe() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    let (tx, mut rx) = mpsc::channel::<i64>(1);
    let count = 10;
    let sub = client.subscribe(&Context::background(), "nftest", tx, ("someSubscription", count, 0)).await.unwrap();
    for i in 0..count {
        assert_eq!(within(5, "value", rx.recv()).await, Some(i), "value mismatch");
    }
    sub.unsubscribe().await;
    tokio::select! {
        v = rx.recv() => assert_eq!(v, None, "received value after unsubscribe"),
        e = sub.err() => assert_eq!(e, None, "Err returned a non-nil error after explicit unsubscribe"),
        _ = tokio::time::sleep(Duration::from_secs(1)) => panic!("subscription not closed within 1s after unsubscribe"),
    }
    client.close().await;
    server.stop();
}

/// The connection drops while `subscribe` is waiting for a response.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_subscribe_close() {
    let server = new_test_server();
    let (got_tx, mut got_rx) = mpsc::unbounded_channel();
    let (unblock_tx, unblock_rx) = mpsc::unbounded_channel();
    let st = Arc::new(NotifState {
        unsubscribed: None,
        got_hang_subscription_req: Some(got_tx),
        unblock_hang_subscription: Some(tokio::sync::Mutex::new(unblock_rx)),
    });
    server.register_name("nftest2", &notification_service(st)).unwrap();
    let client = server.dial_inproc().await;

    let (tx, _rx) = mpsc::channel::<i64>(1);
    let c2 = client.clone();
    let task = tokio::spawn(async move { c2.subscribe(&Context::background(), "nftest2", tx, ("hangSubscription", 999)).await });

    got_rx.recv().await.unwrap();
    client.close().await;
    unblock_tx.send(()).unwrap();

    let res = within(1, "Subscribe did not return within 1s after Close", task).await.unwrap();
    assert!(res.is_err(), "Subscribe returned nil error after Close");
    server.stop();
}

/// Reproduces go-ethereum issue 17837 where the client hangs during shutdown when
/// `unsubscribe` races with `Client::close`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_close_unsubscribe_race() {
    let server = new_test_server();
    for _ in 0..20 {
        let client = server.dial_inproc().await;
        let (tx, _rx) = mpsc::channel::<i64>(1);
        let sub = client.subscribe(&Context::background(), "nftest", tx, ("someSubscription", 3, 1)).await.unwrap();
        let c2 = client.clone();
        tokio::spawn(async move { c2.close().await });
        let s2 = sub.clone();
        tokio::spawn(async move { s2.unsubscribe().await });
        within(5, "subscription not closed within timeout", sub.err()).await;
    }
    server.stop();
}

/// Go `unsubscribeRecorder`: collects the subscription IDs of `*_unsubscribe` calls.
struct UnsubscribeRecorder {
    inner: StreamCodec,
    unsubscribes: Mutex<HashSet<String>>,
}

#[async_trait]
impl Codec for UnsubscribeRecorder {
    async fn read_batch(&self) -> Result<(Vec<quorum_rpc::json::Message>, bool), Error> {
        let (msgs, batch) = self.inner.read_batch().await?;
        for msg in &msgs {
            if msg.is_unsubscribe() {
                let params: Vec<String> = serde_json::from_slice(msg.params.as_deref().unwrap()).expect("unsubscribe decode error");
                self.unsubscribes.lock().unwrap().insert(params[0].clone());
            }
        }
        Ok((msgs, batch))
    }
    async fn write_json(&self, ctx: &Context, data: &[u8]) -> Result<(), Error> {
        self.inner.write_json(ctx, data).await
    }
    fn close(&self) {
        self.inner.close()
    }
    fn closed(&self) -> tokio_util::sync::CancellationToken {
        self.inner.closed()
    }
    fn remote_addr(&self) -> String {
        self.inner.remote_addr()
    }
    fn configure(&self, sec_ctx: SecurityContext) {
        self.inner.configure(sec_ctx)
    }
    fn resolve(&self) -> SecurityContext {
        self.inner.resolve()
    }
}

/// `Client` calls the `_unsubscribe` method on the server when `unsubscribe` is called on a
/// subscription.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_subscription_unsubscribe_server() {
    let srv = Arc::new(Server::new());
    srv.register_name("nftest", &notification_service(Arc::new(NotifState::default()))).unwrap();
    let (p1, p2) = tokio::io::duplex(1 << 16);
    let recorder = Arc::new(UnsubscribeRecorder { inner: StreamCodec::from_stream(p1, ""), unsubscribes: Mutex::new(HashSet::new()) });
    let (s, r) = (srv.clone(), recorder.clone());
    tokio::spawn(async move { s.serve_codec(r).await });

    let p2: Arc<dyn Codec> = Arc::new(StreamCodec::from_stream(p2, ""));
    let connect: quorum_rpc::client::ReconnectFn = Arc::new(move |_ctx| {
        let p2 = p2.clone();
        Box::pin(async move { Ok(p2) })
    });
    let client = Client::new_client(&Context::background(), connect).await.unwrap();

    let (tx, _rx) = mpsc::channel::<i64>(1);
    let sub = client.subscribe(&Context::background(), "nftest", tx, ("someSubscription", 1, 1)).await.unwrap();

    // Unsubscribe and check that unsubscribe was called.
    sub.unsubscribe().await;
    assert!(recorder.unsubscribes.lock().unwrap().contains(&sub.id()), "client did not call unsubscribe method");
    assert_eq!(sub.err().await, None, "subscription error channel not closed after unsubscribe");
    client.close().await;
    srv.stop();
}

/// The client doesn't lock up when a single subscriber doesn't read subscription events.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_notification_storm() {
    let server = new_test_server();
    async fn do_test(server: &Arc<Server>, count: i64, want_error: bool) {
        let client = server.dial_inproc().await;
        let (ctx, cancel) = Context::background().with_timeout(Duration::from_secs(10));
        let (tx, mut rx) = mpsc::channel::<i64>(1);
        // Subscribe on the server. It will start sending many notifications very quickly.
        let sub = client.subscribe(&ctx, "nftest", tx, ("someSubscription", count, 0)).await.expect("can't subscribe");
        // Process each notification, try to run a call in between each of them.
        for i in 0..count {
            // When the subscription fails, Go's channel stays open and Err() fires; here the
            // channel is dropped along with the error, so a closed channel means "look at Err".
            let failed = tokio::select! {
                val = rx.recv() => match val {
                    Some(v) => { assert_eq!(v, i, "({i}/{count}) unexpected value"); None }
                    None => Some(sub.err().await),
                },
                e = sub.err() => Some(e),
            };
            if let Some(e) = failed {
                match e {
                    Some(Some(Error::SubscriptionQueueOverflow)) if want_error => {}
                    other => panic!("({i}/{count}) got error {other:?}, want overflow: {want_error}"),
                }
                sub.unsubscribe().await;
                client.close().await;
                return;
            }
            let r: Result<i64, Error> = client.call_context(&ctx, "nftest_echo", (i,)).await;
            if let Err(e) = r {
                assert!(want_error, "({i}/{count}) call error: {e}");
                sub.unsubscribe().await;
                client.close().await;
                return;
            }
        }
        assert!(!want_error, "didn't get expected error");
        sub.unsubscribe().await;
        cancel.cancel();
        client.close().await;
    }
    do_test(&server, 8000, false).await;
    do_test(&server, MAX_CLIENT_SUBSCRIPTION_BUFFER as i64 + 4000, true).await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_set_header() {
    let srv = new_test_server();
    let got_header = Arc::new(AtomicBool::new(false));
    let (g2, s2) = (got_header.clone(), srv.clone());
    let handler: quorum_rpc::websocket::HttpHandler = Arc::new(move |req| {
        if req.headers().get("test").and_then(|v| v.to_str().ok()) == Some("ok") {
            g2.store(true, Ordering::SeqCst);
        }
        let s = s2.clone();
        Box::pin(async move { s.serve_http(req).await })
    });
    let hs = http_test_server(handler).await;
    let client = quorum_rpc::dial(&format!("http://{}", hs.addr())).await.unwrap();

    client.set_header("test", "ok");
    client.supported_modules().await.unwrap();
    assert!(got_header.load(Ordering::SeqCst), "client did not set custom header");

    // Check that Content-Type can be replaced.
    client.set_header("content-type", "application/x-garbage");
    let err = client.supported_modules().await.expect_err("no error for invalid content-type header");
    assert!(err.to_string().contains("Unsupported Media Type"), "error is not related to content-type: {err:?}");
    srv.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_http() {
    let server = new_test_server();
    let (client, _hs) = http_test_client(&server, "http", None).await;
    // Launch concurrent requests.
    let want = EchoResult { string: "a".into(), int: 1, args: Some(EchoArgs::default()) };
    let mut tasks = Vec::new();
    for _ in 0..100 {
        let c = client.clone();
        tasks.push(tokio::spawn(async move { c.call::<EchoResult, _>("test_echo", ("a", 1, EchoArgs::default())).await }));
    }
    for t in tasks {
        let r = within(5, "http results", t).await.unwrap().unwrap();
        assert_eq!(r, want);
    }
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_reconnect() {
    async fn start_server(addr: &str) -> (Arc<Server>, quorum_rpc::stack::HandlerServer) {
        let srv = new_test_server();
        let l = tokio::net::TcpListener::bind(addr).await.expect("can't listen");
        let hs = quorum_rpc::stack::serve_handler(l, srv.websocket_handler(&["*".to_string()])).unwrap();
        (srv, hs)
    }
    let (ctx, cancel) = Context::background().with_timeout(Duration::from_secs(12));

    // Start a server and corresponding client.
    let (s1, l1) = start_server("127.0.0.1:0").await;
    let addr = l1.addr();
    let client = quorum_rpc::dial_context(&ctx, &format!("ws://{}", addr)).await.expect("can't dial");

    // Perform a call. This should work because the server is up.
    let _: EchoResult = client.call_context(&ctx, "test_echo", ("", 1, Option::<EchoArgs>::None)).await.unwrap();

    // Shut down the server and allow for some cool down time so we can listen on the same
    // address again.
    l1.close();
    s1.stop();
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Try calling again. It shouldn't work.
    let r: Result<EchoResult, Error> = client.call_context(&ctx, "test_echo", ("", 2, Option::<EchoArgs>::None)).await;
    assert!(r.is_err(), "successful call while the server is down");

    // Start it up again and call again. The connection should be reestablished. We spawn
    // multiple calls here to check whether this hangs somehow.
    let (s2, l2) = start_server(&addr.to_string()).await;
    let mut tasks = Vec::new();
    for _ in 0..20 {
        let (c, ctx) = (client.clone(), ctx.clone());
        tasks.push(tokio::spawn(async move { c.call_context::<EchoResult, _>(&ctx, "test_echo", ("", 3, Option::<EchoArgs>::None)).await }));
    }
    let mut errcount = 0;
    let mut last = None;
    for t in tasks {
        if let Err(e) = t.await.unwrap() {
            errcount += 1;
            last = Some(e);
        }
    }
    eprintln!("{errcount} errors, last error: {last:?}");
    assert!(errcount <= 1, "expected one error after disconnect, got {errcount}");
    cancel.cancel();
    drop(l2);
    s2.stop();
}

// ----- Quorum: credentials and PSI -----

struct EnabledManager;

#[async_trait]
impl AuthenticationManager for EnabledManager {
    async fn authenticate(&self, _token: &str) -> Result<PreAuthenticatedToken, Error> {
        let t = Timestamp::from_system_time(SystemTime::now() + Duration::from_secs(3600));
        Ok(PreAuthenticatedToken { raw_token: vec![], expired_at: Some(t), authorities: Vec::<GrantedAuthority>::new() })
    }
    async fn is_enabled(&self) -> Result<bool, Error> {
        Ok(true)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_with_credentials_when_targeting_http() {
    let server = new_test_server();
    server.set_authentication_manager(Arc::new(EnabledManager));
    let hs = http_test_server(rpc_http_handler(&server)).await;
    let c = quorum_rpc::dial(&format!("http://{}", hs.addr())).await.unwrap();
    let authenticated = c.with_http_credentials(Arc::new(|_| Ok("Bearer arbitrary_token".to_string())));
    let err = authenticated.call_context::<IgnoredAny, _>(&Context::background(), "arbitrary_call", ()).await.unwrap_err();
    assert_eq!(err.to_string(), "arbitrary_call - access denied");
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_with_credentials_when_targeting_ws() {
    let server = new_test_server();
    server.set_authentication_manager(Arc::new(EnabledManager));
    let hs = http_test_server(server.websocket_handler(&["*".to_string()])).await;
    let ctx = Context::background().with_credentials_provider(Arc::new(|_| Ok("Bearer arbitrary_token".to_string())));
    let c = quorum_rpc::dial_context(&ctx, &format!("ws://{}", hs.addr())).await.unwrap();
    let err = c.call_context::<IgnoredAny, _>(&Context::background(), "arbitrary_call", ()).await.unwrap_err();
    assert_eq!(err.to_string(), "arbitrary_call - access denied");
    server.stop();
}

async fn verify_psi(client: &Client, expected: &str, what: &str) {
    let resp: EchoPsiResult = client.call("test_echoCtxPSI", ()).await.unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(resp.psi, expected, "{what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_http_ws_when_default_psi() {
    for transport in ["http", "ws"] {
        let server = new_test_server();
        let (client, _hs) = http_test_client(&server, transport, None).await;
        verify_psi(&client, "private", transport).await;
        client.close().await;
        server.stop();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_inproc_when_default_psi() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    verify_psi(&client, "private", "inproc").await;
    client.close().await;
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_ipc_when_default_psi() {
    let server = new_test_server();
    let (client, l) = ipc_test_client(&server, None).await;
    verify_psi(&client, "private", "ipc").await;
    client.close().await;
    l.close();
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_when_providing_psi_via_url_param() {
    for transport in ["http", "ws"] {
        let server = new_test_server();
        let handler = if transport == "ws" { server.websocket_handler(&["*".to_string()]) } else { rpc_http_handler(&server) };
        let hs = http_test_server(handler).await;
        let endpoint = format!("{}://{}?PSI=PS1", transport, hs.addr());
        let client = quorum_rpc::dial(&endpoint).await.unwrap();
        verify_psi(&client, "PS1", &endpoint).await;
        server.stop();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_ipc_when_setup_psi_explicitly() {
    let server = new_test_server();
    let (client, l) = ipc_test_client(&server, None).await;
    client.with_psi("arbitrary_psi".into());
    verify_psi(&client, "arbitrary_psi", "ipc").await;
    client.close().await;
    l.close();
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_inproc_when_setup_psi_explicitly() {
    let server = new_test_server();
    let client = server.dial_inproc().await;
    client.with_psi("arbitrary_psi".into());
    verify_psi(&client, "arbitrary_psi", "inproc").await;
    client.close().await;
    server.stop();
}
