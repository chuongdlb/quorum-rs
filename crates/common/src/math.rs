//! Port of `common/math` (`big.go`, `integer.go`).
//!
//! Go's `*big.Int` is mapped to [`num_bigint::BigInt`] wherever the Go function accepts values
//! that are not limited to 256 bits (so results match Go for inputs > 256 bits and negative
//! inputs). Functions that mutate their argument in Go (`U256`, `U256Bytes`, `Exp`) take
//! shared references here and return a fresh value; the numerical result is identical.

use crate::U256;
use num_bigint::{BigInt, BigUint, Sign};
use num_traits::{One, Signed, Zero};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

pub use num_bigint;

// ---------------------------------------------------------------------------------------
// integer.go constants
// ---------------------------------------------------------------------------------------

pub const MAX_INT8: i64 = (1 << 7) - 1;
pub const MIN_INT8: i64 = -(1 << 7);
pub const MAX_INT16: i64 = (1 << 15) - 1;
pub const MIN_INT16: i64 = -(1 << 15);
pub const MAX_INT32: i64 = (1 << 31) - 1;
pub const MIN_INT32: i64 = -(1 << 31);
pub const MAX_INT64: i64 = i64::MAX;
pub const MIN_INT64: i64 = i64::MIN;
pub const MAX_UINT8: u64 = (1 << 8) - 1;
pub const MAX_UINT16: u64 = (1 << 16) - 1;
pub const MAX_UINT32: u64 = (1 << 32) - 1;
pub const MAX_UINT64: u64 = u64::MAX;

/// Go `MaxBig63` (2^63 - 1) as an unsigned word.
pub const MAX_BIG63: u64 = i64::MAX as u64;
/// Go `MaxBig256` (2^256 - 1).
pub const MAX_BIG256: U256 = U256::MAX;

/// Go `MaxBig256` as an arbitrary precision integer.
pub fn max_big256() -> BigInt {
    u256_to_bigint(MAX_BIG256)
}

/// Go `MaxBig63` as an arbitrary precision integer.
pub fn max_big63() -> BigInt {
    BigInt::from(MAX_BIG63)
}

fn tt255() -> BigInt {
    BigInt::one() << 255usize
}

fn tt256() -> BigInt {
    BigInt::one() << 256usize
}

fn tt256m1() -> BigInt {
    tt256() - 1
}

// ---------------------------------------------------------------------------------------
// Go strconv.Quote subset used by the "%q" verbs in error messages
// ---------------------------------------------------------------------------------------

/// Go `strconv.Quote` (`%q`) for valid UTF-8 input. Non-ASCII printable runes are kept
/// as-is; control characters use Go's escapes. (Go's Unicode `IsPrint` tables are
/// approximated with "not a control or format character" for non-ASCII runes.)
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if (' '..='~').contains(&c) => out.push(c),
            c if (c as u32) < 0x80 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() || c == '\u{feff}' || c == '\u{a0}' || c.is_whitespace() => {
                if (c as u32) < 0x10000 {
                    out.push_str(&format!("\\u{:04x}", c as u32))
                } else {
                    out.push_str(&format!("\\U{:08x}", c as u32))
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------------------
// big.Int string parsing with Go's SetString semantics
// ---------------------------------------------------------------------------------------

/// Go `new(big.Int).SetString(s, base)` for base 10 and 16: an optional single `+`/`-`
/// followed by at least one digit of the base; no underscores, no prefixes, no spaces.
pub(crate) fn set_string(s: &str, base: u32) -> Option<BigInt> {
    let b = s.as_bytes();
    let (neg, digits) = match b.first() {
        Some(b'+') => (false, &b[1..]),
        Some(b'-') => (true, &b[1..]),
        _ => (false, b),
    };
    if digits.is_empty() || !digits.iter().all(|&c| (c as char).to_digit(base).is_some()) {
        return None;
    }
    let mag = BigUint::parse_bytes(digits, base)?;
    Some(BigInt::from_biguint(if neg { Sign::Minus } else { Sign::Plus }, mag))
}

// ---------------------------------------------------------------------------------------
// HexOrDecimal256 / Decimal256
// ---------------------------------------------------------------------------------------

/// Error text of Go's `invalid hex or decimal integer %q`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid hex or decimal integer {}", go_quote(.0))]
pub struct InvalidIntegerError(pub String);

/// Go `math.HexOrDecimal256`: an integer that is marshalled as hex but unmarshalled from
/// either hex (`0x` prefix) or decimal text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub struct HexOrDecimal256(pub BigInt);

impl HexOrDecimal256 {
    /// Go `NewHexOrDecimal256`.
    pub fn new(x: i64) -> Self {
        HexOrDecimal256(BigInt::from(x))
    }

    /// Go `(*HexOrDecimal256).UnmarshalText`.
    pub fn unmarshal_text(input: &str) -> Result<Self, InvalidIntegerError> {
        match parse_big256(input) {
            Some(v) => Ok(HexOrDecimal256(v)),
            None => Err(InvalidIntegerError(input.to_string())),
        }
    }

    /// Go `MarshalText`: `fmt.Sprintf("%#x", i)` (so negative values are `-0x...`).
    pub fn marshal_text(&self) -> String {
        format!("{:#x}", self.0)
    }

    /// The value as `U256` if it is within `0..2^256`.
    pub fn to_u256(&self) -> Option<U256> {
        bigint_to_u256(&self.0)
    }
}

impl Serialize for HexOrDecimal256 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for HexOrDecimal256 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Self::unmarshal_text(&s).map_err(de::Error::custom)
    }
}

/// Go `math.Decimal256`: like [`HexOrDecimal256`] but marshalled as a decimal string.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub struct Decimal256(pub BigInt);

impl Decimal256 {
    /// Go `NewDecimal256`.
    pub fn new(x: i64) -> Self {
        Decimal256(BigInt::from(x))
    }

    /// Go `(*Decimal256).UnmarshalText` (same parser as `HexOrDecimal256`).
    pub fn unmarshal_text(input: &str) -> Result<Self, InvalidIntegerError> {
        match parse_big256(input) {
            Some(v) => Ok(Decimal256(v)),
            None => Err(InvalidIntegerError(input.to_string())),
        }
    }

    /// Go `MarshalText`.
    pub fn marshal_text(&self) -> String {
        self.0.to_string()
    }
}

impl std::fmt::Display for Decimal256 {
    /// Go `(*Decimal256).String`: `fmt.Sprintf("%#d", i)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for Decimal256 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for Decimal256 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Self::unmarshal_text(&s).map_err(de::Error::custom)
    }
}

/// Go `ParseBig256`: parses a decimal or `0x`-prefixed hexadecimal string. The empty string
/// is zero. Fails when the magnitude needs more than 256 bits. Like Go's `SetString`, a
/// leading `+`/`-` sign is accepted (also after the `0x` prefix).
pub fn parse_big256(s: &str) -> Option<BigInt> {
    if s.is_empty() {
        return Some(BigInt::zero());
    }
    let b = s.as_bytes();
    let v = if b.len() >= 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X') {
        set_string(&s[2..], 16)
    } else {
        set_string(s, 10)
    };
    match v {
        Some(v) if v.bits() > 256 => None,
        other => other,
    }
}

/// Go `MustParseBig256`; panics with `invalid 256 bit integer: <s>`.
pub fn must_parse_big256(s: &str) -> BigInt {
    parse_big256(s).unwrap_or_else(|| panic!("invalid 256 bit integer: {s}"))
}

/// Converts a `U256` to a `BigInt`.
pub fn u256_to_bigint(v: U256) -> BigInt {
    BigInt::from_bytes_be(Sign::Plus, &v.to_be_bytes::<32>())
}

/// Converts a non-negative `BigInt` below 2^256 to `U256`.
pub fn bigint_to_u256(v: &BigInt) -> Option<U256> {
    if v.is_negative() || v.bits() > 256 {
        return None;
    }
    let mut limbs = [0u64; 4];
    for (i, d) in v.magnitude().iter_u64_digits().enumerate() {
        limbs[i] = d;
    }
    Some(U256::from_limbs(limbs))
}

// ---------------------------------------------------------------------------------------
// big.go helpers
// ---------------------------------------------------------------------------------------

/// Go `BigPow(a, b)`: a**b; like `big.Int.Exp` with a nil modulus, the result is 1 when
/// `b <= 0`.
pub fn big_pow(a: i64, b: i64) -> BigInt {
    if b <= 0 {
        return BigInt::one();
    }
    let e = u32::try_from(b).expect("BigPow exponent too large");
    num_traits::pow::Pow::pow(BigInt::from(a), e)
}

/// Go `BigMax`: returns `y` if `x < y`, otherwise `x` (a reference to one of the inputs).
pub fn big_max<'a, T: Ord>(x: &'a T, y: &'a T) -> &'a T {
    if x < y {
        y
    } else {
        x
    }
}

/// Go `BigMin`: returns `y` if `x > y`, otherwise `x` (a reference to one of the inputs).
pub fn big_min<'a, T: Ord>(x: &'a T, y: &'a T) -> &'a T {
    if x > y {
        y
    } else {
        x
    }
}

/// Go `FirstBitSet`: index of the first set bit (counting from the least significant), or
/// the bit length when no bit is set (0 for zero).
pub fn first_bit_set(v: &BigInt) -> usize {
    match v.magnitude().trailing_zeros() {
        // lowest set bit of -m (two's complement) equals that of m
        Some(tz) => tz as usize,
        None => 0,
    }
}

/// Go `PaddedBigBytes`: big-endian bytes of |bigint| left-padded with zeros to `n` bytes
/// (longer values are returned unpadded).
pub fn padded_big_bytes(bigint: &BigInt, n: usize) -> Vec<u8> {
    if (bigint.bits() as usize) / 8 >= n {
        return big_bytes(bigint);
    }
    let mut ret = vec![0u8; n];
    read_bits(bigint, &mut ret);
    ret
}

/// Go `big.Int.Bytes`: minimal big-endian bytes of |x| (empty for zero).
pub fn big_bytes(x: &BigInt) -> Vec<u8> {
    if x.is_zero() {
        Vec::new()
    } else {
        x.magnitude().to_bytes_be()
    }
}

/// Go `bigEndianByteAt`: the n-th byte counted from the least significant end of |bigint|.
pub fn big_endian_byte_at(bigint: &BigInt, n: usize) -> u8 {
    let i = n / 8;
    match bigint.magnitude().iter_u64_digits().nth(i) {
        None => 0,
        Some(word) => (word >> (8 * (n % 8))) as u8,
    }
}

/// Go `Byte`: the n-th byte (from the most significant end) of the big-endian
/// `padlength`-byte representation of `bigint`.
pub fn byte(bigint: &BigInt, padlength: usize, n: usize) -> u8 {
    if n >= padlength {
        return 0;
    }
    big_endian_byte_at(bigint, padlength - 1 - n)
}

/// Go `ReadBits`: writes the big-endian bytes of |bigint| into `buf`, right aligned. Like
/// Go, whole 64-bit words are written; bytes of `buf` above the value's highest word are
/// left untouched.
pub fn read_bits(bigint: &BigInt, buf: &mut [u8]) {
    let mut i = buf.len();
    for mut d in bigint.magnitude().iter_u64_digits() {
        let mut j = 0;
        while j < 8 && i > 0 {
            i -= 1;
            buf[i] = d as u8;
            d >>= 8;
            j += 1;
        }
    }
}

/// Go `U256`: `x mod 2^256` (two's complement wrap for negative values).
pub fn u256(x: &BigInt) -> BigInt {
    x & tt256m1()
}

/// Go `U256Bytes`: `PaddedBigBytes(U256(n), 32)`.
pub fn u256_bytes(n: &BigInt) -> Vec<u8> {
    padded_big_bytes(&u256(n), 32)
}

/// Go `S256`: interprets a 256-bit unsigned value as two's complement signed.
/// `x` if `x < 2^255`, else `x - 2^256`.
pub fn s256(x: &BigInt) -> BigInt {
    if *x < tt255() {
        x.clone()
    } else {
        x - tt256()
    }
}

/// Go `Exp`: `base**exponent mod 2^256`, with Go's semantics for arbitrary-size inputs
/// (the exponent's magnitude is used; `exp(_, 0) == 1`).
pub fn exp(base: &BigInt, exponent: &BigInt) -> BigInt {
    let mut result = BigInt::one();
    let mut base = base.clone();
    for word in exponent.magnitude().iter_u64_digits() {
        let mut word = word;
        for _ in 0..64 {
            if word & 1 == 1 {
                result = u256(&(&result * &base));
            }
            base = u256(&(&base * &base));
            word >>= 1;
        }
    }
    result
}

/// `base**exponent mod 2^256` for EVM-style 256-bit operands (same value as [`exp`]).
pub fn exp_u256(base: U256, exponent: U256) -> U256 {
    base.wrapping_pow(exponent)
}

// ---------------------------------------------------------------------------------------
// integer.go
// ---------------------------------------------------------------------------------------

/// Go `math.HexOrDecimal64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct HexOrDecimal64(pub u64);

impl HexOrDecimal64 {
    /// Go `(*HexOrDecimal64).UnmarshalText`.
    pub fn unmarshal_text(input: &str) -> Result<Self, InvalidIntegerError> {
        match parse_uint64(input) {
            Some(v) => Ok(HexOrDecimal64(v)),
            None => Err(InvalidIntegerError(input.to_string())),
        }
    }

    /// Go `MarshalText`: `fmt.Sprintf("%#x", uint64(i))`.
    pub fn marshal_text(&self) -> String {
        format!("{:#x}", self.0)
    }
}

impl Serialize for HexOrDecimal64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for HexOrDecimal64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Self::unmarshal_text(&s).map_err(de::Error::custom)
    }
}

/// Go `strconv.ParseUint(s, base, 64)` for base 10 and 16 (digits only, no sign, no
/// underscores, non-empty, must fit 64 bits).
pub fn parse_uint_base(s: &str, base: u32) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut n: u64 = 0;
    for &c in s.as_bytes() {
        let d = (c as char).to_digit(base)? as u64;
        n = n.checked_mul(base as u64)?.checked_add(d)?;
    }
    Some(n)
}

/// Go `ParseUint64`: decimal or `0x`-prefixed hexadecimal; the empty string is zero.
pub fn parse_uint64(s: &str) -> Option<u64> {
    if s.is_empty() {
        return Some(0);
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X') {
        return parse_uint_base(&s[2..], 16);
    }
    parse_uint_base(s, 10)
}

/// Go `MustParseUint64`; panics with `invalid unsigned 64 bit integer: <s>`.
pub fn must_parse_uint64(s: &str) -> u64 {
    parse_uint64(s).unwrap_or_else(|| panic!("invalid unsigned 64 bit integer: {s}"))
}

/// Go `SafeSub`: `x - y` and whether it underflowed (the wrapped difference is returned).
pub fn safe_sub(x: u64, y: u64) -> (u64, bool) {
    x.overflowing_sub(y)
}

/// Go `SafeAdd`: `x + y` and whether it overflowed (the wrapped sum is returned).
pub fn safe_add(x: u64, y: u64) -> (u64, bool) {
    x.overflowing_add(y)
}

/// Go `SafeMul`: the low 64 bits of `x * y` and whether the product overflowed.
pub fn safe_mul(x: u64, y: u64) -> (u64, bool) {
    x.overflowing_mul(y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(s: &str) -> BigInt {
        s.parse().unwrap()
    }

    // ---- ported from big_test.go ----

    #[test]
    fn hex_or_decimal256() {
        let cases: &[(&str, Option<i128>)] = &[
            ("", Some(0)),
            ("0", Some(0)),
            ("0x0", Some(0)),
            ("12345678", Some(12345678)),
            ("0x12345678", Some(0x12345678)),
            ("0X12345678", Some(0x12345678)),
            ("0123456789", Some(123456789)),
            ("00", Some(0)),
            ("0x00", Some(0)),
            ("0x012345678abc", Some(0x12345678abc)),
            ("abcdef", None),
            ("0xgg", None),
            ("115792089237316195423570985008687907853269984665640564039457584007913129639936", None),
        ];
        for (input, want) in cases {
            let r = HexOrDecimal256::unmarshal_text(input);
            match want {
                None => assert!(r.is_err(), "{input}"),
                Some(w) => assert_eq!(r.unwrap().0, BigInt::from(*w), "{input}"),
            }
        }
    }

    #[test]
    #[should_panic]
    fn must_parse_big256_panics() {
        must_parse_big256("ggg");
    }

    #[test]
    fn big_max_min() {
        let a = BigInt::from(10);
        let b = BigInt::from(5);
        assert!(std::ptr::eq(big_max(&a, &b), &a));
        assert!(std::ptr::eq(big_max(&b, &a), &a));
        assert!(std::ptr::eq(big_min(&a, &b), &b));
        assert!(std::ptr::eq(big_min(&b, &a), &b));
    }

    #[test]
    fn first_bit_set_vectors() {
        for (n, ix) in [(0, 0), (1, 0), (2, 1), (0x100, 8)] {
            assert_eq!(first_bit_set(&BigInt::from(n)), ix);
        }
    }

    #[test]
    fn padded_big_bytes_vectors() {
        let cases: Vec<(BigInt, usize, Vec<u8>)> = vec![
            (BigInt::from(0), 4, vec![0, 0, 0, 0]),
            (BigInt::from(1), 4, vec![0, 0, 0, 1]),
            (BigInt::from(512), 4, vec![0, 0, 2, 0]),
            (big_pow(2, 32), 4, vec![1, 0, 0, 0, 0]),
        ];
        for (num, n, want) in cases {
            assert_eq!(padded_big_bytes(&num, n), want);
        }
    }

    #[test]
    fn read_bits_vectors() {
        for input in [
            "000000000000000000000000000000000000000000000000000000FEFCF3F8F0",
            "0000000000012345000000000000000000000000000000000000FEFCF3F8F0",
            "18F8F8F1000111000110011100222004330052300000000000000000FEFCF3F8F0",
        ] {
            let want = hex::decode(input).unwrap();
            let int = set_string(input, 16).unwrap();
            let mut buf = vec![0u8; want.len()];
            read_bits(&int, &mut buf);
            assert_eq!(buf, want);
        }
    }

    #[test]
    fn u256_vectors() {
        let p = |e: i64| big_pow(2, e);
        let cases: Vec<(BigInt, BigInt)> = vec![
            (BigInt::from(0), BigInt::from(0)),
            (BigInt::from(1), BigInt::from(1)),
            (p(255), p(255)),
            (p(256), BigInt::from(0)),
            (p(256) + 1, BigInt::from(1)),
            (BigInt::from(-1), p(256) - 1),
            (BigInt::from(-2), p(256) - 2),
            (p(-255), BigInt::from(1)),
        ];
        for (x, y) in cases {
            assert_eq!(u256(&x), y);
        }
    }

    #[test]
    fn u256_bytes_vector() {
        let mut want = vec![0u8; 32];
        want[31] = 1;
        assert_eq!(u256_bytes(&BigInt::from(1)), want);
    }

    #[test]
    fn big_endian_byte_at_vectors() {
        let cases: &[(&str, usize, u8)] = &[
            ("00", 0, 0x00),
            ("01", 1, 0x00),
            ("00", 1, 0x00),
            ("01", 0, 0x01),
            ("0000000000000000000000000000000000000000000000000000000000102030", 0, 0x30),
            ("0000000000000000000000000000000000000000000000000000000000102030", 1, 0x20),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 31, 0xAB),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 32, 0x00),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 500, 0x00),
        ];
        for (x, y, exp) in cases {
            let v = BigInt::from_bytes_be(Sign::Plus, &hex::decode(x).unwrap());
            assert_eq!(big_endian_byte_at(&v, *y), *exp, "{x} {y}");
        }
    }

    #[test]
    fn little_endian_byte_at_vectors() {
        let cases: &[(&str, usize, u8)] = &[
            ("00", 0, 0x00),
            ("01", 1, 0x00),
            ("00", 1, 0x00),
            ("01", 0, 0x00),
            ("0000000000000000000000000000000000000000000000000000000000102030", 0, 0x00),
            ("0000000000000000000000000000000000000000000000000000000000102030", 1, 0x00),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 31, 0x00),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 32, 0x00),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 0, 0xAB),
            ("ABCDEF0908070605040302010000000000000000000000000000000000000000", 1, 0xCD),
            ("00CDEF090807060504030201ffffffffffffffffffffffffffffffffffffffff", 0, 0x00),
            ("00CDEF090807060504030201ffffffffffffffffffffffffffffffffffffffff", 1, 0xCD),
            ("0000000000000000000000000000000000000000000000000000000000102030", 31, 0x30),
            ("0000000000000000000000000000000000000000000000000000000000102030", 30, 0x20),
            ("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", 32, 0x0),
            ("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", 31, 0xFF),
            ("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", 0xFFFF, 0x0),
        ];
        for (x, y, exp) in cases {
            let v = BigInt::from_bytes_be(Sign::Plus, &hex::decode(x).unwrap());
            assert_eq!(byte(&v, 32, *y), *exp, "{x} {y}");
        }
    }

    #[test]
    fn s256_vectors() {
        let p = |e: i64| big_pow(2, e);
        let cases: Vec<(BigInt, BigInt)> = vec![
            (BigInt::from(0), BigInt::from(0)),
            (BigInt::from(1), BigInt::from(1)),
            (BigInt::from(2), BigInt::from(2)),
            (p(255) - 1, p(255) - 1),
            (p(255), -p(255)),
            (p(256) - 1, BigInt::from(-1)),
            (p(256) - 2, BigInt::from(-2)),
        ];
        for (x, y) in cases {
            assert_eq!(s256(&x), y);
        }
    }

    #[test]
    fn exp_vectors() {
        let cases: Vec<(i64, i64, BigInt)> = vec![
            (0, 0, BigInt::from(1)),
            (1, 0, BigInt::from(1)),
            (1, 1, BigInt::from(1)),
            (1, 2, BigInt::from(1)),
            (3, 144, must_parse_big256("507528786056415600719754159741696356908742250191663887263627442114881")),
            (2, 255, must_parse_big256("57896044618658097711785492504343953926634992332820282019728792003956564819968")),
        ];
        for (b, e, want) in cases {
            assert_eq!(exp(&BigInt::from(b), &BigInt::from(e)), want);
        }
        assert_eq!(exp_u256(U256::from(3u64), U256::from(144u64)).to_string(), "507528786056415600719754159741696356908742250191663887263627442114881");
    }

    // ---- ported from integer_test.go ----

    #[test]
    fn overflow() {
        #[derive(Clone, Copy)]
        enum Op {
            Sub,
            Add,
            Mul,
        }
        let cases = [
            (u64::MAX, 1, true, Op::Add),
            (u64::MAX - 1, 1, false, Op::Add),
            (0, 1, true, Op::Sub),
            (0, 0, false, Op::Sub),
            (0, 0, false, Op::Mul),
            (10, 10, false, Op::Mul),
            (u64::MAX, 2, true, Op::Mul),
            (u64::MAX, 1, false, Op::Mul),
        ];
        for (i, (x, y, ov, op)) in cases.into_iter().enumerate() {
            let (_, got) = match op {
                Op::Sub => safe_sub(x, y),
                Op::Add => safe_add(x, y),
                Op::Mul => safe_mul(x, y),
            };
            assert_eq!(got, ov, "case {i}");
        }
    }

    #[test]
    fn hex_or_decimal64() {
        let cases: &[(&str, u64, bool)] = &[
            ("", 0, true),
            ("0", 0, true),
            ("0x0", 0, true),
            ("12345678", 12345678, true),
            ("0x12345678", 0x12345678, true),
            ("0X12345678", 0x12345678, true),
            ("0123456789", 123456789, true),
            ("0x00", 0, true),
            ("0x012345678abc", 0x12345678abc, true),
            ("abcdef", 0, false),
            ("0xgg", 0, false),
            ("18446744073709551617", 0, false),
        ];
        for (input, num, ok) in cases {
            let r = HexOrDecimal64::unmarshal_text(input);
            assert_eq!(r.is_ok(), *ok, "{input}");
            if let Ok(v) = r {
                assert_eq!(v.0, *num, "{input}");
            }
        }
    }

    #[test]
    fn must_parse_uint64_ok() {
        assert_eq!(must_parse_uint64("12345"), 12345);
    }

    #[test]
    #[should_panic]
    fn must_parse_uint64_panics() {
        must_parse_uint64("ggg");
    }

    #[test]
    fn marshal_and_errors() {
        assert_eq!(HexOrDecimal256::new(-255).marshal_text(), "-0xff");
        assert_eq!(HexOrDecimal256::new(0).marshal_text(), "0x0");
        assert_eq!(HexOrDecimal64(255).marshal_text(), "0xff");
        assert_eq!(
            HexOrDecimal64::unmarshal_text("a\"b\n").unwrap_err().to_string(),
            "invalid hex or decimal integer \"a\\\"b\\n\""
        );
        assert_eq!(serde_json::to_string(&HexOrDecimal256::new(16)).unwrap(), "\"0x10\"");
        assert_eq!(serde_json::from_str::<HexOrDecimal64>("\"0x10\"").unwrap(), HexOrDecimal64(16));
        assert!(serde_json::from_str::<HexOrDecimal64>("16").is_err());
        assert_eq!(big("5"), BigInt::from(5));
    }

    // ---- differential vectors generated by the Go implementation ----

    #[derive(serde::Deserialize)]
    struct Pb {
        #[serde(rename = "in")]
        input: String,
        ok: bool,
        dec: String,
        marshal: String,
        dec256: String,
    }
    #[derive(serde::Deserialize)]
    struct Pu {
        #[serde(rename = "in")]
        input: String,
        ok: bool,
        val: String,
        marshal: String,
    }
    #[derive(serde::Deserialize)]
    struct Bf {
        x: String,
        y: String,
        n: usize,
        m: usize,
        result: String,
    }

    fn data() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/data/math.json")).unwrap()
    }

    fn vec_of<T: serde::de::DeserializeOwned>(d: &serde_json::Value, k: &str) -> Vec<T> {
        serde_json::from_value(d[k].clone()).unwrap()
    }

    #[test]
    fn go_differential_parse() {
        let d = data();
        let cases: Vec<Pb> = vec_of(&d, "parse_big256");
        assert!(cases.len() > 2000);
        for c in &cases {
            let got = parse_big256(&c.input);
            assert_eq!(got.is_some(), c.ok, "ParseBig256({:?})", c.input);
            if let Some(v) = got {
                assert_eq!(v.to_string(), c.dec, "{:?}", c.input);
                assert_eq!(HexOrDecimal256(v.clone()).marshal_text(), c.marshal, "{:?}", c.input);
                assert_eq!(Decimal256(v).to_string(), c.dec256);
            }
        }
        let cases: Vec<Pu> = vec_of(&d, "parse_uint64");
        for c in &cases {
            let got = parse_uint64(&c.input);
            assert_eq!(got.is_some(), c.ok, "ParseUint64({:?})", c.input);
            if let Some(v) = got {
                assert_eq!(v.to_string(), c.val, "{:?}", c.input);
                assert_eq!(HexOrDecimal64(v).marshal_text(), c.marshal);
            }
        }
    }

    #[test]
    fn go_differential_bigint_funcs() {
        let d = data();
        let x = |c: &Bf| big(&c.x);
        for c in vec_of::<Bf>(&d, "padded_big_bytes") {
            assert_eq!(hex::encode(padded_big_bytes(&x(&c), c.n)), c.result, "padded {} {}", c.x, c.n);
        }
        for c in vec_of::<Bf>(&d, "read_bits") {
            let mut buf = vec![0xAAu8; c.n];
            read_bits(&x(&c), &mut buf);
            assert_eq!(hex::encode(buf), c.result, "read_bits {} {}", c.x, c.n);
        }
        for c in vec_of::<Bf>(&d, "u256") {
            assert_eq!(u256(&x(&c)).to_string(), c.result, "u256 {}", c.x);
        }
        for c in vec_of::<Bf>(&d, "u256_bytes") {
            assert_eq!(hex::encode(u256_bytes(&x(&c))), c.result);
        }
        for c in vec_of::<Bf>(&d, "s256") {
            assert_eq!(s256(&x(&c)).to_string(), c.result, "s256 {}", c.x);
        }
        for c in vec_of::<Bf>(&d, "first_bit_set") {
            assert_eq!(first_bit_set(&x(&c)).to_string(), c.result, "fbs {}", c.x);
        }
        for c in vec_of::<Bf>(&d, "byte") {
            assert_eq!(byte(&x(&c), 32 + c.m % 3, c.n).to_string(), c.result, "byte {} {} {}", c.x, c.n, c.m);
        }
        for c in vec_of::<Bf>(&d, "exp") {
            assert_eq!(exp(&x(&c), &big(&c.y)).to_string(), c.result, "exp {} {}", c.x, c.y);
        }
        for c in vec_of::<Bf>(&d, "big_max") {
            assert_eq!(big_max(&x(&c), &big(&c.y)).to_string(), c.result);
        }
        for c in vec_of::<Bf>(&d, "big_min") {
            assert_eq!(big_min(&x(&c), &big(&c.y)).to_string(), c.result);
        }
        for c in vec_of::<Bf>(&d, "big_pow") {
            let a: i64 = c.x.parse().unwrap();
            let b: i64 = c.y.parse().unwrap();
            assert_eq!(big_pow(a, b).to_string(), c.result, "pow {a} {b}");
        }
    }

    #[test]
    fn go_differential_exp_u256() {
        // For operands that fit 256 bits the wrapping U256 pow equals Go's Exp.
        let d = data();
        for c in vec_of::<Bf>(&d, "exp") {
            let (b, e) = (big(&c.x), big(&c.y));
            if let (Some(bu), Some(eu)) = (bigint_to_u256(&b), bigint_to_u256(&e)) {
                assert_eq!(exp_u256(bu, eu).to_string(), c.result);
            }
        }
    }

    #[test]
    fn go_differential_safe() {
        let d = data();
        for c in d["safe"].as_array().unwrap() {
            let s = |k: &str| c[k].as_str().unwrap().parse::<u64>().unwrap();
            let (x, y) = (s("x"), s("y"));
            assert_eq!(safe_add(x, y), (s("add"), c["add_ov"].as_bool().unwrap()));
            assert_eq!(safe_sub(x, y), (s("sub"), c["sub_ov"].as_bool().unwrap()));
            assert_eq!(safe_mul(x, y), (s("mul"), c["mul_ov"].as_bool().unwrap()));
        }
    }
}
