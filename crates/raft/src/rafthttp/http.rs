//! A small HTTP/1.1 implementation over `std::net`: just what the etcd rafthttp protocol needs
//! (keep-alive, Content-Length and chunked bodies, chunked streaming responses).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const MAX_HEADER_LINE: usize = 64 * 1024;
const MAX_HEADERS: usize = 256;
pub const MAX_BODY: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct Headers(pub Vec<(String, String)>);

impl Headers {
    /// Case-insensitive lookup of the first value (Go `Header.Get`).
    pub fn get(&self, k: &str) -> &str {
        self.0.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).unwrap_or("")
    }
    pub fn set(&mut self, k: &str, v: &str) {
        self.0.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
        self.0.push((k.to_string(), v.to_string()));
    }
}

fn read_line(r: &mut dyn BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof in header line"));
        }
        if let Some(i) = buf.iter().position(|b| *b == b'\n') {
            line.extend_from_slice(&buf[..i]);
            r.consume(i + 1);
            break;
        }
        let n = buf.len();
        line.extend_from_slice(buf);
        r.consume(n);
        if line.len() > MAX_HEADER_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "header line too long"));
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map(Some).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non UTF-8 header"))
}

fn read_headers(r: &mut dyn BufRead) -> io::Result<Headers> {
    let mut h = Headers::default();
    loop {
        let l = read_line(r)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof in headers"))?;
        if l.is_empty() {
            return Ok(h);
        }
        let (k, v) = l.split_once(':').ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed header"))?;
        h.0.push((k.trim().to_string(), v.trim().to_string()));
        if h.0.len() > MAX_HEADERS {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "too many headers"));
        }
    }
}

pub struct Request {
    pub method: String,
    /// path without the query string
    pub path: String,
    pub headers: Headers,
    pub close: bool,
}

/// Reads one request head; `Ok(None)` is a clean close between requests.
pub fn read_request_head(r: &mut dyn BufRead) -> io::Result<Option<Request>> {
    let line = loop {
        match read_line(r)? {
            None => return Ok(None),
            Some(l) if l.is_empty() => continue,
            Some(l) => break l,
        }
    };
    let mut parts = line.split_whitespace();
    let (method, target, version) = match (parts.next(), parts.next(), parts.next()) {
        (Some(m), Some(t), Some(v)) => (m, t, v),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed request line")),
    };
    let headers = read_headers(r)?;
    let path = target.split(['?', '#']).next().unwrap_or("").to_string();
    let conn = headers.get("Connection").to_ascii_lowercase();
    let close = conn.contains("close") || (version == "HTTP/1.0" && !conn.contains("keep-alive"));
    Ok(Some(Request { method: method.to_string(), path, headers, close }))
}

/// Reads the whole request body (Content-Length or chunked).
pub fn read_body(r: &mut dyn BufRead, h: &Headers) -> io::Result<Vec<u8>> {
    if h.get("Transfer-Encoding").to_ascii_lowercase().contains("chunked") {
        let mut out = Vec::new();
        ChunkedReader::new(r).take(MAX_BODY).read_to_end(&mut out)?;
        return Ok(out);
    }
    let n: u64 = h.get("Content-Length").parse().unwrap_or(0);
    if n > MAX_BODY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let mut out = vec![0u8; n as usize];
    r.read_exact(&mut out)?;
    Ok(out)
}

/// Decodes a chunked body from a buffered reader.
pub struct ChunkedReader<R: BufRead> {
    r: R,
    left: u64,
    done: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    pub fn new(r: R) -> ChunkedReader<R> {
        ChunkedReader { r, left: 0, done: false }
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let l = read_line(&mut self.r)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof in chunk header"))?;
            let hex = l.split(';').next().unwrap_or("").trim();
            let n = u64::from_str_radix(hex, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if n == 0 {
                // trailers until the blank line
                loop {
                    match read_line(&mut self.r)? {
                        Some(t) if !t.is_empty() => continue,
                        _ => break,
                    }
                }
                self.done = true;
                return Ok(0);
            }
            self.left = n;
        }
        let want = buf.len().min(self.left as usize);
        let n = self.r.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof in chunk"));
        }
        self.left -= n as u64;
        if self.left == 0 {
            // CRLF after the chunk
            let mut crlf = [0u8; 2];
            self.r.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

/// Encodes writes as chunks; data is buffered until `flush`, which emits one chunk and flushes
/// the socket (like the Go `http.Flusher`).
pub struct ChunkedWriter<W: Write> {
    w: W,
    buf: Vec<u8>,
}

impl<W: Write> ChunkedWriter<W> {
    pub fn new(w: W) -> ChunkedWriter<W> {
        ChunkedWriter { w, buf: Vec::new() }
    }
    fn emit(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            write!(self.w, "{:x}\r\n", self.buf.len())?;
            self.w.write_all(&self.buf)?;
            self.w.write_all(b"\r\n")?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl<W: Write> Write for ChunkedWriter<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= 4096 {
            self.emit()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.emit()?;
        self.w.flush()
    }
}

pub fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        410 => "Gone",
        412 => "Precondition Failed",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

/// RFC 7231 date like Go's `http.TimeFormat`.
pub fn http_date(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (y, mo, d, h, mi, s, wd) = civil(secs);
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{}, {:02} {} {} {:02}:{:02}:{:02} GMT", WD[wd], d, MO[mo as usize - 1], y, h, mi, s)
}

/// (year, month, day, hour, minute, second, weekday index from Thursday)
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32, days.rem_euclid(7) as usize)
}

/// Go `time.Time` JSON/RFC3339Nano text in UTC.
pub fn rfc3339_nano(t: std::time::SystemTime) -> String {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let (y, mo, da, h, mi, s, _) = civil(d.as_secs() as i64);
    let mut out = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, mo, da, h, mi, s);
    let ns = d.subsec_nanos();
    if ns != 0 {
        let f = format!("{:09}", ns);
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Writes a complete response with a body (Content-Length framing).
pub fn write_response(w: &mut dyn Write, code: u16, headers: &Headers, body: &[u8]) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", code, status_text(code));
    for (k, v) in &headers.0 {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str(&format!("Date: {}\r\n", http_date(std::time::SystemTime::now())));
    if code != 204 {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    if code != 204 {
        w.write_all(body)?;
    }
    w.flush()
}

/// Go `http.Error`
pub fn write_error(w: &mut dyn Write, mut headers: Headers, code: u16, msg: &str) -> io::Result<()> {
    headers.set("Content-Type", "text/plain; charset=utf-8");
    headers.set("X-Content-Type-Options", "nosniff");
    write_response(w, code, &headers, format!("{}\n", msg).as_bytes())
}

// ---------------------------------------------------------------------------------------------
// client

/// `scheme://host:port` (no path) as used for peer URLs.
pub fn parse_peer_url(u: &str) -> Option<(String, u16)> {
    let rest = u.strip_prefix("http://")?;
    let hostport = rest.trim_end_matches('/');
    let (h, p) = hostport.rsplit_once(':')?;
    let port: u16 = p.parse().ok()?;
    let host = h.trim_start_matches('[').trim_end_matches(']');
    Some((host.to_string(), port))
}

pub fn dial(url: &str, timeout: Duration) -> io::Result<TcpStream> {
    let (host, port) = parse_peer_url(url).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("unsupported URL {}", url)))?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for a in (host.as_str(), port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub struct ResponseHead {
    pub status: u16,
    pub headers: Headers,
}

pub fn read_response_head(r: &mut dyn BufRead) -> io::Result<ResponseHead> {
    let line = read_line(r)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof before response"))?;
    let mut parts = line.splitn(3, ' ');
    let _ver = parts.next();
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad status line {:?}", line)))?;
    let headers = read_headers(r)?;
    Ok(ResponseHead { status, headers })
}

/// Reads a response body whose framing is described by the head.
pub fn read_response_body(r: &mut dyn BufRead, head: &ResponseHead) -> io::Result<Vec<u8>> {
    if head.status == 204 || head.status == 304 || (100..200).contains(&head.status) {
        return Ok(Vec::new());
    }
    if head.headers.get("Transfer-Encoding").to_ascii_lowercase().contains("chunked") {
        let mut out = Vec::new();
        ChunkedReader::new(r).take(MAX_BODY).read_to_end(&mut out)?;
        return Ok(out);
    }
    if !head.headers.get("Content-Length").is_empty() {
        let n: u64 = head.headers.get("Content-Length").parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad content-length"))?;
        if n > MAX_BODY {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
        }
        let mut out = vec![0u8; n as usize];
        r.read_exact(&mut out)?;
        return Ok(out);
    }
    let mut out = Vec::new();
    r.take(MAX_BODY).read_to_end(&mut out)?;
    Ok(out)
}

pub fn new_reader(s: &TcpStream) -> io::Result<BufReader<TcpStream>> {
    Ok(BufReader::with_capacity(16 * 1024, s.try_clone()?))
}
