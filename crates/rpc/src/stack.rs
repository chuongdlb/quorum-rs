//! The part of `node/rpcstack.go` and `node/endpoints.go` that belongs to the RPC layer: the
//! HTTP server that multiplexes JSON-RPC over HTTP and WebSocket (path prefixes, virtual
//! hosts, CORS, gzip), the IPC server, API registration from a module whitelist, and the TLS
//! aware listener.

use crate::context::Context;
use crate::error::Error;
use crate::http::{http_error, HttpTimeouts, RemoteAddr, DEFAULT_HTTP_TIMEOUTS, MAX_REQUEST_CONTENT_LENGTH};
use crate::security::AuthenticationManager;
use crate::server::{start_ipc_endpoint, Server, METADATA_API};
use crate::types::Api;
use crate::websocket::HttpHandler;
use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Go `httpConfig`: the JSON-RPC/HTTP configuration.
#[derive(Debug, Clone, Default)]
pub struct HttpConfig {
    pub modules: Vec<String>,
    pub cors_allowed_origins: Vec<String>,
    pub vhosts: Vec<String>,
    /// Path prefix on which to mount the http handler.
    pub prefix: String,
}

/// Go `wsConfig`: the JSON-RPC/WebSocket configuration.
#[derive(Debug, Clone, Default)]
pub struct WsConfig {
    pub origins: Vec<String>,
    pub modules: Vec<String>,
    /// Path prefix on which to mount the ws handler.
    pub prefix: String,
}

/// Go `security.TLSConfigurationSource`.
#[async_trait]
pub trait TlsConfigurationSource: Send + Sync {
    async fn get(&self, ctx: &Context) -> Result<Option<Arc<rustls::ServerConfig>>, Error>;
}

struct RpcHandler {
    handler: HttpHandler,
    server: Arc<Server>,
}

struct Running {
    local_addr: std::net::SocketAddr,
    shutdown: CancellationToken,
    active: Arc<ActiveConns>,
}

#[derive(Default)]
struct ActiveConns {
    n: AtomicUsize,
    notify: Notify,
}

struct ActiveGuard(Arc<ActiveConns>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if self.0.n.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.notify.notify_waiters();
        }
    }
}

struct HostState {
    host: String,
    port: u16,
    endpoint: String,
    running: Option<Running>,
}

/// Go `httpServer`: the HTTP/WebSocket server of a node.
pub struct HttpServer {
    timeouts: Option<HttpTimeouts>,
    state: Mutex<HostState>,
    http_config: Mutex<HttpConfig>,
    http_handler: Mutex<Option<Arc<RpcHandler>>>,
    ws_config: Mutex<WsConfig>,
    ws_handler: Mutex<Option<Arc<RpcHandler>>>,
    /// Handlers registered by path pattern (Go `http.ServeMux`).
    mux: Mutex<HashMap<String, HttpHandler>>,
    handler_names: Mutex<HashMap<String, String>>,
    /// Quorum: whether the server supports multitenancy.
    is_multitenant: bool,
}

impl HttpServer {
    /// Go `newHTTPServer`. `None` timeouts mean the zero `HTTPTimeouts` (no timeouts).
    pub fn new(timeouts: Option<HttpTimeouts>) -> Arc<HttpServer> {
        HttpServer::with_multitenancy(timeouts, false)
    }

    /// Go `newHTTPServer(...).withMultitenancy(b)`.
    pub fn with_multitenancy(timeouts: Option<HttpTimeouts>, is_multitenant: bool) -> Arc<HttpServer> {
        Arc::new(HttpServer {
            timeouts,
            state: Mutex::new(HostState { host: String::new(), port: 0, endpoint: String::new(), running: None }),
            http_config: Mutex::new(HttpConfig::default()),
            http_handler: Mutex::new(None),
            ws_config: Mutex::new(WsConfig::default()),
            ws_handler: Mutex::new(None),
            mux: Mutex::new(HashMap::new()),
            handler_names: Mutex::new(HashMap::new()),
            is_multitenant,
        })
    }

    /// Go `setListenAddr`: the address can only be set while the server isn't running.
    pub fn set_listen_addr(&self, host: &str, port: u16) -> Result<(), Error> {
        let mut st = self.state.lock().unwrap();
        if st.running.is_some() && (host != st.host || port != st.port) {
            return Err(Error::Other(format!("HTTP server already running on {}", st.endpoint)));
        }
        st.host = host.to_string();
        st.port = port;
        st.endpoint = format!("{}:{}", host, port);
        Ok(())
    }

    /// Go `httpServer.port`.
    pub fn port(&self) -> u16 {
        self.state.lock().unwrap().port
    }

    /// Go `wsConfig.prefix`.
    pub fn ws_prefix(&self) -> String {
        self.ws_config.lock().unwrap().prefix.clone()
    }

    /// Go `listenAddr`.
    pub fn listen_addr(&self) -> String {
        let st = self.state.lock().unwrap();
        match &st.running {
            Some(r) => r.local_addr.to_string(),
            None => st.endpoint.clone(),
        }
    }

    /// Go `RegisterHandler` of the node: mounts `handler` on `path` of the HTTP server. A
    /// pattern ending in `/` matches the whole subtree.
    pub fn register_handler(&self, name: &str, path: &str, handler: HttpHandler) {
        self.mux.lock().unwrap().insert(path.to_string(), handler);
        self.handler_names.lock().unwrap().insert(path.to_string(), name.to_string());
    }

    /// Go `rpcAllowed`.
    pub fn rpc_allowed(&self) -> bool {
        self.http_handler.lock().unwrap().is_some()
    }

    /// Go `wsAllowed`.
    pub fn ws_allowed(&self) -> bool {
        self.ws_handler.lock().unwrap().is_some()
    }

    /// Go `start`: starts the HTTP server if it is enabled and not already running. A TLS
    /// listener is used when `tls` provides a configuration.
    pub async fn start(self: &Arc<Self>, tls: Option<&dyn TlsConfigurationSource>) -> Result<(), Error> {
        let endpoint = {
            let st = self.state.lock().unwrap();
            if st.endpoint.is_empty() || st.running.is_some() {
                return Ok(()); // already running or not configured
            }
            st.endpoint.clone()
        };
        let mut timeouts = self.timeouts;
        if let Some(t) = &mut timeouts {
            check_timeouts(t);
        }

        let (is_tls, listener, acceptor) = match start_listener(&endpoint, tls).await {
            Ok(v) => v,
            Err(e) => {
                // If the server fails to start, we need to clear out the RPC and WS
                // configuration so they can be configured another time.
                self.disable_rpc();
                self.disable_ws();
                return Err(e);
            }
        };
        let local_addr = listener.local_addr().map_err(|e| Error::Io(e.to_string()))?;
        let shutdown = CancellationToken::new();
        let active = Arc::new(ActiveConns::default());
        {
            let mut st = self.state.lock().unwrap();
            if st.running.is_some() {
                return Ok(());
            }
            st.running = Some(Running { local_addr, shutdown: shutdown.clone(), active: active.clone() });
        }
        let srv = self.clone();
        let conn_handler: ConnHandler = Arc::new(move |req, remote, timers| {
            let srv = srv.clone();
            Box::pin(async move {
                let handler: HttpHandler = Arc::new(move |req| {
                    let srv = srv.clone();
                    Box::pin(async move { srv.route(req).await })
                });
                handle_request(handler, req, remote, timers).await
            })
        });
        tokio::spawn(accept_loop(conn_handler, listener, acceptor, timeouts, shutdown, active));

        if self.ws_allowed() {
            let mut url = format!("ws://{}", local_addr);
            url.push_str(&self.ws_config.lock().unwrap().prefix);
            log::info!("WebSocket enabled url={}", url);
        }
        // if server is websocket only, return after logging
        if !self.rpc_allowed() {
            return Ok(());
        }
        // Log http endpoint.
        {
            let cfg = self.http_config.lock().unwrap();
            log::info!(
                "HTTP server started endpoint={} prefix={} cors={} vhosts={} isTls={}",
                local_addr,
                cfg.prefix,
                cfg.cors_allowed_origins.join(","),
                cfg.vhosts.join(","),
                is_tls
            );
        }
        // Log all handlers mounted on server.
        let names = self.handler_names.lock().unwrap();
        let mut paths: Vec<&String> = names.keys().collect();
        paths.sort();
        let mut logged = BTreeSet::new();
        for path in paths {
            let name = &names[path];
            if logged.insert(name.clone()) {
                log::info!("{} enabled url=http://{}{}", name, local_addr, path);
            }
        }
        Ok(())
    }

    /// Go `stop`: shuts down the HTTP server.
    pub async fn stop(&self) {
        let running = self.do_stop_prepare();
        if let Some(r) = running {
            Self::wait_stopped(r).await;
        }
    }

    /// Go `doStop` (first half): stops the RPC servers and the accept loop and clears the
    /// listener state.
    fn do_stop_prepare(&self) -> Option<Running> {
        let running = {
            let mut st = self.state.lock().unwrap();
            let r = st.running.take()?;
            st.host.clear();
            st.port = 0;
            st.endpoint.clear();
            r
        };
        // Shut down the server.
        self.disable_rpc();
        self.disable_ws();
        running.shutdown.cancel();
        log::info!("HTTP server stopped endpoint={}", running.local_addr);
        Some(running)
    }

    async fn wait_stopped(r: Running) {
        // http.Server.Shutdown: wait for the active connections to finish.
        loop {
            let notified = r.active.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if r.active.n.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Go `enableRPC`: turns on JSON-RPC over HTTP on the server.
    pub fn enable_rpc(
        &self,
        apis: &[Api],
        config: HttpConfig,
        auth_manager: Option<Arc<dyn AuthenticationManager>>,
    ) -> Result<(), Error> {
        if self.rpc_allowed() {
            return Err(Error::Other("JSON-RPC over HTTP is already enabled".to_string()));
        }
        // Create RPC server and handler.
        let srv = Arc::new(Server::new_protected(auth_manager, self.is_multitenant));
        register_apis_from_whitelist(apis, &config.modules, &srv, false)?;
        let inner = srv.clone();
        let handler: HttpHandler = Arc::new(move |req| {
            let s = inner.clone();
            Box::pin(async move { s.serve_http(req).await })
        });
        let stack = new_http_handler_stack(handler, &config.cors_allowed_origins, &config.vhosts);
        *self.http_config.lock().unwrap() = config;
        *self.http_handler.lock().unwrap() = Some(Arc::new(RpcHandler { handler: stack, server: srv }));
        Ok(())
    }

    /// Go `disableRPC`: stops the HTTP RPC handler.
    pub fn disable_rpc(&self) -> bool {
        let h = self.http_handler.lock().unwrap().take();
        match h {
            Some(h) => {
                h.server.stop();
                true
            }
            None => false,
        }
    }

    /// Go `enableWS`: turns on JSON-RPC over WebSocket on the server.
    pub fn enable_ws(
        &self,
        apis: &[Api],
        config: WsConfig,
        auth_manager: Option<Arc<dyn AuthenticationManager>>,
    ) -> Result<(), Error> {
        if self.ws_allowed() {
            return Err(Error::Other("JSON-RPC over WebSocket is already enabled".to_string()));
        }
        // Create RPC server and handler.
        let srv = Arc::new(Server::new_protected(auth_manager, self.is_multitenant));
        register_apis_from_whitelist(apis, &config.modules, &srv, false)?;
        let handler = srv.websocket_handler(&config.origins);
        *self.ws_config.lock().unwrap() = config;
        *self.ws_handler.lock().unwrap() = Some(Arc::new(RpcHandler { handler, server: srv }));
        Ok(())
    }

    /// Go `stopWS`: disables JSON-RPC over WebSocket and also stops the server if it only
    /// serves WebSocket.
    pub async fn stop_ws(&self) {
        if self.disable_ws() && !self.rpc_allowed() {
            self.stop().await;
        }
    }

    /// Go `disableWS`.
    pub fn disable_ws(&self) -> bool {
        let h = self.ws_handler.lock().unwrap().take();
        match h {
            Some(h) => {
                h.server.stop();
                true
            }
            None => false,
        }
    }

    /// Go `ServeHTTP` of the `httpServer`: routes a request to the WebSocket handler, a
    /// registered handler or the JSON-RPC handler.
    pub async fn route(&self, req: Request<Bytes>) -> Response<Bytes> {
        // check if ws request and serve if ws enabled
        let ws = self.ws_handler.lock().unwrap().clone();
        if let Some(ws) = ws {
            if is_websocket(req.headers()) {
                if check_path(req.uri().path(), &self.ws_config.lock().unwrap().prefix) {
                    return (ws.handler)(req).await;
                }
                // Go returns without writing: an empty 200 response.
                return Response::builder().status(StatusCode::OK).body(Bytes::new()).expect("valid response");
            }
        }
        // if http-rpc is enabled, try to serve request
        let rpc = self.http_handler.lock().unwrap().clone();
        if let Some(rpc) = rpc {
            // First try to route in the mux. Requests to a path below root are handled by
            // the mux, which has all the handlers registered via RegisterHandler. These are
            // made available when RPC is enabled.
            let mux = self.mux_lookup(req.uri().path());
            if let Some(h) = mux {
                return h(req).await;
            }
            if check_path(req.uri().path(), &self.http_config.lock().unwrap().prefix) {
                return (rpc.handler)(req).await;
            }
        }
        Response::builder().status(StatusCode::NOT_FOUND).body(Bytes::new()).expect("valid response")
    }

    /// `http.ServeMux` pattern matching: the exact pattern, else the longest subtree
    /// pattern (ending in `/`) that is a prefix of the path.
    fn mux_lookup(&self, path: &str) -> Option<HttpHandler> {
        let mux = self.mux.lock().unwrap();
        if mux.is_empty() {
            return None;
        }
        if let Some(h) = mux.get(path) {
            return Some(h.clone());
        }
        mux.iter()
            .filter(|(p, _)| p.ends_with('/') && path.starts_with(p.as_str()))
            .max_by_key(|(p, _)| p.len())
            .map(|(_, h)| h.clone())
    }

}

/// A request handler working on one connection of the HTTP listener.
type ConnHandler = Arc<
    dyn Fn(Request<Incoming>, String, Option<Arc<ConnTimers>>) -> futures_util::future::BoxFuture<'static, Result<Response<Full<Bytes>>, std::io::Error>>
        + Send
        + Sync,
>;

/// The deadlines of one connection, Go's `net/http` server semantics for `ReadTimeout`,
/// `WriteTimeout` and `IdleTimeout` (`http.Server.Serve`, `conn.readRequest`):
/// * a new connection and every request start with the read deadline `ReadTimeout` from the first byte
///   (from the accept for the first request): the request line, the headers and the body have to arrive
///   within it; a silent expiry in the headers closes the connection, an expiry in the body hands the part
///   that arrived to the handler (the JSON parse error of Go) and the response closes the connection;
/// * once the headers are parsed the write deadline `WriteTimeout` runs; the handler is not interrupted, a
///   response that is not written when it expires is never sent and the connection is closed;
/// * after the response the connection waits for the next request for `IdleTimeout`;
/// * an upgraded (WebSocket) connection has no deadline.
pub struct ConnTimers {
    t: HttpTimeouts,
    st: Mutex<TimerState>,
}

struct TimerState {
    /// the deadline of the request line and headers (`None` once they are parsed)
    read_deadline: Option<std::time::Instant>,
    /// the deadline of the response (`None` between requests)
    write_deadline: Option<std::time::Instant>,
    /// waiting for the first byte of the next request
    idle: bool,
    /// when the current request started
    request_start: std::time::Instant,
}

impl ConnTimers {
    fn new(t: HttpTimeouts) -> Arc<ConnTimers> {
        let now = std::time::Instant::now();
        Arc::new(ConnTimers { t, st: Mutex::new(TimerState { read_deadline: Some(now + t.read_timeout), write_deadline: None, idle: false, request_start: now }) })
    }

    fn on_bytes(&self) {
        let mut st = self.st.lock().unwrap();
        if st.idle {
            let now = std::time::Instant::now();
            st.idle = false;
            st.request_start = now;
            st.read_deadline = Some(now + self.t.read_timeout);
        }
    }

    /// The headers are parsed: the body has until the end of `ReadTimeout`, the response until `WriteTimeout`
    /// from now. Returns the end of the read timeout.
    fn headers_read(&self, upgrade: bool) -> std::time::Instant {
        let mut st = self.st.lock().unwrap();
        st.read_deadline = None;
        st.write_deadline = if upgrade { None } else { Some(std::time::Instant::now() + self.t.write_timeout) };
        st.request_start + self.t.read_timeout
    }

    /// The handler returned: the connection is idle until the next request.
    fn response_ready(&self) {
        let mut st = self.st.lock().unwrap();
        st.idle = true;
        st.read_deadline = Some(std::time::Instant::now() + self.t.idle_timeout);
    }

    fn deadlines(&self) -> (Option<std::time::Instant>, Option<std::time::Instant>) {
        let st = self.st.lock().unwrap();
        (st.read_deadline, st.write_deadline)
    }
}

/// One armed `tokio` timer that follows a changing deadline.
struct Deadline {
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
    armed: Option<std::time::Instant>,
}

impl Deadline {
    fn new() -> Deadline {
        Deadline { sleep: Box::pin(tokio::time::sleep(std::time::Duration::from_secs(0))), armed: None }
    }

    /// Whether `d` has passed; registers the waker of the task otherwise.
    fn expired(&mut self, d: Option<std::time::Instant>, cx: &mut std::task::Context<'_>) -> bool {
        let Some(d) = d else {
            self.armed = None;
            return false;
        };
        if std::time::Instant::now() >= d {
            return true;
        }
        if self.armed != Some(d) {
            self.sleep.as_mut().reset(tokio::time::Instant::from_std(d));
            self.armed = Some(d);
        }
        std::future::Future::poll(self.sleep.as_mut(), cx).is_ready()
    }
}

/// The IO of a connection with the deadlines of its [`ConnTimers`].
struct DeadlineIo<I> {
    inner: I,
    timers: Option<Arc<ConnTimers>>,
    read: Deadline,
    write: Deadline,
}

fn timed_out(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::TimedOut, format!("i/o timeout ({what})"))
}

impl<I: AsyncRead + Unpin> AsyncRead for DeadlineIo<I> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        match std::pin::Pin::new(&mut this.inner).poll_read(cx, buf) {
            std::task::Poll::Pending => {}
            std::task::Poll::Ready(r) => {
                if r.is_ok() && buf.filled().len() > before {
                    if let Some(t) = &this.timers {
                        t.on_bytes();
                    }
                }
                return std::task::Poll::Ready(r);
            }
        }
        if let Some(t) = &this.timers {
            if this.read.expired(t.deadlines().0, cx) {
                return std::task::Poll::Ready(Err(timed_out("read")));
            }
        }
        std::task::Poll::Pending
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for DeadlineIo<I> {
    /// A write after the write deadline fails; a write that blocks is bounded by it. (The deadline is
    /// only looked at when something is written or blocked: hyper polls the IO while the handler runs.)
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        let this = &mut *self;
        let deadline = this.timers.as_ref().and_then(|t| t.deadlines().1);
        if deadline.map_or(false, |d| std::time::Instant::now() >= d) {
            return std::task::Poll::Ready(Err(timed_out("write")));
        }
        match std::pin::Pin::new(&mut this.inner).poll_write(cx, buf) {
            std::task::Poll::Pending if this.write.expired(deadline, cx) => std::task::Poll::Ready(Err(timed_out("write"))),
            r => r,
        }
    }

    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        let deadline = this.timers.as_ref().and_then(|t| t.deadlines().1);
        match std::pin::Pin::new(&mut this.inner).poll_flush(cx) {
            std::task::Poll::Pending if this.write.expired(deadline, cx) => std::task::Poll::Ready(Err(timed_out("write"))),
            r => r,
        }
    }

    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Reads the body of a request (at most 5MB are used) within the read timeout, attaches the peer
/// address and hands the buffered request to `handler`. The handler is not interrupted by the write
/// timeout (see [`ConnTimers`]).
async fn handle_request(
    handler: HttpHandler,
    req: Request<Incoming>,
    remote: String,
    timers: Option<Arc<ConnTimers>>,
) -> Result<Response<Full<Bytes>>, std::io::Error> {
    let (mut parts, body) = req.into_parts();
    let upgrade = is_websocket(&parts.headers);
    let read_deadline = timers.as_ref().map(|t| t.headers_read(upgrade));
    let mut cut_short = false;
    let bytes = if upgrade || crate::http::content_length(&parts.headers) > MAX_REQUEST_CONTENT_LENGTH as i64 {
        // The 413 is produced by the RPC handler from the declared length.
        Bytes::new()
    } else {
        let mut buf: Vec<u8> = Vec::new();
        let read = read_limited(body, &mut buf, MAX_REQUEST_CONTENT_LENGTH);
        match read_deadline {
            Some(d) => match tokio::time::timeout_at(tokio::time::Instant::from_std(d), read).await {
                Ok(r) => r?,
                // Go: the body read fails with `i/o timeout`, the part that arrived is parsed
                // (a parse error) and the connection is closed after the response
                Err(_) => cut_short = true,
            },
            None => read.await?,
        }
        Bytes::from(buf)
    };
    parts.extensions.insert(RemoteAddr(remote));
    let req = Request::from_parts(parts, bytes);
    let resp = handler(req).await;
    let (mut parts, body) = resp.into_parts();
    if cut_short {
        parts.headers.insert(hyper::http::header::CONNECTION, HeaderValue::from_static("close"));
    }
    if let Some(t) = &timers {
        if !upgrade {
            t.response_ready();
        }
    }
    Ok(Response::from_parts(parts, Full::new(body)))
}

/// A running HTTP listener serving one handler (Go `httptest.Server`).
pub struct HandlerServer {
    addr: std::net::SocketAddr,
    shutdown: CancellationToken,
}

impl HandlerServer {
    pub fn addr(&self) -> std::net::SocketAddr {
        self.addr
    }

    /// Stops accepting connections and shuts down the open ones.
    pub fn close(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for HandlerServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Serves `handler` on `listener` without timeouts. This is what Go's `http.Serve(l, h)`
/// does for a single handler, e.g. the WebSocket handler of a [`Server`].
pub fn serve_handler(listener: TcpListener, handler: HttpHandler) -> std::io::Result<HandlerServer> {
    let addr = listener.local_addr()?;
    let shutdown = CancellationToken::new();
    let active = Arc::new(ActiveConns::default());
    let conn_handler: ConnHandler = Arc::new(move |req, remote, timers| {
        let handler = handler.clone();
        Box::pin(async move { handle_request(handler, req, remote, timers).await })
    });
    tokio::spawn(accept_loop(conn_handler, listener, None, None, shutdown.clone(), active));
    Ok(HandlerServer { addr, shutdown })
}

async fn read_limited(mut body: Incoming, buf: &mut Vec<u8>, limit: usize) -> Result<(), std::io::Error> {
    while buf.len() < limit {
        match body.frame().await {
            None => break,
            Some(Err(e)) => return Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    let room = limit - buf.len();
                    buf.extend_from_slice(&data[..data.len().min(room)]);
                }
            }
        }
    }
    Ok(())
}

/// Go `isWebsocket`: checks the headers of an http request for a websocket upgrade request.
pub fn is_websocket(headers: &HeaderMap) -> bool {
    let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    get("upgrade") == "websocket" && get("connection").contains("upgrade")
}

/// Go `checkPath`: whether a request URL path matches a given path prefix.
pub fn check_path(url_path: &str, prefix: &str) -> bool {
    // if no prefix has been specified, request URL must be on root
    if prefix.is_empty() {
        return url_path == "/";
    }
    // otherwise, check to make sure prefix matches
    url_path.len() >= prefix.len() && url_path.as_bytes()[..prefix.len()] == *prefix.as_bytes()
}

/// Go `validatePrefix`: checks if `path` is a valid configuration value for the RPC prefix
/// option.
pub fn validate_prefix(what: &str, path: &str) -> Result<(), Error> {
    if path.is_empty() {
        return Ok(());
    }
    if !path.starts_with('/') {
        return Err(Error::Other(format!("{} RPC path prefix {} does not contain leading \"/\"", what, crate::error::go_quote(path))));
    }
    if path.contains(['?', '#']) {
        // This is just to avoid confusion. While these would match correctly (i.e. they'd
        // match if URL-escaped into path), it's not easy to understand for users when
        // setting that on the command line.
        return Err(Error::Other(format!(
            "{} RPC path prefix {} contains URL meta-characters",
            what,
            crate::error::go_quote(path)
        )));
    }
    Ok(())
}

/// Go `CheckTimeouts`: ensures that timeout values are meaningful.
pub fn check_timeouts(t: &mut HttpTimeouts) {
    use std::time::Duration;
    let min = Duration::from_secs(1);
    if t.read_timeout < min {
        log::warn!("Sanitizing invalid HTTP read timeout provided={:?} updated={:?}", t.read_timeout, DEFAULT_HTTP_TIMEOUTS.read_timeout);
        t.read_timeout = DEFAULT_HTTP_TIMEOUTS.read_timeout;
    }
    if t.write_timeout < min {
        log::warn!("Sanitizing invalid HTTP write timeout provided={:?} updated={:?}", t.write_timeout, DEFAULT_HTTP_TIMEOUTS.write_timeout);
        t.write_timeout = DEFAULT_HTTP_TIMEOUTS.write_timeout;
    }
    if t.idle_timeout < min {
        log::warn!("Sanitizing invalid HTTP idle timeout provided={:?} updated={:?}", t.idle_timeout, DEFAULT_HTTP_TIMEOUTS.idle_timeout);
        t.idle_timeout = DEFAULT_HTTP_TIMEOUTS.idle_timeout;
    }
}

/// Go `startListener` (Quorum): a TCP listener with TLS when `tls` provides a configuration.
/// Returns whether TLS is enabled.
async fn start_listener(
    endpoint: &str,
    tls: Option<&dyn TlsConfigurationSource>,
) -> Result<(bool, TcpListener, Option<tokio_rustls::TlsAcceptor>), Error> {
    let mut reason: Option<String> = None;
    let mut config = None;
    match tls {
        Some(src) => match src.get(&Context::background()).await {
            Ok(Some(c)) => config = Some(c),
            Ok(None) => {
                // tls.Listen refuses a config without certificates
                return Err(Error::Io(format!(
                    "listen tcp {}: tls: neither Certificates, GetCertificate, nor GetConfigForClient set in Config",
                    endpoint
                )));
            }
            Err(e) => reason = Some(e.to_string()),
        },
        None => reason = Some("no TLSConfigurationSource found".to_string()),
    }
    let listener = TcpListener::bind(endpoint)
        .await
        .map_err(|e| Error::Io(format!("listen tcp {}: bind: {}", endpoint, crate::ipc::go_errno_text(&e))))?;
    match config {
        Some(c) => Ok((true, listener, Some(tokio_rustls::TlsAcceptor::from(c)))),
        None => {
            log::info!("Security: TLS not enabled endpoint={} reason={}", endpoint, reason.unwrap_or_default());
            Ok((false, listener, None))
        }
    }
}

async fn accept_loop(
    srv: ConnHandler,
    listener: TcpListener,
    acceptor: Option<tokio_rustls::TlsAcceptor>,
    timeouts: Option<HttpTimeouts>,
    shutdown: CancellationToken,
    active: Arc<ActiveConns>,
) {
    loop {
        let (stream, peer) = tokio::select! {
            _ = shutdown.cancelled() => return,
            r = listener.accept() => match r {
                Ok(v) => v,
                Err(e) => {
                    if crate::server::is_temporary_error(&e) {
                        log::warn!("RPC accept error err={}", e);
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        continue;
                    }
                    return;
                }
            },
        };
        let _ = stream.set_nodelay(true);
        active.n.fetch_add(1, Ordering::SeqCst);
        let guard = ActiveGuard(active.clone());
        let (srv, acceptor, shutdown) = (srv.clone(), acceptor.clone(), shutdown.clone());
        tokio::spawn(async move {
            let _guard = guard;
            let remote = peer.to_string();
            match acceptor {
                Some(a) => match a.accept(stream).await {
                    Ok(tls) => serve_conn(tls, remote, srv, timeouts, shutdown).await,
                    Err(e) => log::debug!("TLS handshake failed err={}", e),
                },
                None => serve_conn(stream, remote, srv, timeouts, shutdown).await,
            }
        });
    }
}

async fn serve_conn<I>(io: I, remote: String, srv: ConnHandler, timeouts: Option<HttpTimeouts>, shutdown: CancellationToken)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let timers = timeouts.map(ConnTimers::new);
    let svc_timers = timers.clone();
    let svc = service_fn(move |req: Request<Incoming>| {
        let (srv, remote, timers) = (srv.clone(), remote.clone(), svc_timers.clone());
        async move { srv(req, remote, timers).await }
    });
    let io = DeadlineIo { inner: io, timers, read: Deadline::new(), write: Deadline::new() };
    let builder = hyper::server::conn::http1::Builder::new();
    let conn = builder.serve_connection(TokioIo::new(io), svc).with_upgrades();
    tokio::pin!(conn);
    tokio::select! {
        r = conn.as_mut() => {
            if let Err(e) = r {
                log::trace!("HTTP connection error err={}", e);
            }
        }
        _ = shutdown.cancelled() => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Handler stack: CORS, virtual hosts, gzip
// ---------------------------------------------------------------------------------------

/// Go `NewHTTPHandlerStack`: wraps the HTTP related handlers (gzip, virtual hosts, CORS).
pub fn new_http_handler_stack(srv: HttpHandler, cors: &[String], vhosts: &[String]) -> HttpHandler {
    // Wrap the CORS-handler within a host-handler
    let handler = new_cors_handler(srv, cors);
    let handler = new_vhost_handler(vhosts, handler);
    new_gzip_handler(handler)
}

/// The options of Go's `cors.New` as used by `newCorsHandler` (`rs/cors` v1.7.0).
struct Cors {
    allowed_origins: Vec<String>,
    allowed_w_origins: Vec<(String, String)>,
    allowed_methods: Vec<String>,
    max_age: u32,
    allowed_origins_all: bool,
}

impl Cors {
    fn new(origins: &[String]) -> Cors {
        let mut c = Cors {
            allowed_origins: Vec::new(),
            allowed_w_origins: Vec::new(),
            allowed_methods: vec!["POST".to_string(), "GET".to_string()],
            max_age: 600,
            allowed_origins_all: false,
        };
        for origin in origins {
            let origin = origin.to_lowercase();
            if origin == "*" {
                // If "*" is present in the list, turn the whole list into a match all
                c.allowed_origins_all = true;
                c.allowed_origins.clear();
                c.allowed_w_origins.clear();
                break;
            } else if let Some(i) = origin.find('*') {
                // Split the origin in two: start and end string without the *
                c.allowed_w_origins.push((origin[..i].to_string(), origin[i + 1..].to_string()));
            } else {
                c.allowed_origins.push(origin);
            }
        }
        c
    }

    fn is_origin_allowed(&self, origin: &str) -> bool {
        if self.allowed_origins_all {
            return true;
        }
        let origin = origin.to_lowercase();
        if self.allowed_origins.iter().any(|o| *o == origin) {
            return true;
        }
        self.allowed_w_origins
            .iter()
            .any(|(p, s)| origin.len() >= p.len() + s.len() && origin.starts_with(p.as_str()) && origin.ends_with(s.as_str()))
    }

    fn is_method_allowed(&self, method: &str) -> bool {
        if self.allowed_methods.is_empty() {
            // If no method allowed, always return false, even for preflight request
            return false;
        }
        let method = method.to_uppercase();
        if method == "OPTIONS" {
            // Always allow preflight requests
            return true;
        }
        self.allowed_methods.iter().any(|m| *m == method)
    }

    fn handle_preflight(&self, req_headers: &HeaderMap, headers: &mut HeaderMap) {
        let origin = req_headers.get("origin").and_then(|v| v.to_str().ok()).unwrap_or("");
        // Always set Vary headers
        for v in ["Origin", "Access-Control-Request-Method", "Access-Control-Request-Headers"] {
            headers.append("vary", HeaderValue::from_static(v));
        }
        if origin.is_empty() || !self.is_origin_allowed(origin) {
            return;
        }
        let req_method = req_headers.get("access-control-request-method").and_then(|v| v.to_str().ok()).unwrap_or("");
        if !self.is_method_allowed(req_method) {
            return;
        }
        // AllowedHeaders is "*": any requested header is allowed
        let req_hdrs = parse_header_list(req_headers.get("access-control-request-headers").and_then(|v| v.to_str().ok()).unwrap_or(""));
        let allow_origin = if self.allowed_origins_all { "*" } else { origin };
        if let Ok(v) = HeaderValue::from_str(allow_origin) {
            headers.insert("access-control-allow-origin", v);
        }
        // Spec says: Since the list of methods can be unbounded, simply returning the method
        // indicated by Access-Control-Request-Method (if supported) can be enough
        if let Ok(v) = HeaderValue::from_str(&req_method.to_uppercase()) {
            headers.insert("access-control-allow-methods", v);
        }
        if !req_hdrs.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&req_hdrs.join(", ")) {
                headers.insert("access-control-allow-headers", v);
            }
        }
        if self.max_age > 0 {
            headers.insert("access-control-max-age", HeaderValue::from_str(&self.max_age.to_string()).expect("digits"));
        }
    }

    fn handle_actual_request(&self, method: &Method, req_headers: &HeaderMap, headers: &mut HeaderMap) {
        let origin = req_headers.get("origin").and_then(|v| v.to_str().ok()).unwrap_or("");
        // Always set Vary
        headers.append("vary", HeaderValue::from_static("Origin"));
        if origin.is_empty() || !self.is_origin_allowed(origin) {
            return;
        }
        // The spec doesn't instruct to check the allowed methods for simple cross-origin
        // requests; the library does.
        if !self.is_method_allowed(method.as_str()) {
            return;
        }
        let allow_origin = if self.allowed_origins_all { "*" } else { origin };
        if let Ok(v) = HeaderValue::from_str(allow_origin) {
            headers.insert("access-control-allow-origin", v);
        }
    }
}

/// `rs/cors` `parseHeaderList`: tokenizes and normalizes a header list.
fn parse_header_list(list: &str) -> Vec<String> {
    let b = list.as_bytes();
    let l = b.len();
    let mut h: Vec<u8> = Vec::with_capacity(l);
    let mut upper = true;
    let mut headers = Vec::new();
    for i in 0..l {
        let c = b[i];
        match c {
            b'a'..=b'z' => h.push(if upper { c - 32 } else { c }),
            b'A'..=b'Z' => h.push(if !upper { c + 32 } else { c }),
            b'-' | b'_' | b'0'..=b'9' => h.push(c),
            _ => {}
        }
        if c == b' ' || c == b',' || i == l - 1 {
            if !h.is_empty() {
                // Flush the found header
                headers.push(String::from_utf8_lossy(&h).into_owned());
                h.clear();
                upper = true;
            }
        } else {
            upper = c == b'-' || c == b'_';
        }
    }
    headers
}

/// Go `newCorsHandler`: CORS support is disabled if the user has not specified a custom CORS
/// configuration.
fn new_cors_handler(srv: HttpHandler, allowed_origins: &[String]) -> HttpHandler {
    if allowed_origins.is_empty() {
        return srv;
    }
    let cors = Arc::new(Cors::new(allowed_origins));
    Arc::new(move |req: Request<Bytes>| {
        let (cors, srv) = (cors.clone(), srv.clone());
        Box::pin(async move {
            let is_preflight = req.method() == Method::OPTIONS
                && req.headers().get("access-control-request-method").and_then(|v| v.to_str().ok()).unwrap_or("") != "";
            if is_preflight {
                let mut headers = HeaderMap::new();
                cors.handle_preflight(req.headers(), &mut headers);
                // Preflight requests are standalone and stop the chain.
                let mut resp = Response::builder().status(StatusCode::OK).body(Bytes::new()).expect("valid response");
                *resp.headers_mut() = headers;
                resp
            } else {
                let mut cors_headers = HeaderMap::new();
                cors.handle_actual_request(req.method(), req.headers(), &mut cors_headers);
                let mut resp = srv(req).await;
                for (k, v) in cors_headers.iter() {
                    if k == "vary" {
                        resp.headers_mut().append(k.clone(), v.clone());
                    } else {
                        resp.headers_mut().insert(k.clone(), v.clone());
                    }
                }
                resp
            }
        })
    })
}

/// Go `newVHostHandler`: validates the Host header of incoming requests. Using virtual
/// hosts can help prevent DNS rebinding attacks.
fn new_vhost_handler(vhosts: &[String], next: HttpHandler) -> HttpHandler {
    let vhost_map: BTreeSet<String> = vhosts.iter().map(|h| h.to_lowercase()).collect();
    let vhost_map = Arc::new(vhost_map);
    Arc::new(move |req: Request<Bytes>| {
        let (vhosts, next) = (vhost_map.clone(), next.clone());
        Box::pin(async move {
            let host_hdr = req
                .headers()
                .get("host")
                .and_then(|v| v.to_str().ok())
                .map(String::from)
                .or_else(|| req.uri().authority().map(|a| a.to_string()))
                .unwrap_or_default();
            // if r.Host is not set, we can continue serving since a browser would set the
            // Host header
            if host_hdr.is_empty() {
                return next(req).await;
            }
            let host = split_host_port(&host_hdr).unwrap_or_else(|| host_hdr.clone());
            if IpAddr::from_str(&host).is_ok() {
                // It's an IP address, we can serve that
                return next(req).await;
            }
            // Not an IP address, but a hostname. Need to validate
            if vhosts.contains("*") || vhosts.contains(&host) {
                return next(req).await;
            }
            http_error(StatusCode::FORBIDDEN, "invalid host specified")
        })
    })
}

/// `net.SplitHostPort` returning the host, or `None` on error.
fn split_host_port(hostport: &str) -> Option<String> {
    if let Some(inner) = hostport.strip_prefix('[') {
        let end = inner.find(']')?;
        let after = &inner[end + 1..];
        let port = after.strip_prefix(':')?;
        if port.contains(':') {
            return None;
        }
        return Some(inner[..end].to_string());
    }
    let i = hostport.rfind(':')?;
    let host = &hostport[..i];
    if host.contains(':') || hostport[i + 1..].contains(':') {
        return None;
    }
    if hostport.contains(['[', ']']) {
        return None;
    }
    Some(host.to_string())
}

/// Go `newGzipHandler`.
fn new_gzip_handler(next: HttpHandler) -> HttpHandler {
    Arc::new(move |req: Request<Bytes>| {
        let next = next.clone();
        Box::pin(async move {
            let wants_gzip = req.headers().get("accept-encoding").and_then(|v| v.to_str().ok()).unwrap_or("").contains("gzip");
            if !wants_gzip {
                return next(req).await;
            }
            let resp = next(req).await;
            let (mut parts, body) = resp.into_parts();
            parts.headers.insert("content-encoding", HeaderValue::from_static("gzip"));
            parts.headers.remove("content-length");
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = enc.write_all(&body);
            let out = enc.finish().unwrap_or_default();
            Response::from_parts(parts, Bytes::from(out))
        })
    })
}

// ---------------------------------------------------------------------------------------
// IPC server and API registration
// ---------------------------------------------------------------------------------------

/// Go `ipcServer`.
pub struct IpcServer {
    endpoint: String,
    state: Mutex<Option<(Arc<crate::ipc::IpcListener>, Arc<Server>)>>,
    /// Quorum: whether the server supports multitenancy.
    is_multitenant: bool,
}

impl IpcServer {
    pub fn new(endpoint: &str) -> IpcServer {
        IpcServer { endpoint: endpoint.to_string(), state: Mutex::new(None), is_multitenant: false }
    }

    /// Quorum `withMultitenancy`.
    pub fn with_multitenancy(mut self, b: bool) -> IpcServer {
        self.is_multitenant = b;
        self
    }

    /// Go `start`.
    pub async fn start(&self, apis: &[Api]) -> Result<(), Error> {
        if self.state.lock().unwrap().is_some() {
            return Ok(()); // already running
        }
        let (listener, srv) = match start_ipc_endpoint(&self.endpoint, apis).await {
            Ok(v) => v,
            Err(e) => {
                log::warn!("IPC opening failed url={} error={}", self.endpoint, e);
                return Err(e);
            }
        };
        srv.enable_multitenancy(self.is_multitenant);
        log::info!("IPC endpoint opened url={} isMultitenant={}", self.endpoint, self.is_multitenant);
        *self.state.lock().unwrap() = Some((listener, srv));
        Ok(())
    }

    /// Go `stop`.
    pub fn stop(&self) -> Result<(), Error> {
        let st = self.state.lock().unwrap().take();
        match st {
            None => Ok(()), // not running
            Some((listener, srv)) => {
                listener.close();
                srv.stop();
                log::info!("IPC endpoint closed url={}", self.endpoint);
                Ok(())
            }
        }
    }
}

/// Go `checkModuleAvailability`: checks that all names given in modules are actually
/// available API services. The metadata module ("rpc") is always available.
pub fn check_module_availability(modules: &[String], apis: &[Api]) -> (Vec<String>, Vec<String>) {
    let mut available: Vec<String> = Vec::new();
    for api in apis {
        if !available.contains(&api.namespace) {
            available.push(api.namespace.clone());
        }
    }
    let bad = modules.iter().filter(|m| !available.contains(m) && m.as_str() != METADATA_API).cloned().collect();
    (bad, available)
}

/// Go `RegisterApisFromWhitelist`: checks the given modules' availability, generates a
/// whitelist based on the allowed modules, and registers all of the APIs exposed by the
/// services.
pub fn register_apis_from_whitelist(apis: &[Api], modules: &[String], srv: &Server, expose_all: bool) -> Result<(), Error> {
    let (bad, available) = check_module_availability(modules, apis);
    if !bad.is_empty() {
        log::error!("Unavailable modules in HTTP API list unavailable={:?} available={:?}", bad, available);
    }
    // Generate the whitelist based on the allowed modules
    let whitelist: BTreeSet<&String> = modules.iter().collect();
    // Register all the APIs exposed by the services
    for api in apis {
        if expose_all || whitelist.contains(&api.namespace) || (whitelist.is_empty() && api.public) {
            srv.register_name(&api.namespace, &api.service)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_path_cases() {
        assert!(check_path("/", ""));
        assert!(!check_path("/x", ""));
        assert!(check_path("/rpc", "/rpc"));
        assert!(check_path("/rpc/sub", "/rpc"));
        assert!(!check_path("/r", "/rpc"));
    }

    #[test]
    fn validate_prefix_cases() {
        assert!(validate_prefix("HTTP", "").is_ok());
        assert!(validate_prefix("HTTP", "/ok").is_ok());
        assert_eq!(
            validate_prefix("HTTP", "bad").unwrap_err().to_string(),
            "HTTP RPC path prefix \"bad\" does not contain leading \"/\""
        );
        assert_eq!(
            validate_prefix("WS", "/a?b").unwrap_err().to_string(),
            "WS RPC path prefix \"/a?b\" contains URL meta-characters"
        );
    }

    #[test]
    fn websocket_detection() {
        let mut h = HeaderMap::new();
        h.insert("upgrade", "WebSocket".parse().unwrap());
        h.insert("connection", "keep-alive, Upgrade".parse().unwrap());
        assert!(is_websocket(&h));
        h.insert("connection", "keep-alive".parse().unwrap());
        assert!(!is_websocket(&h));
    }

    #[test]
    fn cors_header_list() {
        assert_eq!(parse_header_list("content-type, X-requested-WITH"), vec!["Content-Type", "X-Requested-With"]);
        assert_eq!(parse_header_list(""), Vec::<String>::new());
    }

    #[test]
    fn host_splitting() {
        assert_eq!(split_host_port("localhost:8545").as_deref(), Some("localhost"));
        assert_eq!(split_host_port("[::1]:8545").as_deref(), Some("::1"));
        assert_eq!(split_host_port("localhost"), None);
        assert_eq!(split_host_port("[::1]"), None);
        assert_eq!(split_host_port("a:b:c"), None);
    }
}
