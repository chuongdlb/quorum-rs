//! Port of `common/quorum.go`.

use crate::Address;

/// Hex-encoded 64 byte array of "17" values (Go `MaxPrivateIntrinsicDataHex`).
pub const MAX_PRIVATE_INTRINSIC_DATA_HEX: &str = "11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111";

/// Go `QuorumPrivacyPrecompileContractAddress`: `0x...7a`.
pub fn quorum_privacy_precompile_contract_address() -> Address {
    Address::from_slice(&[0x7a])
}
