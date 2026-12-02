//! Port of `consensus/protocol.go` (Quorum).

use quorum_common::Address;
use quorum_types::Block;
use std::collections::HashMap;
use std::sync::Arc;

// Constants to match up protocol versions and messages
// istanbul/99 was added to accommodate new eth/64 handshake status data with fork id
// this is for backward compatibility which allows a mixed old/new istanbul node network
// istanbul/64 will continue using old status data as eth/63
pub const ETH63: u64 = 63;
pub const ETH64: u64 = 64;
pub const ETH65: u64 = 65;
pub const ETH66: u64 = 66;
pub const ISTANBUL64: u64 = 64;
pub const ISTANBUL99: u64 = 99;
/// this istanbul subprotocol will be registered in addition to "eth"
pub const ISTANBUL100: u64 = 100;

/// Protocol defines the protocol of the consensus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Protocol {
    /// Official short name of the protocol used during capability negotiation.
    pub name: String,
    /// Supported versions of the eth protocol (first is primary).
    pub versions: Vec<u64>,
    /// Number of implemented message corresponding to different protocol versions.
    pub lengths: HashMap<u64, u64>,
}

fn protocol(name: &str, versions: &[u64], lengths: &[(u64, u64)]) -> Protocol {
    Protocol { name: name.to_string(), versions: versions.to_vec(), lengths: lengths.iter().copied().collect() }
}

/// Go `IstanbulProtocol`. istanbul/100 has to have 22 message to be backwards compatible
/// although at the p2p layer it only has 1 message with msg.Code 17.
pub fn istanbul_protocol() -> Protocol {
    protocol("istanbul", &[ISTANBUL100, ISTANBUL99, ISTANBUL64], &[(ISTANBUL100, 22), (ISTANBUL99, 18), (ISTANBUL64, 18)])
}

/// Go `CliqueProtocol`.
pub fn clique_protocol() -> Protocol {
    protocol("eth", &[ETH66, ETH65, ETH64, ETH63], &[(ETH65, 17), (ETH64, 17), (ETH63, 17)])
}

/// Go `EthProtocol`. Default: Keep up-to-date with eth/protocol.go.
pub fn eth_protocol() -> Protocol {
    protocol("eth", &[ETH66, ETH65, ETH64, ETH63], &[(ETH65, 17), (ETH64, 17), (ETH63, 17)])
}

/// Go `NorewardsProtocol`.
pub fn norewards_protocol() -> Protocol {
    protocol("Norewards", &[0], &[(0, 0)])
}

/// Go `Broadcaster`: the interface to enqueue blocks to fetcher and find peer.
pub trait Broadcaster: Send + Sync {
    /// Enqueue add a block into fetcher queue.
    fn enqueue(&self, id: &str, block: Arc<Block>);
    /// FindPeers retrieves peers by addresses.
    fn find_peers(&self, addrs: &HashMap<Address, bool>) -> HashMap<Address, Arc<dyn Peer>>;
}

/// Go `Peer`: the interface to communicate with peer.
pub trait Peer: Send + Sync {
    /// Send sends the message to this peer.
    fn send(&self, msgcode: u64, data: &dyn quorum_rlp::Encodable) -> Result<(), Error>;

    /// SendConsensus sends the message to this p2p peer using the consensus specific devp2p
    /// subprotocol.
    fn send_consensus(&self, msgcode: u64, data: &dyn quorum_rlp::Encodable) -> Result<(), Error>;

    /// SendQBFTConsensus is used to send consensus subprotocol messages from an "eth" peer
    /// without encoding the payload.
    fn send_qbft_consensus(&self, msgcode: u64, payload: &[u8]) -> Result<(), Error>;
}

use crate::Error;

