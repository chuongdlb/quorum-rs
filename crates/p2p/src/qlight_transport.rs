//! Port of `p2p/qlight_transport.go`: the Quorum light-client transports, RLPx optionally
//! wrapped in TLS.
//!
//! Go keeps a package level `*tls.Config` (`SetQLightTLSConfig`) that is used for both the
//! client and the server role. rustls has separate client and server configurations, so
//! [`QlightTlsConfig`] carries both plus the server name the client verifies.

use crate::message::{Msg, MsgReader, MsgWriter};
use crate::peer_error::{Error, Result};
use crate::transport::{new_rlpx, BoxStream, ProtoHandshake, Transport, HANDSHAKE_TIMEOUT};
use crate::util::BoxFuture;
use quorum_crypto::{PrivateKey, PublicKey};
use std::sync::{Arc, RwLock};

/// The Rust counterpart of the `*tls.Config` given to Go's `SetQLightTLSConfig`.
#[derive(Clone)]
pub struct QlightTlsConfig {
    /// Used when this node dials (`tls.Client`).
    pub client: Option<Arc<rustls::ClientConfig>>,
    /// Used when this node accepts (`tls.Server`).
    pub server: Option<Arc<rustls::ServerConfig>>,
    /// Go `tls.Config.ServerName`: the name the dialed server's certificate must match.
    pub server_name: String,
}

static QLIGHT_TLS_CONFIG: RwLock<Option<Arc<QlightTlsConfig>>> = RwLock::new(None);

/// Go `SetQLightTLSConfig`.
pub fn set_qlight_tls_config(config: Option<QlightTlsConfig>) {
    *QLIGHT_TLS_CONFIG.write().unwrap() = config.map(Arc::new);
}

/// Go `tlsErrorTransport`: a transport whose every operation fails with the TLS setup error.
pub struct TlsErrorTransport {
    err: Error,
}

impl MsgReader for TlsErrorTransport {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move { Err(self.err.clone()) })
    }
}

impl MsgWriter for TlsErrorTransport {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { Err(self.err.clone()) })
    }
}

impl Transport for TlsErrorTransport {
    fn do_enc_handshake<'a>(&'a self, _prv: &'a PrivateKey) -> BoxFuture<'a, Result<PublicKey>> {
        Box::pin(async move { Err(self.err.clone()) })
    }

    fn do_proto_handshake<'a>(&'a self, _our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake>> {
        Box::pin(async move { Err(self.err.clone()) })
    }

    fn close<'a>(&'a self, _err: &'a Error) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn tls_error(e: impl std::fmt::Display) -> Arc<dyn Transport> {
    Arc::new(TlsErrorTransport { err: Error::Msg(e.to_string()) })
}

/// Go `NewQlightClientTransport`.
pub async fn new_qlight_client_transport(conn: BoxStream, dial_dest: Option<PublicKey>) -> Arc<dyn Transport> {
    crate::log::info_v("Setting up qlight client transport", &[]);
    let cfg = QLIGHT_TLS_CONFIG.read().unwrap().clone();
    if let Some(cfg) = cfg {
        let Some(client) = cfg.client.clone() else {
            return tls_error("tls: no client configuration");
        };
        // Go: "tls: either ServerName or InsecureSkipVerify must be specified in the tls.Config"
        let name = match rustls::pki_types::ServerName::try_from(cfg.server_name.clone()) {
            Ok(n) if !cfg.server_name.is_empty() => n,
            _ => return tls_error("tls: either ServerName or InsecureSkipVerify must be specified in the tls.Config"),
        };
        let connector = tokio_rustls::TlsConnector::from(client);
        // Go has no deadline here and would block on a silent peer; the handshake timeout of
        // the RLPx handshake is applied instead.
        let res = tokio::time::timeout(HANDSHAKE_TIMEOUT, connector.connect(name, conn)).await;
        return match res {
            Ok(Ok(tls)) => {
                crate::log::info_v("Qlight client tls transport established successfully", &[]);
                Arc::new(new_rlpx(Box::new(tls), dial_dest))
            }
            Ok(Err(e)) => {
                crate::log::error_v("Failure setting up qlight client transport", &[("err", e.to_string().into())]);
                tls_error(e)
            }
            Err(_) => {
                crate::log::error_v("Failure setting up qlight client transport", &[("err", "i/o timeout".into())]);
                tls_error("i/o timeout")
            }
        };
    }
    Arc::new(new_rlpx(conn, dial_dest))
}

/// Go `NewQlightServerTransport`.
pub async fn new_qlight_server_transport(conn: BoxStream, dial_dest: Option<PublicKey>) -> Arc<dyn Transport> {
    crate::log::info_v("Setting up qlight server transport", &[]);
    let cfg = QLIGHT_TLS_CONFIG.read().unwrap().clone();
    if let Some(cfg) = cfg {
        let Some(server) = cfg.server.clone() else {
            return tls_error("tls: no certificates configured");
        };
        let acceptor = tokio_rustls::TlsAcceptor::from(server);
        let res = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(conn)).await;
        return match res {
            Ok(Ok(tls)) => {
                crate::log::info_v("Qlight server tls transport established successfully", &[]);
                Arc::new(new_rlpx(Box::new(tls), dial_dest))
            }
            Ok(Err(e)) => {
                crate::log::error_v("Failure setting up qlight server transport", &[("err", e.to_string().into())]);
                tls_error(e)
            }
            Err(_) => {
                crate::log::error_v("Failure setting up qlight server transport", &[("err", "i/o timeout".into())]);
                tls_error("i/o timeout")
            }
        };
    }
    Arc::new(new_rlpx(conn, dial_dest))
}
