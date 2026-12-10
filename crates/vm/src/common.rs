//! Port of `core/vm/common.go`.

use quorum_common::U256;

/// Low 64 bits and whether the value did not fit (holiman `Uint64WithOverflow`).
#[inline(always)]
pub fn u64_overflow(x: &U256) -> (u64, bool) {
    let l = x.as_limbs();
    (l[0], (l[1] | l[2] | l[3]) != 0)
}

/// `IsUint64`.
#[inline(always)]
pub fn is_u64(x: &U256) -> bool {
    let l = x.as_limbs();
    (l[1] | l[2] | l[3]) == 0
}

/// Low 64 bits (`Uint64`).
#[inline(always)]
pub fn low_u64(x: &U256) -> u64 {
    x.as_limbs()[0]
}

/// calcMemSize64 calculates the required memory size, and returns
/// the size and whether the result overflowed uint64
#[inline]
pub fn calc_mem_size64(off: &U256, l: &U256) -> (u64, bool) {
    if !is_u64(l) {
        return (0, true);
    }
    calc_mem_size64_with_uint(off, low_u64(l))
}

/// Identical to `calc_mem_size64`, but length is a u64.
#[inline]
pub fn calc_mem_size64_with_uint(off: &U256, length64: u64) -> (u64, bool) {
    // if length is zero, memsize is always zero, regardless of offset
    if length64 == 0 {
        return (0, false);
    }
    // Check that offset doesn't overflow
    let (offset64, overflow) = u64_overflow(off);
    if overflow {
        return (0, true);
    }
    let val = offset64.wrapping_add(length64);
    // if value < either of its parts, then it overflowed
    (val, val < offset64)
}

/// getData returns a slice from the data based on the start and size and pads
/// up to size with zeros. Allocates; hot paths use [`copy_padded`] instead.
pub fn get_data(data: &[u8], start: u64, size: u64) -> Vec<u8> {
    let mut out = vec![0u8; size as usize];
    copy_padded(data, start, &mut out);
    out
}

/// Copies `data[start..]` into `dst` (zero filling the rest). Overflow safe like `getData`.
#[inline]
pub fn copy_padded(data: &[u8], start: u64, dst: &mut [u8]) {
    let length = data.len() as u64;
    let start = start.min(length);
    let end = start.saturating_add(dst.len() as u64).min(length);
    let src = &data[start as usize..end as usize];
    dst[..src.len()].copy_from_slice(src);
    for b in &mut dst[src.len()..] {
        *b = 0;
    }
}

/// toWordSize returns the ceiled word size required for memory expansion.
#[inline]
pub fn to_word_size(size: u64) -> u64 {
    if size > u64::MAX - 31 {
        return u64::MAX / 32 + 1;
    }
    (size + 31) / 32
}

pub fn all_zero(b: &[u8]) -> bool {
    b.iter().all(|&x| x == 0)
}

/// `math.SafeAdd`.
#[inline(always)]
pub fn safe_add(x: u64, y: u64) -> (u64, bool) {
    x.overflowing_add(y)
}

/// `math.SafeMul`.
#[inline(always)]
pub fn safe_mul(x: u64, y: u64) -> (u64, bool) {
    x.overflowing_mul(y)
}

/// `Bytes20()` of the low 20 bytes of a word.
#[inline]
pub fn to_address(x: &U256) -> quorum_common::Address {
    let b = x.to_be_bytes::<32>();
    let mut a = [0u8; 20];
    a.copy_from_slice(&b[12..]);
    quorum_common::Address(a)
}

/// `SetBytes` of an address (left padded).
#[inline]
pub fn from_address(a: &quorum_common::Address) -> U256 {
    U256::from_be_slice(&a.0)
}

/// `Bytes32()` as a hash.
#[inline]
pub fn to_hash(x: &U256) -> quorum_common::Hash {
    quorum_common::Hash(x.to_be_bytes::<32>())
}

#[inline]
pub fn from_hash(h: &quorum_common::Hash) -> U256 {
    U256::from_be_bytes(h.0)
}
