//! Port of `core/types/mps.go`.

use std::fmt;

/// The value comes from Tessera privacy group detail, it could be a privacy group name or ID
/// (Go `PrivateStateIdentifier`, a `string`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrivateStateIdentifier(pub String);

impl fmt::Display for PrivateStateIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Go `ToPrivateStateIdentifier`.
pub fn to_private_state_identifier(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier(s.to_string())
}

impl From<&str> for PrivateStateIdentifier {
    fn from(s: &str) -> Self {
        PrivateStateIdentifier(s.to_string())
    }
}

impl From<String> for PrivateStateIdentifier {
    fn from(s: String) -> Self {
        PrivateStateIdentifier(s)
    }
}

impl PrivateStateIdentifier {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
