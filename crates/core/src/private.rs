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
