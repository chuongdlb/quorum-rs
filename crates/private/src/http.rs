//! A small blocking HTTP/1.1 client with the transports Go's `common/http.CreateClient` builds:
//! TCP, TCP+TLS (from `quorum_common::http::Config`) and unix domain sockets (the `httpunix`
//! transport of Go).

use quorum_common::http::{self as cfgmod, Config};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A response: status, header fields (names as sent by the server) and the complete body.
#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// Go's `fmt.Sprintf("%+v", res)` of a `*http.Response`. The two pointer fields (`Body`,
    /// `Request`) print their addresses in Go; they are rendered as a fixed placeholder address.
    pub fn go_plus_v(&self) -> String {
        let mut keys: Vec<String> = self.headers.iter().map(|(k, _)| k.clone()).collect();
        keys.sort();
        keys.dedup();
        let header = keys.iter().map(|k| format!("{}:[{}]", k, self.header_values(k).join(" "))).collect::<Vec<_>>().join(" ");
        let chunked = self.header_values("Transfer-Encoding").iter().any(|v| v.eq_ignore_ascii_case("chunked"));
        let content_length: i64 = if chunked { -1 } else { self.header_values("Content-Length").first().and_then(|v| v.trim().parse().ok()).unwrap_or(-1) };
        let close = self.header_values("Connection").iter().any(|v| v.eq_ignore_ascii_case("close"));
        format!(
            "&{{Status:{} {} StatusCode:{} Proto:HTTP/1.1 ProtoMajor:1 ProtoMinor:1 Header:map[{}] Body:0xc000000000 ContentLength:{} TransferEncoding:[{}] Close:{} Uncompressed:false Trailer:map[] Request:0xc000000000 TLS:<nil>}}",
            self.status,
            self.reason,
            self.status,
            header,
            content_length,
            if chunked { "chunked" } else { "" },
            close
        )
    }

    /// Go `res.Header["Name"]`: the values of the (canonicalised) header name.
    pub fn header_values(&self, name: &str) -> Vec<String> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).collect()
    }
}

/// A request to send.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub method: String,
    /// the full URL (`http://host:port/path`, `https://...` or `http+unix://c/path`)
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

enum Kind {
    Unix { path: String, dial_timeout: Option<Duration>, header_timeout: Option<Duration> },
    Tcp { timeout: Option<Duration>, tls: Option<Arc<rustls::ClientConfig>>, tls_error: Option<Arc<Mutex<Option<String>>>> },
}

/// Go `engine.Client`: the transport and the base URL requests are made against.
pub struct Client {
    kind: Kind,
    pub base_url: String,
}

/// Test support: a unix endpoint served over already-connected AF_UNIX socketpairs. A sandbox
/// can deny `socket(AF_UNIX)`/`bind` while still allowing `socketpair`; the test servers
/// register their path here and every dial gets a fresh connected stream.
type UnixPairFactory = Arc<dyn Fn() -> std::io::Result<UnixStream> + Send + Sync>;

fn unix_pair_factories() -> &'static Mutex<std::collections::HashMap<String, UnixPairFactory>> {
    static FACTORIES: std::sync::OnceLock<Mutex<std::collections::HashMap<String, UnixPairFactory>>> = std::sync::OnceLock::new();
    FACTORIES.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Registers `factory` as the connector for `path` (used by [`crate::testutil::MockServer`]).
pub(crate) fn register_unix_pair(path: &str, factory: UnixPairFactory) {
    unix_pair_factories().lock().unwrap().insert(path.to_string(), factory);
}

/// Removes the connector registered for `path`, if any.
pub(crate) fn unregister_unix_pair(path: &str) {
    unix_pair_factories().lock().unwrap().remove(path);
}

fn secs(n: u64) -> Option<Duration> {
    if n == 0 {
        None
    } else {
        Some(Duration::from_secs(n))
    }
}

impl Client {
    /// A plain HTTP client against `base_url` (Go `&engine.Client{HttpClient: &http.Client{}, BaseURL: url}`).
    pub fn with_base_url(base_url: &str) -> Client {
        Client { kind: Kind::Tcp { timeout: None, tls: None, tls_error: None }, base_url: base_url.to_string() }
    }

    /// A client that talks to the unix domain socket at `path` (Go `httpunix` transport, no timeouts).
    pub fn with_unix_socket(path: &str) -> Client {
        Client { kind: Kind::Unix { path: path.to_string(), dial_timeout: None, header_timeout: None }, base_url: "http+unix://c".into() }
    }

    /// Go `FullPath`.
    pub fn full_path(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Go `Client.Get`.
    pub fn get(&self, path: &str) -> Result<Response, String> {
        self.get_url(path)
    }

    fn get_url(&self, path: &str) -> Result<Response, String> {
        let req = Request { method: "GET".into(), url: self.full_path(path), ..Default::default() };
        self.do_request(&req).map_err(|e| format!("unable to submit request (method:{},path:{}). Cause: {}", "GET", path, e))
    }

    /// Go `http.Client.Do`. Errors are formatted like Go's `*url.Error`.
    pub fn do_request(&self, req: &Request) -> Result<Response, String> {
        let url_err = |cause: String| format!("{} \"{}\": {}", go_method(&req.method), req.url, cause);
        let (scheme, host_port, path) = split_url(&req.url).map_err(|e| url_err(e))?;
        let deadline = match &self.kind {
            Kind::Tcp { timeout: Some(t), .. } => Some(Instant::now() + *t),
            _ => None,
        };
        match (&self.kind, scheme.as_str()) {
            (Kind::Unix { path: sock, dial_timeout, header_timeout }, "http+unix") => {
                let stream = dial_unix(sock, *dial_timeout).map_err(|e| url_err(e))?;
                let mut conn = Conn::Unix(stream);
                exchange(&mut conn, req, &host_port, &path, deadline, *header_timeout).map_err(url_err)
            }
            (Kind::Tcp { tls, tls_error, .. }, "http") | (Kind::Tcp { tls, tls_error, .. }, "https") => {
                let addr = if host_port.contains(':') && !host_port.starts_with('[') || host_port.starts_with('[') && host_port.contains("]:") {
                    host_port.clone()
                } else if scheme == "https" {
                    format!("{}:443", host_port)
                } else {
                    format!("{}:80", host_port)
                };
                let tcp = dial_tcp(&addr, deadline).map_err(|e| url_err(e))?;
                let mut conn = if scheme == "https" {
                    let cfg = tls.clone().ok_or_else(|| url_err("tls: no client configuration (TlsMode is off)".into()))?;
                    let host = host_port.rsplit_once(':').map(|(h, _)| h).unwrap_or(&host_port).trim_matches(|c| c == '[' || c == ']').to_string();
                    let name = rustls_pki_types::ServerName::try_from(host.clone()).map_err(|e| url_err(format!("tls: failed to verify certificate: {}", e)))?;
                    let c = rustls::ClientConnection::new(cfg, name).map_err(|e| url_err(format!("tls: {}", e)))?;
                    Conn::Tls(Box::new(rustls::StreamOwned::new(c, tcp)))
                } else {
                    Conn::Tcp(tcp)
                };
                if let Some(te) = tls_error {
                    *te.lock().unwrap() = None;
                }
                exchange(&mut conn, req, &host_port, &path, deadline, None).map_err(|e| {
                    // Go aborts the handshake with the error `GetClientCertificate` returned
                    match tls_error.as_ref().and_then(|te| te.lock().unwrap().clone()) {
                        Some(client_cert_err) => url_err(client_cert_err),
                        None => url_err(e),
                    }
                })
            }
            (_, s) => Err(url_err(format!("unsupported protocol scheme \"{}\"", s))),
        }
    }
}

/// The text Go's `crypto/tls` + `net` give for an I/O error: TLS failures are mapped from the
/// rustls error they carry (verification errors with the `tls: failed to verify certificate:`
/// prefix Go 1.20 adds, alerts as `remote error: tls: ...`), other errors by errno.
fn go_io_error_text(e: &std::io::Error) -> String {
    use rustls::{AlertDescription as A, CertificateError as C, Error as E};
    let tls = e.get_ref().and_then(|i| i.downcast_ref::<E>());
    match tls {
        Some(E::InvalidCertificate(c)) => {
            let detail = match c {
                C::UnknownIssuer => "x509: certificate signed by unknown authority".to_string(),
                C::Expired | C::ExpiredContext { .. } => "x509: certificate has expired or is not yet valid".to_string(),
                C::NotValidYet | C::NotValidYetContext { .. } => "x509: certificate has expired or is not yet valid".to_string(),
                C::NotValidForName | C::NotValidForNameContext { .. } => "x509: certificate is not valid for the requested host name".to_string(),
                C::BadSignature => "x509: certificate signature verification failed".to_string(),
                other => format!("x509: {:?}", other),
            };
            format!("tls: failed to verify certificate: {}", detail)
        }
        Some(E::AlertReceived(a)) => {
            let text = match a {
                A::BadCertificate => "bad certificate",
                A::UnknownCA => "unknown certificate authority",
                A::HandshakeFailure => "handshake failure",
                A::CertificateRequired => "certificate required",
                A::CertificateExpired => "expired certificate",
                A::CertificateRevoked => "revoked certificate",
                A::UnsupportedCertificate => "unsupported certificate",
                A::AccessDenied => "access denied",
                A::InternalError => "internal error",
                A::ProtocolVersion => "protocol version not supported",
                A::DecryptError => "error decrypting message",
                A::UnexpectedMessage => "unexpected message",
                A::IllegalParameter => "illegal parameter",
                _ => return format!("remote error: tls: {:?}", a),
            };
            format!("remote error: tls: {}", text)
        }
        Some(other) => format!("tls: {}", other),
        None => cfgmod::go_errno_text(e),
    }
}

fn go_method(m: &str) -> String {
    let mut c = m.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
        None => String::new(),
    }
}

fn split_url(url: &str) -> Result<(String, String, String), String> {
    let (scheme, rest) = url.split_once("://").ok_or_else(|| format!("unsupported protocol scheme \"\""))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err("no Host in request URL".into());
    }
    Ok((scheme.to_string(), host.to_string(), path.to_string()))
}

enum Conn {
    Tcp(TcpStream),
    Unix(UnixStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Conn {
    fn set_timeouts(&mut self, t: Option<Duration>) {
        let (r, w) = (t, t);
        match self {
            Conn::Tcp(s) => {
                let _ = s.set_read_timeout(r);
                let _ = s.set_write_timeout(w);
            }
            Conn::Unix(s) => {
                let _ = s.set_read_timeout(r);
                let _ = s.set_write_timeout(w);
            }
            Conn::Tls(s) => {
                let _ = s.sock.set_read_timeout(r);
                let _ = s.sock.set_write_timeout(w);
            }
        }
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Tcp(s) => s.read(buf),
            Conn::Unix(s) => s.read(buf),
            Conn::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Tcp(s) => s.write(buf),
            Conn::Unix(s) => s.write(buf),
            Conn::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Tcp(s) => s.flush(),
            Conn::Unix(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

fn dial_unix(path: &str, timeout: Option<Duration>) -> Result<UnixStream, String> {
    // std has no connect timeout for unix sockets; a local connect does not block
    let _ = timeout;
    let factory = unix_pair_factories().lock().unwrap().get(path).cloned();
    if let Some(factory) = factory {
        return factory().map_err(|e| format!("dial unix {}: connect: {}", path, cfgmod::go_errno_text(&e)));
    }
    // Go's net.DialUnix reports ENOENT for a missing endpoint. Checking first keeps that
    // error when the sandbox refuses socket(AF_UNIX) before the kernel looks at the path.
    if let Err(e) = std::fs::symlink_metadata(path) {
        if e.kind() == std::io::ErrorKind::NotFound {
            return Err(format!("dial unix {}: connect: no such file or directory", path));
        }
    }
    UnixStream::connect(path).map_err(|e| format!("dial unix {}: connect: {}", path, cfgmod::go_errno_text(&e)))
}

fn dial_tcp(addr: &str, deadline: Option<Instant>) -> Result<TcpStream, String> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<_> = addr.to_socket_addrs().map_err(|e| format!("dial tcp: lookup {}: {}", addr, e))?.collect();
    let mut last = None;
    for a in addrs {
        let r = match deadline {
            Some(d) => TcpStream::connect_timeout(&a, d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))),
            None => TcpStream::connect(a),
        };
        match r {
            Ok(s) => return Ok(s),
            Err(e) => last = Some(format!("dial tcp {}: connect: {}", a, cfgmod::go_errno_text(&e))),
        }
    }
    Err(last.unwrap_or_else(|| format!("dial tcp: lookup {}: no such host", addr)))
}

fn exchange(conn: &mut Conn, req: &Request, host: &str, path: &str, deadline: Option<Instant>, header_timeout: Option<Duration>) -> Result<Response, String> {
    let remaining = |d: Option<Instant>| d.map(|d| d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
    conn.set_timeouts(remaining(deadline));
    // request head
    let mut head = format!("{} {} HTTP/1.1\r\nHost: {}\r\n", req.method, path, host);
    let has = |n: &str| req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    if !has("User-Agent") {
        head.push_str("User-Agent: Go-http-client/1.1\r\n");
    }
    if !req.body.is_empty() || req.method == "POST" || req.method == "PUT" || req.method == "PATCH" {
        head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
    }
    for (k, v) in &req.headers {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str("Connection: close\r\n\r\n");
    let io_err = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "context deadline exceeded (Client.Timeout exceeded while awaiting headers)".to_string(),
        std::io::ErrorKind::UnexpectedEof => "EOF".to_string(),
        _ => go_io_error_text(&e),
    };
    conn.write_all(head.as_bytes()).map_err(io_err)?;
    conn.write_all(&req.body).map_err(io_err)?;
    conn.flush().map_err(io_err)?;
    // response head (ResponseHeaderTimeout applies from here until the head is complete)
    let head_deadline = header_timeout.map(|t| Instant::now() + t);
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let (status, reason, headers, consumed) = loop {
        let mut hdrs = [httparse::EMPTY_HEADER; 128];
        let mut resp = httparse::Response::new(&mut hdrs);
        match resp.parse(&buf) {
            Ok(httparse::Status::Complete(n)) => {
                let headers: Vec<(String, String)> = resp.headers.iter().map(|h| (canonical_header(h.name), String::from_utf8_lossy(h.value).into_owned())).collect();
                break (resp.code.unwrap_or(0), resp.reason.unwrap_or("").to_string(), headers, n);
            }
            Ok(httparse::Status::Partial) => {}
            Err(e) => return Err(format!("malformed HTTP response: {}", e)),
        }
        if let Some(hd) = head_deadline {
            conn.set_timeouts(Some(hd.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))));
        } else {
            conn.set_timeouts(remaining(deadline));
        }
        let n = conn.read(&mut tmp).map_err(|e| {
            if header_timeout.is_some() && matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                "net/http: timeout awaiting response headers".to_string()
            } else {
                io_err(e)
            }
        })?;
        if n == 0 {
            return Err(if buf.is_empty() { "EOF".to_string() } else { "unexpected EOF".to_string() });
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    // body
    conn.set_timeouts(remaining(deadline));
    let mut body: Vec<u8> = buf[consumed..].to_vec();
    let find = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    let no_body = req.method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);
    let body = if no_body {
        Vec::new()
    } else if find("Transfer-Encoding").map_or(false, |v| v.to_ascii_lowercase().contains("chunked")) {
        read_chunked(conn, body, &io_err)?
    } else if let Some(cl) = find("Content-Length") {
        let want: usize = cl.trim().parse().map_err(|_| format!("bad Content-Length {:?}", cl))?;
        while body.len() < want {
            let n = conn.read(&mut tmp).map_err(io_err)?;
            if n == 0 {
                return Err("unexpected EOF".into());
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(want);
        body
    } else {
        loop {
            let n = conn.read(&mut tmp).map_err(io_err)?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body
    };
    Ok(Response { status, reason, headers, body })
}

fn read_chunked(conn: &mut Conn, mut buf: Vec<u8>, io_err: &dyn Fn(std::io::Error) -> String) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut fill = |buf: &mut Vec<u8>, conn: &mut Conn| -> Result<(), String> {
        let n = conn.read(&mut tmp).map_err(io_err)?;
        if n == 0 {
            return Err("unexpected EOF".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        Ok(())
    };
    loop {
        // chunk size line
        let line_end = loop {
            if let Some(p) = buf.windows(2).position(|w| w == b"\r\n") {
                break p;
            }
            fill(&mut buf, conn)?;
        };
        let line = String::from_utf8_lossy(&buf[..line_end]).into_owned();
        let size = usize::from_str_radix(line.split(';').next().unwrap().trim(), 16).map_err(|_| format!("malformed chunked encoding"))?;
        buf.drain(..line_end + 2);
        if size == 0 {
            return Ok(out);
        }
        while buf.len() < size + 2 {
            fill(&mut buf, conn)?;
        }
        out.extend_from_slice(&buf[..size]);
        buf.drain(..size + 2);
    }
}

/// Go's `textproto.CanonicalMIMEHeaderKey`.
fn canonical_header(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = true;
    for c in name.chars() {
        if upper {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        upper = c == '-';
    }
    out
}

/// Go `CreateClient`.
pub fn create_client(cfg: &Config) -> Result<Client, String> {
    if cfgmod::is_socket_configured(cfg) {
        log::info!("Connecting to private tx manager using IPC socket");
        let path = std::path::Path::new(&cfg.work_dir).join(&cfg.socket);
        return Ok(Client {
            kind: Kind::Unix { path: path.to_string_lossy().into_owned(), dial_timeout: secs(cfg.dial_timeout), header_timeout: secs(cfg.timeout) },
            base_url: "http+unix://c".into(),
        });
    }
    let mut tls = None;
    let mut tls_error = None;
    if cfg.tls_mode == cfgmod::TLS_OFF {
        log::info!("Connecting to private tx manager using HTTP");
    } else {
        log::info!("Connecting to private tx manager using HTTPS");
        let (config, err) = new_tls_config(cfg).map_err(|e| format!("unable to create http.client to private tx manager due to: {}", e))?;
        tls = Some(Arc::new(config));
        tls_error = err;
    }
    Ok(Client { kind: Kind::Tcp { timeout: secs(cfg.timeout), tls, tls_error }, base_url: cfg.http_url.clone() })
}

// ---- TLS (common/http/certificate.go + transport.go newTLSConfig) ----

fn load_root_ca_certs(root_ca_path: &str) -> Result<rustls::RootCertStore, String> {
    let mut pool = rustls::RootCertStore::empty();
    // x509.SystemCertPool(); on failure Go falls back to an empty pool
    let native = rustls_native_certs::load_native_certs();
    for c in native.certs {
        let _ = pool.add(c);
    }
    if root_ca_path.is_empty() {
        return Ok(pool);
    }
    for entry in root_ca_path.split(',') {
        let info = std::fs::symlink_metadata(entry).map_err(|e| format!("unable to check whether RootCA entry '{}' is a file or directory, due to: {}", entry, cfgmod::go_path_error("lstat", entry, &e)))?;
        if info.is_dir() {
            let mut names: Vec<String> = std::fs::read_dir(entry)
                .map_err(|e| format!("unable to read contents of RootCA directory '{}', due to: {}", entry, cfgmod::go_path_error("open", entry, &e)))?
                .filter_map(|d| d.ok().map(|d| d.file_name().to_string_lossy().into_owned()))
                .collect();
            names.sort(); // ioutil.ReadDir returns the entries sorted by filename
            for n in names {
                load_root_ca_from_file(&format!("{}/{}", entry, n), &mut pool)?;
            }
        } else {
            load_root_ca_from_file(entry, &mut pool)?;
        }
    }
    Ok(pool)
}

fn load_root_ca_from_file(file: &str, roots: &mut rustls::RootCertStore) -> Result<(), String> {
    use rustls_pki_types::pem::PemObject;
    log::debug!("loading RootCA certificate for connection to private transaction manager file={}", file);
    let data = std::fs::read(file).map_err(|e| {
        // os.ReadFile opens the directory successfully and fails on the read
        let op = if e.raw_os_error() == Some(21) { "read" } else { "open" };
        format!("unable to read contents of RootCA certificate file '{}', due to: {}", file, cfgmod::go_path_error(op, file, &e))
    })?;
    let mut added = 0;
    for der in rustls_pki_types::CertificateDer::pem_slice_iter(&data).flatten() {
        if roots.add(der).is_ok() {
            added += 1;
        }
    }
    if added == 0 {
        return Err(format!("failed to add TlsRootCA certificate to pool, check that '{}' contains a valid RootCA certificate", file));
    }
    Ok(())
}

#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _: &rustls_pki_types::CertificateDer<'_>, _: &[rustls_pki_types::CertificateDer<'_>], _: &rustls_pki_types::ServerName<'_>, _: &[u8], _: rustls_pki_types::UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &rustls_pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &rustls_pki_types::CertificateDer<'_>, d: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Resolves the client certificate by loading the key pair at handshake time, like Go's
/// `GetClientCertificate` callback.
#[derive(Debug)]
struct LazyClientCert {
    cert: String,
    key: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
    /// the last `failed to load client key pair` error, reported instead of the alert the server answers with
    error: Arc<Mutex<Option<String>>>,
}

impl rustls::client::ResolvesClientCert for LazyClientCert {
    fn resolve(&self, _: &[&[u8]], _: &[rustls::SignatureScheme]) -> Option<Arc<rustls::sign::CertifiedKey>> {
        use rustls_pki_types::pem::PemObject;
        // Go `tls.LoadX509KeyPair` error texts
        let load = || -> Result<rustls::sign::CertifiedKey, String> {
            let cert_pem = std::fs::read(&self.cert).map_err(|e| cfgmod::go_path_error("open", &self.cert, &e))?;
            let key_pem = std::fs::read(&self.key).map_err(|e| cfgmod::go_path_error("open", &self.key, &e))?;
            let certs: Vec<_> = rustls_pki_types::CertificateDer::pem_slice_iter(&cert_pem).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
            if certs.is_empty() {
                return Err("tls: failed to find any PEM data in certificate input".into());
            }
            let key = rustls_pki_types::PrivateKeyDer::from_pem_slice(&key_pem).map_err(|_| "tls: failed to find any PEM data in key input".to_string())?;
            let signing = self.provider.key_provider.load_private_key(key).map_err(|e| format!("tls: failed to parse private key: {}", e))?;
            Ok(rustls::sign::CertifiedKey::new(certs, signing))
        };
        match load() {
            Ok(k) => Some(Arc::new(k)),
            Err(e) => {
                let msg = format!("failed to load client key pair from '{}', '{}': {}", self.cert, self.key, e);
                log::error!("{}", msg);
                *self.error.lock().unwrap() = Some(msg);
                None
            }
        }
    }

    fn has_certs(&self) -> bool {
        true
    }
}

#[allow(clippy::type_complexity)]
fn new_tls_config(cfg: &Config) -> Result<(rustls::ClientConfig, Option<Arc<Mutex<Option<String>>>>), String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = load_root_ca_certs(&cfg.tls_root_ca)?;
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
    let builder = if cfg.tls_insecure_skip_verify {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider.clone())))
    } else {
        builder.with_root_certificates(roots)
    };
    let mut error = None;
    let config = if !cfg.tls_client_cert.is_empty() && !cfg.tls_client_key.is_empty() {
        let e = Arc::new(Mutex::new(None));
        error = Some(e.clone());
        builder.with_client_cert_resolver(Arc::new(LazyClientCert { cert: cfg.tls_client_cert.clone(), key: cfg.tls_client_key.clone(), provider, error: e }))
    } else {
        builder.with_no_client_auth()
    };
    Ok((config, error))
}
