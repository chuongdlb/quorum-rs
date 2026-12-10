//! Port of `private/engine/common.go`: the types shared by all private transaction manager
//! implementations.

use quorum_common::{EncryptedPayloadHashes, Hash};
pub use quorum_types::{PrivacyFlagType, PRIVACY_FLAG_MANDATORY_RECIPIENTS, PRIVACY_FLAG_PARTY_PROTECTION, PRIVACY_FLAG_STANDARD_PRIVATE, PRIVACY_FLAG_STATE_VALIDATION};

pub const PRIVACY_GROUP_RESIDENT: &str = "RESIDENT";
pub const PRIVACY_GROUP_LEGACY: &str = "LEGACY";
pub const PRIVACY_GROUP_PANTHEON: &str = "PANTHEON";

/// An error of the private transaction manager layer; the message is Go's error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtmError(pub String);

impl PtmError {
    pub fn new(s: impl Into<String>) -> PtmError {
        PtmError(s.into())
    }
}

impl std::fmt::Display for PtmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PtmError {}

/// `ErrPrivateTxManagerNotinUse`
pub fn err_private_tx_manager_not_in_use() -> PtmError {
    PtmError::new("private transaction manager is not in use")
}

/// `ErrPrivateTxManagerNotReady`
pub fn err_private_tx_manager_not_ready() -> PtmError {
    PtmError::new("private transaction manager is not ready")
}

/// `ErrPrivateTxManagerNotSupported`
pub fn err_private_tx_manager_not_supported() -> PtmError {
    PtmError::new("private transaction manager does not support this operation")
}

/// `ErrPrivateTxManagerDoesNotSupportPrivacyEnhancements`
pub fn err_private_tx_manager_does_not_support_privacy_enhancements() -> PtmError {
    PtmError::new("private transaction manager does not support privacy enhancements")
}

/// `ErrPrivateTxManagerDoesNotSupportMandatoryRecipients`
pub fn err_private_tx_manager_does_not_support_mandatory_recipients() -> PtmError {
    PtmError::new("private transaction manager does not support mandatory recipients")
}

/// Go `PrivacyGroup` (JSON field names as in Go).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyGroup {
    pub type_: String,
    pub name: String,
    pub privacy_group_id: String,
    pub description: String,
    pub from: String,
    /// `None` is a Go nil slice (JSON `null`)
    pub members: Option<Vec<String>>,
}

impl PrivacyGroup {
    /// `json.Marshal` of the group.
    pub fn to_json(&self) -> String {
        let members = match &self.members {
            None => "null".to_string(),
            Some(m) => format!("[{}]", m.iter().map(|s| crate::json::go_string(s)).collect::<Vec<_>>().join(",")),
        };
        format!(
            r#"{{"type":{},"name":{},"privacyGroupId":{},"description":{},"from":{},"members":{}}}"#,
            crate::json::go_string(&self.type_),
            crate::json::go_string(&self.name),
            crate::json::go_string(&self.privacy_group_id),
            crate::json::go_string(&self.description),
            crate::json::go_string(&self.from),
            members
        )
    }

    pub fn from_json_value(v: &serde_json::Value) -> Option<PrivacyGroup> {
        let o = v.as_object()?;
        let s = |n: &str| match crate::json::get_field(o, n) {
            Some(serde_json::Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let members = match crate::json::get_field(o, "members") {
            Some(serde_json::Value::Array(a)) => Some(a.iter().map(|m| m.as_str().unwrap_or("").to_string()).collect()),
            _ => None,
        };
        Some(PrivacyGroup { type_: s("type"), name: s("name"), privacy_group_id: s("privacyGroupId"), description: s("description"), from: s("from"), members })
    }
}

/// Additional information for the private transaction that the Private Transaction Manager carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtraMetadata {
    /// Hashes of affected Contracts
    pub ac_hashes: EncryptedPayloadHashes,
    /// Root Hash of a Merkle Trie containing all affected contract account in state objects
    pub ac_merkle_root: Hash,
    /// Privacy flag for contract: standardPrivate, partyProtection, psv
    pub privacy_flag: PrivacyFlagType,
    /// Contract participants that are managed by the corresponding Tessera. Being used in Multi Tenancy
    pub managed_parties: Vec<String>,
    /// The sender of the transaction
    pub sender: String,
    /// Recipients that are mandated to be included
    pub mandatory_recipients: Vec<String>,
}

/// Go `QuorumPayloadExtra`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuorumPayloadExtra {
    pub payload: String,
    pub extra_meta_data: Option<ExtraMetadata>,
    pub is_sender: bool,
}

/// Go `PrivateTransactionManagerFeature`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Feature(pub u64);

pub const NONE: Feature = Feature(0);
pub const PRIVACY_ENHANCEMENTS: Feature = Feature(1);
pub const MULTI_TENANCY: Feature = Feature(2);
pub const MULTIPLE_PRIVATE_STATES: Feature = Feature(4);
pub const MANDATORY_RECIPIENTS: Feature = Feature(8);

/// Go `FeatureSet`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeatureSet {
    features: u64,
}

impl FeatureSet {
    pub fn new(features: &[Feature]) -> FeatureSet {
        FeatureSet { features: features.iter().fold(0, |a, f| a | f.0) }
    }

    pub fn has_feature(&self, feature: Feature) -> bool {
        feature.0 & self.features != 0
    }
}

/// Go `engine.Client`: the HTTP client of a private transaction manager and its base URL.
pub use crate::http::Client;
