//! Port of `eth/protocols/eth/handshake.go`.

use super::peer::Peer;
use super::protocol::*;
use quorum_common::{Hash, U256};
use quorum_core::forkid;
use quorum_p2p::message::send;
use quorum_p2p::peer_error::{DiscReason, Error, Result};
use std::time::Duration;

/// The maximum allowed time for the `eth` handshake to complete before dropping the
/// connection as malicious.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

impl Peer {
    /// Go `Handshake`: executes the eth protocol handshake, negotiating version number,
    /// network IDs, difficulties, head and genesis blocks.
    pub async fn handshake(&self, network: u64, td: U256, head: Hash, genesis: Hash, fork_id: forkid::ID, fork_filter: &forkid::Filter) -> Result<()> {
        // Send out own handshake concurrently with reading the remote one
        let send_status = async {
            send(
                &*self.rw,
                STATUS_MSG,
                &StatusPacket { protocol_version: self.version(), network_id: network, td, head, genesis, fork_id: ForkId(fork_id) },
            )
            .await
        };
        let read_status = self.read_status(network, genesis, fork_filter);
        let joined = async { tokio::try_join!(send_status, read_status) };
        let status = match tokio::time::timeout(HANDSHAKE_TIMEOUT, joined).await {
            Ok(r) => r?.1,
            Err(_) => return Err(Error::Disc(DiscReason::DiscReadTimeout)),
        };
        self.set_head(status.head, status.td);

        // TD at mainnet block #7753254 is 76 bits. If it becomes 100 million times larger,
        // it will still fit within 100 bits
        let tdlen = status.td.bit_len();
        if tdlen > 100 {
            return Err(Error::msg(format!("too large total difficulty: bitlen {tdlen}")));
        }
        Ok(())
    }

    /// Go `readStatus`: reads the remote handshake message.
    async fn read_status(&self, network: u64, genesis: Hash, fork_filter: &forkid::Filter) -> Result<StatusPacket> {
        let msg = self.rw.read_msg().await?;
        if msg.code != STATUS_MSG {
            return Err(Error::msg(format!("{ERR_NO_STATUS_MSG}: first msg has code {:x} (!= {:x})", msg.code, STATUS_MSG)));
        }
        if msg.size > MAX_MESSAGE_SIZE {
            return Err(Error::msg(format!("{ERR_MSG_TOO_LARGE}: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
        }
        // Decode the handshake and make sure everything matches
        let status: StatusPacket = quorum_rlp::decode(&msg.payload).map_err(|e| Error::msg(format!("{ERR_DECODE}: message {msg}: {e}")))?;
        if status.network_id != network {
            return Err(Error::msg(format!("{ERR_NETWORK_ID_MISMATCH}: {} (!= {})", status.network_id, network)));
        }
        if status.protocol_version != self.version() && status.protocol_version != 99 {
            return Err(Error::msg(format!("{ERR_PROTOCOL_VERSION_MISMATCH}: {} (!= {})", status.protocol_version, self.version())));
        }
        if status.genesis != genesis {
            return Err(Error::msg(format!("{ERR_GENESIS_MISMATCH}: {:x} (!= {:x})", status.genesis, genesis)));
        }
        if let Err(e) = fork_filter(status.fork_id.0) {
            return Err(Error::msg(format!("{ERR_FORK_ID_REJECTED}: {e}")));
        }
        Ok(status)
    }
}
