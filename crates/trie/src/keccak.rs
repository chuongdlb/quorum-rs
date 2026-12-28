//! Keccak-256 as used by the trie (node hashing, secure trie key hashing, proofs).
//!
//! `quorum_common::keccak256` (tiny-keccak, portable Rust) is the default. With the
//! `asm-keccak` feature on x86_64 / aarch64 the hash is computed by the assembly kernels of
//! `keccak-asm` instead, which is markedly faster on the trie's 32..600 byte inputs. The two
//! produce identical digests (`tests::backends_agree`).

use quorum_common::Hash;

#[cfg(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline]
pub(crate) fn keccak256(data: &[u8]) -> Hash {
    // One-shot digest: specializes 20/32/64-byte reads and skips the streaming buffer.
    use keccak_asm::Digest;
    Hash(keccak_asm::Keccak256::digest(data).into())
}

#[cfg(not(all(feature = "asm-keccak", any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[inline]
pub(crate) fn keccak256(data: &[u8]) -> Hash {
    quorum_common::keccak256(data)
}

#[cfg(test)]
mod tests {
    #[test]
    fn backends_agree() {
        let mut s = 7u64;
        for len in 0..600usize {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (s >> 33) as u8
                })
                .collect();
            assert_eq!(super::keccak256(&data), quorum_common::keccak256(&data), "len {len}");
        }
    }
}
