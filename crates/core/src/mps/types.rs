//! Port of `core/mps/types.go`.

use quorum_types::PrivateStateIdentifier;
use std::collections::HashSet;
use std::fmt;

/// `PrivateStateType`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivateStateType(pub u64);

#[allow(non_upper_case_globals)]
impl PrivateStateType {
    pub const Resident: PrivateStateType = PrivateStateType(0);
    pub const Legacy: PrivateStateType = PrivateStateType(1);
    pub const Pantheon: PrivateStateType = PrivateStateType(2);
}

/// `PrivateStateMetadata`: the metadata of a private state (a Tessera privacy group).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateStateMetadata {
    pub id: PrivateStateIdentifier,
    pub name: String,
    pub description: String,
    pub type_: PrivateStateType,
    /// Addresses stores the public keys in the SAME ORDER being configured in Tessera
    pub addresses: Vec<String>,
    /// addressIndex is to facilitate fast searching
    address_index: HashSet<String>,
}

impl PrivateStateMetadata {
    /// `NewPrivateStateMetadata`
    pub fn new(id: PrivateStateIdentifier, name: &str, desc: &str, t: PrivateStateType, addresses: Vec<String>) -> PrivateStateMetadata {
        let address_index = addresses.iter().cloned().collect();
        PrivateStateMetadata { id, name: name.to_string(), description: desc.to_string(), type_: t, addresses, address_index }
    }

    /// `NotIncludeAny` returns true if NONE of the addresses is a member of the metadata.
    pub fn not_include_any(&self, addresses: &[String]) -> bool {
        !addresses.iter().any(|a| self.address_index.contains(a))
    }

    /// `FilterAddresses` returns the addresses that are members of the metadata.
    pub fn filter_addresses(&self, addresses: &[String]) -> Vec<String> {
        addresses.iter().filter(|a| self.address_index.contains(*a)).cloned().collect()
    }
}

impl fmt::Display for PrivateStateMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Go: "ID=%s,Name=%s,Desc=%s,Type=%d,Addresses=%v"
        write!(f, "ID={},Name={},Desc={},Type={},Addresses=[{}]", self.id, self.name, self.description, self.type_.0, self.addresses.join(" "))
    }
}

/// `DefaultPrivateStateMetadata`: the metadata for the single private state being used when
/// MPS is disabled.
pub fn default_private_state_metadata() -> std::sync::Arc<PrivateStateMetadata> {
    use std::sync::{Arc, OnceLock};
    static M: OnceLock<Arc<PrivateStateMetadata>> = OnceLock::new();
    M.get_or_init(|| Arc::new(PrivateStateMetadata::new(PrivateStateIdentifier::default_psi(), "private", "legacy private state", PrivateStateType::Resident, Vec::new()))).clone()
}

/// `EmptyPrivateStateMetadata`: the metadata for the empty private state being used when MPS
/// is enabled.
pub fn empty_private_state_metadata() -> std::sync::Arc<PrivateStateMetadata> {
    use std::sync::{Arc, OnceLock};
    static M: OnceLock<Arc<PrivateStateMetadata>> = OnceLock::new();
    M.get_or_init(|| Arc::new(PrivateStateMetadata::new(PrivateStateIdentifier::empty_psi(), "empty", "empty state metadata", PrivateStateType::Resident, Vec::new()))).clone()
}
