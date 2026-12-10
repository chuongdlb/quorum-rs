//! Types the VM borrows from other crates (`core/types`).

pub use quorum_types::{AccessList, AccessTuple, Log, PrivateStateIdentifier, Receipt, Transaction};
/// `types.PrivacyMetadata` (the transaction level metadata, not `state.PrivacyMetadata`).
pub use quorum_types::PrivacyMetadata as TxPrivacyMetadata;

use quorum_common::Address;

/// `common.QuorumPrivacyPrecompileContractAddress()`.
pub fn quorum_common_privacy_precompile_address() -> Address {
    quorum_types::quorum_privacy_precompile_contract_address()
}
