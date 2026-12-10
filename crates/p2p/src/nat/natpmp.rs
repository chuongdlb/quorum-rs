use super::{Error, Interface};
use crate::netutil::ip_string;
use quorum_common::duration::Duration;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Instant;

/// A NAT-PMP client (port of `jackpal/go-nat-pmp`).
pub(crate) struct Client {
    gateway: IpAddr,
    /// Total time spent retrying; zero selects the default of about 128 seconds.
    timeout: std::time::Duration,
    /// The gateway's NAT-PMP port (5351; tests use another one).
    port: u16,
}

impl Client {
    pub(crate) fn new(gateway: IpAddr) -> Client {
        Client { gateway, timeout: std::time::Duration::ZERO, port: 5351 }
    }

    /// One request/response exchange with exponential backoff (250ms, doubling).
    fn call(&self, msg: &[u8]) -> Result<Vec<u8>, Error> {
        let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| Error(e.to_string()))?;
        let addr = SocketAddr::new(self.gateway, self.port);
        let (deadline, max_tries) = if self.timeout.is_zero() {
            (None, 9)
        } else {
            (Some(Instant::now() + self.timeout), u32::MAX)
        };
        let mut wait = std::time::Duration::from_millis(250);
        let mut tries = 0;
        while tries < max_tries {
            if let Some(d) = deadline {
                if Instant::now() >= d {
                    break;
                }
            }
            sock.send_to(msg, addr).map_err(|e| Error(e.to_string()))?;
            sock.set_read_timeout(Some(wait)).map_err(|e| Error(e.to_string()))?;
            let mut buf = [0u8; 16];
            loop {
                match sock.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        if from.ip() != self.gateway {
                            continue;
                        }
                        return Ok(buf[..n].to_vec());
                    }
                    Err(_) => break,
                }
            }
            wait *= 2;
            tries += 1;
        }
        Err(Error("Timed out trying to contact gateway".into()))
    }

    fn rpc(&self, msg: &[u8], size: usize) -> Result<Vec<u8>, Error> {
        let r = self.call(msg)?;
        if r.len() != size {
            return Err(Error(format!("unexpected result size {}, expected {}", r.len(), size)));
        }
        if r[0] != 0 {
            return Err(Error(format!("unknown protocol version {}", r[0])));
        }
        let expected = msg[1] | 0x80;
        if r[1] != expected {
            return Err(Error(format!("Unexpected opcode {}. Expected {}", r[1], expected)));
        }
        let code = u16::from_be_bytes([r[2], r[3]]);
        if code != 0 {
            return Err(Error(format!("Non-zero result code {code}")));
        }
        Ok(r)
    }

    pub(crate) fn get_external_address(&self) -> Result<Ipv4Addr, Error> {
        let r = self.rpc(&[0, 0], 12)?;
        Ok(Ipv4Addr::new(r[8], r[9], r[10], r[11]))
    }

    pub(crate) fn add_port_mapping(&self, protocol: &str, internal: u16, external: u16, lifetime: u32) -> Result<(), Error> {
        let opcode = match protocol {
            "udp" => 1,
            "tcp" => 2,
            p => return Err(Error(format!("unknown protocol {p}"))),
        };
        let mut msg = [0u8; 12];
        msg[1] = opcode;
        msg[4..6].copy_from_slice(&internal.to_be_bytes());
        msg[6..8].copy_from_slice(&external.to_be_bytes());
        msg[8..12].copy_from_slice(&lifetime.to_be_bytes());
        self.rpc(&msg, 16)?;
        Ok(())
    }
}

/// Go `nat.pmp`.
pub(crate) struct Pmp {
    gw: IpAddr,
    c: Client,
}

impl Pmp {
    pub(crate) fn new(gw: IpAddr) -> Pmp {
        Pmp { gw, c: Client::new(gw) }
    }
}

impl Interface for Pmp {
    fn string(&self) -> String {
        format!("NAT-PMP({})", ip_string(&self.gw))
    }
    fn external_ip(&self) -> Result<IpAddr, Error> {
        Ok(IpAddr::V4(self.c.get_external_address()?))
    }
    fn add_mapping(&self, protocol: &str, extport: u16, intport: u16, _name: &str, lifetime: Duration) -> Result<(), Error> {
        if lifetime.0 <= 0 {
            return Err(Error("lifetime must not be <= 0".into()));
        }
        self.c.add_port_mapping(&protocol.to_lowercase(), intport, extport, (lifetime.0 / 1_000_000_000) as u32)
    }
    fn delete_mapping(&self, protocol: &str, _extport: u16, intport: u16) -> Result<(), Error> {
        self.c.add_port_mapping(&protocol.to_lowercase(), intport, 0, 0)
    }
}

/// Go `potentialGateways`: the `.1`-addresses of the private IPv4 networks this host is in.
fn potential_gateways() -> Vec<Ipv4Addr> {
    let mut gws = Vec::new();
    for (ip, mask) in local_ipv4_networks() {
        let o = ip.octets();
        let lan = o[0] == 10 || (o[0] == 172 && (16..32).contains(&o[1])) || (o[0] == 192 && o[1] == 168);
        if lan {
            let m = mask.octets();
            let mut g = [o[0] & m[0], o[1] & m[1], o[2] & m[2], o[3] & m[3]];
            g[3] |= 1;
            gws.push(Ipv4Addr::from(g));
        }
    }
    gws
}

/// Local IPv4 interface addresses with their netmasks (via `getifaddrs`).
pub(crate) fn local_ipv4_networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let a = &*cur;
            if !a.ifa_addr.is_null() && !a.ifa_netmask.is_null() && (*a.ifa_addr).sa_family as i32 == libc::AF_INET {
                let ip = &*(a.ifa_addr as *const libc::sockaddr_in);
                let mk = &*(a.ifa_netmask as *const libc::sockaddr_in);
                out.push((Ipv4Addr::from(u32::from_be(ip.sin_addr.s_addr)), Ipv4Addr::from(u32::from_be(mk.sin_addr.s_addr))));
            }
            cur = a.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }
    out
}

/// Go `discoverPMP`.
pub(crate) fn discover_pmp() -> Option<Arc<dyn Interface>> {
    let gws = potential_gateways();
    let (tx, rx) = std::sync::mpsc::channel::<Option<Pmp>>();
    for gw in &gws {
        let gw = IpAddr::V4(*gw);
        let tx = tx.clone();
        std::thread::spawn(move || {
            let c = Client::new(gw);
            let _ = tx.send(match c.get_external_address() {
                Err(_) => None,
                Ok(_) => Some(Pmp { gw, c }),
            });
        });
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(1);
    for _ in &gws {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(p)) => return Some(Arc::new(p)),
            Ok(None) => {}
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mock NAT-PMP gateway on 127.0.0.1 (RFC 6886 wire format) checks the exact request bytes
    /// the client sends and the response parsing, including the error paths.
    #[test]
    fn client_against_mock_gateway() {
        let gw = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = gw.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut seen = Vec::new();
            for _ in 0..4 {
                let (n, from) = gw.recv_from(&mut buf).unwrap();
                let req = buf[..n].to_vec();
                seen.push(req.clone());
                let reply: Vec<u8> = match (req[1], seen.len()) {
                    (0, _) => vec![0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 7], // external address
                    (2, 2) => {
                        // mapping response: version, opcode|0x80, result, epoch, int, ext, lifetime
                        let mut r = vec![0, 128 + 2, 0, 0, 0, 0, 0, 1];
                        r.extend_from_slice(&req[4..12]);
                        r
                    }
                    (2, _) => vec![0, 128 + 2, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0], // result code 3
                    _ => unreachable!(),
                };
                gw.send_to(&reply, from).unwrap();
            }
            seen
        });
        let mut c = Client::new(IpAddr::V4(Ipv4Addr::LOCALHOST));
        c.port = port;
        assert_eq!(c.get_external_address().unwrap(), Ipv4Addr::new(203, 0, 113, 7));
        c.add_port_mapping("tcp", 30303, 30304, 3600).unwrap();
        let e = c.add_port_mapping("tcp", 1, 2, 3).unwrap_err();
        assert_eq!(e.to_string(), "Non-zero result code 3");
        assert_eq!(c.add_port_mapping("sctp", 1, 2, 3).unwrap_err().to_string(), "unknown protocol sctp");
        // a 4th request is never sent for the unknown protocol; unblock the mock
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.send_to(&[0, 0], ("127.0.0.1", port)).unwrap();
        let seen = h.join().unwrap();
        assert_eq!(seen[0], vec![0, 0]);
        // opcode 2 (TCP), reserved, internal port, external port, lifetime
        assert_eq!(seen[1], vec![0, 2, 0, 0, 0x76, 0x5f, 0x76, 0x60, 0, 0, 0x0e, 0x10]);
    }
}
