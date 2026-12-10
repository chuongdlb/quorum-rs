//! Quorum privacy types the VM interface needs.
//!
//! These mirror `private/engine.PrivacyFlagType` and `core/state.PrivacyMetadata`; they live
//! here until the crates that own them exist, and are meant to be re-exported from there.

use quorum_common::EncryptedPayloadHash;

pub use quorum_types::PrivacyFlagType;

/// `state.PrivacyMetadata`: attached to every private contract account.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct PrivacyMetadata {
    pub creation_tx_hash: EncryptedPayloadHash,
    pub privacy_flag: PrivacyFlagType,
}

impl PrivacyMetadata {
    /// `state.NewStatePrivacyMetadata`.
    pub fn new(creation_tx_hash: EncryptedPayloadHash, privacy_flag: PrivacyFlagType) -> Self {
        PrivacyMetadata { creation_tx_hash, privacy_flag }
    }
}
