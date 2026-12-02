//! Port of `p2p/discover`: the Node Discovery Protocol v4 (and v5).

pub mod lookup;
pub mod ntp;
pub mod table;
pub mod v4_udp;
pub mod v4wire;
pub mod v5_udp;
pub mod v5wire;

mod node;

#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod v4_udp_tests;
#[cfg(test)]
mod v4_lookup_tests;
#[cfg(test)]
mod v5_udp_tests;

pub use node::DNode;
pub use table::Table;
pub use v4_udp::{listen_v4, UdpV4};
pub use v5_udp::{listen_v5, TalkRequestHandler, UdpV5};

use crate::enode::Node;
use crate::enr::IdentityScheme;
use crate::netutil::Netlist;
use crate::util::BoxFuture;
use quorum_common::mclock::Clock;
use quorum_crypto::PrivateKey;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Errors of the discovery protocol; `Display` is the Go error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscError {
    /// Go `errExpired`.
    Expired,
    /// Go `errUnsolicitedReply`.
    UnsolicitedReply,
    /// Go `errUnknownNode`.
    UnknownNode,
    /// Go `errTimeout`.
    Timeout,
    /// Go `errClockWarp`.
    ClockWarp,
    /// Go `errClosed`.
    Closed,
    /// Go `errLowPort`.
    LowPort,
    Other(String),
}

impl std::fmt::Display for DiscError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DiscError::Expired => "expired",
            DiscError::UnsolicitedReply => "unsolicited reply",
            DiscError::UnknownNode => "unknown node",
            DiscError::Timeout => "RPC timeout",
            DiscError::ClockWarp => "reply deadline too far in the future",
            DiscError::Closed => "socket closed",
            DiscError::LowPort => "low port",
            DiscError::Other(s) => s,
        })
    }
}

impl std::error::Error for DiscError {}

impl DiscError {
    pub fn other(s: impl Into<String>) -> DiscError {
        DiscError::Other(s.into())
    }
}

/// Go `UDPConn`: a network connection on which discovery runs.
pub trait UdpConn: Send + Sync {
    /// Reads a packet; IPv4-mapped IPv6 sender addresses are returned as IPv4.
    fn read_from_udp<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>>;
    fn write_to_udp<'a>(&'a self, b: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>>;
    fn close(&self) -> io::Result<()>;
    fn local_addr(&self) -> SocketAddr;
}

/// Go `ReadPacket`: a packet read from the network.
#[derive(Clone, Debug)]
pub struct ReadPacket {
    pub data: Vec<u8>,
    pub addr: SocketAddr,
}

/// Go `Config`: the settings for the discovery protocols.
#[derive(Default)]
pub struct Config {
    pub private_key: Option<PrivateKey>,
    /// network whitelist
    pub net_restrict: Option<Netlist>,
    /// list of bootstrap nodes
    pub bootnodes: Vec<Node>,
    /// unhandled packets are sent on this channel
    pub unhandled: Option<mpsc::Sender<ReadPacket>>,
    /// allowed identity schemes
    pub valid_schemes: Option<Arc<dyn IdentityScheme + Send + Sync>>,
    pub clock: Option<Arc<dyn Clock>>,
}

/// Canonical form of an address: IPv4-mapped IPv6 addresses become IPv4 (Go's `net.IP.Equal`
/// treats both forms as the same address).
pub fn canon_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(a),
        },
        v => v,
    }
}

pub fn canon_addr(a: SocketAddr) -> SocketAddr {
    SocketAddr::new(canon_ip(a.ip()), a.port())
}

/// A [`UdpConn`] over a tokio UDP socket.
pub struct TokioUdp {
    /// The socket; taken by `close`, so that it is really closed (Go's `UDPConn.Close` closes
    /// the descriptor) once the reads and writes in flight have ended.
    sock: std::sync::Mutex<Option<Arc<tokio::net::UdpSocket>>>,
    local: SocketAddr,
    closed: crate::util::Signal,
}

impl TokioUdp {
    pub fn new(sock: tokio::net::UdpSocket) -> TokioUdp {
        let local = sock.local_addr().unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        TokioUdp { sock: std::sync::Mutex::new(Some(Arc::new(sock))), local, closed: crate::util::Signal::new() }
    }

    pub async fn bind(addr: SocketAddr) -> io::Result<TokioUdp> {
        Ok(TokioUdp::new(tokio::net::UdpSocket::bind(addr).await?))
    }

    fn socket(&self) -> Option<Arc<tokio::net::UdpSocket>> {
        self.sock.lock().unwrap().clone()
    }
}

impl UdpConn for TokioUdp {
    fn read_from_udp<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<(usize, SocketAddr)>> {
        Box::pin(async move {
            let Some(sock) = self.socket() else {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "use of closed network connection"));
            };
            tokio::select! {
                r = sock.recv_from(buf) => r.map(|(n, a)| (n, canon_addr(a))),
                _ = self.closed.wait() => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "use of closed network connection")),
            }
        })
    }

    fn write_to_udp<'a>(&'a self, b: &'a [u8], addr: SocketAddr) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async move {
            let Some(sock) = self.socket() else {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "use of closed network connection"));
            };
            // A dual-stack socket needs IPv4 destinations in mapped form; a v4 socket needs plain.
            let addr = match (self.local.is_ipv6(), addr.ip()) {
                (true, IpAddr::V4(v4)) => SocketAddr::new(IpAddr::V6(v4.to_ipv6_mapped()), addr.port()),
                _ => addr,
            };
            sock.send_to(b, addr).await
        })
    }

    fn close(&self) -> io::Result<()> {
        self.closed.fire();
        self.sock.lock().unwrap().take();
        Ok(())
    }

    fn local_addr(&self) -> SocketAddr {
        self.local
    }
}

/// A small PRNG standing in for Go's `math/rand.Rand` (the sequence is not Go's).
pub(crate) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn seed(&mut self, seed: u64) {
        self.0 = seed ^ 0x9E37_79B9_7F4A_7C15;
    }

    pub fn next_u64(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Go `Intn`: uniform in [0, n).
    pub fn intn(&mut self, n: usize) -> usize {
        assert!(n > 0, "invalid argument to Intn");
        (self.next_u64() % n as u64) as usize
    }

    /// Go `Int63n`.
    pub fn int63n(&mut self, n: i64) -> i64 {
        assert!(n > 0, "invalid argument to Int63n");
        ((self.next_u64() >> 1) % n as u64) as i64
    }

    /// Go `Perm`.
    pub fn perm(&mut self, n: usize) -> Vec<usize> {
        let mut m: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            let j = self.intn(i + 1);
            m.swap(i, j);
        }
        m
    }
}

pub(crate) fn random_seed() -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("system randomness unavailable");
    u64::from_be_bytes(b)
}

/// The default identity schemes (`enode.ValidSchemes`) as an owned value.
pub struct ValidSchemes;

impl IdentityScheme for ValidSchemes {
    fn verify(&self, r: &crate::enr::Record, sig: &[u8]) -> Result<(), crate::enr::Error> {
        crate::enode::valid_schemes().verify(r, sig)
    }

    fn node_addr(&self, r: &crate::enr::Record) -> Option<Vec<u8>> {
        crate::enode::valid_schemes().node_addr(r)
    }
}

/// `enode.ValidSchemesForTesting` (also accepts the "null" scheme) as an owned value.
#[cfg(test)]
pub struct ValidSchemesForTesting;

#[cfg(test)]
impl IdentityScheme for ValidSchemesForTesting {
    fn verify(&self, r: &crate::enr::Record, sig: &[u8]) -> Result<(), crate::enr::Error> {
        crate::enode::valid_schemes_for_testing().verify(r, sig)
    }

    fn node_addr(&self, r: &crate::enr::Record) -> Option<Vec<u8>> {
        crate::enode::valid_schemes_for_testing().node_addr(r)
    }
}
