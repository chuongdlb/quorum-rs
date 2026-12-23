//! Runtime-dispatched Keccak-256 one-shot implementation for x86_64 using AVX2.
//!
//! The `keccak-asm` crate picks its AVX2 backend at compile time from `target_feature`, which
//! would require building the whole workspace with `target-cpu=native` (non-portable binaries).
//! This module instead compiles the AVX2 permutation as a `#[target_feature(enable = "avx2")]`
//! function and only calls it when the CPU supports AVX2 at run time; every other machine keeps
//! using the assembly / portable backend in `lib.rs`.
//!
//! The permutation is adapted from Andy Polyakov's Cryptogams `keccak1600-avx2.pl`
//! (BSD-3-Clause) via the `keccak-asm` crate's Rust port (also BSD-3-Clause, Copyright (c)
//! 2017 CRYPTOGAMS by <appro@openssl.org>).

use core::arch::x86_64::*;
use core::ptr;

const KECCAK: u8 = 0x01;
const RATE: usize = 136;

#[allow(dead_code)]
const RC: [u64; 24] = [
    0x1,
    0x8082,
    0x800000000000808a,
    0x8000000080008000,
    0x808b,
    0x80000001,
    0x8000000080008081,
    0x8000000000008009,
    0x8a,
    0x88,
    0x80008009,
    0x8000000a,
    0x8000808b,
    0x800000000000008b,
    0x8000000000008089,
    0x8000000000008003,
    0x8000000000008002,
    0x8000000000000080,
    0x800a,
    0x800000008000000a,
    0x8000000080008081,
    0x8000000000008080,
    0x80000001,
    0x8000000080008008,
];

#[inline(always)]
unsafe fn tail<const PAD: u8>(input: *const u8, len: usize) -> u64 {
    if PAD == 0 {
        return 0;
    }
    let remaining = len % 8;
    let mut input = input.add(len - remaining);
    let mut value = u64::from(PAD) << (remaining * 8);
    // Read only the trailing bytes; a padded block and a copy call are unnecessary.
    if remaining & 4 != 0 {
        value |= u64::from(ptr::read_unaligned(input.cast::<u32>()));
        input = input.add(4);
    }
    if remaining & 2 != 0 {
        value |= u64::from(ptr::read_unaligned(input.cast::<u16>())) << ((remaining & 4) * 8);
        input = input.add(2);
    }
    if remaining & 1 != 0 {
        value |= u64::from(input.read()) << ((remaining & 6) * 8);
    }
    value
}

#[inline(always)]
unsafe fn word<const PAD: u8>(input: *const u8, len: usize, rate: usize, lane: usize, tail: u64) -> u64 {
    let offset = lane * 8;
    if offset >= rate {
        return 0;
    }
    if PAD == 0 {
        return ptr::read_unaligned(input.add(offset).cast());
    }
    let mut value = if offset + 8 <= len {
        ptr::read_unaligned(input.add(offset).cast())
    } else if lane == len / 8 {
        tail
    } else {
        0
    };
    if offset == rate - 8 && len < rate {
        value |= 1 << 63;
    }
    value
}

/// Keccak-256 of `data` (one-shot). Caller must have checked AVX2 support.
#[target_feature(enable = "avx2")]
pub unsafe fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut lanes = Lanes::new();
    lanes.absorb_message::<RATE, KECCAK>(data.as_ptr(), data.len());
    let mut out = [0u8; 32];
    lanes.squeeze(out.as_mut_ptr(), 32);
    out
}

struct Lanes {
    a00: __m256i,
    a01: __m256i,
    a20: __m256i,
    a31: __m256i,
    a21: __m256i,
    a41: __m256i,
    a11: __m256i,
}

impl Lanes {
    #[inline(always)]
    unsafe fn new() -> Self {
        core::mem::zeroed()
    }

    #[inline(always)]
    unsafe fn absorb_message<const RATE: usize, const PAD: u8>(
        &mut self,
        mut input: *const u8,
        mut len: usize,
    ) {
        loop {
            let last = len < RATE;
            self.absorb_block::<PAD>(input, len.min(RATE), RATE);
            self.permute();
            if last {
                break;
            }
            input = input.add(RATE);
            len -= RATE;
        }
    }

    #[inline(always)]
    unsafe fn absorb_block<const PAD: u8>(&mut self, input: *const u8, len: usize, rate: usize) {
        let tail = tail::<PAD>(input, len);
        self.a00 = _mm256_xor_si256(
            self.a00,
            _mm256_set1_epi64x(word::<PAD>(input, len, rate, 0, tail) as i64),
        );
        self.a01 = _mm256_xor_si256(
            self.a01,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 4, tail) as i64,
                word::<PAD>(input, len, rate, 3, tail) as i64,
                word::<PAD>(input, len, rate, 2, tail) as i64,
                word::<PAD>(input, len, rate, 1, tail) as i64,
            ),
        );
        self.a20 = _mm256_xor_si256(
            self.a20,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 15, tail) as i64,
                word::<PAD>(input, len, rate, 5, tail) as i64,
                word::<PAD>(input, len, rate, 20, tail) as i64,
                word::<PAD>(input, len, rate, 10, tail) as i64,
            ),
        );
        self.a31 = _mm256_xor_si256(
            self.a31,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 14, tail) as i64,
                word::<PAD>(input, len, rate, 23, tail) as i64,
                word::<PAD>(input, len, rate, 7, tail) as i64,
                word::<PAD>(input, len, rate, 16, tail) as i64,
            ),
        );
        self.a21 = _mm256_xor_si256(
            self.a21,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 19, tail) as i64,
                word::<PAD>(input, len, rate, 8, tail) as i64,
                word::<PAD>(input, len, rate, 22, tail) as i64,
                word::<PAD>(input, len, rate, 11, tail) as i64,
            ),
        );
        self.a41 = _mm256_xor_si256(
            self.a41,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 9, tail) as i64,
                word::<PAD>(input, len, rate, 13, tail) as i64,
                word::<PAD>(input, len, rate, 17, tail) as i64,
                word::<PAD>(input, len, rate, 21, tail) as i64,
            ),
        );
        self.a11 = _mm256_xor_si256(
            self.a11,
            _mm256_set_epi64x(
                word::<PAD>(input, len, rate, 24, tail) as i64,
                word::<PAD>(input, len, rate, 18, tail) as i64,
                word::<PAD>(input, len, rate, 12, tail) as i64,
                word::<PAD>(input, len, rate, 6, tail) as i64,
            ),
        );
    }

    #[inline(always)]
    unsafe fn permute(&mut self) {
        for &rc in &RC {
            let mut t6 = _mm256_shuffle_epi32::<78>(self.a20);
            let mut t5 = _mm256_xor_si256(self.a41, self.a31);
            let mut t2 = _mm256_xor_si256(self.a21, self.a11);
            t5 = _mm256_xor_si256(t5, self.a01);
            t5 = _mm256_xor_si256(t5, t2);
            let mut t4 = _mm256_permute4x64_epi64::<147>(t5);
            t6 = _mm256_xor_si256(t6, self.a20);
            let mut t0 = _mm256_permute4x64_epi64::<78>(t6);
            let mut t1 = _mm256_srli_epi64::<63>(t5);
            t2 = _mm256_add_epi64(t5, t5);
            t1 = _mm256_or_si256(t1, t2);
            let mut t8 = _mm256_permute4x64_epi64::<57>(t1);
            let mut t7 = _mm256_xor_si256(t1, t4);
            t7 = _mm256_permute4x64_epi64::<0>(t7);
            t6 = _mm256_xor_si256(t6, self.a00);
            t6 = _mm256_xor_si256(t6, t0);
            t0 = _mm256_srli_epi64::<63>(t6);
            t1 = _mm256_add_epi64(t6, t6);
            t1 = _mm256_or_si256(t1, t0);
            self.a20 = _mm256_xor_si256(self.a20, t7);
            self.a00 = _mm256_xor_si256(self.a00, t7);
            t8 = _mm256_blend_epi32::<192>(t8, t1);
            t4 = _mm256_blend_epi32::<3>(t4, t6);
            t8 = _mm256_xor_si256(t8, t4);
            let mut t3 = _mm256_sllv_epi64(self.a20, _mm256_set_epi64x(41, 36, 18, 3));
            self.a20 = _mm256_srlv_epi64(self.a20, _mm256_set_epi64x(23, 28, 46, 61));
            self.a20 = _mm256_or_si256(self.a20, t3);
            self.a31 = _mm256_xor_si256(self.a31, t8);
            t4 = _mm256_sllv_epi64(self.a31, _mm256_set_epi64x(39, 56, 6, 45));
            self.a31 = _mm256_srlv_epi64(self.a31, _mm256_set_epi64x(25, 8, 58, 19));
            self.a31 = _mm256_or_si256(self.a31, t4);
            self.a21 = _mm256_xor_si256(self.a21, t8);
            t5 = _mm256_sllv_epi64(self.a21, _mm256_set_epi64x(8, 55, 61, 10));
            self.a21 = _mm256_srlv_epi64(self.a21, _mm256_set_epi64x(56, 9, 3, 54));
            self.a21 = _mm256_or_si256(self.a21, t5);
            self.a41 = _mm256_xor_si256(self.a41, t8);
            t6 = _mm256_sllv_epi64(self.a41, _mm256_set_epi64x(20, 25, 15, 2));
            self.a41 = _mm256_srlv_epi64(self.a41, _mm256_set_epi64x(44, 39, 49, 62));
            self.a41 = _mm256_or_si256(self.a41, t6);
            self.a11 = _mm256_xor_si256(self.a11, t8);
            t3 = _mm256_permute4x64_epi64::<141>(self.a20);
            t4 = _mm256_permute4x64_epi64::<141>(self.a31);
            t7 = _mm256_sllv_epi64(self.a11, _mm256_set_epi64x(14, 21, 43, 44));
            t1 = _mm256_srlv_epi64(self.a11, _mm256_set_epi64x(50, 43, 21, 20));
            t1 = _mm256_or_si256(t1, t7);
            self.a01 = _mm256_xor_si256(self.a01, t8);
            t5 = _mm256_permute4x64_epi64::<27>(self.a21);
            t6 = _mm256_permute4x64_epi64::<114>(self.a41);
            t8 = _mm256_sllv_epi64(self.a01, _mm256_set_epi64x(27, 28, 62, 1));
            t2 = _mm256_srlv_epi64(self.a01, _mm256_set_epi64x(37, 36, 2, 63));
            t2 = _mm256_or_si256(t2, t8);

            self.a20 = chi(t2, mix(t4, t5, t6, t3), mix(t6, t4, t3, t5));
            self.a31 = _mm256_permute4x64_epi64::<27>(chi(t3, mix(t2, t6, t4, t5), mix(t4, t2, t5, t6)));
            self.a21 = chi(t4, mix(t6, t3, t5, t2), mix(t5, t6, t2, t3));
            self.a41 = _mm256_permute4x64_epi64::<141>(chi(t5, mix(t3, t4, t2, t6), mix(t2, t3, t6, t4)));
            self.a11 = _mm256_permute4x64_epi64::<114>(chi(t6, mix(t5, t2, t3, t4), mix(t3, t5, t4, t2)));
            self.a01 = chi(
                t1,
                _mm256_blend_epi32::<192>(_mm256_permute4x64_epi64::<57>(t1), self.a00),
                _mm256_blend_epi32::<48>(_mm256_permute4x64_epi64::<30>(t1), self.a00),
            );
            self.a00 = _mm256_xor_si256(
                self.a00,
                _mm256_permute4x64_epi64::<0>(_mm256_andnot_si256(t1, _mm256_srli_si256::<8>(t1))),
            );
            self.a00 = _mm256_xor_si256(self.a00, _mm256_set1_epi64x(rc as i64));
        }
    }

    #[inline(always)]
    unsafe fn squeeze(&self, output: *mut u8, len: usize) {
        if len > 0 {
            let word = (_mm256_extract_epi64::<0>(self.a00) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output, len.min(8));
        }
        if len > 8 {
            let word = (_mm256_extract_epi64::<0>(self.a01) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(8), (len - 8).min(8));
        }
        if len > 16 {
            let word = (_mm256_extract_epi64::<1>(self.a01) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(16), (len - 16).min(8));
        }
        if len > 24 {
            let word = (_mm256_extract_epi64::<2>(self.a01) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(24), (len - 24).min(8));
        }
        if len > 32 {
            let word = (_mm256_extract_epi64::<3>(self.a01) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(32), (len - 32).min(8));
        }
        if len > 40 {
            let word = (_mm256_extract_epi64::<2>(self.a20) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(40), (len - 40).min(8));
        }
        if len > 48 {
            let word = (_mm256_extract_epi64::<0>(self.a11) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(48), (len - 48).min(8));
        }
        if len > 56 {
            let word = (_mm256_extract_epi64::<1>(self.a31) as u64).to_le_bytes();
            ptr::copy_nonoverlapping(word.as_ptr(), output.add(56), (len - 56).min(8));
        }
    }
}

#[inline(always)]
unsafe fn mix(a: __m256i, b: __m256i, c: __m256i, d: __m256i) -> __m256i {
    // Use two blend levels to select [a[0], b[1], c[2], d[3]].
    _mm256_blend_epi32::<60>(_mm256_blend_epi32::<192>(a, d), _mm256_blend_epi32::<48>(b, c))
}

#[inline(always)]
unsafe fn chi(a: __m256i, b: __m256i, c: __m256i) -> __m256i {
    _mm256_xor_si256(a, _mm256_andnot_si256(b, c))
}
