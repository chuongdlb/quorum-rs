//! Port of go-ethereum/GoQuorum `common`: fixed-size primitive types and hex helpers.
//!
//! API frozen for the other crates:
//! - [`Address`] (20 bytes), [`Hash`] (32 bytes), [`EncryptedPayloadHash`] (64 bytes, Quorum)
//! - [`Bytes`] (hex-serialised byte vector, Go `hexutil.Bytes`)
//! - [`U256`] (re-export of `ruint::aliases::U256`)
//! - [`keccak256`]
//! - [`hexutil`] (Go `common/hexutil` string forms)

pub mod base64;
pub mod big;
pub mod bytes;
pub mod debug;
pub mod fdlimit;
pub mod hexutil;
pub mod http;
pub mod path;
pub mod quorum;
pub mod slice;
pub mod test_utils;
pub mod bitutil;
pub mod duration;
pub mod format;
pub mod heap;
pub mod mclock;
pub mod prque;
pub mod math;
#[cfg(all(target_arch = "x86_64", feature = "asm-keccak"))]
mod keccak_avx2;
mod types;
mod types_ext;

pub use ruint;
pub use ruint::aliases::U256;
pub use types::{Address, Bytes, EncryptedPayloadHash, Hash, ScanError};
pub use types_ext::{
    base64_to_encrypted_payload_hash, base64_to_hash, bytes_to_encrypted_payload_hash, empty_encrypted_payload_hash,
    empty_hash, format_terminal_string, is_hex_address, Base64Error, DecryptRequest, EncryptedPayloadHashes,
    GraphqlInput, MixedcaseAddress, ScanSource, UnprefixedAddress, UnprefixedHash, ADDRESS_LENGTH,
    ENCRYPTED_PAYLOAD_HASH_LENGTH, ERR_NOT_PRIVATE_CONTRACT, ERR_NO_ACCOUNT_EXTRA_DATA, HASH_LENGTH,
};

/// Keccak-256 of the concatenation of `parts` is `keccak256_concat`; this hashes one slice.
///
/// On the assembly backend this is the one-shot `digest`, which specializes the common
/// 20/32/64-byte inputs (state/trie keys and hashes) and avoids the streaming buffer setup.
#[cfg(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline]
pub fn keccak256(data: &[u8]) -> Hash {
    // Runtime dispatch: the AVX2 permutation is about 2x faster than the portable assembly
    // kernel on x86_64 CPUs that have AVX2, without requiring a `target-cpu=native` build.
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this CPU (checked immediately above).
        return Hash(unsafe { keccak_avx2::keccak256(data) });
    }
    use keccak_asm::Digest;
    Hash(keccak_asm::Keccak256::digest(data).into())
}

#[cfg(not(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[inline]
pub fn keccak256(data: &[u8]) -> Hash {
    keccak256_concat_portable(&[data])
}

/// Keccak-256 over several slices, as Go `crypto.Keccak256(data...)`.
///
/// With the default `asm-keccak` feature on x86_64 / aarch64 the permutation runs in the
/// assembly kernels of `keccak-asm`; elsewhere in portable Rust (`tiny-keccak`). The digests
/// are identical (`tests::keccak_backends_agree`).
#[cfg(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline]
pub fn keccak256_concat(parts: &[&[u8]]) -> Hash {
    use keccak_asm::Digest;
    if parts.len() == 1 {
        return keccak256(parts[0]);
    }
    let mut k = keccak_asm::Keccak256::new();
    for p in parts {
        k.update(p);
    }
    Hash(k.finalize().into())
}

/// Keccak-256 over several slices, as Go `crypto.Keccak256(data...)` (portable backend).
#[cfg(not(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64"))))]
pub fn keccak256_concat(parts: &[&[u8]]) -> Hash {
    keccak256_concat_portable(parts)
}

/// Portable Keccak-256 (`tiny-keccak`); the reference for the assembly backend.
pub fn keccak256_concat_portable(parts: &[&[u8]]) -> Hash {
    use tiny_keccak::{Hasher, Keccak};
    let mut k = Keccak::v256();
    for p in parts {
        k.update(p);
    }
    let mut out = [0u8; 32];
    k.finalize(&mut out);
    Hash(out)
}

/// Hash of the empty byte string (Go `crypto.Keccak256(nil)`, the empty code hash).
pub const EMPTY_CODE_HASH: Hash = Hash([
    0xc5, 0xd2, 0x46, 0x01, 0x86, 0xf7, 0x23, 0x3c, 0x92, 0x7e, 0x7d, 0xb2, 0xdc, 0xc7, 0x03, 0xc0,
    0xe5, 0x00, 0xb6, 0x53, 0xca, 0x82, 0x27, 0x3b, 0x7b, 0xfa, 0xd8, 0x04, 0x5d, 0x85, 0xa4, 0x70,
]);

/// Root hash of an empty trie (Go `types.EmptyRootHash`).
pub const EMPTY_ROOT_HASH: Hash = Hash([
    0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45, 0xe6, 0x92, 0xc0, 0xf8, 0x6e,
    0x5b, 0x48, 0xe0, 0x1b, 0x99, 0x6c, 0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21,
]);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keccak_backends_agree() {
        let mut s = 7u64;
        for len in 0..700usize {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (s >> 33) as u8
                })
                .collect();
            assert_eq!(keccak256(&data), keccak256_concat_portable(&[&data]), "len {len}");
            let cut = (s >> 20) as usize % (len + 1);
            assert_eq!(keccak256_concat(&[&data[..cut], &[], &data[cut..]]), keccak256_concat_portable(&[&data]), "len {len} cut {cut}");
        }
        assert_eq!(keccak256(&[]), EMPTY_CODE_HASH);
    }

    #[cfg(all(target_arch = "x86_64", feature = "asm-keccak"))]
    #[test]
    fn keccak_avx2_backend_agrees_when_available() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut s = 3u64;
        for len in [0, 1, 7, 8, 19, 20, 31, 32, 33, 63, 64, 65, 135, 136, 137, 271, 272, 273, 1000] {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (s >> 33) as u8
                })
                .collect();
            // SAFETY: AVX2 support checked above.
            let h = Hash(unsafe { keccak_avx2::keccak256(&data) });
            assert_eq!(h, keccak256_concat_portable(&[&data]), "len {len}");
        }
    }

    #[test]
    fn constants() {
        assert_eq!(keccak256(&[]), EMPTY_CODE_HASH);
        assert_eq!(keccak256(&[0x80]), EMPTY_ROOT_HASH);
    }

    #[test]
    fn address_checksum() {
        let a: Address = "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed".parse().unwrap();
        assert_eq!(a.to_string(), "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed");
        assert_eq!(serde_json::to_string(&a).unwrap(), "\"0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed\"");
    }

    #[test]
    fn set_bytes_semantics() {
        // Go SetBytes: longer input keeps the rightmost bytes, shorter is left-padded.
        let h = Hash::from_slice(&[1, 2]);
        assert_eq!(h.0[30..], [1, 2]);
        let long = [7u8; 40];
        assert_eq!(Address::from_slice(&long).0, [7u8; 20]);
    }
}
