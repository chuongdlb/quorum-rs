//! Port of `consensus/istanbul/utils.go`.

use quorum_common::{Address, Hash};
use quorum_consensus::Error;
use quorum_rlp::Encodable;

use crate::errors::ERR_UNAUTHORIZED_ADDRESS;
use crate::validator::ValidatorSet;

/// Go `RLPHash`: the keccak256 of the RLP encoding of `v`.
pub fn rlp_hash<T: Encodable + ?Sized>(v: &T) -> Hash {
    quorum_common::keccak256(&quorum_rlp::encode(v))
}

/// Go `GetSignatureAddress`: the address recovered from the keccak256 of `data` and `sig`.
pub fn get_signature_address(data: &[u8], sig: &[u8]) -> Result<Address, Error> {
    crate::common::get_signature_address(data, sig).map_err(Error::other)
}

/// Go `GetSignatureAddressNoHashing`: the address recovered from `data` itself (already a
/// 32 byte digest) and `sig`.
pub fn get_signature_address_no_hashing(data: &[u8], sig: &[u8]) -> Result<Address, Error> {
    let pubkey = quorum_crypto::sig_to_pub(data, sig).map_err(Error::other)?;
    Ok(quorum_crypto::pubkey_to_address(&pubkey))
}

/// Go `CheckValidatorSignature`: the signer of `data`, if it is a member of `val_set`.
pub fn check_validator_signature(val_set: &ValidatorSet, data: &[u8], sig: &[u8]) -> Result<Address, Error> {
    // 1. Get signature address
    let signer = match get_signature_address(data, sig) {
        Ok(s) => s,
        Err(e) => {
            log::error!("Failed to get signer address err={e}");
            return Err(e);
        }
    };
    // 2. Check validator
    let (_, val) = val_set.get_by_address(&signer);
    match val {
        Some(v) => Ok(v.address()),
        None => Err(ERR_UNAUTHORIZED_ADDRESS()),
    }
}
