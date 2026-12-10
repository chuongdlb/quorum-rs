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

/// Go `DefaultPrivateStateIdentifier`: the default privacy group name created when no
/// privacy group has been configured in Tessera.
pub const DEFAULT_PRIVATE_STATE_IDENTIFIER_STR: &str = "private";

/// Go `EmptyPrivateStateIdentifier`: the identifier for the empty private state which is to
/// hold state of transactions "as if" to which the node is not party.
pub const EMPTY_PRIVATE_STATE_IDENTIFIER_STR: &str = "empty";

impl PrivateStateIdentifier {
    /// Go `DefaultPrivateStateIdentifier`.
    pub fn default_psi() -> PrivateStateIdentifier {
        PrivateStateIdentifier(DEFAULT_PRIVATE_STATE_IDENTIFIER_STR.to_string())
    }

    /// Go `EmptyPrivateStateIdentifier`.
    pub fn empty_psi() -> PrivateStateIdentifier {
        PrivateStateIdentifier(EMPTY_PRIVATE_STATE_IDENTIFIER_STR.to_string())
    }
}
