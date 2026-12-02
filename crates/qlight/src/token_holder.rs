//! Port of `qlight/token_holder.go`: the qlight client's holder of the auth token.
//!
//! The token manager plugin (plugin system, out of scope) is not ported: a holder is always the
//! plugin-less Go holder (`NewTokenHolder(psi, nil)` of the `none` and `external` token
//! management strategies), so the token is only changed by [`TokenHolder::set_current_token`] and
//! never refreshed (Go: "token plugin is missing, no update possible").

use async_trait::async_trait;
use std::sync::{Arc, Mutex};

/// Go `RunningPeerAuthUpdater`.
#[async_trait]
pub trait RunningPeerAuthUpdater: Send + Sync {
    /// Go `UpdateTokenForRunningQPeers`.
    async fn update_token_for_running_q_peers(&self, token: &str) -> Result<(), String>;
}

/// Go `TokenHolder`.
pub struct TokenHolder {
    token: Mutex<String>,
    psi: String,
    peer_updater: Mutex<Option<Arc<dyn RunningPeerAuthUpdater>>>,
}

impl TokenHolder {
    /// Go `NewTokenHolder(psi, nil)` (no plugin manager).
    pub fn new(psi: &str) -> Arc<TokenHolder> {
        Arc::new(TokenHolder { token: Mutex::new(String::new()), psi: psi.to_string(), peer_updater: Mutex::new(None) })
    }

    /// The private state identifier the holder was created for (used by the plugin in Go).
    pub fn psi(&self) -> &str {
        &self.psi
    }

    /// Go `SetPeerUpdater`.
    pub fn set_peer_updater(&self, peer_updater: Arc<dyn RunningPeerAuthUpdater>) {
        *self.peer_updater.lock().unwrap() = Some(peer_updater);
    }

    /// Go `HttpCredentialsProvider`.
    pub fn http_credentials_provider(&self) -> String {
        self.current_token()
    }

    /// Go `CurrentToken` of a holder without a plugin.
    pub fn current_token(&self) -> String {
        quorum_log::warn!("token plugin is missing, no update possible");
        self.token.lock().unwrap().clone()
    }

    /// Go `SetCurrentToken`.
    pub fn set_current_token(&self, v: &str) {
        *self.token.lock().unwrap() = v.to_string();
    }

    /// The peer updater, if one was set.
    pub fn peer_updater(&self) -> Option<Arc<dyn RunningPeerAuthUpdater>> {
        self.peer_updater.lock().unwrap().clone()
    }
}

/// Go `(*TokenHolder).CurrentToken` on a nil holder: "token holder nil, returning empty token".
pub fn current_token_of(holder: &Option<Arc<TokenHolder>>) -> String {
    match holder {
        None => {
            quorum_log::warn!("token holder nil, returning empty token");
            String::new()
        }
        Some(h) => h.current_token(),
    }
}
