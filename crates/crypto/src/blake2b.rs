//! Go `crypto/blake2b`: the `F` compression function of EIP-152 (precompile 0x09).
//!
//! Only `F` is ported (it is the only symbol of the package imported outside `crypto/`);
//! the hash constructors (`New256/384/512`, `Sum*`, `blake2x`) are not.

const IV: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

const PRECOMPUTED: [[u8; 16]; 10] = [
    [0, 2, 4, 6, 1, 3, 5, 7, 8, 10, 12, 14, 9, 11, 13, 15],
    [14, 4, 9, 13, 10, 8, 15, 6, 1, 0, 11, 5, 12, 2, 7, 3],
    [11, 12, 5, 15, 8, 0, 2, 13, 10, 3, 7, 9, 14, 6, 1, 4],
    [7, 3, 13, 11, 9, 1, 12, 14, 2, 5, 4, 15, 6, 10, 0, 8],
    [9, 5, 2, 10, 0, 7, 4, 15, 14, 11, 6, 3, 1, 12, 8, 13],
    [2, 6, 0, 8, 12, 10, 11, 3, 4, 7, 15, 1, 13, 5, 14, 9],
    [12, 1, 14, 4, 5, 15, 13, 10, 0, 6, 9, 8, 7, 3, 2, 11],
    [13, 7, 12, 3, 11, 14, 1, 9, 5, 15, 8, 2, 0, 4, 6, 10],
    [6, 14, 11, 0, 15, 9, 3, 8, 12, 13, 1, 10, 2, 7, 4, 5],
    [10, 8, 7, 1, 2, 4, 6, 5, 15, 9, 3, 13, 11, 14, 12, 0],
];

#[inline(always)]
fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(x).wrapping_add(v[b]);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(y).wrapping_add(v[b]);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

/// Go `blake2b.F`: BLAKE2b compression of message block `m` into state `h` with offset
/// counter `c`, final-block flag and number of `rounds` (any `u32`, sigma repeats mod 10).
pub fn f(h: &mut [u64; 8], m: &[u64; 16], c: [u64; 2], final_block: bool, rounds: u32) {
    let flag = if final_block { u64::MAX } else { 0 };
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&IV);
    v[12] ^= c[0];
    v[13] ^= c[1];
    v[14] ^= flag;
    for i in 0..rounds as usize {
        let s = &PRECOMPUTED[i % 10];
        g(&mut v, 0, 4, 8, 12, m[s[0] as usize], m[s[4] as usize]);
        g(&mut v, 1, 5, 9, 13, m[s[1] as usize], m[s[5] as usize]);
        g(&mut v, 2, 6, 10, 14, m[s[2] as usize], m[s[6] as usize]);
        g(&mut v, 3, 7, 11, 15, m[s[3] as usize], m[s[7] as usize]);
        g(&mut v, 0, 5, 10, 15, m[s[8] as usize], m[s[12] as usize]);
        g(&mut v, 1, 6, 11, 12, m[s[9] as usize], m[s[13] as usize]);
        g(&mut v, 2, 7, 8, 13, m[s[10] as usize], m[s[14] as usize]);
        g(&mut v, 3, 4, 9, 14, m[s[11] as usize], m[s[15] as usize]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

/// Input length of the EIP-152 precompile.
pub const F_INPUT_LENGTH: usize = 213;

/// Errors of the `blake2F` precompile (`core/vm/contracts.go`), Display text identical to Go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PrecompileError {
    #[error("invalid input length")]
    InvalidInputLength,
    #[error("invalid final flag")]
    InvalidFinalFlag,
}

/// The `Run` body of Go's `blake2F` precompile: parse the 213-byte input
/// (`rounds[4,be] h[64,le] m[128,le] t[16,le] final[1]`), run [`f`], return `h` (64 bytes, le).
pub fn run_f_precompile(input: &[u8]) -> Result<[u8; 64], PrecompileError> {
    if input.len() != F_INPUT_LENGTH {
        return Err(PrecompileError::InvalidInputLength);
    }
    if input[212] > 1 {
        return Err(PrecompileError::InvalidFinalFlag);
    }
    let rounds = u32::from_be_bytes(input[0..4].try_into().unwrap());
    let final_block = input[212] == 1;
    let le = |o: usize| u64::from_le_bytes(input[o..o + 8].try_into().unwrap());
    let mut h = [0u64; 8];
    let mut m = [0u64; 16];
    for (i, x) in h.iter_mut().enumerate() {
        *x = le(4 + i * 8);
    }
    for (i, x) in m.iter_mut().enumerate() {
        *x = le(68 + i * 8);
    }
    let t = [le(196), le(204)];
    f(&mut h, &m, t, final_block, rounds);
    let mut out = [0u8; 64];
    for (i, x) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&x.to_le_bytes());
    }
    Ok(out)
}
