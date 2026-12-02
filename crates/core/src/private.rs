//! The slice of Go's `private` / `private/engine` packages the state transition needs: the
//! private transaction manager hook and `engine.ExtraMetadata`. The `private` crate owns the
//! real client and re-exports/implements these.

use quorum_common::{EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use quorum_types::PrivacyFlagType;
use std::sync::{OnceLock, RwLock};

/// `engine.ExtraMetadata`: additional information for the private transaction that the
/// Private Transaction Manager carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtraMetadata {
    /// Hashes of affected Contracts
    pub ac_hashes: EncryptedPayloadHashes,
    /// Root Hash of a Merkle Trie containing all affected contract account in state objects
    pub ac_merkle_root: Hash,
    /// Privacy flag for contract: standardPrivate, partyProtection, psv
    pub privacy_flag: PrivacyFlagType,
    /// Contract participants that are managed by the corresponding Tessera (multitenancy).
    pub managed_parties: Vec<String>,
    /// The sender of the transaction
    pub sender: String,
    /// Recipients that are mandated to be included
    pub mandatory_recipients: Vec<String>,
}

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

/// `private.P.Receive`; an error when no manager is configured (Go would nil-deref `private.P`
/// being the unconfigured stub; the stub's `Receive` returns an "unsupported" error).
pub fn receive(data: &EncryptedPayloadHash) -> Result<Received, String> {
    let g = P.get_or_init(|| RwLock::new(None)).read().unwrap();
    match g.as_ref() {
        Some(p) => p.receive(data),
        None => Err("Private transaction manager not available".into()),
    }
}
