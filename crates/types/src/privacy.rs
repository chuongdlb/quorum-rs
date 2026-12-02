//! `PrivacyFlagType` of Go `private/engine` (needed by `PrivacyMetadata`). The `private`
//! crate re-exports this type.

use std::fmt;

/// Go `engine.PrivacyFlagType` (a `uint64`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrivacyFlagType(pub u64);

pub const PRIVACY_FLAG_STANDARD_PRIVATE: PrivacyFlagType = PrivacyFlagType(0);
pub const PRIVACY_FLAG_PARTY_PROTECTION: PrivacyFlagType = PrivacyFlagType(1);
pub const PRIVACY_FLAG_MANDATORY_RECIPIENTS: PrivacyFlagType = PrivacyFlagType(2);
pub const PRIVACY_FLAG_STATE_VALIDATION: PrivacyFlagType = PrivacyFlagType(3);

impl PrivacyFlagType {
    pub fn is_not_standard_private(self) -> bool {
        !self.is_standard_private()
    }

    pub fn is_standard_private(self) -> bool {
        self == PRIVACY_FLAG_STANDARD_PRIVATE
    }

    pub fn has(self, other: PrivacyFlagType) -> bool {
        other.0 & self.0 == other.0
    }

    pub fn has_all(self, others: &[PrivacyFlagType]) -> bool {
        let mut all = 0u64;
        for f in others {
            all |= f.0;
        }
        self.has(PrivacyFlagType(all))
    }

    pub fn validate(self) -> Result<(), PrivacyFlagError> {
        if self == PRIVACY_FLAG_STANDARD_PRIVATE
            || self == PRIVACY_FLAG_PARTY_PROTECTION
            || self == PRIVACY_FLAG_MANDATORY_RECIPIENTS
            || self == PRIVACY_FLAG_STATE_VALIDATION
        {
            return Ok(());
        }
        Err(PrivacyFlagError)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyFlagError;

impl fmt::Display for PrivacyFlagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid privacy flag")
    }
}

impl std::error::Error for PrivacyFlagError {}
