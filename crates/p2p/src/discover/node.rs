//! Port of `p2p/discover/node.go`.

use super::v4wire::Pubkey;
use crate::enode::Node;
use std::net::{IpAddr, SocketAddr};
use std::time::Instant;

/// Go `discover.node`: a node in the table, with table bookkeeping.
#[derive(Clone, Debug)]
pub struct DNode {
    pub node: Node,
    /// time when the node was added to the table
    pub added_at: Option<Instant>,
    /// how often liveness was checked
    pub liveness_checks: u32,
}

impl DNode {
    /// Go `wrapNode`.
    pub fn wrap(n: &Node) -> DNode {
        DNode { node: n.clone(), added_at: None, liveness_checks: 0 }
    }

    pub fn id(&self) -> crate::enode::ID {
        self.node.id()
    }

    pub fn ip(&self) -> Option<IpAddr> {
        self.node.ip().map(super::canon_ip)
    }

    pub fn seq(&self) -> u64 {
        self.node.seq()
    }

    /// Go `addr`: the UDP address; the IP may be absent.
    pub fn addr(&self) -> UdpAddr {
        UdpAddr { ip: self.ip(), port: self.node.udp() }
    }
}

/// Go `*net.UDPAddr` (the IP may be nil).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpAddr {
    pub ip: Option<IpAddr>,
    pub port: u16,
}

impl UdpAddr {
    pub fn socket(&self) -> Option<SocketAddr> {
        self.ip.map(|ip| SocketAddr::new(ip, self.port))
    }
}

impl From<SocketAddr> for UdpAddr {
    fn from(a: SocketAddr) -> Self {
        let a = super::canon_addr(a);
        UdpAddr { ip: Some(a.ip()), port: a.port() }
    }
}

impl std::fmt::Display for UdpAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.ip {
            Some(ip) => write!(f, "{}", SocketAddr::new(ip, self.port)),
            None => write!(f, ":{}", self.port),
        }
    }
}

/// Go `wrapNodes`.
pub fn wrap_nodes(ns: &[Node]) -> Vec<DNode> {
    ns.iter().map(DNode::wrap).collect()
}

/// Go `unwrapNodes`.
pub fn unwrap_nodes(ns: &[DNode]) -> Vec<Node> {
    ns.iter().map(|n| n.node.clone()).collect()
}

/// Go `encPubkey` (the same 64-byte encoding as `v4wire.Pubkey`).
pub type EncPubkey = Pubkey;
