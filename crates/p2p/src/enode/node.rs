use super::{Error, ID};
use crate::enr::{self, Entry, IdentityScheme, Record};
use crate::netutil::{ip_string, is_multicast, is_unspecified, to4};
use quorum_crypto::PublicKey;
use std::fmt;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Go `errMissingPrefix`.
pub(crate) const ERR_MISSING_PREFIX: &str = "missing 'enr:' prefix for base64-encoded record";

/// Go `net.LookupIP`: all addresses of a host name (a literal address resolves to itself).
pub(crate) fn lookup_ip(host: &str) -> Result<Vec<IpAddr>, Error> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    // Go's `net.LookupIP` accepts an IPv6 literal with a zone ("fe80::1%eth0") and resolves
    // it to the address without the zone; `ToSocketAddrs` rejects the zone suffix.
    if let Some((addr, _)) = host.split_once('%') {
        if let Ok(ip) = addr.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
    }
    let fail = || Error(format!("lookup {host}: no such host"));
    if host.is_empty() {
        return Err(fail());
    }
    let addrs: Vec<IpAddr> = (host, 0u16).to_socket_addrs().map_err(|_| fail())?.map(|a| a.ip()).collect();
    if addrs.is_empty() {
        return Err(fail());
    }
    Ok(addrs)
}

struct NodeInner {
    r: Record,
    id: ID,
    /// Node-level change (KNOWN-ISSUES.md #2): a node parsed for a static/trusted peer list
    /// keeps its DNS name and must not block on DNS in `Node::ip()`; the dial scheduler
    /// resolves it asynchronously through its injected resolver.
    no_blocking_dns: AtomicBool,
    /// The address resolved when `enode.Parse` parsed a DNS hostname (Go's `Node.IP()` did
    /// this lookup; here it is done once at parse time so `Node::ip()` never blocks on DNS).
    parse_ip: std::sync::OnceLock<IpAddr>,
}

/// Go `enode.Node`: represents a host on the network. The fields of Node are immutable;
/// cloning is cheap.
#[derive(Clone)]
pub struct Node(Arc<NodeInner>);

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id && self.0.r == other.0.r
    }
}
impl Eq for Node {}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Node({})", self)
    }
}

impl Node {
    pub(crate) fn from_parts(r: Record, id: ID) -> Node {
        Node(Arc::new(NodeInner { r, id, no_blocking_dns: AtomicBool::new(false), parse_ip: std::sync::OnceLock::new() }))
    }

    /// Go `enode.New`: creates a node from a node record, verifying its signature with the
    /// given identity scheme.
    pub fn new(valid_schemes: &dyn IdentityScheme, r: &Record) -> Result<Node, Error> {
        valid_schemes.verify(r, r.signature().unwrap_or(&[]))?;
        let addr = valid_schemes.node_addr(r).unwrap_or_default();
        let n = addr.len().min(32);
        if n != 32 {
            return Err(Error(format!("invalid node ID length {}, need {}", n, 32)));
        }
        let mut id = ID::default();
        id.0.copy_from_slice(&addr[..32]);
        Ok(Node::from_parts(r.clone(), id))
    }

    /// Go `enode.MustParse`: parses with the default schemes and panics on error.
    pub fn must_parse(rawurl: &str) -> Node {
        Node::parse(super::valid_schemes(), rawurl).unwrap_or_else(|e| panic!("invalid node: {e}"))
    }

    /// Node-level change (KNOWN-ISSUES.md #2): parses a node designator for a static/trusted
    /// node list, keeping a DNS hostname in the record instead of resolving it once. ENR
    /// input is parsed as in `parse`.
    pub fn parse_static(input: &str) -> Result<Node, Error> {
        let n = if input.starts_with("enode://") {
            super::parse_v4_static(input)?
        } else {
            Node::parse(super::valid_schemes(), input)?
        };
        n.mark_static();
        Ok(n)
    }

    /// Marks a node parsed for a static/trusted peer list (KNOWN-ISSUES.md #2).
    pub(crate) fn mark_static(&self) {
        self.0.no_blocking_dns.store(true, Ordering::SeqCst);
    }

    /// Records the IP resolved at parse time for a hostname node (see `Node::ip`).
    pub(crate) fn set_parse_ip(&self, ip: IpAddr) {
        let _ = self.0.parse_ip.set(ip);
    }

    /// Go `enode.Parse`: parses a node designator (`enode://` URL or `enr:` text).
    pub fn parse(valid_schemes: &dyn IdentityScheme, input: &str) -> Result<Node, Error> {
        if input.starts_with("enode://") {
            return super::parse_v4(input);
        }
        if !input.starts_with("enr:") {
            return Err(Error(ERR_MISSING_PREFIX.into()));
        }
        let bin = quorum_common::base64::RAW_URL.decode(input[4..].as_bytes()).map_err(|e| Error(e.to_string()))?;
        let r = Record::decode(&bin)?;
        Node::new(valid_schemes, &r)
    }

    /// Go `ID`.
    pub fn id(&self) -> ID {
        self.0.id
    }

    /// Go `Seq`.
    pub fn seq(&self) -> u64 {
        self.0.r.seq()
    }

    /// Go `Incomplete`: whether the node is missing the IP address. A node parsed for a
    /// static/trusted list (`parse_static`) with a DNS hostname has its address in the
    /// hostname, so it is not incomplete even before the dial scheduler resolves it (its
    /// URL must keep the name; KNOWN-ISSUES.md #2).
    pub fn incomplete(&self) -> bool {
        if self.ip().is_some() {
            return false;
        }
        if self.0.no_blocking_dns.load(Ordering::SeqCst) && !self.host().is_empty() {
            return false;
        }
        !self.has_raft_port() || (self.host().is_empty() && self.has_raft_port())
    }

    /// Go `Load`: retrieves an entry from the underlying record.
    pub fn load<E: Entry + ?Sized>(&self, k: &mut E) -> Result<(), enr::Error> {
        self.0.r.load(k)
    }

    /// Go `IP`: the IP address of the node. This never does DNS: it returns the address
    /// stored in the record or the address resolved once when `enode.Parse` parsed the
    /// hostname. A hostname record with neither (a static/trusted peer kept by
    /// `parse_static`, an unresolved raft URL) yields `None`; the dial scheduler resolves
    /// static names through its injected resolver off the async workers
    /// (KNOWN-ISSUES.md #2).
    pub fn ip(&self) -> Option<IpAddr> {
        self.load_ip().or_else(|| self.0.parse_ip.get().copied())
    }

    /// Go `Node.IP()` for synchronous callers that need the address of a hostname node now
    /// (raft `newAddress` / `isNodeAlreadyInCluster`, permission node contracts): when the
    /// record carries a hostname it is looked up here, falling back to `ip()` if the name does
    /// not resolve, exactly like Go's `IP()`. `Node::ip()` itself never does DNS
    /// (KNOWN-ISSUES.md #2); async dial paths keep using the dial scheduler's resolver.
    pub fn resolve_ip(&self) -> Option<IpAddr> {
        let host = self.host();
        if !host.is_empty() {
            if let Ok(ips) = lookup_ip(&host) {
                if let Some(ip) = ips.first() {
                    return Some(match to4(ip) {
                        Some(b) => IpAddr::from(b),
                        None => *ip,
                    });
                }
            }
        }
        self.ip()
    }

    /// The IP stored in the record, without resolving a hostname entry: the non-blocking
    /// accessor for async paths (the dial scheduler resolves hostnames via its own resolver).
    pub(crate) fn stored_ip(&self) -> Option<IpAddr> {
        self.load_ip()
    }

    fn load_ip(&self) -> Option<IpAddr> {
        let mut ip4 = enr::Ipv4::default();
        if self.load(&mut ip4).is_ok() {
            return Some(IpAddr::V4(ip4.0));
        }
        let mut ip6 = enr::Ipv6::default();
        if self.load(&mut ip6).is_ok() {
            return Some(IpAddr::V6(ip6.0));
        }
        None
    }

    /// Go `Host` (Quorum): the hostname entry, or "".
    pub fn host(&self) -> String {
        let mut h = enr::Hostname::default();
        let _ = self.load(&mut h);
        h.0
    }

    /// Go `UDP`.
    pub fn udp(&self) -> u16 {
        let mut p = enr::Udp::default();
        let _ = self.load(&mut p);
        p.0
    }

    /// Go `RaftPort` (Quorum).
    pub fn raft_port(&self) -> u16 {
        let mut p = enr::RaftPort::default();
        match self.load(&mut p) {
            Ok(()) => p.0,
            Err(_) => 0,
        }
    }

    /// Go `HasRaftPort` (Quorum).
    pub fn has_raft_port(&self) -> bool {
        self.raft_port() > 0
    }

    /// Go `TCP`.
    pub fn tcp(&self) -> u16 {
        let mut p = enr::Tcp::default();
        let _ = self.load(&mut p);
        p.0
    }

    /// Go `Pubkey`: the secp256k1 public key of the node, if present.
    pub fn pubkey(&self) -> Option<PublicKey> {
        let mut k = super::Secp256k1::default();
        self.load(&mut k).ok()?;
        k.0
    }

    /// Go `Record`: a copy of the underlying record.
    pub fn record(&self) -> Record {
        self.0.r.clone()
    }

    pub(crate) fn record_ref(&self) -> &Record {
        &self.0.r
    }

    /// Go `ValidateComplete`: checks whether the node has a valid IP and UDP port.
    pub fn validate_complete(&self) -> Result<(), Error> {
        if self.incomplete() {
            return Err(Error("missing IP address".into()));
        }
        if self.udp() == 0 {
            return Err(Error("missing UDP port".into()));
        }
        let Some(ip) = self.ip() else { return Err(Error("missing IP address".into())) };
        if is_multicast(&ip) || is_unspecified(&ip) {
            return Err(Error("invalid IP (multicast/unspecified)".into()));
        }
        // Validate the node key (on curve, etc.).
        let mut key = super::Secp256k1::default();
        self.load(&mut key)?;
        Ok(())
    }

    /// Go `MarshalText`.
    pub fn marshal_text(&self) -> String {
        self.to_string()
    }

    /// Go `UnmarshalText`.
    pub fn unmarshal_text(text: &str) -> Result<Node, Error> {
        Node::parse(super::valid_schemes(), text)
    }

    /// Go `isNewV4`: true for nodes created by `NewV4`.
    pub(crate) fn is_new_v4(&self) -> bool {
        let mut k = super::S256Raw::default();
        self.0.r.identity_scheme().is_empty()
            && self.0.r.load(&mut k).is_ok()
            && self.0.r.signature().map_or(true, |s| s.is_empty())
    }
}

impl fmt::Display for Node {
    /// Go `String`: `enode://` URL for v4-compat nodes, `enr:` base64 otherwise.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_new_v4() {
            return f.write_str(&self.url_v4());
        }
        let enc = self.0.r.raw();
        write!(f, "enr:{}", quorum_common::base64::RAW_URL.encode(enc))
    }
}

pub(crate) fn go_ip(ip: &IpAddr) -> String {
    ip_string(ip)
}
