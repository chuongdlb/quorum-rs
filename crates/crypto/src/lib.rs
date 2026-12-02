//! Port of GoQuorum `crypto/` (go-ethereum 1.10.3 + Quorum).
//!
//! # API
//!
//! Everything here is re-exported from the crate root. No third-party curve type
//! appears in a public signature; keys are [`PrivateKey`] / [`PublicKey`] and all other
//! values are byte arrays, [`Hash`] or [`Address`].
//!
//! Hashing (Go `crypto.Keccak256*`):
//! - [`keccak256`]`(&[u8]) -> Hash`, [`keccak256_concat`]`(&[&[u8]]) -> Hash`
//! - [`keccak512`]`(&[&[u8]]) -> [u8; 64]`
//! - [`KeccakState`]: streaming Keccak-256 (`write`, `reset`, `read_hash`, `hash_data`)
//!
//! secp256k1 (Go `crypto.go`, `signature_cgo.go`, `secp256k1/`):
//! - [`generate_key`]`() -> PrivateKey`, [`to_ecdsa`], [`to_ecdsa_unsafe`], [`hex_to_ecdsa`],
//!   [`load_ecdsa`], [`save_ecdsa`], [`PrivateKey::to_bytes`] (Go `FromECDSA`)
//! - [`sign`]`(digest: &[u8], &PrivateKey) -> Result<[u8; 65], Error>` (`r || s || v`, v in {0,1},
//!   RFC6979, byte-identical to Go); [`sign_hash`]`(&Hash, &PrivateKey) -> [u8; 65]`
//! - [`ecrecover`]`(hash: &[u8], sig: &[u8]) -> Result<[u8; 65], Error>` (uncompressed pubkey,
//!   accepts recovery id 0..=3, does not reject high-s, like Go)
//! - [`sig_to_pub`]`(hash, sig) -> Result<PublicKey, Error>`
//! - [`verify_signature`]`(pubkey: &[u8], digest: &[u8], sig64: &[u8]) -> bool` (rejects high-s)
//! - [`compress_pubkey`]`(&PublicKey) -> [u8; 33]`, [`decompress_pubkey`]`(&[u8]) -> Result<PublicKey, Error>`
//! - [`unmarshal_pubkey`]`(&[u8]) -> Result<PublicKey, Error>` (65 bytes, prefix 04 only),
//!   [`from_ecdsa_pub`]`(&PublicKey) -> [u8; 65]`
//! - [`pubkey_to_address`]`(&PublicKey) -> Address`
//! - [`create_address`]`(Address, nonce: u64) -> Address`,
//!   [`create_address2`]`(Address, salt: [u8; 32], inithash: &[u8]) -> Address`
//! - [`validate_signature_values`]`(v: u8, r: &U256, s: &U256, homestead: bool) -> bool`
//! - constants [`SIGNATURE_LENGTH`], [`RECOVERY_ID_OFFSET`], [`DIGEST_LENGTH`]
//!
//! Sub-packages (modules; each is added in its own commit, listed here so dependents can plan):
//! - [`ecies`]: Go `crypto/ecies` (RLPx handshake encryption), wire compatible.
//! - [`blake2b`]: [`blake2b::f`] is the EIP-152 `F` compression function (precompile 9).
//! - [`bn256`]: [`bn256::g1_add`], [`bn256::g1_scalar_mul`], [`bn256::pairing_check`], with Go's
//!   exact input validation (precompiles 6, 7, 8).
//! - [`bls12381`]: operations for the EIP-2537 precompiles (0x0a..0x12) with Go's encoding
//!   and validation.
//! - [`signify`]: Go `crypto/signify`.

mod ecdsa;
pub mod blake2b;
pub mod bn256;
pub mod bls12381;
pub mod ecies;
pub mod signify;

pub use ecdsa::*;
pub use quorum_common::{keccak256, keccak256_concat, Address, Hash, U256};
