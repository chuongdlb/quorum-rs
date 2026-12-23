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
    if let Some(addr) = lookup_self_signature(&hash_data, sig) {
        return Ok(addr);
    }
    let pubkey = quorum_crypto::sig_to_pub(&hash_data.0, sig)?;
    Ok(quorum_crypto::pubkey_to_address(&pubkey))
}

/// Recent signatures this process produced itself. A consensus message we just signed is posted
/// to our own event mux (Go's `Broadcast` sends to self as well) and verifying it with ecrecover
/// is pure duplicate work: the signer is known. The cache is only consulted when the exact
/// (digest, signature) pair matches one we created, so a peer can never use it to impersonate
/// anyone (a matching signature really was made with our key).
struct SelfSignature {
    digest: Hash,
    sig: Vec<u8>,
    address: Address,
}

fn self_signatures() -> &'static std::sync::Mutex<std::collections::VecDeque<SelfSignature>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<SelfSignature>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(256)))
}

pub(crate) fn remember_self_signature(digest: Hash, sig: &[u8], address: Address) {
    let mut cache = match self_signatures().lock() {
        Ok(c) => c,
        Err(_) => return,
    };
    if cache.len() >= 256 {
        cache.pop_front();
    }
    cache.push_back(SelfSignature { digest, sig: sig.to_vec(), address });
}

fn lookup_self_signature(digest: &Hash, sig: &[u8]) -> Option<Address> {
    let cache = self_signatures().lock().ok()?;
    cache.iter().rev().find(|e| e.digest == *digest && e.sig.as_slice() == sig).map(|e| e.address)
}
