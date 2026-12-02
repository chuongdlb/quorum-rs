//! Quorum privacy types the VM interface needs.
//!
//! These mirror `private/engine.PrivacyFlagType` and `core/state.PrivacyMetadata`; they live
//! here until the crates that own them exist, and are meant to be re-exported from there.

use quorum_common::EncryptedPayloadHash;

/// `engine.PrivacyFlagType`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, PartialOrd, Ord)]
pub struct PrivacyFlagType(pub u64);

impl PrivacyFlagType {
    pub const STANDARD_PRIVATE: PrivacyFlagType = PrivacyFlagType(0);
    pub const PARTY_PROTECTION: PrivacyFlagType = PrivacyFlagType(1);
    pub const MANDATORY_RECIPIENTS: PrivacyFlagType = PrivacyFlagType(2);
    pub const STATE_VALIDATION: PrivacyFlagType = PrivacyFlagType(3);

    pub fn is_not_standard_private(self) -> bool {
        !self.is_standard_private()
    }

    pub fn is_standard_private(self) -> bool {
        self == Self::STANDARD_PRIVATE
    }

    pub fn has(self, other: PrivacyFlagType) -> bool {
        other.0 & self.0 == other.0
    }
}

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
