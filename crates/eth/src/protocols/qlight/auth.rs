//! Port of `eth/protocols/qlight/auth.go`.

use super::peer::Peer;
use quorum_p2p::peer_error::DiscReason;
use std::sync::Arc;
use std::time::Duration;

/// Go ticker period of the periodic auth check.
pub const AUTH_CHECK_INTERVAL: Duration = Duration::from_secs(30);

impl Peer {
    /// Go `PeriodicAuthCheck`: re-authorizes the peer's token every 30 s until the peer is
    /// closed; a peer that fails the check is disconnected.
    pub async fn periodic_auth_check(self: Arc<Self>) {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + AUTH_CHECK_INTERVAL, AUTH_CHECK_INTERVAL);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    quorum_log::debug!("Performing periodic auth check", "peer" => crate::handler::short_id(self.id()));
                    let f = self.periodic_auth_func.lock().unwrap().clone();
                    if let Some(f) = f {
                        if let Err(e) = f().await {
                            quorum_log::error!("Disconnecting peer due to periodic auth check", "peer" => crate::handler::short_id(self.id()), "err" => e);
                            self.peer.disconnect(DiscReason::DiscAuthError).await;
                        }
                    }
                }
                _ = self.term().wait() => return,
            }
        }
    }
}
