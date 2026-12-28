use super::{go_hex_decode, sign_v4_compat, Error, Node, Secp256k1, V4CompatID, ID};
use crate::enr::{self, Record};
use crate::netutil::{ip_string, to4};
use crate::url;
use quorum_crypto::{self as crypto, PublicKey};
use std::net::IpAddr;

/// Go `incompleteNodeURL` = `(?i)^(?:enode://)?([0-9a-f]+)$`.
fn incomplete_node_url(s: &str) -> Option<&str> {
    let rest = match s.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("enode://") => &s[8..],
        _ => s,
    };
    if !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_hexdigit()) {
        Some(rest)
    } else {
        None
    }
}

/// Go `enode.MustParseV4`.
pub fn must_parse_v4(rawurl: &str) -> Node {
    parse_v4(rawurl).unwrap_or_else(|e| panic!("invalid node URL: {e}"))
}

/// Go `enode.ParseV4`: parses a node URL. There are two basic forms of node URLs:
///
///   - incomplete nodes, which only have the public key (node ID)
///   - complete nodes, which contain the public key and IP/Port information
///
/// For incomplete nodes, the designator must look like one of these
///
///	enode://<hex node id>
///	<hex node id>
///
/// For complete nodes, the node ID is encoded in the username portion of the URL, separated
/// from the host by an @ sign. The hostname can only be given as an IP address or DNS domain
/// name. The port in the host name section is the TCP listening port. If the TCP and UDP
/// (discovery) ports differ, the UDP port is specified as query parameter "discport".
///
/// Quorum: the `raftport` query parameter carries the raft port; with it the host may be an
/// unresolvable name that is kept in the record.
pub fn parse_v4(rawurl: &str) -> Result<Node, Error> {
    if let Some(m) = incomplete_node_url(rawurl) {
        let id = parse_pubkey(m).map_err(|e| Error(format!("invalid public key ({e})")))?;
        return Ok(new_v4(&id, None, 0, 0));
    }
    parse_complete(rawurl, false)
}

/// Node-level change (KNOWN-ISSUES.md #2): like `parse_v4`, but a DNS hostname is kept in
/// the node record instead of being resolved once and replaced by the address of the moment
/// (and an unresolvable name is not rejected). Used for static/trusted node lists, whose
/// peers are re-resolved by the dial scheduler.
pub fn parse_v4_static(rawurl: &str) -> Result<Node, Error> {
    let n = if let Some(m) = incomplete_node_url(rawurl) {
        let id = parse_pubkey(m).map_err(|e| Error(format!("invalid public key ({e})")))?;
        new_v4(&id, None, 0, 0)
    } else {
        parse_complete(rawurl, true)?
    };
    n.mark_static();
    Ok(n)
}

/// Go `enode.NewV4`: creates a node from discovery v4 node information. The record contained
/// in the node has a zero-length signature.
pub fn new_v4(pubkey: &PublicKey, ip: Option<IpAddr>, tcp: u16, udp: u16) -> Node {
    let mut r = Record::new();
    if let Some(ip) = ip {
        r.set(&enr::Ip(ip));
    }
    new_v4_record(pubkey, r, tcp, udp)
}

/// A copy of a static hostname node with its hostname resolved to `ip`: the returned node
/// keeps the hostname for the next re-resolution and also carries the IP, so async dial paths
/// use the stored IP instead of performing blocking DNS through `Node::ip()`.
pub(crate) fn node_with_resolved_ip(n: &Node, ip: IpAddr) -> Option<Node> {
    let pk = n.pubkey()?;
    let mut r = Record::new();
    let host = n.host();
    if !host.is_empty() {
        r.set(&enr::Hostname(host));
    }
    r.set(&enr::Ip(ip));
    if n.raft_port() != 0 {
        r.set(&enr::RaftPort(n.raft_port()));
    }
    Some(new_v4_record(&pk, r, n.tcp(), n.udp()))
}

fn new_v4_record(pubkey: &PublicKey, mut r: Record, tcp: u16, udp: u16) -> Node {
    if udp != 0 {
        r.set(&enr::Udp(udp));
    }
    if tcp != 0 {
        r.set(&enr::Tcp(tcp));
    }
    sign_v4_compat(&mut r, pubkey);
    Node::new(&V4CompatID, &r).expect("v4 compat node")
}

/// Go `enode.NewV4Hostname` (Quorum): like `NewV4` but with a host name and raft port.
pub fn new_v4_hostname(pubkey: &PublicKey, hostname: &str, tcp: u16, udp: u16, raft_port: u16) -> Node {
    let mut r = Record::new();
    match hostname.parse::<IpAddr>() {
        Err(_) => r.set(&enr::Hostname(hostname.to_string())),
        Ok(ip) => r.set(&enr::Ip(ip)),
    }
    if raft_port != 0 {
        r.set(&enr::RaftPort(raft_port));
    }
    new_v4_record(pubkey, r, tcp, udp)
}

/// Go `strconv.ParseUint(s, 10, 16)` success check.
fn parse_u16(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

fn parse_complete(rawurl: &str, keep_hostname: bool) -> Result<Node, Error> {
    let u = url::parse(rawurl).map_err(|e| Error(e.0))?;
    if u.scheme != "enode" {
        return Err(Error("invalid URL scheme, want \"enode\"".into()));
    }
    let user = match &u.user {
        None => return Err(Error("does not contain node ID".into())),
        Some(u) => u,
    };
    let id = parse_pubkey(&user.to_string()).map_err(|e| Error(format!("invalid public key ({e})")))?;
    let qv = u.query();
    let host = u.hostname();

    if keep_hostname {
        // Node-level change (KNOWN-ISSUES.md #2): keep the DNS name even if it does not
        // resolve at start-up and even if it is not a raft URL, so the dial scheduler can
        // resolve it again later.
        let tcp_port = parse_u16(&u.port()).ok_or_else(|| Error("invalid port".into()))?;
        let mut udp_port = tcp_port;
        if !qv.get("discport").is_empty() {
            udp_port = parse_u16(&qv.get("discport")).ok_or_else(|| Error("invalid discport in query".into()))?;
        }
        let mut raft_port = 0;
        if !qv.get("raftport").is_empty() {
            raft_port = parse_u16(&qv.get("raftport")).ok_or_else(|| Error("invalid raftport in query".into()))?;
        }
        if host.is_empty() {
            if raft_port != 0 {
                return Err(Error("empty hostname in raft url".into()));
            }
            // Go's parse path resolves the host, which fails for an empty name with this
            // error; return it directly instead of relying on lookup_ip("") failing.
            return Err(Error(format!("lookup {host}: no such host")));
        }
        return Ok(new_v4_hostname(&id, &host, tcp_port, udp_port, raft_port));
    }

    // Go parity: resolve the host once at parse time and keep the resulting IP.
    let mut ip: Option<IpAddr> = None;
    match super::node::lookup_ip(&host) {
        Err(e) => {
            if qv.get("raftport").is_empty() {
                return Err(e);
            }
        }
        Ok(ips) => {
            let first = ips[0];
            ip = Some(match to4(&first) {
                Some(b) => IpAddr::from(b),
                None => first,
            });
        }
    }
    let tcp_port = parse_u16(&u.port()).ok_or_else(|| Error("invalid port".into()))?;
    let mut udp_port = tcp_port;
    if !qv.get("discport").is_empty() {
        udp_port = parse_u16(&qv.get("discport")).ok_or_else(|| Error("invalid discport in query".into()))?;
    }

    // Quorum: raft port.
    if !qv.get("raftport").is_empty() {
        let raft_port = parse_u16(&qv.get("raftport")).ok_or_else(|| Error("invalid raftport in query".into()))?;
        if host.is_empty() {
            return Err(Error("empty hostname in raft url".into()));
        }
        let n = new_v4_hostname(&id, &host, tcp_port, udp_port, raft_port);
        // The record keeps the hostname only (Go parity); the address resolved at parse
        // time is cached on the node so `Node::ip()` does not do DNS.
        if let Some(ip) = ip {
            n.set_parse_ip(ip);
        }
        return Ok(n);
    }
    Ok(new_v4(&id, ip, tcp_port, udp_port))
}

/// Go `enode.HexPubkey`.
pub fn hex_pubkey(h: &str) -> Result<PublicKey, Error> {
    parse_pubkey(h)
}

fn parse_pubkey(input: &str) -> Result<PublicKey, Error> {
    let b = go_hex_decode(input)?;
    if b.len() != 64 {
        return Err(Error(format!("wrong length, want {} hex chars", 128)));
    }
    let mut full = vec![0x4u8];
    full.extend_from_slice(&b);
    crypto::unmarshal_pubkey(&full).map_err(|e| Error(e.to_string()))
}

impl Node {
    fn enode_id_string(&self) -> String {
        let mut scheme = enr::ID::default();
        let _ = self.load(&mut scheme);
        let mut key = Secp256k1::default();
        let _ = self.load(&mut key);
        // Go also takes the first branch for scheme "v4" without a key, where it would panic
        // slicing a nil public key; a verified v4 node always has its key.
        match key.0 {
            Some(k) => hex::encode(&k.to_uncompressed()[1..]),
            None => format!("{}.{}", scheme.0, hex::encode(self.id().0)),
        }
    }

    /// Go `EnodeID` (Quorum): the node's public key in hex (v4) or `<scheme>.<id>`.
    pub fn enode_id(&self) -> String {
        self.enode_id_string()
    }

    /// Go `URLv4`: returns the URL of the node in the enode:// scheme.
    pub fn url_v4(&self) -> String {
        let nodeid = self.enode_id_string();
        let mut u = url::Url { scheme: "enode".into(), ..Default::default() };
        if self.incomplete() {
            u.host = nodeid;
        } else {
            u.user = Some(url::Userinfo::user(&nodeid));
            let host = self.host();
            if !host.is_empty() && host.parse::<IpAddr>().is_err() {
                u.host = join_host_port(&host, &self.tcp().to_string());
            } else {
                // Go net.TCPAddr{IP: n.IP(), Port: n.TCP()}.String()
                let ip = self.ip().map(|ip| ip_string(&ip)).unwrap_or_default();
                u.host = join_host_port(&ip, &self.tcp().to_string());
            }
            if self.udp() != self.tcp() {
                u.raw_query = format!("discport={}", self.udp());
            }
            if self.has_raft_port() {
                let raft_query = format!("raftport={}", self.raft_port());
                if !u.raw_query.is_empty() {
                    u.raw_query = format!("{}&{}", u.raw_query, raft_query);
                } else {
                    u.raw_query = raft_query;
                }
            }
        }
        u.to_string()
    }
}

/// Go `net.JoinHostPort`.
pub fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Go `enode.PubkeyToIDV4`: the v4 node ID of a public key (Keccak-256 of X || Y).
pub fn pubkey_to_id_v4(key: &PublicKey) -> ID {
    let mut e = [0u8; 64];
    e[..32].copy_from_slice(&key.x());
    e[32..].copy_from_slice(&key.y());
    ID(quorum_common::keccak256(&e).0)
}

/// Go `node.Config.parsePersistentNodes` (node/config.go): loads a `static-nodes.json` /
/// `trusted-nodes.json` style list of node URLs. A missing file yields no nodes; unparsable
/// files and entries are skipped, with the Go error text handed to the logger.
pub fn parse_persistent_nodes(path: &std::path::Path) -> Vec<Node> {
    if std::fs::metadata(path).is_err() {
        return Vec::new();
    }
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            crate::log::error_v(&format!("Can't load node list file: {e}"), &[]);
            return Vec::new();
        }
    };
    let list: Vec<String> = match serde_json::from_slice::<Option<Vec<String>>>(&data) {
        Ok(l) => l.unwrap_or_default(),
        Err(e) => {
            crate::log::error_v(&format!("Can't load node list file: {e}"), &[]);
            return Vec::new();
        }
    };
    let mut nodes = Vec::new();
    for url in list {
        if url.is_empty() {
            continue;
        }
        match Node::parse_static(&url) {
            Ok(n) => nodes.push(n),
            Err(e) => crate::log::error_v(&format!("Node URL {url}: {e}\n"), &[]),
        }
    }
    nodes
}
