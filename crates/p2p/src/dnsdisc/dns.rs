//! The default [`Resolver`]: a minimal stub resolver that sends TXT queries to the name
//! servers listed in `/etc/resolv.conf` (UDP, falling back to TCP when the answer is
//! truncated). It stands in for Go's `net.Resolver`.

use super::client::Resolver;
use crate::util::BoxFuture;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Queries the system's configured name servers.
pub struct SystemResolver {
    servers: Vec<SocketAddr>,
}

impl Default for SystemResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemResolver {
    /// Reads `/etc/resolv.conf` (falling back to 127.0.0.1:53).
    pub fn new() -> SystemResolver {
        let mut servers = vec![];
        if let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") {
            for line in text.lines() {
                let mut f = line.split_whitespace();
                if f.next() == Some("nameserver") {
                    if let Some(ip) = f.next() {
                        let ip = ip.split('%').next().unwrap_or(ip);
                        if let Ok(ip) = ip.parse::<std::net::IpAddr>() {
                            servers.push(SocketAddr::new(ip, 53));
                        }
                    }
                }
            }
        }
        if servers.is_empty() {
            servers.push(SocketAddr::from(([127, 0, 0, 1], 53)));
        }
        SystemResolver { servers }
    }

    /// A resolver that talks to the given servers only.
    pub fn with_servers(servers: Vec<SocketAddr>) -> SystemResolver {
        SystemResolver { servers }
    }

    async fn lookup(&self, name: &str) -> Result<Vec<String>, String> {
        let mut last = format!("lookup {name}: no name servers");
        for _attempt in 0..2 {
            for srv in &self.servers {
                match query_txt(*srv, name).await {
                    Ok(v) => return Ok(v),
                    Err(QueryError::NoSuchHost) => return Err(format!("lookup {name} on {srv}: no such host")),
                    Err(QueryError::Other(e)) => last = format!("lookup {name} on {srv}: {e}"),
                }
            }
        }
        Err(last)
    }
}

impl Resolver for SystemResolver {
    fn lookup_txt<'a>(&'a self, domain: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(self.lookup(domain))
    }
}

enum QueryError {
    NoSuchHost,
    Other(String),
}

fn build_query(id: u16, name: &str) -> Result<Vec<u8>, QueryError> {
    let mut q = Vec::with_capacity(32 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // RD
    q.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QDCOUNT=1
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(QueryError::Other("invalid domain name".into()));
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0, 16, 0, 1]); // TXT, IN
    Ok(q)
}

async fn query_txt(srv: SocketAddr, name: &str) -> Result<Vec<String>, QueryError> {
    let mut idb = [0u8; 2];
    getrandom::fill(&mut idb).map_err(|e| QueryError::Other(e.to_string()))?;
    let id = u16::from_be_bytes(idb);
    let q = build_query(id, name)?;
    let bind: SocketAddr = if srv.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let sock = tokio::net::UdpSocket::bind(bind).await.map_err(|e| QueryError::Other(e.to_string()))?;
    sock.connect(srv).await.map_err(|e| QueryError::Other(e.to_string()))?;
    sock.send(&q).await.map_err(|e| QueryError::Other(e.to_string()))?;
    let mut buf = vec![0u8; 4096];
    let resp = loop {
        let n = tokio::time::timeout(Duration::from_secs(5), sock.recv(&mut buf))
            .await
            .map_err(|_| QueryError::Other("i/o timeout".into()))?
            .map_err(|e| QueryError::Other(e.to_string()))?;
        if n >= 12 && buf[..2] == id.to_be_bytes() {
            break buf[..n].to_vec();
        }
    };
    if resp[2] & 0x02 != 0 {
        // truncated: retry over TCP
        return query_txt_tcp(srv, id, &q, name).await;
    }
    parse_response(&resp, name)
}

async fn query_txt_tcp(srv: SocketAddr, id: u16, q: &[u8], name: &str) -> Result<Vec<String>, QueryError> {
    let io = |e: std::io::Error| QueryError::Other(e.to_string());
    let mut s = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(srv))
        .await
        .map_err(|_| QueryError::Other("i/o timeout".into()))?
        .map_err(io)?;
    let mut msg = (q.len() as u16).to_be_bytes().to_vec();
    msg.extend_from_slice(q);
    s.write_all(&msg).await.map_err(io)?;
    let mut lenb = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut lenb))
        .await
        .map_err(|_| QueryError::Other("i/o timeout".into()))?
        .map_err(io)?;
    let mut resp = vec![0u8; u16::from_be_bytes(lenb) as usize];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut resp))
        .await
        .map_err(|_| QueryError::Other("i/o timeout".into()))?
        .map_err(io)?;
    if resp.len() < 12 || resp[..2] != id.to_be_bytes() {
        return Err(QueryError::Other("server misbehaving".into()));
    }
    parse_response(&resp, name)
}

fn skip_name(m: &[u8], mut p: usize) -> Option<usize> {
    loop {
        let l = *m.get(p)? as usize;
        if l == 0 {
            return Some(p + 1);
        }
        if l & 0xC0 == 0xC0 {
            return Some(p + 2);
        }
        p += 1 + l;
    }
}

fn parse_response(m: &[u8], _name: &str) -> Result<Vec<String>, QueryError> {
    let bad = || QueryError::Other("server misbehaving".into());
    if m.len() < 12 {
        return Err(bad());
    }
    match m[3] & 0x0F {
        0 => {}
        3 => return Err(QueryError::NoSuchHost),
        c => return Err(QueryError::Other(format!("server returned rcode {c}"))),
    }
    let qd = u16::from_be_bytes([m[4], m[5]]) as usize;
    let an = u16::from_be_bytes([m[6], m[7]]) as usize;
    let mut p = 12;
    for _ in 0..qd {
        p = skip_name(m, p).ok_or_else(bad)? + 4;
    }
    let mut out = vec![];
    for _ in 0..an {
        p = skip_name(m, p).ok_or_else(bad)?;
        if p + 10 > m.len() {
            return Err(bad());
        }
        let typ = u16::from_be_bytes([m[p], m[p + 1]]);
        let rdlen = u16::from_be_bytes([m[p + 8], m[p + 9]]) as usize;
        p += 10;
        if p + rdlen > m.len() {
            return Err(bad());
        }
        if typ == 16 {
            // TXT: one or more <character-string>s, concatenated (as Go's LookupTXT does).
            let mut txt = Vec::new();
            let mut q = p;
            while q < p + rdlen {
                let l = m[q] as usize;
                if q + 1 + l > p + rdlen {
                    return Err(bad());
                }
                txt.extend_from_slice(&m[q + 1..q + 1 + l]);
                q += 1 + l;
            }
            out.push(String::from_utf8_lossy(&txt).into_owned());
        }
        p += rdlen;
    }
    if out.is_empty() {
        return Err(QueryError::Other("no such host".into()));
    }
    Ok(out)
}
