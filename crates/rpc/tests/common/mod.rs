//! The test services of Go's `rpc/testservice_test.go` and the transport helpers of
//! `client_test.go` (`httpTestClient`, `ipcTestClient`, `flakeyListener`).
#![allow(dead_code)]

use async_trait::async_trait;
use quorum_rpc::codec::{Codec, StreamCodec};
use quorum_rpc::error::Error;
use quorum_rpc::server::Listener;
use quorum_rpc::stack::{serve_handler, HandlerServer};
use quorum_rpc::subscription::sequential_id_generator;
use quorum_rpc::{rpc_arg_serde, CallContext, Client, Server, Service, Subscription};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct EchoArgs {
    #[serde(rename = "S")]
    pub s: String,
}
rpc_arg_serde!(EchoArgs, "rpc.echoArgs");

/// The `echoArgs` of the replay oracle, which lives in Go package `main`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct ReplayArgs {
    #[serde(rename = "S")]
    pub s: String,
}
rpc_arg_serde!(ReplayArgs, "main.echoArgs");

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct EchoResult {
    #[serde(rename = "String")]
    pub string: String,
    #[serde(rename = "Int")]
    pub int: i64,
    #[serde(rename = "Args")]
    pub args: Option<EchoArgs>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct EchoPsiResult {
    #[serde(rename = "PSI")]
    pub psi: String,
}

/// Go `testError`: code 444 with data.
pub fn test_error() -> Error {
    Error::with_data(444, "testError", Value::String("testError data".into()))
}

/// Go `testService`.
pub fn test_service() -> Service {
    Service::named("*rpc.testService")
        .method("NoArgsRets", || Ok::<_, Error>(()))
        .method("Echo", |s: String, i: isize, args: Option<EchoArgs>| {
            Ok::<_, Error>(EchoResult { string: s, int: i as i64, args })
        })
        .method_ctx("EchoWithCtx", |_ctx: CallContext, s: String, i: isize, args: Option<EchoArgs>| {
            Ok::<_, Error>(EchoResult { string: s, int: i as i64, args })
        })
        .method_ctx("EchoCtxId", |ctx: CallContext| {
            let raw = ctx.request_id().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_else(|| "null".into());
            serde_json::value::RawValue::from_string(raw).map_err(|e| Error::Other(e.to_string()))
        })
        .method_ctx("EchoCtxPSI", |ctx: CallContext| match ctx.private_state_identifier() {
            None => Err(Error::Other("no PSI found in the context".into())),
            Some(psi) => Ok(EchoPsiResult { psi: psi.0.clone() }),
        })
        .async_method("Sleep", |_ctx: CallContext, d: i64| async move {
            tokio::time::sleep(Duration::from_nanos(d.max(0) as u64)).await;
            Ok::<_, Error>(())
        })
        .async_method("Block", |ctx: CallContext| async move {
            ctx.done().await;
            Err::<(), _>(Error::Other("context canceled in testservice_block".into()))
        })
        .method("Rets", || Ok::<_, Error>(String::new()))
        .method("ReturnError", || Err::<(), _>(test_error()))
        .async_method("CallMeBack", |ctx: CallContext, method: String, args: Vec<Value>| async move {
            let c = ctx.client().ok_or_else(|| Error::Other("no client".into()))?;
            c.call::<Value, _>(&method, args).await
        })
        .async_method("CallMeBackLater", |ctx: CallContext, method: String, args: Vec<Value>| async move {
            let c = ctx.client().ok_or_else(|| Error::Other("no client".into()))?;
            let done = ctx.clone();
            tokio::spawn(async move {
                done.done().await;
                let _ = c.call::<Value, _>(&method, args).await;
            });
            Ok::<_, Error>(())
        })
        .subscription("Subscription", |_ctx: CallContext| async move { Ok::<Option<Subscription>, Error>(None) })
}

/// The service of the replay oracle (`tests/replay/oracle_main.go.txt`); the type names in
/// invalid-argument errors have to match Go's.
pub fn replay_service() -> Service {
    use quorum_rpc::{GoFloat32, GoFloat64, GoRawMessage};
    use std::collections::BTreeMap;
    Service::named("*main.testService")
        .method("NoArgsRets", || Ok::<_, Error>(()))
        .method("Echo", |s: String, i: isize, args: Option<ReplayArgs>| {
            Ok::<_, Error>(EchoResult { string: s, int: i as i64, args: args.map(|a| EchoArgs { s: a.s }) })
        })
        .method_ctx("EchoWithCtx", |_ctx: CallContext, s: String, i: isize, args: Option<ReplayArgs>| {
            Ok::<_, Error>(EchoResult { string: s, int: i as i64, args: args.map(|a| EchoArgs { s: a.s }) })
        })
        .method("Rets", || Ok::<_, Error>(String::new()))
        .method("ReturnError", || Err::<(), _>(test_error()))
        .method("Raw", || Ok::<_, Error>(GoRawMessage(br#"{ "a" : [1, 2 ,3 ] }"#.to_vec())))
        .method("Html", || Ok::<_, Error>("<b>&</b>\u{2028}\u{8}".to_string()))
        .method("Float", |f: f64| Ok::<_, Error>(GoFloat64(f)))
        .method("Float32", |f: f32| Ok::<_, Error>(GoFloat32(f)))
        .method("Nums", |a: i64, b: u64, c: f64| {
            Ok::<_, Error>(serde_json::json!([a, b, GoFloat64(c)]))
        })
        .method("Map", |m: BTreeMap<String, isize>| Ok::<_, Error>(m))
        .method("Slice", |v: Vec<String>| Ok::<_, Error>(v))
        .method("Opt", |a: String, b: Option<isize>| {
            Ok::<_, Error>(match b {
                None => format!("{a}:nil"),
                Some(b) => format!("{a}:{b}"),
            })
        })
}

/// Go `notificationTestService`'s channels.
#[derive(Default)]
pub struct NotifState {
    pub unsubscribed: Option<mpsc::UnboundedSender<String>>,
    pub got_hang_subscription_req: Option<mpsc::UnboundedSender<()>>,
    pub unblock_hang_subscription: Option<Mutex<mpsc::UnboundedReceiver<()>>>,
}

/// Go `notificationTestService`.
pub fn notification_service(st: Arc<NotifState>) -> Service {
    let st1 = st.clone();
    let st2 = st.clone();
    let st3 = st.clone();
    Service::named("*rpc.notificationTestService")
        .method("Echo", |i: i64| Ok::<_, Error>(i))
        .method("Unsubscribe", move |subid: String| {
            if let Some(u) = &st1.unsubscribed {
                let _ = u.send(subid);
            }
            Ok::<_, Error>(())
        })
        .subscription("SomeSubscription", move |ctx: CallContext, n: i64, val: i64| {
            let st = st2.clone();
            async move {
                let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
                // By explicitly creating a subscription we make sure that the subscription id
                // is sent back to the client before the first notification is sent.
                let sub = notifier.create_subscription().await;
                let ret = sub.clone();
                tokio::spawn(async move {
                    for i in 0..n {
                        if notifier.notify(&sub.id, &(val + i)).await.is_err() {
                            return;
                        }
                    }
                    tokio::select! {
                        _ = notifier.closed() => {}
                        _ = sub.err() => {}
                    }
                    if let Some(u) = &st.unsubscribed {
                        let _ = u.send(sub.id.clone());
                    }
                });
                Ok::<_, Error>(ret)
            }
        })
        .subscription("HangSubscription", move |ctx: CallContext, val: i64| {
            let st = st3.clone();
            async move {
                let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
                if let Some(g) = &st.got_hang_subscription_req {
                    let _ = g.send(());
                }
                if let Some(u) = &st.unblock_hang_subscription {
                    u.lock().await.recv().await;
                }
                let sub = notifier.create_subscription().await;
                let ret = sub.clone();
                tokio::spawn(async move {
                    let _ = notifier.notify(&sub.id, &val).await;
                });
                Ok::<_, Error>(ret)
            }
        })
}

/// Go `largeRespService`.
pub fn large_resp_service(length: usize) -> Service {
    Service::named("rpc.largeRespService").method("LargeResp", move || Ok::<_, Error>("x".repeat(length)))
}

/// Go `newTestServer`.
pub fn new_test_server() -> Arc<Server> {
    let mut server = Server::new();
    server.set_id_generator(sequential_id_generator());
    server.register_name("test", &test_service()).unwrap();
    server.register_name("nftest", &notification_service(Arc::new(NotifState::default()))).unwrap();
    Arc::new(server)
}

// ---------------------------------------------------------------------------------------
// transports
// ---------------------------------------------------------------------------------------

static RAND: AtomicU64 = AtomicU64::new(0x2545F4914F6CDD1D);

/// A cheap thread-safe pseudo random number in `0..n` (`rand.Int63n`).
pub fn rand_below(n: u64) -> u64 {
    let mut z = RAND.fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed).wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    (z ^ (z >> 31)) % n.max(1)
}

/// Go `flakeyListener` for TCP: a proxy in front of `backend` that delays each accepted
/// connection by a random time and kills it after a random timeout. Returns the proxy
/// address.
pub async fn flakey_proxy(backend: std::net::SocketAddr, max_kill: Duration, max_accept_delay: Duration) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut client, _) = match l.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let delay = Duration::from_nanos(rand_below(max_accept_delay.as_nanos() as u64));
                tokio::time::sleep(delay).await;
                let mut server = match tokio::net::TcpStream::connect(backend).await {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let kill = Duration::from_nanos(rand_below(max_kill.as_nanos() as u64));
                let _ = tokio::time::timeout(kill, tokio::io::copy_bidirectional(&mut client, &mut server)).await;
            });
        }
    });
    addr
}

/// Go `flakeyListener` for any [`Listener`].
pub struct FlakeyListener<L> {
    pub inner: L,
    pub max_kill_timeout: Duration,
    pub max_accept_delay: Duration,
}

#[async_trait]
impl<L: Listener> Listener for FlakeyListener<L> {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        let delay = Duration::from_nanos(rand_below(self.max_accept_delay.as_nanos() as u64));
        tokio::time::sleep(delay).await;
        let c = self.inner.accept().await?;
        let timeout = Duration::from_nanos(rand_below(self.max_kill_timeout.as_nanos() as u64));
        let c2 = c.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            c2.close();
        });
        Ok(c)
    }
}

/// A running HTTP test server (Go `httptest.Server`).
pub struct HttpTest {
    pub server: HandlerServer,
}

impl HttpTest {
    pub fn addr(&self) -> std::net::SocketAddr {
        self.server.addr()
    }
}

/// Go `httptest.NewServer(handler)`.
pub async fn http_test_server(handler: quorum_rpc::websocket::HttpHandler) -> HttpTest {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    HttpTest { server: serve_handler(l, handler).unwrap() }
}

/// The handler Go uses for `httptest.NewServer(srv)`.
pub fn rpc_http_handler(srv: &Arc<Server>) -> quorum_rpc::websocket::HttpHandler {
    let s = srv.clone();
    Arc::new(move |req| {
        let s = s.clone();
        Box::pin(async move { s.serve_http(req).await })
    })
}

/// Go `httpTestClient`.
pub async fn http_test_client(srv: &Arc<Server>, transport: &str, flakey: Option<(Duration, Duration)>) -> (Client, HttpTest) {
    let handler = match transport {
        "ws" => srv.websocket_handler(&["*".to_string()]),
        "http" => rpc_http_handler(srv),
        t => panic!("unknown HTTP transport: {t}"),
    };
    let hs = http_test_server(handler).await;
    let mut addr = hs.addr();
    if let Some((max_kill, max_delay)) = flakey {
        addr = flakey_proxy(addr, max_kill, max_delay).await;
    }
    let client = quorum_rpc::dial(&format!("{}://{}", transport, addr)).await.unwrap();
    (client, hs)
}

static IPC_N: AtomicU64 = AtomicU64::new(0);

/// A unique unix socket path.
pub fn ipc_endpoint() -> String {
    format!("/tmp/qrpc-ipc-{}-{}", std::process::id(), IPC_N.fetch_add(1, Ordering::SeqCst))
}

/// Whether this process may create a filesystem unix socket. The goal sandbox denies
/// `socket(AF_UNIX)`/`bind`; `socketpair(AF_UNIX)` is still permitted, so the IPC helpers use
/// connected AF_UNIX pairs there while keeping the same codec and transport.
pub fn unix_sockets_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let p = format!("/tmp/qrpc-probe-{}-{}", std::process::id(), IPC_N.fetch_add(1, Ordering::SeqCst));
        match std::os::unix::net::UnixListener::bind(&p) {
            Ok(l) => {
                drop(l);
                let _ = std::fs::remove_file(&p);
                true
            }
            Err(_) => false,
        }
    })
}

fn unix_pair() -> std::io::Result<(tokio::net::UnixStream, tokio::net::UnixStream)> {
    let (a, b) = std::os::unix::net::UnixStream::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((tokio::net::UnixStream::from_std(a)?, tokio::net::UnixStream::from_std(b)?))
}

struct PairShared {
    queue: std::sync::Mutex<VecDeque<tokio::net::UnixStream>>,
    conns: std::sync::Mutex<Vec<Arc<dyn Codec>>>,
    notify: tokio::sync::Notify,
    closed: AtomicBool,
}

impl PairShared {
    fn new() -> Arc<PairShared> {
        Arc::new(PairShared { queue: std::sync::Mutex::new(VecDeque::new()), conns: std::sync::Mutex::new(Vec::new()), notify: tokio::sync::Notify::new(), closed: AtomicBool::new(false) })
    }
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for c in self.conns.lock().unwrap().drain(..) {
            c.close();
        }
        self.notify.notify_waiters();
    }
}

struct PairListener {
    shared: Arc<PairShared>,
    flakey: Option<(Duration, Duration)>,
}

#[async_trait]
impl Listener for PairListener {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        loop {
            if self.shared.closed.load(Ordering::SeqCst) {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, "use of closed network connection"));
            }
            let next = self.shared.queue.lock().unwrap().pop_front();
            if let Some(s) = next {
                if let Some((max_kill, max_delay)) = self.flakey {
                    let delay = Duration::from_nanos(rand_below(max_delay.as_nanos().max(1) as u64));
                    tokio::time::sleep(delay).await;
                }
                let codec: Arc<dyn Codec> = Arc::new(StreamCodec::from_unix(s));
                self.shared.conns.lock().unwrap().push(codec.clone());
                if let Some((max_kill, _)) = self.flakey {
                    let timeout = Duration::from_nanos(rand_below(max_kill.as_nanos().max(1) as u64));
                    let c2 = codec.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(timeout).await;
                        c2.close();
                    });
                }
                return Ok(codec);
            }
            let _ = tokio::time::timeout(Duration::from_millis(10), self.shared.notify.notified()).await;
        }
    }
}

/// The listener returned by [`ipc_test_client`]: a real filesystem listener when AF_UNIX binds
/// are permitted, otherwise an in-process AF_UNIX socketpair listener.
pub struct TestIpcListener {
    real: Option<Arc<quorum_rpc::ipc::IpcListener>>,
    pair: Option<Arc<PairShared>>,
}

impl TestIpcListener {
    pub fn close(&self) {
        if let Some(l) = &self.real {
            l.close();
        }
        if let Some(p) = &self.pair {
            p.close();
        }
    }
}

/// Go `ipcTestClient`: serves `srv` on a new unix socket and connects a client to it.
pub async fn ipc_test_client(srv: &Arc<Server>, flakey: Option<(Duration, Duration)>) -> (Client, Arc<TestIpcListener>) {
    if unix_sockets_available() {
        let endpoint = ipc_endpoint();
        let l = Arc::new(quorum_rpc::ipc::ipc_listen(&endpoint).unwrap());
        let (s, l2) = (srv.clone(), l.clone());
        match flakey {
            None => {
                tokio::spawn(async move {
                    let _ = s.serve_listener(&*l2).await;
                });
            }
            Some((max_kill_timeout, max_accept_delay)) => {
                tokio::spawn(async move {
                    let fl = FlakeyListener { inner: ArcListener(l2), max_kill_timeout, max_accept_delay };
                    let _ = s.serve_listener(&fl).await;
                });
            }
        }
        let client = quorum_rpc::dial(&endpoint).await.unwrap();
        return (client, Arc::new(TestIpcListener { real: Some(l), pair: None }));
    }
    let shared = PairShared::new();
    let listener = PairListener { shared: shared.clone(), flakey };
    let s = srv.clone();
    tokio::spawn(async move {
        let _ = s.serve_listener(&listener).await;
    });
    let sh = shared.clone();
    let connect: quorum_rpc::client::ReconnectFn = Arc::new(move |_ctx| {
        let sh = sh.clone();
        Box::pin(async move {
            if sh.closed.load(Ordering::SeqCst) {
                return Err(Error::Other("use of closed network connection".into()));
            }
            let (client, server) = unix_pair().map_err(|e| Error::Io(e.to_string()))?;
            sh.queue.lock().unwrap().push_back(server);
            sh.notify.notify_one();
            Ok(Arc::new(StreamCodec::from_unix(client)) as Arc<dyn Codec>)
        })
    });
    let client = Client::new_client(&quorum_rpc::Context::background(), connect).await.unwrap();
    (client, Arc::new(TestIpcListener { real: None, pair: Some(shared) }))
}

/// `Listener` for a shared IPC listener.
pub struct ArcListener(pub Arc<quorum_rpc::ipc::IpcListener>);

#[async_trait]
impl Listener for ArcListener {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        self.0.accept().await
    }
}

/// Runs `fut` with a timeout, failing the test with `what` when it expires.
pub async fn within<T>(secs: u64, what: &str, fut: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(v) => v,
        Err(_) => panic!("timeout ({secs}s): {what}"),
    }
}
