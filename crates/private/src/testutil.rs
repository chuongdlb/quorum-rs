//! A small multi-threaded HTTP/1.1 server over TCP and unix domain sockets, used to stand in
//! for Go's `httptest.NewServer` and for a real Tessera in tests.

use crate::http::Client;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// A request as the server received it.
#[derive(Clone, Debug, Default)]
pub struct ServerRequest {
    pub method: String,
    /// the raw request target (Go `RequestURI`)
    pub uri: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ServerRequest {
    /// First value of a header (case-insensitive name, like `http.Header.Get`).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// All values of a header.
    pub fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }
}

/// A response to send.
#[derive(Clone, Debug)]
pub struct ServerResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ServerResponse {
    pub fn ok(body: impl Into<Vec<u8>>) -> ServerResponse {
        ServerResponse { status: 200, headers: vec![], body: body.into() }
    }

    pub fn status(status: u16) -> ServerResponse {
        ServerResponse { status, headers: vec![], body: vec![] }
    }

    pub fn with_header(mut self, k: &str, v: &str) -> ServerResponse {
        self.headers.push((k.into(), v.into()));
        self
    }
}

pub type Handler = Arc<dyn Fn(&ServerRequest) -> ServerResponse + Send + Sync>;

enum Addr {
    Tcp(String),
    Unix(String),
}

pub struct MockServer {
    addr: Addr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// every request received, in order of arrival
    pub requests: Arc<Mutex<Vec<ServerRequest>>>,
}

trait Stream: Read + Write + Send {}
impl Stream for TcpStream {}
impl Stream for UnixStream {}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn read_request(s: &mut dyn Stream) -> Option<ServerRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let mut hdrs = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut hdrs);
        if let Ok(httparse::Status::Complete(n)) = req.parse(&buf) {
            let headers: Vec<(String, String)> = req.headers.iter().map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).into_owned())).collect();
            let mut out = ServerRequest { method: req.method.unwrap_or("").into(), uri: req.path.unwrap_or("").into(), headers, body: vec![] };
            let want: usize = out.header("Content-Length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            let mut body = buf[n..].to_vec();
            while body.len() < want {
                let m = s.read(&mut tmp).ok()?;
                if m == 0 {
                    return None;
                }
                body.extend_from_slice(&tmp[..m]);
            }
            body.truncate(want);
            out.body = body;
            return Some(out);
        }
        let m = s.read(&mut tmp).ok()?;
        if m == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..m]);
    }
}

fn serve_conn(mut s: Box<dyn Stream>, handler: Handler, log: Arc<Mutex<Vec<ServerRequest>>>) {
    let req = match read_request(s.as_mut()) {
        Some(r) => r,
        None => return, // wake-up connection or broken client
    };
    log.lock().unwrap().push(req.clone());
    let res = handler(&req);
    let mut head = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n", res.status, status_text(res.status), res.body.len());
    for (k, v) in &res.headers {
        head += &format!("{}: {}\r\n", k, v);
    }
    head += "\r\n";
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(&res.body);
    let _ = s.flush();
}

impl MockServer {
    /// Starts a server on an ephemeral 127.0.0.1 TCP port (Go `httptest.NewServer`).
    pub fn start_tcp(handler: impl Fn(&ServerRequest) -> ServerResponse + Send + Sync + 'static) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handler: Handler = Arc::new(handler);
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (st, rq) = (stop.clone(), requests.clone());
        let thread = std::thread::spawn(move || {
            for conn in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(c) = conn {
                    let (h, l) = (handler.clone(), rq.clone());
                    std::thread::spawn(move || serve_conn(Box::new(c), h, l));
                }
            }
        });
        MockServer { addr: Addr::Tcp(addr), stop, thread: Some(thread), requests }
    }

    /// Starts a server on a unix domain socket in a fresh temporary directory.
    pub fn start_unix(handler: impl Fn(&ServerRequest) -> ServerResponse + Send + Sync + 'static) -> MockServer {
        let dir = std::env::temp_dir().join(format!("qptm-{}-{}", std::process::id(), UNIQUE.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.ipc").to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&path);
        let handler: Handler = Arc::new(handler);
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        match UnixListener::bind(&path) {
            Ok(listener) => {
                let (h, l, st) = (handler, requests.clone(), stop.clone());
                let thread = std::thread::spawn(move || {
                    for conn in listener.incoming() {
                        if st.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(c) = conn {
                            let (h, l) = (h.clone(), l.clone());
                            std::thread::spawn(move || serve_conn(Box::new(c), h, l));
                        }
                    }
                });
                MockServer { addr: Addr::Unix(path), stop, thread: Some(thread), requests }
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(libc::EPERM) => {
                // Sandbox denies socket(AF_UNIX): keep a socket-type file so config detection
                // sees a unix endpoint, and serve each connection over an AF_UNIX socketpair.
                let c_path = std::ffi::CString::new(path.as_str()).unwrap();
                let rc = unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFSOCK | 0o600, 0) };
                assert_eq!(rc, 0, "mknod {}: {}", path, std::io::Error::last_os_error());
                let (h, l, st) = (handler, requests.clone(), stop.clone());
                crate::http::register_unix_pair(
                    &path,
                    Arc::new(move || {
                        let (client, server) = UnixStream::pair()?;
                        if !st.load(Ordering::SeqCst) {
                            let (h, l) = (h.clone(), l.clone());
                            std::thread::spawn(move || serve_conn(Box::new(server), h, l));
                        }
                        Ok(client)
                    }),
                );
                MockServer { addr: Addr::Unix(path), stop, thread: None, requests }
            }
            Err(e) => panic!("bind unix {}: {}", path, e),
        }
    }

    /// `http://127.0.0.1:port` for TCP servers.
    pub fn url(&self) -> String {
        match &self.addr {
            Addr::Tcp(a) => format!("http://{}", a),
            Addr::Unix(_) => "http+unix://c".into(),
        }
    }

    /// `host:port` of a TCP server.
    pub fn host_port(&self) -> Option<String> {
        match &self.addr {
            Addr::Tcp(a) => Some(a.clone()),
            _ => None,
        }
    }

    /// Path of a unix socket server.
    pub fn socket_path(&self) -> Option<String> {
        match &self.addr {
            Addr::Unix(p) => Some(p.clone()),
            _ => None,
        }
    }

    /// A client for this server.
    pub fn client(&self) -> Client {
        match &self.addr {
            Addr::Tcp(a) => Client::with_base_url(&format!("http://{}", a)),
            Addr::Unix(p) => Client::with_unix_socket(p),
        }
    }

    /// The requests received so far.
    pub fn captured(&self) -> Vec<ServerRequest> {
        self.requests.lock().unwrap().clone()
    }
}

static UNIQUE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if self.thread.is_some() {
            match &self.addr {
                Addr::Tcp(a) => {
                    let _ = TcpStream::connect(a);
                }
                Addr::Unix(p) => {
                    let _ = UnixStream::connect(p);
                }
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Addr::Unix(p) = &self.addr {
            crate::http::unregister_unix_pair(p);
            let _ = std::fs::remove_file(p);
            if let Some(d) = std::path::Path::new(p).parent() {
                let _ = std::fs::remove_dir(d);
            }
        }
    }
}
