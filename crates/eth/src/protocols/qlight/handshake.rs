//! Port of `eth/protocols/qlight/handshake.go`.

use super::peer::Peer;
use super::protocol::*;
use quorum_p2p::message::send;
use quorum_p2p::peer_error::{DiscReason, Error, Result};
use std::time::Duration;

/// Go `handshakeTimeout`: the maximum allowed time for the qlight handshake to complete before
/// dropping the connection as malicious.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

impl Peer {
    /// Go `QLightHandshake`: sends our status (role, PSI and token) while reading the remote
    /// one, then records the remote's.
    pub async fn qlight_handshake(&self, server: bool, psi: &str, token: &str) -> Result<()> {
        let send_status = async {
            send(&*self.rw, QLIGHT_STATUS_MSG, &QLightStatusData { protocol_version: self.version(), server, psi: psi.to_string(), token: token.to_string() }).await
        };
        let joined = async { tokio::try_join!(send_status, self.read_qlight_status()) };
        let status = match tokio::time::timeout(HANDSHAKE_TIMEOUT, joined).await {
            Ok(r) => r?.1,
            Err(_) => return Err(Error::Disc(DiscReason::DiscReadTimeout)),
        };
        self.set_qlight_status(status.server, status.psi, status.token);
        Ok(())
    }

    /// Go `readQLightStatus`: reads the remote handshake message.
    async fn read_qlight_status(&self) -> Result<QLightStatusData> {
        let msg = self.rw.read_msg().await?;
        if msg.code != QLIGHT_STATUS_MSG {
            return Err(Error::msg(format!("{ERR_NO_STATUS_MSG}: second msg has code {:x} (!= {:x})", msg.code, QLIGHT_STATUS_MSG)));
        }
        if msg.size > MAX_MESSAGE_SIZE {
            return Err(Error::msg(format!("Message too long: {} > {}", msg.size, MAX_MESSAGE_SIZE)));
        }
        // Decode the handshake and make sure everything matches
        let status: QLightStatusData = msg.decode().map_err(|e| Error::msg(format!("{ERR_DECODE}: msg {msg}: {e}")))?;
        if !status.server && status.psi.is_empty() {
            return Err(Error::msg("client connected without specifying PSI"));
        }
        Ok(status)
    }
}
