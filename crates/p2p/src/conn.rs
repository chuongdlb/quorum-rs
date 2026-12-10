//! The `conn` type of `p2p/server.go`: a connection with its flags, node and negotiated caps.

use crate::enode::Node;
use crate::message::{Msg, MsgReader, MsgWriter};
use crate::peer_error::{DiscReason, Error, Result};
use crate::protocol::Cap;
use crate::transport::Transport;
use crate::util::BoxFuture;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

/// Go `connFlag`.
pub type ConnFlag = i32;
pub const DYN_DIALED_CONN: ConnFlag = 1 << 0;
pub const STATIC_DIALED_CONN: ConnFlag = 1 << 1;
pub const INBOUND_CONN: ConnFlag = 1 << 2;
pub const TRUSTED_CONN: ConnFlag = 1 << 3;

/// Go `connFlag.String`.
pub fn flags_string(f: ConnFlag) -> String {
    let mut s = String::new();
    if f & TRUSTED_CONN != 0 {
        s += "-trusted";
    }
    if f & DYN_DIALED_CONN != 0 {
        s += "-dyndial";
    }
    if f & STATIC_DIALED_CONN != 0 {
        s += "-staticdial";
    }
    if f & INBOUND_CONN != 0 {
        s += "-inbound";
    }
    if !s.is_empty() {
        s.remove(0);
    }
    s
}

/// A `net.Addr`: a TCP endpoint or the in-memory pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addr {
    Tcp(SocketAddr),
    Pipe,
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Addr::Tcp(a) => a.fmt(f),
            Addr::Pipe => f.write_str("pipe"),
        }
    }
}

/// A network connection together with its endpoint addresses (Go `net.Conn`).
pub struct NetConn {
    pub stream: crate::transport::BoxStream,
    pub local: Addr,
    pub remote: Addr,
}

impl NetConn {
    /// Wraps a TCP stream.
    pub fn from_tcp(s: tokio::net::TcpStream) -> std::io::Result<NetConn> {
        let local = crate::discover::canon_addr(s.local_addr()?);
        let remote = crate::discover::canon_addr(s.peer_addr()?);
        let _ = s.set_nodelay(true);
        Ok(NetConn { stream: Box::new(s), local: Addr::Tcp(local), remote: Addr::Tcp(remote) })
    }
}

/// Go `conn`.
pub struct Conn {
    pub(crate) local_addr: Addr,
    pub(crate) remote_addr: Addr,
    pub(crate) transport: Option<Arc<dyn Transport>>,
    pub(crate) node: Node,
    pub(crate) flags: AtomicI32,
    /// valid after the protocol handshake
    pub(crate) caps: Vec<Cap>,
    /// valid after the protocol handshake
    pub(crate) name: String,
}

impl Conn {
    pub fn new(local_addr: Addr, remote_addr: Addr, transport: Option<Arc<dyn Transport>>, node: Node, flags: ConnFlag) -> Conn {
        Conn { local_addr, remote_addr, transport, node, flags: AtomicI32::new(flags), caps: vec![], name: String::new() }
    }

    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Go `conn.is`.
    pub fn is(&self, f: ConnFlag) -> bool {
        self.flags.load(Ordering::SeqCst) & f != 0
    }

    /// Go `conn.set`.
    pub fn set(&self, f: ConnFlag, val: bool) {
        if val {
            self.flags.fetch_or(f, Ordering::SeqCst);
        } else {
            self.flags.fetch_and(!f, Ordering::SeqCst);
        }
    }

    pub fn flags(&self) -> ConnFlag {
        self.flags.load(Ordering::SeqCst)
    }

    /// Go `conn.close(err)`: closes the underlying transport.
    pub async fn close(&self, err: &Error) {
        if let Some(t) = &self.transport {
            t.close(err).await;
        }
    }

    /// Go `close(DiscReason)`.
    pub async fn close_reason(&self, r: DiscReason) {
        self.close(&Error::Disc(r)).await
    }
}

impl fmt::Display for Conn {
    /// Go `conn.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = flags_string(self.flags());
        if self.node.id() != crate::enode::ID::default() {
            s += " ";
            s += &self.node.id().to_string();
        }
        s += " ";
        s += &self.remote_addr.to_string();
        f.write_str(&s)
    }
}

impl MsgReader for Conn {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move {
            match &self.transport {
                Some(t) => t.read_msg().await,
                None => Err(Error::Eof),
            }
        })
    }
}

impl MsgWriter for Conn {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match &self.transport {
                Some(t) => t.write_msg(msg).await,
                None => Err(Error::Eof),
            }
        })
    }
}
