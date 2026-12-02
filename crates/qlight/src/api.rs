//! Port of `qlight/api.go`: the `qlight` RPC namespace of the client (`qlight_setCurrentToken`,
//! `qlight_getCurrentToken`, `qlight_reloadPlugin`).
//!
//! In Go `NewPrivateQLightAPI` never sets the `tokenHolder` field, so every method that reaches the
//! holder dereferences a nil pointer, the RPC layer recovers the panic and the caller gets the
//! error `method handler crashed`; `qlight_reloadPlugin` therefore always fails, and
//! `qlight_setCurrentToken` / `qlight_getCurrentToken` fail too. This port returns that same error
//! for those calls (without panicking) unless the holder is given explicitly with
//! [`PrivateQLightApi::with_token_holder`], which a caller may use to make the namespace work as it
//! was evidently meant to.

use crate::token_holder::{RunningPeerAuthUpdater, TokenHolder};
use quorum_rpc::{Client, Error as RpcError, Service};
use std::sync::Arc;

/// Go `PrivateQLightAPI`.
pub struct PrivateQLightApi {
    token_holder: Option<Arc<TokenHolder>>,
    peer_updater: Arc<dyn RunningPeerAuthUpdater>,
    rpc_client: Option<Client>,
}

fn crashed() -> RpcError {
    RpcError::Other("method handler crashed".to_string())
}

impl PrivateQLightApi {
    /// Go `NewPrivateQLightAPI`.
    pub fn new(peer_updater: Arc<dyn RunningPeerAuthUpdater>, rpc_client: Option<Client>) -> Arc<PrivateQLightApi> {
        Arc::new(PrivateQLightApi { token_holder: None, peer_updater, rpc_client })
    }

    /// Not in Go: the API with a token holder, i.e. with the field Go forgot to set.
    pub fn with_token_holder(peer_updater: Arc<dyn RunningPeerAuthUpdater>, rpc_client: Option<Client>, token_holder: Arc<TokenHolder>) -> Arc<PrivateQLightApi> {
        Arc::new(PrivateQLightApi { token_holder: Some(token_holder), peer_updater, rpc_client })
    }

    /// Go `SetCurrentToken`.
    pub async fn set_current_token(&self, token: &str) -> Result<(), RpcError> {
        let holder = self.token_holder.as_ref().ok_or_else(crashed)?;
        holder.set_current_token(token);
        if let Err(e) = self.peer_updater.update_token_for_running_q_peers(token).await {
            // Go ignores the error
            quorum_log::debug!("update token for running qlight peers failed", "err" => e);
        }
        if let Some(c) = &self.rpc_client {
            if !token.is_empty() {
                let h = holder.clone();
                c.with_http_credentials(Arc::new(move |_| Ok(h.http_credentials_provider())));
            } else {
                c.with_http_credentials(Arc::new(|_| Ok(String::new())));
            }
        }
        Ok(())
    }

    /// Go `GetCurrentToken`.
    pub fn get_current_token(&self) -> Result<String, RpcError> {
        let holder = self.token_holder.as_ref().ok_or_else(crashed)?;
        Ok(holder.current_token())
    }

    /// Go `ReloadPlugin`: the token manager plugin is not ported, so a holder that exists reports
    /// that no plugin manager is available.
    pub fn reload_plugin(&self) -> Result<(), RpcError> {
        let _ = self.token_holder.as_ref().ok_or_else(crashed)?;
        Err(RpcError::Other("the token manager plugin is not supported".to_string()))
    }

    /// The RPC service to register under the namespace `qlight` (version `1.0`, not public).
    pub fn service(self: &Arc<Self>) -> Service {
        let (a, b, c) = (self.clone(), self.clone(), self.clone());
        Service::new()
            .async_method("SetCurrentToken", move |_ctx, token: String| {
                let a = a.clone();
                async move { a.set_current_token(&token).await }
            })
            .method("GetCurrentToken", move || b.get_current_token())
            .method("ReloadPlugin", move || c.reload_plugin())
    }
}
