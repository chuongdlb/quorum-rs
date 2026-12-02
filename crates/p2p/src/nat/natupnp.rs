use super::{Error, Interface};
use quorum_common::duration::Duration;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const SOAP_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const RATE_LIMIT: std::time::Duration = std::time::Duration::from_millis(200);

/// A UPnP IGD service endpoint.
struct Upnp {
    service: &'static str,
    service_type: String,
    /// `host:port` of the device description (`URLBase.Host` in Go).
    host: String,
    control_url: String,
    last_req: Mutex<Option<Instant>>,
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let i = xml.find(&open)? + open.len();
    let j = xml[i..].find(&close)? + i;
    Some(xml[i..j].trim())
}

/// Splits `http://host:port/path` into (host:port, path).
fn split_url(u: &str) -> Option<(String, String)> {
    let rest = u.strip_prefix("http://")?;
    match rest.find('/') {
        Some(i) => Some((rest[..i].to_string(), rest[i..].to_string())),
        None => Some((rest.to_string(), "/".to_string())),
    }
}

fn http(host: &str, method: &str, path: &str, headers: &[(&str, String)], body: &str) -> Result<String, Error> {
    let addr = host
        .to_socket_addrs()
        .or_else(|_| format!("{host}:80").to_socket_addrs())
        .map_err(|e| Error(e.to_string()))?
        .next()
        .ok_or_else(|| Error("no address".into()))?;
    let mut s = TcpStream::connect_timeout(&addr, SOAP_REQUEST_TIMEOUT).map_err(|e| Error(e.to_string()))?;
    s.set_read_timeout(Some(SOAP_REQUEST_TIMEOUT)).ok();
    s.set_write_timeout(Some(SOAP_REQUEST_TIMEOUT)).ok();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).map_err(|e| Error(e.to_string()))?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).map_err(|e| Error(e.to_string()))?;
    let text = String::from_utf8_lossy(&resp).into_owned();
    let status = text.lines().next().unwrap_or("");
    let code: u32 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("").to_string();
    if code != 200 {
        return Err(Error(format!("SOAP request got HTTP status {code}: {}", tag(&body, "errorDescription").unwrap_or(""))));
    }
    Ok(body)
}

impl Upnp {
    fn soap(&self, action: &str, args: &[(&str, String)]) -> Result<String, Error> {
        let mut inner = String::new();
        for (k, v) in args {
            inner.push_str(&format!("<{k}>{v}</{k}>"));
        }
        let body = format!(
            "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{st}\">{inner}</u:{action}></s:Body></s:Envelope>",
            st = self.service_type
        );
        self.with_rate_limit(|| {
            http(
                &self.host,
                "POST",
                &self.control_url,
                &[
                    ("Content-Type", "text/xml; charset=\"utf-8\"".into()),
                    ("SOAPAction", format!("\"{}#{}\"", self.service_type, action)),
                ],
                &body,
            )
        })
    }

    fn with_rate_limit<T>(&self, f: impl FnOnce() -> T) -> T {
        let mut last = self.last_req.lock().unwrap();
        if let Some(t) = *last {
            let el = t.elapsed();
            if el < RATE_LIMIT {
                std::thread::sleep(RATE_LIMIT - el);
            }
        }
        let r = f();
        *last = Some(Instant::now());
        r
    }

    fn nat_enabled(&self) -> bool {
        match self.soap("GetNATRSIPStatus", &[]) {
            Ok(b) => tag(&b, "NewNATEnabled").map_or(false, |v| v == "1" || v.eq_ignore_ascii_case("true")),
            Err(_) => false,
        }
    }

    /// Go `internalAddress`: the local address in the same network as the device.
    fn internal_address(&self) -> Result<IpAddr, Error> {
        let dev: SocketAddr = self
            .host
            .to_socket_addrs()
            .map_err(|e| Error(e.to_string()))?
            .find(|a| a.is_ipv4())
            .ok_or_else(|| Error("no IPv4 address".into()))?;
        let dip = match dev.ip() {
            IpAddr::V4(a) => a,
            _ => unreachable!(),
        };
        for (ip, mask) in super::natpmp::local_ipv4_networks() {
            let (i, m, d) = (u32::from(ip), u32::from(mask), u32::from(dip));
            if i & m == d & m {
                return Ok(IpAddr::V4(ip));
            }
        }
        Err(Error(format!("could not find local address in same net as {dev}")))
    }
}

impl Interface for Upnp {
    fn string(&self) -> String {
        format!("UPNP {}", self.service)
    }

    fn external_ip(&self) -> Result<IpAddr, Error> {
        let b = self.soap("GetExternalIPAddress", &[])?;
        let s = tag(&b, "NewExternalIPAddress").unwrap_or("");
        s.parse::<IpAddr>().map_err(|_| Error("bad IP in response".into()))
    }

    fn add_mapping(&self, protocol: &str, extport: u16, intport: u16, desc: &str, lifetime: Duration) -> Result<(), Error> {
        let ip = match self.internal_address() {
            Ok(ip) => ip,
            Err(_) => return Ok(()), // Go returns nil here
        };
        let protocol = protocol.to_uppercase();
        let lifetime_s = (lifetime.0 / 1_000_000_000) as u32;
        let _ = self.delete_mapping(&protocol, extport, intport);
        self.soap(
            "AddPortMapping",
            &[
                ("NewRemoteHost", String::new()),
                ("NewExternalPort", extport.to_string()),
                ("NewProtocol", protocol),
                ("NewInternalPort", intport.to_string()),
                ("NewInternalClient", crate::netutil::ip_string(&ip)),
                ("NewEnabled", "1".into()),
                ("NewPortMappingDescription", desc.to_string()),
                ("NewLeaseDuration", lifetime_s.to_string()),
            ],
        )
        .map(|_| ())
    }

    fn delete_mapping(&self, protocol: &str, extport: u16, _intport: u16) -> Result<(), Error> {
        self.soap(
            "DeletePortMapping",
            &[("NewRemoteHost", String::new()), ("NewExternalPort", extport.to_string()), ("NewProtocol", protocol.to_uppercase())],
        )
        .map(|_| ())
    }
}

const SERVICES: &[(&str, &str, &str)] = &[
    ("urn:schemas-upnp-org:device:WANConnectionDevice:1", "urn:schemas-upnp-org:service:WANIPConnection:1", "IGDv1-IP1"),
    ("urn:schemas-upnp-org:device:WANConnectionDevice:1", "urn:schemas-upnp-org:service:WANPPPConnection:1", "IGDv1-PPP1"),
    ("urn:schemas-upnp-org:device:WANConnectionDevice:2", "urn:schemas-upnp-org:service:WANIPConnection:1", "IGDv2-IP1"),
    ("urn:schemas-upnp-org:device:WANConnectionDevice:2", "urn:schemas-upnp-org:service:WANIPConnection:2", "IGDv2-IP2"),
    ("urn:schemas-upnp-org:device:WANConnectionDevice:2", "urn:schemas-upnp-org:service:WANPPPConnection:1", "IGDv2-PPP1"),
];

/// SSDP search; returns the `LOCATION` of every responder within the MX window.
fn ssdp_search(target: &str) -> Vec<String> {
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    let msg = format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nST: {target}\r\nMAN: \"ssdp:discover\"\r\nMX: 3\r\n\r\n");
    if sock.send_to(msg.as_bytes(), (Ipv4Addr::new(239, 255, 255, 250), 1900)).is_err() {
        return vec![];
    }
    let end = Instant::now() + std::time::Duration::from_secs(3);
    let mut locs = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        sock.set_read_timeout(Some(left)).ok();
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("location") {
                            let v = v.trim().to_string();
                            if !locs.contains(&v) {
                                locs.push(v);
                            }
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    locs
}

/// Go `discover`: finds the first device offering one of the wanted services with NAT enabled.
fn discover(target: &str) -> Option<Upnp> {
    for loc in ssdp_search(target) {
        let (host, path) = split_url(&loc)?;
        let xml = match http(&host, "GET", &path, &[], "") {
            Ok(x) => x,
            Err(_) => continue,
        };
        let url_base_host = tag(&xml, "URLBase").and_then(|b| split_url(b)).map(|x| x.0).unwrap_or(host.clone());
        let mut rest = xml.as_str();
        while let Some(i) = rest.find("<service>") {
            let j = rest[i..].find("</service>").map(|j| j + i).unwrap_or(rest.len());
            let block = &rest[i..j];
            if let (Some(st), Some(cu)) = (tag(block, "serviceType"), tag(block, "controlURL")) {
                if let Some((_, _, name)) = SERVICES.iter().find(|(t, s, _)| *t == target && *s == st) {
                    let control = if cu.starts_with("http://") { split_url(cu).map(|x| x.1).unwrap_or(cu.to_string()) } else if cu.starts_with('/') { cu.to_string() } else { format!("/{cu}") };
                    let u = Upnp {
                        service: name,
                        service_type: st.to_string(),
                        host: url_base_host.clone(),
                        control_url: control,
                        last_req: Mutex::new(None),
                    };
                    if u.nat_enabled() {
                        return Some(u);
                    }
                }
            }
            rest = &rest[j..];
        }
    }
    None
}

/// Go `discoverUPnP`.
pub(crate) fn discover_upnp() -> Option<Arc<dyn Interface>> {
    let (tx, rx) = std::sync::mpsc::channel::<Option<Upnp>>();
    for t in ["urn:schemas-upnp-org:device:WANConnectionDevice:1", "urn:schemas-upnp-org:device:WANConnectionDevice:2"] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(discover(t));
        });
    }
    for _ in 0..2 {
        if let Ok(Some(u)) = rx.recv() {
            return Some(Arc::new(u));
        }
    }
    None
}
