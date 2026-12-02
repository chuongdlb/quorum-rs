//! 256-bit arithmetic with the exact behaviour of holiman/uint256 as used by the EVM.

use quorum_common::U256;

#[inline(always)]
pub fn is_neg(x: &U256) -> bool {
    x.bit(255)
}

#[inline(always)]
fn abs(x: U256) -> U256 {
    if is_neg(&x) {
        x.wrapping_neg()
    } else {
        x
    }
}

/// `z.Div(x, y)`: division by zero is zero.
#[inline]
pub fn div(x: U256, y: U256) -> U256 {
    if y.is_zero() {
        U256::ZERO
    } else {
        x / y
    }
}

/// `z.Mod(x, y)`: modulo zero is zero.
#[inline]
pub fn rem(x: U256, y: U256) -> U256 {
    if y.is_zero() {
        U256::ZERO
    } else {
        x % y
    }
}

/// `z.SDiv(x, y)`.
pub fn sdiv(x: U256, y: U256) -> U256 {
    if y.is_zero() || x.is_zero() {
        return U256::ZERO;
    }
    let (xn, yn) = (is_neg(&x), is_neg(&y));
    let q = abs(x) / abs(y);
    if xn != yn {
        q.wrapping_neg()
    } else {
        q
    }
}

/// `z.SMod(x, y)`: the sign of the result follows the dividend.
pub fn smod(x: U256, y: U256) -> U256 {
    if y.is_zero() || x.is_zero() {
        return U256::ZERO;
    }
    let xn = is_neg(&x);
    let r = abs(x) % abs(y);
    if xn {
        r.wrapping_neg()
    } else {
        r
    }
}

/// `z.ExtendSign(x, byteNum)`.
pub fn extend_sign(x: U256, byte_num: &U256) -> U256 {
    if !crate::common::is_u64(byte_num) || crate::common::low_u64(byte_num) > 30 {
        return x;
    }
    let bit = (crate::common::low_u64(byte_num) * 8 + 7) as usize;
    let mask = (U256::from(1u8) << bit) - U256::from(1u8);
    if x.bit(bit) {
        x | !mask
    } else {
        x & mask
    }
}

/// `z.Byte(n)`: the n'th byte counting from the most significant one, zero if n >= 32.
#[inline]
pub fn byte(th: &U256, val: &U256) -> U256 {
    if !crate::common::is_u64(th) || crate::common::low_u64(th) >= 32 {
        return U256::ZERO;
    }
    let i = crate::common::low_u64(th) as usize;
    U256::from(val.byte(31 - i))
}

/// Signed less-than.
#[inline]
pub fn slt(x: &U256, y: &U256) -> bool {
    match (is_neg(x), is_neg(y)) {
        (true, false) => true,
        (false, true) => false,
        _ => x < y,
    }
}

/// Signed greater-than.
#[inline]
pub fn sgt(x: &U256, y: &U256) -> bool {
    slt(y, x)
}

/// `z.SRsh(x, n)` for n < 256 (and any n, saturating).
#[inline]
pub fn srsh(x: U256, n: usize) -> U256 {
    if is_neg(&x) {
        if n >= 256 {
            U256::MAX
        } else {
            !((!x) >> n)
        }
    } else if n >= 256 {
        U256::ZERO
    } else {
        x >> n
    }
}

/// `z.Exp(base, exponent)` (wrapping).
#[inline]
pub fn exp(base: U256, exponent: U256) -> U256 {
    base.pow(exponent)
}

/// `z.AddMod(x, y, m)`; zero modulus gives zero.
#[inline]
pub fn addmod(x: U256, y: U256, m: U256) -> U256 {
    if m.is_zero() {
        U256::ZERO
    } else {
        x.add_mod(y, m)
    }
}

/// `z.MulMod(x, y, m)`; zero modulus gives zero.
#[inline]
pub fn mulmod(x: U256, y: U256, m: U256) -> U256 {
    if m.is_zero() {
        U256::ZERO
    } else {
        x.mul_mod(y, m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> U256 {
        U256::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
    }

    #[test]
    fn signed_ops() {
        let min = U256::from(1u8) << 255usize;
        let m1 = U256::MAX;
        assert_eq!(sdiv(min, m1), min);
        assert_eq!(sdiv(U256::from(7u8), U256::ZERO), U256::ZERO);
        assert_eq!(smod(U256::from(10u8).wrapping_neg(), U256::from(3u8)), U256::from(1u8).wrapping_neg());
        assert_eq!(srsh(m1, 300), U256::MAX);
        assert_eq!(srsh(min, 1), u("c000000000000000000000000000000000000000000000000000000000000000"));
        assert_eq!(extend_sign(U256::from(0x80u8), &U256::ZERO), U256::MAX - U256::from(0x7fu8));
        assert!(slt(&m1, &U256::ZERO));
        assert_eq!(byte(&U256::from(31u8), &U256::from(0xabu8)), U256::from(0xabu8));
        assert_eq!(addmod(U256::MAX, U256::from(2u8), U256::from(2u8)), U256::from(1u8));
    }
}
