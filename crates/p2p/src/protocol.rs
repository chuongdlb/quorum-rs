//! Port of `p2p/protocol.go`.

use crate::enode::{NodeIterator, ID};
use crate::enr::Entry;
use crate::message::MsgReadWriter;
use crate::peer::Peer;
use crate::peer_error::Result;
use crate::util::BoxFuture;
use quorum_rlp::{RlpDecodable, RlpEncodable};
use std::fmt;
use std::sync::Arc;

/// Go `Protocol.Run`: starts the protocol on a peer. It must block until the protocol is
/// finished; returning `Err` (or `Ok`) disconnects the peer.
pub type RunFn = Arc<dyn Fn(Arc<Peer>, Arc<dyn MsgReadWriter>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Represents a P2P subprotocol implementation.
#[derive(Clone)]
pub struct Protocol {
    /// Name should contain the official protocol name, often a three-letter word.
    pub name: String,
    /// Version should contain the version number of the protocol.
    pub version: u64,
    /// Length should contain the number of message codes used by the protocol.
    pub length: u64,
    pub run: RunFn,
    /// Go `NodeInfo`: retrieves metadata about the protocol (nil means none).
    pub node_info: Option<Arc<dyn Fn() -> serde_json::Value + Send + Sync>>,
    /// Go `PeerInfo`: retrieves metadata about a peer; `None` result means "handshake".
    pub peer_info: Option<Arc<dyn Fn(ID) -> Option<serde_json::Value> + Send + Sync>>,
    /// Go `DialCandidates`: an iterator of nodes to dial for this protocol.
    pub dial_candidates: Option<Arc<dyn NodeIterator>>,
    /// Go `Attributes`: ENR entries advertised by this protocol.
    pub attributes: Vec<Arc<dyn Entry + Send + Sync>>,
}

impl Protocol {
    pub fn new(name: &str, version: u64, length: u64, run: RunFn) -> Protocol {
        Protocol { name: name.to_string(), version, length, run, node_info: None, peer_info: None, dial_candidates: None, attributes: vec![] }
    }

    pub(crate) fn cap(&self) -> Cap {
        Cap { name: self.name.clone(), version: self.version }
    }
}

/// Cap is the structure of a peer capability.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "p2p.Cap")]
pub struct Cap {
    #[rlp(go_name = "Name")]
    pub name: String,
    #[rlp(go_name = "Version")]
    pub version: u64,
}

impl fmt::Display for Cap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.name, self.version)
    }
}

/// Wraps an async closure as a [`RunFn`].
pub fn run_fn<F, Fut>(f: F) -> RunFn
where
    F: Fn(Arc<Peer>, Arc<dyn MsgReadWriter>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    Arc::new(move |p, rw| Box::pin(f(p, rw)))
}
