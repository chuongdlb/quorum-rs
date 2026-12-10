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
//! Sub-packages (modules):
//! - [`ecies`]: Go `crypto/ecies` (RLPx handshake encryption), wire compatible:
//!   `ecies::PrivateKey::{generate, import_ecdsa, generate_shared, decrypt}`, `ecies::encrypt`,
//!   `ecies::encrypt_with` (deterministic: caller supplies ephemeral key and IV), `ecies::concat_kdf`.
//! - [`blake2b`]: [`blake2b::f`] is the EIP-152 `F` compression function;
//!   [`blake2b::run_f_precompile`] is the complete body of Go's `blake2F.Run` (precompile 0x09).
//! - [`bn256`]: [`bn256::run_add`], [`bn256::run_scalar_mul`], [`bn256::run_pairing`] are the
//!   complete bodies of Go's `runBn256Add/ScalarMul/Pairing` (precompiles 6, 7, 8): raw EVM input in
//!   (zero-padded like Go's `getData`), output bytes out, Go's exact validation and error text.
//! - [`bls12381`]: one function per EIP-2537 precompile (0x0a..0x12) taking the raw EVM input and
//!   returning the output bytes, with Go's exact validation and error text.
//! - [`signify`]: Go `crypto/signify` (`sign_file`).
//!
//! Gas is not computed here; it belongs to the vm crate. The ecRecover precompile body is a
//! few lines on top of [`validate_signature_values`] and [`ecrecover`] (see
//! `tests/ecdsa.rs::ecrecover_precompile` for a version checked against the Go fixtures).
//!
//! Not ported (nothing outside `crypto/` imports them): the `blake2b` hash constructors
//! (`New256/384/512`, `Sum*`, `blake2x`), `secp256k1.BitCurve` big-integer arithmetic
//! (`S256()`), the non-cgo build (`signature_nocgo.go`), ECIES on P-256/384/521.

mod ecdsa;
pub mod blake2b;
pub mod bn256;
pub mod bls12381;
pub mod ecies;
pub mod signify;

pub use ecdsa::*;
pub use quorum_common::{keccak256, keccak256_concat, Address, Hash, U256};
