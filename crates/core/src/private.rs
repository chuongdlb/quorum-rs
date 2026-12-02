//! The slice of Go's `private` / `private/engine` packages the state transition needs: the
//! private transaction manager hook and `engine.ExtraMetadata`. The `private` crate owns the
//! real client and re-exports/implements these.

use quorum_common::EncryptedPayloadHash;
use std::sync::{OnceLock, RwLock};

/// `engine.ExtraMetadata` (the type of the `private` crate).
pub use quorum_private::engine::ExtraMetadata;

/// The result of `PrivateTransactionManager.Receive`.
#[derive(Clone, Debug, Default)]
pub struct Received {
    pub sender: String,
    pub managed_parties: Vec<String>,
    /// `None` is Go's nil payload (not a participant)
    pub data: Option<Vec<u8>>,
    pub extra_metadata: Option<ExtraMetadata>,
}

/// The private transaction manager (`private.PrivateTransactionManager`), the part used by core.
pub trait PrivateTransactionManager: Send + Sync {
    /// `Receive(data common.EncryptedPayloadHash) (string, []string, []byte, *engine.ExtraMetadata, error)`
    fn receive(&self, data: &EncryptedPayloadHash) -> Result<Received, String>;
    /// `IsSender`
    fn is_sender(&self, _data: &EncryptedPayloadHash) -> Result<bool, String> {
        Err("not implemented".into())
    }
}

static P: OnceLock<RwLock<Option<Box<dyn PrivateTransactionManager>>>> = OnceLock::new();

/// Installs `private.P` (None resets it to the unconfigured state).
pub fn set_private_transaction_manager(p: Option<Box<dyn PrivateTransactionManager>>) {
    *P.get_or_init(|| RwLock::new(None)).write().unwrap() = p;
}

/// `private.P.Receive`: the manager installed with [`set_private_transaction_manager`] (tests,
/// embedders) or else the global `quorum_private::p()`; an error when none is configured.
pub fn receive(data: &EncryptedPayloadHash) -> Result<Received, String> {
    {
        let g = P.get_or_init(|| RwLock::new(None)).read().unwrap();
        if let Some(p) = g.as_ref() {
            return p.receive(data);
        }
    }
    match quorum_private::p() {
        Some(p) => {
            let (sender, managed_parties, data, extra_metadata) = p.receive(data).map_err(|e| e.0)?;
            Ok(Received { sender, managed_parties, data, extra_metadata })
        }
        None => Err("Private transaction manager not available".into()),
    }
}

/// `private.P.IsSender`, with the same selection as [`receive`].
pub fn is_sender(data: &EncryptedPayloadHash) -> Result<bool, String> {
    {
        let g = P.get_or_init(|| RwLock::new(None)).read().unwrap();
        if let Some(p) = g.as_ref() {
            return p.is_sender(data);
        }
    }
    match quorum_private::p() {
        Some(p) => p.is_sender(data).map_err(|e| e.0),
        None => Err("Private transaction manager not available".into()),
    }
}

/// `private.FetchPrivateTransaction` for the privacy marker precompile: the payload the private
/// transaction manager returns for the hash in the marker transaction's data, JSON decoded.
/// `Ok(None)` is Go's nil transaction (this node is not a participant).
struct PtmFetcher;

impl quorum_vm::contracts_quorum::PrivateTransactionFetcher for PtmFetcher {
    fn fetch_private_transaction(&self, data: &[u8]) -> Result<Option<quorum_types::Transaction>, String> {
        let received = receive(&EncryptedPayloadHash::from_bytes(data))?;
        match received.data {
            None => Ok(None),
            Some(payload) => serde_json::from_slice::<quorum_types::Transaction>(&payload).map(Some).map_err(|e| e.to_string()),
        }
    }
}

/// Installs the fetcher the privacy marker precompile uses, once per process (the first chain
/// created does it). Go has it built into the `private` package (`private.FetchPrivateTransaction`);
/// the vm crate cannot depend on the private transaction manager, so core provides it. An embedder
/// that wants another fetcher installs it with `quorum_vm::contracts_quorum::set_private_transaction_fetcher`
/// after creating the chain.
pub fn install_privacy_marker_fetcher() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| quorum_vm::contracts_quorum::set_private_transaction_fetcher(Some(Box::new(PtmFetcher))));
}
