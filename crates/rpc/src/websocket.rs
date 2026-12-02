//! Port of `rpc/websocket.go`: the WebSocket server handler (origin checks, gorilla upgrade
//! semantics, ping loop, 15MB message limit) and the WebSocket client dialer including the
//! Quorum TLS and credential/PSI provider additions.

use crate::client::{Client, ReconnectFn};
use crate::codec::Codec;
use crate::context::Context;
use crate::error::{go_quote, Error};
use crate::http::{go_status, http_error, RemoteAddr};
use crate::json::{first_value, parse_message, Message};
use crate::security::{
    resolve_psi_provider, SecurityContext, HTTP_AUTHORIZATION_HEADER, HTTP_PRIVATE_STATE_IDENTIFIER_HEADER,
};
use crate::server::Server;
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use hyper::http::header::{CONNECTION, UPGRADE};
use hyper::http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::{Message as WsMessage, Role, WebSocketConfig};
use tokio_tungstenite::WebSocketStream;
use tokio_util::sync::CancellationToken;

pub const WS_READ_BUFFER: usize = 1024;
pub const WS_WRITE_BUFFER: usize = 1024;
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(60);
pub const WS_PING_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const WS_MESSAGE_SIZE_LIMIT: usize = 15 * 1024 * 1024;

trait AsyncIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncIo for T {}
type BoxedIo = Box<dyn AsyncIo>;

/// A handler of buffered HTTP requests, as composed by the HTTP stack.
pub type HttpHandler = Arc<dyn Fn(Request<Bytes>) -> BoxFuture<'static, Response<Bytes>> + Send + Sync>;

// ---------------------------------------------------------------------------------------
// Origin validation
// ---------------------------------------------------------------------------------------

/// Go `wsHandshakeValidator`: verifies the origin during the upgrade. When "*" is specified
/// all connections are accepted.
pub fn ws_handshake_validator(allowed_origins: &[String]) -> impl Fn(&HeaderMap) -> bool + Send + Sync + 'static {
    let mut origins: Vec<String> = Vec::new();
    let mut allow_all = false;
    for origin in allowed_origins {
        if origin == "*" {
            allow_all = true;
        }
        if !origin.is_empty() && !origins.contains(origin) {
            origins.push(origin.clone());
        }
    }
    // allow localhost if no allowedOrigins are specified.
    if origins.is_empty() {
        origins.push("http://localhost".to_string());
        origins.push("https://localhost".to_string());
        if let Some(h) = hostname() {
            origins.push(format!("http://{}", h));
            origins.push(format!("https://{}", h));
        }
    }
    log::debug!("Allowed origin(s) for WS RPC interface {:?}", origins);

    move |headers: &HeaderMap| {
        // Skip origin verification if no Origin header is present. The origin check is
        // supposed to protect against browser based attacks. Browsers always set Origin.
        // Non-browser software can put anything in origin and checking it doesn't provide
        // additional security.
        let origin = match headers.get("origin") {
            None => return true,
            Some(o) => o.to_str().unwrap_or("").to_ascii_lowercase(),
        };
        // Verify origin against whitelist.
        if allow_all || origin_is_allowed(&origins, &origin) {
            return true;
        }
        log::warn!("Rejected WebSocket connection origin={}", origin);
        false
    }
}

fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for `buf.len()` bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// Go `originIsAllowed`.
pub fn origin_is_allowed(allowed_origins: &[String], browser_origin: &str) -> bool {
    allowed_origins.iter().any(|o| rule_allows_origin(o, browser_origin))
}

/// Go `ruleAllowsOrigin`.
pub fn rule_allows_origin(allowed_origin: &str, browser_origin: &str) -> bool {
    let (a_scheme, a_host, a_port) = match parse_origin_url(allowed_origin) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("Error parsing allowed origin specification spec={} error={}", allowed_origin, e);
            return false;
        }
    };
    let (b_scheme, b_host, b_port) = match parse_origin_url(browser_origin) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("Error parsing browser 'Origin' field Origin={} error={}", browser_origin, e);
            return false;
        }
    };
    if !a_scheme.is_empty() && a_scheme != b_scheme {
        return false;
    }
    if !a_host.is_empty() && a_host != b_host {
        return false;
    }
    if !a_port.is_empty() && a_port != b_port {
        return false;
    }
    true
}

/// Go `parseOriginURL` (scheme, hostname, port), reproducing `url.Parse`'s behavior for the
/// shapes that matter here.
pub fn parse_origin_url(origin: &str) -> Result<(String, String, String), String> {
    let lower = origin.to_lowercase();
    if lower.bytes().any(|c| c < 0x20 || c == 0x7f) {
        return Err(format!("parse {}: net/url: invalid control character in URL", go_quote(&lower)));
    }
    // getScheme
    let mut scheme = String::new();
    let mut rest = lower.as_str();
    for (i, c) in lower.char_indices() {
        match c {
            'a'..='z' | 'A'..='Z' => {}
            '0'..='9' | '+' | '-' | '.' => {
                if i == 0 {
                    break;
                }
            }
            ':' => {
                if i == 0 {
                    return Err(format!("parse {}: missing protocol scheme", go_quote(&lower)));
                }
                scheme = lower[..i].to_string();
                rest = &lower[i + 1..];
                break;
            }
            _ => break,
        }
    }
    if origin.contains("://") {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let hostport = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
        let (host, port) = split_host_port(hostport).map_err(|e| format!("parse {}: {}", go_quote(&lower), e))?;
        return Ok((scheme, host, port));
    }
    if scheme.is_empty() {
        // no scheme: the first path segment must not contain a colon
        let seg = lower.split('/').next().unwrap_or("");
        if seg.contains(':') {
            return Err(format!("parse {}: first path segment in URL cannot contain colon", go_quote(&lower)));
        }
        return Ok((String::new(), origin.to_string(), String::new()));
    }
    // "host:port" parses as scheme=host, opaque=port
    let opaque = if rest.starts_with('/') { "" } else { rest.split(['?', '#']).next().unwrap_or("") };
    Ok((String::new(), scheme, opaque.to_string()))
}

fn split_host_port(hostport: &str) -> Result<(String, String), String> {
    if let Some(inner) = hostport.strip_prefix('[') {
        let end = inner.find(']').ok_or_else(|| "missing ']' in host".to_string())?;
        let host = &inner[..end];
        let after = &inner[end + 1..];
        return match after {
            "" => Ok((host.to_string(), String::new())),
            _ => match after.strip_prefix(':') {
                Some(p) if p.bytes().all(|c| c.is_ascii_digit()) => Ok((host.to_string(), p.to_string())),
                _ => Err(format!("invalid port {} after host", go_quote(after))),
            },
        };
    }
    match hostport.rfind(':') {
        None => Ok((hostport.to_string(), String::new())),
        Some(i) => {
            let (h, p) = (&hostport[..i], &hostport[i + 1..]);
            if !p.bytes().all(|c| c.is_ascii_digit()) {
                return Err(format!("invalid port {} after host", go_quote(&hostport[i..])));
            }
            Ok((h.to_string(), p.to_string()))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------------------

/// gorilla `tokenListContainsValue`.
fn token_list_contains_value(headers: &HeaderMap, name: &str, value: &str) -> bool {
    headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).any(|v| {
        v.split(',').any(|t| t.trim().eq_ignore_ascii_case(value))
    })
}

fn upgrade_error(status: StatusCode) -> Response<Bytes> {
    let mut r = http_error(status, status.canonical_reason().unwrap_or(""));
    r.headers_mut().insert("sec-websocket-version", "13".parse().expect("static header"));
    r
}

impl Server {
    /// Go `WebsocketHandler`: returns a handler that serves JSON-RPC to WebSocket
    /// connections. `allowed_origins` is a list of allowed origin URLs; "*" allows any.
    pub fn websocket_handler(self: &Arc<Self>, allowed_origins: &[String]) -> HttpHandler {
        let check_origin = Arc::new(ws_handshake_validator(allowed_origins));
        let server = self.clone();
        Arc::new(move |req: Request<Bytes>| {
            let server = server.clone();
            let check_origin = check_origin.clone();
            Box::pin(async move { upgrade(server, check_origin, req) })
        })
    }
}

/// gorilla `Upgrader.Upgrade` followed by the Quorum authentication and `ServeCodec`.
fn upgrade(
    server: Arc<Server>,
    check_origin: Arc<impl Fn(&HeaderMap) -> bool + Send + Sync + 'static>,
    mut req: Request<Bytes>,
) -> Response<Bytes> {
    let headers = req.headers().clone();
    if !token_list_contains_value(&headers, "connection", "upgrade") {
        log::debug!("WebSocket upgrade failed err=websocket: the client is not using the websocket protocol: 'upgrade' token not found in 'Connection' header");
        return upgrade_error(StatusCode::BAD_REQUEST);
    }
    if !token_list_contains_value(&headers, "upgrade", "websocket") {
        log::debug!("WebSocket upgrade failed err=websocket: the client is not using the websocket protocol: 'websocket' token not found in 'Upgrade' header");
        return upgrade_error(StatusCode::BAD_REQUEST);
    }
    if req.method() != Method::GET {
        return upgrade_error(StatusCode::METHOD_NOT_ALLOWED);
    }
    if !token_list_contains_value(&headers, "sec-websocket-version", "13") {
        return upgrade_error(StatusCode::BAD_REQUEST);
    }
    if !check_origin(&headers) {
        return upgrade_error(StatusCode::FORBIDDEN);
    }
    let key = headers.get("sec-websocket-key").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if key.is_empty() {
        return upgrade_error(StatusCode::BAD_REQUEST);
    }
    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
    let remote = req.extensions().get::<RemoteAddr>().map(|r| r.0.clone()).unwrap_or_default();
    let query = req.uri().query().map(String::from);
    let on_upgrade = hyper::upgrade::on(&mut req);

    tokio::spawn(async move {
        let upgraded = match on_upgrade.await {
            Ok(u) => u,
            Err(e) => {
                log::debug!("WebSocket upgrade failed err={}", e);
                return;
            }
        };
        let io: BoxedIo = Box::new(TokioIo::new(upgraded));
        let cfg = WebSocketConfig::default().max_message_size(Some(WS_MESSAGE_SIZE_LIMIT)).max_frame_size(Some(WS_MESSAGE_SIZE_LIMIT));
        let ws = WebSocketStream::from_raw_socket(io, Role::Server, Some(cfg)).await;
        let codec = Arc::new(WsCodec::new(ws, remote));
        server.authenticate_http_request(&headers, query.as_deref(), &*codec).await;
        server.serve_codec(codec).await;
    });

    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(UPGRADE, "websocket")
        .header(CONNECTION, "Upgrade")
        .header("sec-websocket-accept", accept)
        .body(Bytes::new())
        .expect("valid response")
}

// ---------------------------------------------------------------------------------------
// Codec
// ---------------------------------------------------------------------------------------

struct WriteReq {
    data: Vec<u8>,
    deadline: Instant,
    reply: oneshot::Sender<Result<(), Error>>,
}

/// Go `websocketCodec`: a JSON codec exchanging one JSON document per text message, with a
/// ping loop that keeps idle connections alive. The connection is owned by one actor task
/// that multiplexes reads, writes and pings.
pub struct WsCodec {
    remote: String,
    read_rx: AsyncMutex<mpsc::Receiver<Result<Vec<u8>, Error>>>,
    write_tx: mpsc::Sender<WriteReq>,
    closed: CancellationToken,
    sec_ctx: Mutex<SecurityContext>,
}

impl WsCodec {
    fn new(ws: WebSocketStream<BoxedIo>, remote: String) -> WsCodec {
        let (read_tx, read_rx) = mpsc::channel(1);
        let (write_tx, write_rx) = mpsc::channel(1);
        let closed = CancellationToken::new();
        tokio::spawn(actor(ws, read_tx, write_rx, closed.clone()));
        WsCodec { remote, read_rx: AsyncMutex::new(read_rx), write_tx, closed, sec_ctx: Mutex::new(SecurityContext::default()) }
    }
}

fn map_ws_error(e: tokio_tungstenite::tungstenite::Error) -> Error {
    use tokio_tungstenite::tungstenite::error::{CapacityError, Error as E};
    match e {
        E::Capacity(CapacityError::MessageTooLong { .. }) => Error::Io("websocket: read limit exceeded".to_string()),
        E::ConnectionClosed | E::AlreadyClosed => Error::Io("websocket: close 1006 (abnormal closure): unexpected EOF".to_string()),
        E::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            Error::Io("websocket: close 1006 (abnormal closure): unexpected EOF".to_string())
        }
        E::Io(io) => Error::Io(io.to_string()),
        other => Error::Io(format!("websocket: {}", other)),
    }
}

async fn actor(
    mut ws: WebSocketStream<BoxedIo>,
    read_tx: mpsc::Sender<Result<Vec<u8>, Error>>,
    mut write_rx: mpsc::Receiver<WriteReq>,
    closed: CancellationToken,
) {
    let ping = tokio::time::sleep(WS_PING_INTERVAL);
    tokio::pin!(ping);
    loop {
        tokio::select! {
            biased;
            _ = closed.cancelled() => break,
            req = write_rx.recv() => {
                let req = match req { Some(r) => r, None => break };
                let text = String::from_utf8(req.data).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                let res = match tokio::time::timeout_at(req.deadline, ws.send(WsMessage::text(text))).await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(map_ws_error(e)),
                    Err(_) => Err(Error::Io("i/o timeout".to_string())),
                };
                if res.is_ok() {
                    // Delay the next idle ping.
                    ping.as_mut().reset(Instant::now() + WS_PING_INTERVAL);
                }
                let _ = req.reply.send(res);
            }
            _ = &mut ping => {
                let _ = tokio::time::timeout(WS_PING_WRITE_TIMEOUT, ws.send(WsMessage::Ping(Bytes::new()))).await;
                ping.as_mut().reset(Instant::now() + WS_PING_INTERVAL);
            }
            msg = ws.next() => {
                let item = match msg {
                    Some(Ok(WsMessage::Text(t))) => Ok(t.as_bytes().to_vec()),
                    Some(Ok(WsMessage::Binary(b))) => Ok(b.to_vec()),
                    Some(Ok(WsMessage::Close(frame))) => {
                        let (code, reason) = frame.map(|f| (u16::from(f.code), f.reason.to_string())).unwrap_or((1005, String::new()));
                        let mut text = format!("websocket: close {} ({})", code, close_text(code));
                        if !reason.is_empty() {
                            text.push_str(": ");
                            text.push_str(&reason);
                        }
                        let _ = read_tx.send(Err(Error::Io(text))).await;
                        break;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        let _ = read_tx.send(Err(map_ws_error(e))).await;
                        break;
                    }
                    None => {
                        let _ = read_tx.send(Err(map_ws_error(tokio_tungstenite::tungstenite::Error::ConnectionClosed))).await;
                        break;
                    }
                };
                tokio::select! {
                    r = read_tx.send(item) => if r.is_err() { break },
                    _ = closed.cancelled() => break,
                }
            }
        }
    }
    closed.cancel();
}

fn close_text(code: u16) -> &'static str {
    match code {
        1000 => "normal",
        1001 => "going away",
        1002 => "protocol error",
        1003 => "unsupported data",
        1005 => "no status",
        1006 => "abnormal closure",
        1007 => "invalid payload data",
        1008 => "policy violation",
        1009 => "message too big",
        1010 => "mandatory extension missing",
        1011 => "internal server error",
        1015 => "TLS handshake error",
        _ => "",
    }
}

#[async_trait]
impl Codec for WsCodec {
    async fn read_batch(&self) -> Result<(Vec<Message>, bool), Error> {
        let mut rx = self.read_rx.lock().await;
        let msg = tokio::select! {
            m = rx.recv() => m,
            _ = self.closed.cancelled() => return Err(Error::Io("use of closed network connection".to_string())),
        };
        let data = match msg {
            Some(Ok(d)) => d,
            Some(Err(e)) => return Err(e),
            None => return Err(Error::Io("use of closed network connection".to_string())),
        };
        // gorilla ReadJSON: the first JSON value of the message; io.EOF becomes
        // io.ErrUnexpectedEOF.
        let raw = match first_value(&data) {
            Ok(r) => r,
            Err(Error::Eof) => return Err(Error::UnexpectedEof),
            Err(e) => return Err(e),
        };
        Ok(parse_message(raw))
    }

    async fn write_json(&self, ctx: &Context, data: &[u8]) -> Result<(), Error> {
        let mut out = Vec::with_capacity(data.len() + 1);
        out.extend_from_slice(data);
        out.push(b'\n');
        let deadline = ctx.deadline().unwrap_or_else(|| Instant::now() + crate::codec::DEFAULT_WRITE_TIMEOUT);
        let (tx, rx) = oneshot::channel();
        let req = WriteReq { data: out, deadline, reply: tx };
        tokio::select! {
            r = self.write_tx.send(req) => if r.is_err() {
                return Err(Error::Io("use of closed network connection".to_string()));
            },
            _ = self.closed.cancelled() => return Err(Error::Io("use of closed network connection".to_string())),
        }
        tokio::select! {
            r = rx => r.unwrap_or_else(|_| Err(Error::Io("use of closed network connection".to_string()))),
            _ = self.closed.cancelled() => Err(Error::Io("use of closed network connection".to_string())),
        }
    }

    fn close(&self) {
        self.closed.cancel();
    }

    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }

    fn configure(&self, sec_ctx: SecurityContext) {
        *self.sec_ctx.lock().unwrap() = sec_ctx;
    }

    fn resolve(&self) -> SecurityContext {
        self.sec_ctx.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------------------

/// Go `DialWebsocket`: creates a new RPC client that communicates with a JSON-RPC server
/// that is listening on the given endpoint. The context is used for the initial connection
/// establishment only.
pub async fn dial_websocket(ctx: &Context, endpoint: &str, origin: &str) -> Result<Client, Error> {
    dial_websocket_with_custom_tls(ctx, endpoint, origin, None).await
}

/// Quorum `DialWebsocketWithCustomTLS`: like [`dial_websocket`] with a custom TLS client
/// configuration (the default trusts the system roots).
pub async fn dial_websocket_with_custom_tls(
    ctx: &Context,
    endpoint: &str,
    origin: &str,
    tls_config: Option<Arc<rustls::ClientConfig>>,
) -> Result<Client, Error> {
    let (endpoint, header) = ws_client_headers(endpoint, origin)?;
    let ctx = resolve_psi_provider(ctx, &endpoint);

    let cred_provider = ctx.credentials_provider();
    let psi_provider = ctx.psi_provider();
    let header = Arc::new(Mutex::new(header));
    let connect: ReconnectFn = Arc::new(move |ctx: Context| {
        let (endpoint, header, tls) = (endpoint.clone(), header.clone(), tls_config.clone());
        let (cred, psi) = (cred_provider.clone(), psi_provider.clone());
        Box::pin(async move {
            if let Some(cred) = cred {
                match cred(&ctx) {
                    Err(e) => log::warn!("unable to obtain credentials from provider err={}", e),
                    Ok(token) => set_header(&header, HTTP_AUTHORIZATION_HEADER, &token),
                }
            }
            if let Some(psi) = psi {
                match psi(&ctx) {
                    Err(e) => log::warn!("unable to obtain PSI from provider err={}", e),
                    Ok(psi) => set_header(&header, HTTP_PRIVATE_STATE_IDENTIFIER_HEADER, &psi.0),
                }
            }
            let headers = header.lock().unwrap().clone();
            let ws = dial_ws(&ctx, &endpoint, &headers, tls).await?;
            Ok(Arc::new(WsCodec::new(ws.0, ws.1)) as Arc<dyn Codec>)
        })
    });
    Client::new_client(&ctx, connect).await
}

fn set_header(h: &Mutex<Vec<(String, String)>>, k: &str, v: &str) {
    let mut h = h.lock().unwrap();
    h.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
    h.push((k.to_string(), v.to_string()));
}

/// Go `wsClientHeaders`: the endpoint without user info and the request headers (an Origin
/// if given, basic authentication from the user info).
pub fn ws_client_headers(endpoint: &str, origin: &str) -> Result<(String, Vec<(String, String)>), Error> {
    crate::client::url_scheme(endpoint)?;
    let mut header = Vec::new();
    if !origin.is_empty() {
        header.push(("origin".to_string(), origin.to_string()));
    }
    let mut endpoint = endpoint.to_string();
    if let Some((scheme, rest)) = endpoint.split_once("://") {
        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if let Some((user, host)) = authority.rsplit_once('@') {
            use base64::Engine;
            // url.Userinfo.String(): escaped user[:password]
            let b64 = base64::engine::general_purpose::STANDARD.encode(user.as_bytes());
            header.push((HTTP_AUTHORIZATION_HEADER.to_string(), format!("Basic {}", b64)));
            endpoint = format!("{}://{}{}", scheme, host, &rest[auth_end..]);
        }
    }
    Ok((endpoint, header))
}

fn handshake_error(err: impl Into<String>, status: impl Into<String>) -> Error {
    Error::WsHandshake { err: err.into(), status: status.into() }
}

async fn dial_ws(
    ctx: &Context,
    endpoint: &str,
    extra: &[(String, String)],
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<(WebSocketStream<BoxedIo>, String), Error> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Error as WsErr;

    let (scheme, rest) = endpoint.split_once("://").ok_or_else(|| handshake_error("malformed ws or wss URL", ""))?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "ws" => false,
        "wss" => true,
        _ => return Err(handshake_error("malformed ws or wss URL", "")),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = {
        let (h, p) = match authority.rfind(':') {
            Some(i) if !authority.ends_with(']') => (&authority[..i], authority[i + 1..].to_string()),
            _ => (authority, String::new()),
        };
        let h = h.trim_start_matches('[').trim_end_matches(']').to_string();
        (h, if p.is_empty() { if secure { "443".to_string() } else { "80".to_string() } } else { p })
    };
    let addr = if host.contains(':') { format!("[{}]:{}", host, port) } else { format!("{}:{}", host, port) };

    let tcp = tokio::select! {
        r = tokio::net::TcpStream::connect(addr.clone()) => r,
        _ = ctx.done() => {
            return Err(handshake_error(format!("dial tcp {}: operation was canceled", addr), ""));
        }
    };
    let tcp = tcp.map_err(|e| handshake_error(format!("dial tcp {}: connect: {}", addr, crate::ipc::go_errno_text(&e)), ""))?;
    let peer = tcp.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let io: BoxedIo = if secure {
        let cfg = match tls {
            Some(c) => c,
            None => Arc::new(default_tls_config()),
        };
        let name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| handshake_error(format!("tls: {}", e), ""))?;
        let connector = tokio_rustls::TlsConnector::from(cfg);
        let tls_stream = connector.connect(name, tcp).await.map_err(|e| handshake_error(format!("tls: {}", e), ""))?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    // Go sends "GET /?query" for an endpoint without path; the http crate would send "?query".
    let endpoint_norm = match endpoint.find("://") {
        Some(i) => {
            let rest = &endpoint[i + 3..];
            match rest.find(['/', '?', '#']) {
                Some(j) if rest.as_bytes()[j] != b'/' => format!("{}{}/{}", &endpoint[..i + 3], &rest[..j], &rest[j..]),
                _ => endpoint.to_string(),
            }
        }
        None => endpoint.to_string(),
    };
    let mut request = endpoint_norm.as_str().into_client_request().map_err(|e| handshake_error(e.to_string(), ""))?;
    for (k, v) in extra {
        let name = hyper::http::header::HeaderName::from_bytes(k.as_bytes()).map_err(|e| handshake_error(e.to_string(), ""))?;
        let val = hyper::http::header::HeaderValue::from_str(v).map_err(|e| handshake_error(e.to_string(), ""))?;
        request.headers_mut().insert(name, val);
    }
    let cfg = WebSocketConfig::default().max_message_size(Some(WS_MESSAGE_SIZE_LIMIT)).max_frame_size(Some(WS_MESSAGE_SIZE_LIMIT));
    let hs = tokio_tungstenite::client_async_with_config(request, io, Some(cfg));
    let res = tokio::select! {
        r = hs => r,
        _ = ctx.done() => return Err(handshake_error("context canceled", "")),
    };
    match res {
        Ok((ws, _resp)) => Ok((ws, peer)),
        Err(WsErr::Http(resp)) => Err(handshake_error("websocket: bad handshake", go_status(resp.status()))),
        Err(e) => Err(handshake_error(format!("websocket: {}", e), "")),
    }
}

fn default_tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of Go `TestWebsocketOriginCheck`'s allow rules via `ruleAllowsOrigin`.
    #[test]
    fn origin_rules() {
        assert!(rule_allows_origin("http://localhost", "http://localhost"));
        assert!(rule_allows_origin("localhost", "http://localhost:8545"));
        assert!(!rule_allows_origin("https://localhost", "http://localhost"));
        assert!(rule_allows_origin("http://localhost:8545", "http://localhost:8545"));
        assert!(!rule_allows_origin("http://localhost:8545", "http://localhost:8546"));
        assert!(rule_allows_origin("localhost:8545", "http://localhost:8545"));
        assert!(!rule_allows_origin("example.com", "http://localhost"));
    }

    #[test]
    fn client_headers_strip_userinfo() {
        let (ep, h) = ws_client_headers("ws://user:pass@127.0.0.1:8546/x?y=1", "http://o").unwrap();
        assert_eq!(ep, "ws://127.0.0.1:8546/x?y=1");
        assert!(h.contains(&("origin".to_string(), "http://o".to_string())));
        assert!(h.contains(&("Authorization".to_string(), "Basic dXNlcjpwYXNz".to_string())));
    }

    #[test]
    fn upgrade_token_matching() {
        let mut h = HeaderMap::new();
        h.insert("connection", "keep-alive, Upgrade".parse().unwrap());
        assert!(token_list_contains_value(&h, "connection", "upgrade"));
        assert!(!token_list_contains_value(&h, "upgrade", "websocket"));
    }
}
