//! Port of GoQuorum `internal/ethapi`, `eth/filters` and `eth/gasprice`.

pub mod account_api;
pub mod addrlock;
pub mod args;
pub mod backend;
pub mod goargs;
pub mod chain_backend;
pub mod gasprice;
pub mod eth_api;
pub mod filters;
pub mod marshal;
pub mod pool_api;
pub mod tx_api;

/// POST of the async send callback (Go `http.Post(url, "application/json", body)`).
pub fn http_post(url: &str, body: &[u8]) -> Result<(), String> {
    use std::io::{Read, Write};
    let rest = url.strip_prefix("http://").ok_or_else(|| format!("unsupported protocol scheme in {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s = std::net::TcpStream::connect(&addr).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(10))).ok();
    write!(s, "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).map_err(|e| e.to_string())?;
    s.write_all(body).map_err(|e| e.to_string())?;
    let mut sink = Vec::new();
    let _ = s.read_to_end(&mut sink);
    Ok(())
}
