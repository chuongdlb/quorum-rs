//! Port of `consensus/istanbul/common` (constants and `GetSignatureAddress`).

use quorum_common::{Address, Hash, U256};
use quorum_types::{calc_uncle_hash, BlockNonce};

/// Block difficulty (Go `DefaultDifficulty`).
pub fn default_difficulty() -> U256 {
    U256::from(1u64)
}

/// Always Keccak256(RLP([])) as uncles are meaningless outside of PoW.
pub fn nil_uncle_hash() -> Hash {
    calc_uncle_hash(&[])
}

pub const EMPTY_BLOCK_NONCE: BlockNonce = BlockNonce([0u8; 8]);
/// Magic nonce number to vote on adding a new validator.
pub const NONCE_AUTH_VOTE: [u8; 8] = [0xff; 8];
/// Magic nonce number to vote on removing a validator.
pub const NONCE_DROP_VOTE: [u8; 8] = [0x00; 8];

/// Go `istanbulcommon.GetSignatureAddress`: the address recovered from the keccak256 of the data
/// and the signature.
pub fn get_signature_address(data: &[u8], sig: &[u8]) -> Result<Address, quorum_crypto::Error> {
    let hash_data = quorum_common::keccak256(data);
    let pubkey = quorum_crypto::sig_to_pub(&hash_data.0, sig)?;
    Ok(quorum_crypto::pubkey_to_address(&pubkey))
}
