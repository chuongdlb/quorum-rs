//! Port of `rpc/http.go`: the HTTP client transport (`DialHTTP`, `httpConn`) and the HTTP
//! server entry point (`Server.ServeHTTP`, request validation).

use crate::codec::{Codec, StreamCodec};
use crate::context::{Context, HttpMeta};
use crate::error::{go_quote, Error, HttpError};
use crate::json::error_message;
use crate::security::{
    authenticate_http_request, resolve_psi_provider, HttpCredentialsProviderFunc, PsiProviderFunc, SecurityContext,
    HTTP_AUTHORIZATION_HEADER, HTTP_PRIVATE_STATE_IDENTIFIER_HEADER,
};
use crate::server::Server;
use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::http::header::{HeaderName, HeaderValue, ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::AsyncWrite;
use tokio_util::sync::CancellationToken;

/// Go `maxRequestContentLength`.
pub const MAX_REQUEST_CONTENT_LENGTH: usize = 1024 * 1024 * 5;
/// Go `contentType`.
pub const CONTENT_TYPE_JSON: &str = "application/json";

/// Go `acceptedContentTypes`.
/// <https://www.jsonrpc.org/historical/json-rpc-over-http.html#id13>
pub const ACCEPTED_CONTENT_TYPES: [&str; 3] = [CONTENT_TYPE_JSON, "application/json-rpc", "application/jsonrequest"];

/// Go `HTTPTimeouts`: the configuration params for the HTTP RPC server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HttpTimeouts {
    /// Maximum duration for reading the entire request, including the body.
    pub read_timeout: Duration,
    /// Maximum duration before timing out writes of the response.
    pub write_timeout: Duration,
    /// Maximum amount of time to wait for the next request when keep-alives are enabled.
    pub idle_timeout: Duration,
}

/// Go `DefaultHTTPTimeouts`.
pub const DEFAULT_HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    read_timeout: Duration::from_secs(30),
    write_timeout: Duration::from_secs(30),
    idle_timeout: Duration::from_secs(120),
};

type HttpsConnector = hyper_rustls::HttpsConnector<HttpConnector>;

/// The HTTP client used by `DialHTTP` (Go `http.Client`).
#[derive(Clone)]
pub struct HttpClient {
    client: hyper_util::client::legacy::Client<HttpsConnector, Full<Bytes>>,
}

impl HttpClient {
    /// A client that trusts the system root certificates (webpki roots if there are none).
    pub fn new() -> HttpClient {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        if roots.is_empty() {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("ring supports the default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        HttpClient::with_tls_config(cfg)
    }

    /// A client using the given TLS configuration (Go `http.Transport.TLSClientConfig`).
    pub fn with_tls_config(cfg: rustls::ClientConfig) -> HttpClient {
        let connector = HttpsConnectorBuilder::new().with_tls_config(cfg).https_or_http().enable_http1().build();
        HttpClient { client: hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build(connector) }
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        HttpClient::new()
    }
}

struct HttpConnState {
    headers: HeaderMap,
    credentials_provider: Option<HttpCredentialsProviderFunc>,
    psi_provider: Option<PsiProviderFunc>,
}

/// Go `httpConn`: the client side of an HTTP connection. It is treated specially by `Client`.
pub struct HttpConn {
    client: HttpClient,
    url: String,
    closed: CancellationToken,
    state: Mutex<HttpConnState>,
}

impl HttpConn {
    pub(crate) fn set_header(&self, key: &str, value: &str) {
        if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(key.as_bytes()), HeaderValue::from_str(value)) {
            self.state.lock().unwrap().headers.insert(k, v);
        }
    }

    pub(crate) fn set_credentials_provider(&self, f: HttpCredentialsProviderFunc) {
        self.state.lock().unwrap().credentials_provider = Some(f);
    }

    pub(crate) fn set_psi_provider(&self, f: PsiProviderFunc) {
        self.state.lock().unwrap().psi_provider = Some(f);
    }

    /// Go `doRequest`. It populates the Authorization and Quorum-PSI request headers from the
    /// providers (a provider error is logged and ignored) and returns the response body.
    pub(crate) async fn do_request(&self, ctx: &Context, body: Vec<u8>) -> Result<Vec<u8>, Error> {
        ctx.check().map_err(|e| url_error(&self.url, e))?;
        let (mut headers, cred, psi) = {
            let st = self.state.lock().unwrap();
            (st.headers.clone(), st.credentials_provider.clone(), st.psi_provider.clone())
        };
        if let Some(cred) = cred {
            match cred(ctx) {
                Err(e) => log::warn!("unable to obtain http credentials from provider err={}", e),
                Ok(token) => {
                    if let Ok(v) = HeaderValue::from_str(&token) {
                        headers.insert(HeaderName::from_static("authorization"), v);
                    }
                }
            }
        }
        if let Some(psi) = psi {
            match psi(ctx) {
                Err(e) => log::warn!("unable to obtain PSI from provider err={}", e),
                Ok(psi) => {
                    if let Ok(v) = HeaderValue::from_str(&psi.0) {
                        headers.insert(HeaderName::from_static("quorum-psi"), v);
                    }
                }
            }
        }
        let uri: hyper::Uri = self.url.parse().map_err(|e: hyper::http::uri::InvalidUri| {
            Error::Other(format!("parse {}: {}", go_quote(&self.url), e))
        })?;
        // net/http turns the userinfo of the URL into basic authentication when the request
        // has no Authorization header yet.
        if !headers.contains_key("authorization") {
            if let Some(userinfo) = userinfo_of(&self.url) {
                use base64::Engine;
                let b64 = base64::engine::general_purpose::STANDARD.encode(userinfo.as_bytes());
                if let Ok(v) = HeaderValue::from_str(&format!("Basic {}", b64)) {
                    headers.insert(HeaderName::from_static("authorization"), v);
                }
            }
        }
        let uri = strip_userinfo(&uri);
        let mut req = Request::builder().method(Method::POST).uri(uri).body(Full::new(Bytes::from(body))).map_err(|e| {
            Error::Other(format!("net/http: {}", e))
        })?;
        *req.headers_mut() = headers;

        let fut = self.client.client.request(req);
        let resp = tokio::select! {
            r = fut => r,
            _ = ctx.done() => {
                return Err(url_error(&self.url, ctx.err().map(Error::Context).unwrap_or(Error::Other("context canceled".into()))));
            }
        };
        let resp = resp.map_err(|e| Error::Other(format!("Post {}: {}", go_quote(&self.url), describe_client_error(&e, &self.url))))?;
        let status = resp.status();
        let read = async {
            resp.into_body().collect().await.map(|c| c.to_bytes())
        };
        let body = tokio::select! {
            b = read => b,
            _ = ctx.done() => {
                return Err(url_error(&self.url, ctx.err().map(Error::Context).unwrap_or(Error::Other("context canceled".into()))));
            }
        };
        let body = body.map_err(|e| Error::Io(e.to_string()))?;
        if !status.is_success() {
            return Err(Error::Http(HttpError {
                status_code: status.as_u16(),
                status: go_status(status),
                body: body.to_vec(),
            }));
        }
        Ok(body.to_vec())
    }
}

/// Go `resp.Status` (`"404 Not Found"`).
pub(crate) fn go_status(s: StatusCode) -> String {
    format!("{} {}", s.as_u16(), s.canonical_reason().unwrap_or(""))
        .trim_end()
        .to_string()
}

fn url_error(url: &str, e: Error) -> Error {
    Error::Other(format!("Post {}: {}", go_quote(url), e))
}

fn describe_client_error(e: &hyper_util::client::legacy::Error, url: &str) -> String {
    let mut src: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<io::Error>() {
            if io.kind() == io::ErrorKind::ConnectionRefused {
                let host = authority_of(url);
                return format!("dial tcp {}: connect: connection refused", host);
            }
        }
        src = s.source();
    }
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    msg
}

fn authority_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth);
    if auth.contains(':') && !auth.ends_with(']') {
        auth.to_string()
    } else {
        let default_port = if url.starts_with("https") || url.starts_with("wss") { 443 } else { 80 };
        format!("{}:{}", auth, default_port)
    }
}

fn userinfo_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let auth = rest.split(['/', '?', '#']).next()?;
    let (user, _) = auth.rsplit_once('@')?;
    Some(user.to_string())
}

fn strip_userinfo(uri: &hyper::Uri) -> hyper::Uri {
    match uri.authority() {
        Some(a) if a.as_str().contains('@') => {
            let host = a.as_str().rsplit_once('@').map(|(_, h)| h).unwrap_or(a.as_str());
            let mut parts = uri.clone().into_parts();
            parts.authority = host.parse().ok();
            hyper::Uri::from_parts(parts).unwrap_or_else(|_| uri.clone())
        }
        _ => uri.clone(),
    }
}

#[async_trait]
impl Codec for HttpConn {
    async fn read_batch(&self) -> Result<(Vec<crate::json::Message>, bool), Error> {
        self.closed.cancelled().await;
        Err(Error::Eof)
    }

    async fn write_json(&self, _ctx: &Context, _data: &[u8]) -> Result<(), Error> {
        panic!("writeJSON called on httpConn");
    }

    fn close(&self) {
        self.closed.cancel();
    }

    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        self.url.clone()
    }

    fn configure(&self, _sec_ctx: SecurityContext) {
        // Client doesn't need to implement this
    }

    fn resolve(&self) -> SecurityContext {
        // Client doesn't need to implement this
        SecurityContext::default()
    }

    fn is_http_conn(&self) -> bool {
        true
    }
}

/// Go `DialHTTPWithClient`: creates a new RPC client that connects to an RPC server over HTTP
/// using the provided HTTP client.
pub async fn dial_http_with_client(endpoint: &str, client: HttpClient) -> Result<crate::client::Client, Error> {
    // Sanity check URL so we don't end up with a client that will fail every request.
    crate::client::url_scheme(endpoint)?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static(CONTENT_TYPE_JSON));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE_JSON));
    let initctx = resolve_psi_provider(&Context::background(), endpoint);

    let hc = Arc::new(HttpConn {
        client,
        url: endpoint.to_string(),
        closed: CancellationToken::new(),
        state: Mutex::new(HttpConnState { headers, credentials_provider: None, psi_provider: None }),
    });
    let conn: Arc<dyn Codec> = hc.clone();
    // An HTTP client never loses its "connection", so it has nothing to reconnect.
    let c = crate::client::Client::init(
        conn,
        crate::subscription::random_id_generator(),
        Arc::new(Default::default()),
        None,
        Some(hc),
    );
    match initctx.psi_provider() {
        Some(p) => Ok(c.with_psi_provider(p)),
        None => Ok(c),
    }
}

/// Go `DialHTTP`: creates a new RPC client that connects to an RPC server over HTTP.
pub async fn dial_http(endpoint: &str) -> Result<crate::client::Client, Error> {
    dial_http_with_client(endpoint, HttpClient::new()).await
}

// ---------------------------------------------------------------------------------------
// Server side
// ---------------------------------------------------------------------------------------

/// A `Vec<u8>` shared between the codec writer and the HTTP response.
#[derive(Clone, Default)]
pub(crate) struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl AsyncWrite for SharedBuf {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The peer address of a request, attached by the transport (Go `r.RemoteAddr`).
#[derive(Debug, Clone)]
pub struct RemoteAddr(pub String);

/// Go `http.Error`.
pub fn http_error(status: StatusCode, msg: &str) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header("x-content-type-options", "nosniff")
        .body(Bytes::from(format!("{}\n", msg)))
        .expect("valid response")
}

/// The request's declared content length: -1 when unknown (chunked), like Go's
/// `r.ContentLength`.
pub(crate) fn content_length(headers: &HeaderMap) -> i64 {
    if headers.contains_key("transfer-encoding") {
        return -1;
    }
    match headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<i64>().ok()) {
        Some(n) => n,
        None => 0,
    }
}

/// Go `validateRequest`: a non-zero response code and error message if the request is
/// invalid.
pub fn validate_request(method: &Method, headers: &HeaderMap) -> Result<(), (u16, String)> {
    if method == Method::PUT || method == Method::DELETE {
        return Err((405, "method not allowed".to_string()));
    }
    let cl = content_length(headers);
    if cl > MAX_REQUEST_CONTENT_LENGTH as i64 {
        return Err((413, format!("content length too large ({}>{})", cl, MAX_REQUEST_CONTENT_LENGTH)));
    }
    // Allow OPTIONS (regardless of content-type)
    if method == Method::OPTIONS {
        return Ok(());
    }
    // Check content-type
    let ct = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if let Some(mt) = parse_media_type(ct) {
        if ACCEPTED_CONTENT_TYPES.contains(&mt.as_str()) {
            return Ok(());
        }
    }
    // Invalid content-type
    Err((415, format!("invalid content type, only {} is supported", CONTENT_TYPE_JSON)))
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|c| {
            c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
        })
}

/// Go `mime.ParseMediaType`, reduced to its error-or-not result and the lower-cased media
/// type. Returns `None` where Go returns an error.
pub(crate) fn parse_media_type(v: &str) -> Option<String> {
    let (base, rest) = match v.split_once(';') {
        Some((b, r)) => (b, Some(r)),
        None => (v, None),
    };
    let base = base.trim_matches(|c| c == ' ' || c == '\t').to_ascii_lowercase();
    // type "/" subtype, both tokens
    let (t, st) = match base.split_once('/') {
        Some(p) => p,
        None => {
            if base.is_empty() {
                return None;
            }
            // "no media type" case of Go: a bare token is accepted as the media type
            return if is_token(&base) && rest.is_none() { Some(base) } else { None };
        }
    };
    if !is_token(t) || !is_token(st) {
        return None;
    }
    // validate the parameters
    let mut rest = rest.unwrap_or("").trim_start_matches([' ', '\t']).to_string();
    let mut seen: Vec<String> = Vec::new();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        if !is_token(&key) || seen.contains(&key) {
            return None;
        }
        seen.push(key);
        let after = after.trim_start_matches([' ', '\t']);
        if let Some(q) = after.strip_prefix('"') {
            // quoted-string
            let mut end = None;
            let mut esc = false;
            for (i, c) in q.char_indices() {
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    end = Some(i);
                    break;
                }
            }
            let end = end?;
            rest = q[end + 1..].trim_start_matches([' ', '\t']).to_string();
        } else {
            let end = after.find(';').unwrap_or(after.len());
            let val = after[..end].trim_end_matches([' ', '\t']);
            if !is_token(val) {
                return None;
            }
            rest = after[end..].to_string();
        }
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix(';')?.trim_start_matches([' ', '\t']).to_string();
    }
    Some(base)
}

impl Server {
    /// Go `ServeHTTP`: serves JSON-RPC requests over HTTP. The request body must already be
    /// buffered (at most [`MAX_REQUEST_CONTENT_LENGTH`] bytes are used).
    pub async fn serve_http(&self, req: Request<Bytes>) -> Response<Bytes> {
        // Permit dumb empty requests for remote health-checks (AWS)
        if req.method() == Method::GET && content_length(req.headers()) == 0 && req.uri().query().unwrap_or("").is_empty() {
            return Response::builder().status(StatusCode::OK).body(Bytes::new()).expect("valid response");
        }
        if let Err((code, msg)) = validate_request(req.method(), req.headers()) {
            return http_error(StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), &msg);
        }
        let remote = req.extensions().get::<RemoteAddr>().map(|r| r.0.clone()).unwrap_or_default();
        let host = req
            .headers()
            .get("host")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .or_else(|| req.uri().authority().map(|a| a.to_string()))
            .unwrap_or_default();
        let user_agent = req.headers().get("user-agent").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).map(String::from);
        let origin = req.headers().get("origin").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).map(String::from);
        let meta = Arc::new(HttpMeta {
            remote: remote.clone(),
            scheme: format!("{:?}", req.version()),
            local: host,
            user_agent,
            origin,
        });

        // All checks passed, create a codec that reads directly from the request body until
        // EOF, writes the response, and orders the server to process a single request.
        let (parts, body) = req.into_parts();
        let limited = if body.len() > MAX_REQUEST_CONTENT_LENGTH { body.slice(..MAX_REQUEST_CONTENT_LENGTH) } else { body };
        let out = SharedBuf::default();
        let codec = Arc::new(StreamCodec::new(io::Cursor::new(limited.to_vec()), out.clone(), remote));
        self.authenticate_http_request(&parts.headers, parts.uri.query(), &*codec).await;
        self.serve_single_request(meta, codec.clone()).await;
        codec.close();

        let body = std::mem::take(&mut *out.0.lock().unwrap());
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, CONTENT_TYPE_JSON)
            .body(Bytes::from(body))
            .expect("valid response")
    }

    /// Quorum `authenticateHttpRequest`: authenticates the HTTP request and populates the
    /// security context of the codec for the subsequent authorization checks.
    pub(crate) async fn authenticate_http_request(&self, headers: &HeaderMap, query: Option<&str>, codec: &dyn Codec) {
        let sec = SecurityContext { is_multitenant: self.is_multitenant(), ..Default::default() };
        let manager = self.authentication_manager();
        let sec = authenticate_http_request(sec, headers, query, &*manager).await;
        codec.configure(sec);
    }
}

#[allow(dead_code)]
pub(crate) fn parse_error_response() -> Vec<u8> {
    error_message(&Error::invalid_message("parse error")).to_json()
}

#[allow(dead_code)]
const _: &str = HTTP_AUTHORIZATION_HEADER;
#[allow(dead_code)]
const _: &str = HTTP_PRIVATE_STATE_IDENTIFIER_HEADER;

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(ct: Option<&str>, cl: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(ct) = ct {
            h.insert(CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
        }
        if let Some(cl) = cl {
            h.insert(CONTENT_LENGTH, HeaderValue::from_str(cl).unwrap());
        }
        h
    }

    /// Port of Go `TestHTTPErrorResponseWithValidRequest`/`TestHTTPRespBodyUnlimited` helper
    /// expectations for `validateRequest`.
    #[test]
    fn validate_request_cases() {
        assert_eq!(validate_request(&Method::PUT, &headers(None, None)), Err((405, "method not allowed".into())));
        assert_eq!(validate_request(&Method::DELETE, &headers(None, None)), Err((405, "method not allowed".into())));
        assert_eq!(
            validate_request(&Method::POST, &headers(Some("application/json"), Some("5242881"))),
            Err((413, "content length too large (5242881>5242880)".into()))
        );
        assert_eq!(validate_request(&Method::OPTIONS, &headers(None, None)), Ok(()));
        for ct in ["application/json", "application/json-rpc", "application/jsonrequest", "Application/JSON; charset=utf-8"] {
            assert_eq!(validate_request(&Method::POST, &headers(Some(ct), None)), Ok(()), "{ct}");
        }
        for ct in ["", "text/plain", "application/json; charset", "application/json;;"] {
            let want = Err((415, "invalid content type, only application/json is supported".to_string()));
            assert_eq!(validate_request(&Method::POST, &headers(Some(ct), None)), want, "{ct:?}");
        }
    }

    #[test]
    fn go_status_text() {
        assert_eq!(go_status(StatusCode::NOT_FOUND), "404 Not Found");
        assert_eq!(go_status(StatusCode::IM_A_TEAPOT), "418 I'm a teapot");
    }

    #[test]
    fn authority_defaults() {
        assert_eq!(authority_of("http://127.0.0.1:1"), "127.0.0.1:1");
        assert_eq!(authority_of("http://localhost/x"), "localhost:80");
        assert_eq!(authority_of("https://u:p@h/x"), "h:443");
    }
}
