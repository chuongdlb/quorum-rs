//! Port of `common/hexutil`: the 0x-prefixed hex forms used by JSON-RPC and genesis files.
//!
//! Encoding rules (as Go): all hex data must have the prefix `0x`. Byte slices have even
//! length (an empty slice is `0x`). Integers use the least amount of digits (no leading
//! zeros, odd length allowed; zero is `0x0`).

use crate::types::Bytes;
use crate::U256;
use num_bigint::{BigInt, BigUint, Sign};
use num_traits::Zero;
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Errors mirror the Go sentinel errors (same messages).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Go `ErrEmptyString`.
    #[error("empty hex string")]
    Empty,
    /// Go `ErrSyntax`.
    #[error("invalid hex string")]
    Syntax,
    /// Go `ErrMissingPrefix`.
    #[error("hex string without 0x prefix")]
    MissingPrefix,
    /// Go `ErrOddLength`.
    #[error("hex string of odd length")]
    OddLength,
    /// Go `ErrEmptyNumber`.
    #[error("hex string \"0x\"")]
    EmptyNumber,
    /// Go `ErrLeadingZero`.
    #[error("hex number with leading zero digits")]
    LeadingZero,
    /// Go `ErrUint64Range`.
    #[error("hex number > 64 bits")]
    Uint64Range,
    /// Go `ErrBig256Range`.
    #[error("hex number > 256 bits")]
    Big256Range,
    /// Strict fixed-size parse failure from `FromStr` (not a Go error).
    #[error("hex string has length {got_hex_chars}, want {} for a {want}-byte value", want * 2)]
    Length { want: usize, got_hex_chars: usize },
    /// Go `ErrUintRange` (64-bit platform: same text as `Uint64Range`).
    #[error("hex number > 64 bits")]
    UintRange,
    /// Go `UnmarshalFixedText` length error: `hex string has length %d, want %d for %s`.
    #[error("hex string has length {got}, want {want} for {typ}")]
    FixedLength { got: usize, want: usize, typ: String },
}

impl Error {
    /// True for the Go `*decError` sentinels (those wrapped into a `json.UnmarshalTypeError`
    /// by `wrapTypeError`).
    pub fn is_dec_error(&self) -> bool {
        !matches!(self, Error::Length { .. } | Error::FixedLength { .. })
    }
}

/// Errors produced by the `UnmarshalJSON` methods (Go `*json.UnmarshalTypeError` texts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    /// `errNonString(typ)`: the JSON value was not a string.
    NonString { typ: &'static str },
    /// `wrapTypeError(err, typ)`: a sentinel decoding error for the given Go type.
    Type { err: Error, typ: &'static str },
    /// An error that is returned as is (e.g. the fixed-length text error).
    Other(Error),
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonError::NonString { typ } => write!(f, "json: cannot unmarshal non-string into Go value of type {typ}"),
            JsonError::Type { err, typ } => write!(f, "json: cannot unmarshal {err} into Go value of type {typ}"),
            JsonError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for JsonError {}

/// Go `wrapTypeError`.
pub fn wrap_type_error(err: Error, typ: &'static str) -> JsonError {
    if err.is_dec_error() {
        JsonError::Type { err, typ }
    } else {
        JsonError::Other(err)
    }
}

/// Go `isString` + trimming of the quotes: returns the text between the quotes.
pub fn json_string_content(input: &[u8]) -> Option<&[u8]> {
    if input.len() >= 2 && input[0] == b'"' && input[input.len() - 1] == b'"' {
        Some(&input[1..input.len() - 1])
    } else {
        None
    }
}

fn has_prefix(s: &str) -> bool {
    s.len() >= 2 && (s.as_bytes()[1] == b'x' || s.as_bytes()[1] == b'X') && s.as_bytes()[0] == b'0'
}

fn bytes_have_0x_prefix(input: &[u8]) -> bool {
    input.len() >= 2 && input[0] == b'0' && (input[1] == b'x' || input[1] == b'X')
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Go `hex.Decode` followed by `mapError`: error precedence is "first invalid pair
/// character, then (for odd input) the invalid last character, then odd length".
fn hex_decode(src: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(src.len() / 2);
    let mut j = 1;
    while j < src.len() {
        let a = hex_val(src[j - 1]).ok_or(Error::Syntax)?;
        let b = hex_val(src[j]).ok_or(Error::Syntax)?;
        out.push(a << 4 | b);
        j += 2;
    }
    if src.len() % 2 == 1 {
        if hex_val(src[j - 1]).is_none() {
            return Err(Error::Syntax);
        }
        return Err(Error::OddLength);
    }
    Ok(out)
}

/// Go `hexutil.Encode`.
pub fn encode(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 2);
    s.push_str("0x");
    s.push_str(&hex::encode(b));
    s
}

/// Go `hexutil.Decode`: requires the 0x prefix and an even number of digits.
pub fn decode(s: &str) -> Result<Vec<u8>, Error> {
    if s.is_empty() {
        return Err(Error::Empty);
    }
    if !has_prefix(s) {
        return Err(Error::MissingPrefix);
    }
    hex_decode(&s.as_bytes()[2..])
}

/// Go `hexutil.MustDecode`: panics with the error text on invalid input.
pub fn must_decode(s: &str) -> Vec<u8> {
    decode(s).unwrap_or_else(|e| panic!("{e}"))
}

/// Go `common.FromHex`: optional prefix, odd length is left-padded with a zero digit,
/// invalid input yields the bytes decoded so far (Go ignores the error).
pub fn from_hex_lossy(s: &str) -> Vec<u8> {
    let body = if has_prefix(s) { &s[2..] } else { s };
    let padded;
    let body = if body.len() % 2 == 1 {
        padded = format!("0{body}");
        padded.as_str()
    } else {
        body
    };
    // Go's hex.DecodeString returns the bytes decoded before the error.
    let mut out = Vec::with_capacity(body.len() / 2);
    let bytes = body.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        match (hex_val(bytes[i]), hex_val(bytes[i + 1])) {
            (Some(h), Some(l)) => out.push(h << 4 | l),
            _ => break,
        }
        i += 2;
    }
    out
}

/// Go `hexutil.EncodeUint64`: minimal digits, "0x0" for zero.
pub fn encode_u64(v: u64) -> String {
    format!("{v:#x}")
}

/// Go `checkNumber`.
fn check_number(s: &str) -> Result<&str, Error> {
    if s.is_empty() {
        return Err(Error::Empty);
    }
    if !has_prefix(s) {
        return Err(Error::MissingPrefix);
    }
    let body = &s[2..];
    if body.is_empty() {
        return Err(Error::EmptyNumber);
    }
    if body.len() > 1 && body.as_bytes()[0] == b'0' {
        return Err(Error::LeadingZero);
    }
    Ok(body)
}

/// Go `strconv.ParseUint(raw, 16, 64)` followed by `mapError`: the first non-digit before
/// the 17th digit is a syntax error; a valid 17th digit after a full 64-bit prefix is a range
/// error.
fn parse_uint64_hex(raw: &[u8]) -> Result<u64, Error> {
    const CUTOFF: u64 = (u64::MAX / 16) + 1;
    let mut n: u64 = 0;
    for &c in raw {
        let d = hex_val(c).ok_or(Error::Syntax)? as u64;
        if n >= CUTOFF {
            return Err(Error::Uint64Range);
        }
        n *= 16;
        match n.checked_add(d) {
            Some(n1) => n = n1,
            None => return Err(Error::Uint64Range),
        }
    }
    Ok(n)
}

/// Go `hexutil.DecodeUint64`.
pub fn decode_u64(s: &str) -> Result<u64, Error> {
    let body = check_number(s)?;
    parse_uint64_hex(body.as_bytes())
}

/// Go `hexutil.MustDecodeUint64`.
pub fn must_decode_u64(s: &str) -> u64 {
    decode_u64(s).unwrap_or_else(|e| panic!("{e}"))
}

/// Go `hexutil.EncodeBig` for non-negative 256-bit values.
pub fn encode_u256(v: &U256) -> String {
    format!("{v:#x}")
}

/// Go `hexutil.EncodeBig`: `0x0` for zero, `0x...` minimal digits, `-0x...` for negatives.
pub fn encode_big(v: &BigInt) -> String {
    if v.is_zero() {
        return "0x0".to_string();
    }
    format!("{v:#x}")
}

fn decode_number_digits(body: &[u8]) -> Result<BigUint, Error> {
    if body.len() > 64 {
        return Err(Error::Big256Range);
    }
    if !body.iter().all(|&c| hex_val(c).is_some()) {
        return Err(Error::Syntax);
    }
    if body.is_empty() {
        return Ok(BigUint::zero());
    }
    // body is valid hex digits, so this cannot fail
    Ok(BigUint::parse_bytes(body, 16).unwrap_or_else(BigUint::zero))
}

/// Go `hexutil.DecodeBig` (limited to 256 bits, as Go does).
pub fn decode_big(s: &str) -> Result<BigInt, Error> {
    let body = check_number(s)?;
    Ok(BigInt::from_biguint(Sign::Plus, decode_number_digits(body.as_bytes())?))
}

/// Go `hexutil.DecodeBig` returning a `U256`.
pub fn decode_u256(s: &str) -> Result<U256, Error> {
    let body = check_number(s)?;
    if body.len() > 64 {
        return Err(Error::Big256Range);
    }
    if !body.bytes().all(|c| hex_val(c).is_some()) {
        return Err(Error::Syntax);
    }
    U256::from_str_radix(body, 16).map_err(|_| Error::Syntax)
}

/// Go `hexutil.MustDecodeBig`.
pub fn must_decode_big(s: &str) -> BigInt {
    decode_big(s).unwrap_or_else(|e| panic!("{e}"))
}

// ---------------------------------------------------------------------------------------
// json.go: text unmarshalling shared by the types
// ---------------------------------------------------------------------------------------

/// Go `checkText`: strips an optional/required `0x` prefix and checks the digit count is even.
/// Empty input is allowed.
pub fn check_text(input: &[u8], want_prefix: bool) -> Result<&[u8], Error> {
    if input.is_empty() {
        return Ok(input);
    }
    let mut input = input;
    if bytes_have_0x_prefix(input) {
        input = &input[2..];
    } else if want_prefix {
        return Err(Error::MissingPrefix);
    }
    if input.len() % 2 != 0 {
        return Err(Error::OddLength);
    }
    Ok(input)
}

/// Go `checkNumberText`: empty input is allowed, otherwise `0x` + digits without leading zeros.
pub fn check_number_text(input: &[u8]) -> Result<&[u8], Error> {
    if input.is_empty() {
        return Ok(input);
    }
    if !bytes_have_0x_prefix(input) {
        return Err(Error::MissingPrefix);
    }
    let input = &input[2..];
    if input.is_empty() {
        return Err(Error::EmptyNumber);
    }
    if input.len() > 1 && input[0] == b'0' {
        return Err(Error::LeadingZero);
    }
    Ok(input)
}

fn unmarshal_fixed(typname: &str, input: &[u8], out: &mut [u8], want_prefix: bool) -> Result<(), Error> {
    let raw = check_text(input, want_prefix)?;
    if raw.len() / 2 != out.len() {
        return Err(Error::FixedLength { got: raw.len(), want: out.len() * 2, typ: typname.to_string() });
    }
    if raw.iter().any(|&c| hex_val(c).is_none()) {
        return Err(Error::Syntax);
    }
    for (o, pair) in out.iter_mut().zip(raw.chunks_exact(2)) {
        *o = hex_val(pair[0]).unwrap() << 4 | hex_val(pair[1]).unwrap();
    }
    Ok(())
}

/// Go `hexutil.UnmarshalFixedText`: decodes `0x`-prefixed hex into `out`, which must have
/// exactly the decoded length. `out` is untouched on error.
pub fn unmarshal_fixed_text(typname: &str, input: &[u8], out: &mut [u8]) -> Result<(), Error> {
    unmarshal_fixed(typname, input, out, true)
}

/// Go `hexutil.UnmarshalFixedUnprefixedText`: like [`unmarshal_fixed_text`] but the `0x`
/// prefix is optional.
pub fn unmarshal_fixed_unprefixed_text(typname: &str, input: &[u8], out: &mut [u8]) -> Result<(), Error> {
    unmarshal_fixed(typname, input, out, false)
}

/// Go `hexutil.UnmarshalFixedJSON`: `typ` is the Go type string (e.g. `common.Hash`), used
/// in both the length error and the type error.
pub fn unmarshal_fixed_json(typ: &'static str, input: &[u8], out: &mut [u8]) -> Result<(), JsonError> {
    let content = json_string_content(input).ok_or(JsonError::NonString { typ })?;
    unmarshal_fixed_text(typ, content, out).map_err(|e| wrap_type_error(e, typ))
}

// ---------------------------------------------------------------------------------------
// serde plumbing: accept exactly JSON strings, with Go's error text for other JSON values
// ---------------------------------------------------------------------------------------

struct GoStringVisitor {
    typ: &'static str,
}

macro_rules! non_string {
    ($($m:ident($t:ty)),* $(,)?) => {
        $(fn $m<E: de::Error>(self, _v: $t) -> Result<Self::Value, E> {
            Err(E::custom(JsonError::NonString { typ: self.typ }))
        })*
    };
}

impl<'de> de::Visitor<'de> for GoStringVisitor {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a JSON string for {}", self.typ)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<String, E> {
        Ok(v.to_string())
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<String, E> {
        Ok(v)
    }

    non_string!(visit_bool(bool), visit_i64(i64), visit_u64(u64), visit_f64(f64));

    fn visit_unit<E: de::Error>(self) -> Result<String, E> {
        Err(E::custom(JsonError::NonString { typ: self.typ }))
    }

    fn visit_none<E: de::Error>(self) -> Result<String, E> {
        Err(E::custom(JsonError::NonString { typ: self.typ }))
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, _seq: A) -> Result<String, A::Error> {
        Err(de::Error::custom(JsonError::NonString { typ: self.typ }))
    }

    fn visit_map<A: de::MapAccess<'de>>(self, _map: A) -> Result<String, A::Error> {
        Err(de::Error::custom(JsonError::NonString { typ: self.typ }))
    }
}

/// Deserializes a JSON string; any other JSON value fails with Go's
/// `json: cannot unmarshal non-string into Go value of type <typ>`.
pub fn deserialize_go_string<'de, D: Deserializer<'de>>(d: D, typ: &'static str) -> Result<String, D::Error> {
    d.deserialize_any(GoStringVisitor { typ })
}

// ---------------------------------------------------------------------------------------
// hexutil.Bytes
// ---------------------------------------------------------------------------------------

impl Bytes {
    /// Go `Bytes.UnmarshalText`: the empty string is allowed (empty byte string).
    pub fn unmarshal_text(input: &[u8]) -> Result<Bytes, Error> {
        let raw = check_text(input, true)?;
        hex_decode(raw).map(Bytes)
    }

    /// Go `Bytes.UnmarshalJSON` (`input` is the raw JSON value, quotes included).
    pub fn unmarshal_json(input: &[u8]) -> Result<Bytes, JsonError> {
        let content = json_string_content(input).ok_or(JsonError::NonString { typ: "hexutil.Bytes" })?;
        Bytes::unmarshal_text(content).map_err(|e| wrap_type_error(e, "hexutil.Bytes"))
    }

    /// Go `Bytes.MarshalText`.
    pub fn marshal_text(&self) -> String {
        encode(&self.0)
    }
}

// ---------------------------------------------------------------------------------------
// hexutil.Big / Uint64 / Uint
// ---------------------------------------------------------------------------------------

/// Go `hexutil.Big`: marshals as a `0x` hex quantity; unmarshalling is limited to 256 bits
/// and rejects leading zeros. (Backed by an arbitrary precision integer, like `big.Int`.)
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Big(pub BigInt);

impl Big {
    /// Go `Big.UnmarshalText`: the empty string is allowed (zero).
    pub fn unmarshal_text(input: &[u8]) -> Result<Big, Error> {
        let raw = check_number_text(input)?;
        Ok(Big(BigInt::from_biguint(Sign::Plus, decode_number_digits(raw)?)))
    }

    /// Go `Big.UnmarshalJSON`.
    pub fn unmarshal_json(input: &[u8]) -> Result<Big, JsonError> {
        let content = json_string_content(input).ok_or(JsonError::NonString { typ: "*hexutil.Big" })?;
        Big::unmarshal_text(content).map_err(|e| wrap_type_error(e, "*hexutil.Big"))
    }

    /// Go `Big.MarshalText`.
    pub fn marshal_text(&self) -> String {
        encode_big(&self.0)
    }

    /// Go `Big.ToInt`.
    pub fn to_int(&self) -> &BigInt {
        &self.0
    }

    /// The value as a `U256` if it is in `0..2^256`.
    pub fn to_u256(&self) -> Option<U256> {
        crate::math::bigint_to_u256(&self.0)
    }
}

impl From<U256> for Big {
    fn from(v: U256) -> Self {
        Big(crate::math::u256_to_bigint(v))
    }
}

impl fmt::Display for Big {
    /// Go `Big.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encode_big(&self.0))
    }
}

impl Serialize for Big {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for Big {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = deserialize_go_string(d, "*hexutil.Big")?;
        Big::unmarshal_text(s.as_bytes()).map_err(|e| de::Error::custom(wrap_type_error(e, "*hexutil.Big")))
    }
}

/// Go `hexutil.Uint64`: marshals as a `0x` hex quantity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uint64(pub u64);

impl Uint64 {
    /// Go `Uint64.UnmarshalText`: the empty string is allowed (zero).
    pub fn unmarshal_text(input: &[u8]) -> Result<Uint64, Error> {
        let raw = check_number_text(input)?;
        if raw.len() > 16 {
            return Err(Error::Uint64Range);
        }
        let mut dec: u64 = 0;
        for &b in raw {
            let nib = hex_val(b).ok_or(Error::Syntax)?;
            dec = dec * 16 + nib as u64;
        }
        Ok(Uint64(dec))
    }

    /// Go `Uint64.UnmarshalJSON`.
    pub fn unmarshal_json(input: &[u8]) -> Result<Uint64, JsonError> {
        let content = json_string_content(input).ok_or(JsonError::NonString { typ: "hexutil.Uint64" })?;
        Uint64::unmarshal_text(content).map_err(|e| wrap_type_error(e, "hexutil.Uint64"))
    }

    /// Go `Uint64.MarshalText`.
    pub fn marshal_text(&self) -> String {
        encode_u64(self.0)
    }
}

impl fmt::Display for Uint64 {
    /// Go `Uint64.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encode_u64(self.0))
    }
}

impl Serialize for Uint64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for Uint64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = deserialize_go_string(d, "hexutil.Uint64")?;
        Uint64::unmarshal_text(s.as_bytes()).map_err(|e| de::Error::custom(wrap_type_error(e, "hexutil.Uint64")))
    }
}

/// Go `hexutil.Uint`: marshals as a `0x` hex quantity (64-bit `uint`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uint(pub usize);

impl Uint {
    /// Go `Uint.UnmarshalText`: like `Uint64` but out-of-range is `ErrUintRange`.
    pub fn unmarshal_text(input: &[u8]) -> Result<Uint, Error> {
        match Uint64::unmarshal_text(input) {
            Ok(v) => Ok(Uint(v.0 as usize)),
            Err(Error::Uint64Range) => Err(Error::UintRange),
            Err(e) => Err(e),
        }
    }

    /// Go `Uint.UnmarshalJSON`.
    pub fn unmarshal_json(input: &[u8]) -> Result<Uint, JsonError> {
        let content = json_string_content(input).ok_or(JsonError::NonString { typ: "hexutil.Uint" })?;
        Uint::unmarshal_text(content).map_err(|e| wrap_type_error(e, "hexutil.Uint"))
    }

    /// Go `Uint.MarshalText`.
    pub fn marshal_text(&self) -> String {
        encode_u64(self.0 as u64)
    }
}

impl fmt::Display for Uint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encode_u64(self.0 as u64))
    }
}

impl Serialize for Uint {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for Uint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = deserialize_go_string(d, "hexutil.Uint")?;
        Uint::unmarshal_text(s.as_bytes()).map_err(|e| de::Error::custom(wrap_type_error(e, "hexutil.Uint")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rbig(s: &str) -> BigInt {
        BigInt::parse_bytes(s.as_bytes(), 16).unwrap()
    }

    #[test]
    fn go_vectors() {
        assert_eq!(encode(&[]), "0x");
        assert_eq!(encode_u64(0), "0x0");
        assert_eq!(encode_u64(0x1122334455667788), "0x1122334455667788");
        assert_eq!(decode(""), Err(Error::Empty));
        assert_eq!(decode("0"), Err(Error::MissingPrefix));
        assert_eq!(decode("0x0"), Err(Error::OddLength));
        assert_eq!(decode("0xxx"), Err(Error::Syntax));
        assert_eq!(decode("0X0102").unwrap(), vec![1, 2]);
        assert_eq!(decode_u64("0x"), Err(Error::EmptyNumber));
        assert_eq!(decode_u64("0x01"), Err(Error::LeadingZero));
        assert_eq!(decode_u64("0xfffffffffffffffff"), Err(Error::Uint64Range));
        assert_eq!(decode_u64("0x0").unwrap(), 0);
        assert_eq!(decode_u256("0x10").unwrap(), U256::from(16u64));
        assert_eq!(encode_u256(&U256::ZERO), "0x0");
        assert_eq!(from_hex_lossy("0x123"), vec![0x01, 0x23]);
        assert_eq!(from_hex_lossy("abcd"), vec![0xab, 0xcd]);
    }

    // ---- hexutil_test.go ----

    #[test]
    fn encode_bytes() {
        for (input, want) in [(&[][..], "0x"), (&[0][..], "0x00"), (&[0, 0, 1, 2][..], "0x00000102")] {
            assert_eq!(encode(input), want);
        }
    }

    #[test]
    fn decode_bytes() {
        let invalid: &[(&str, Error)] = &[
            ("", Error::Empty),
            ("0", Error::MissingPrefix),
            ("0x0", Error::OddLength),
            ("0x023", Error::OddLength),
            ("0xxx", Error::Syntax),
            ("0x01zz01", Error::Syntax),
            // error precedence of hex.Decode: a bad character wins over odd length
            ("0xg", Error::Syntax),
            ("0xzz0", Error::Syntax),
            ("0x0z0", Error::Syntax),
        ];
        for (input, err) in invalid {
            assert_eq!(decode(input).unwrap_err(), *err, "{input}");
        }
        let valid: &[(&str, &[u8])] = &[
            ("0x", &[]),
            ("0X", &[]),
            ("0x02", &[2]),
            ("0X02", &[2]),
            ("0xffffffffff", &[0xff; 5]),
            ("0xffffffffffffffffffffffffffffffffffff", &[0xff; 18]),
        ];
        for (input, want) in valid {
            assert_eq!(decode(input).unwrap(), *want, "{input}");
        }
    }

    #[test]
    fn encode_big_vectors() {
        for (input, want) in [
            ("0", "0x0"),
            ("1", "0x1"),
            ("ff", "0xff"),
            ("112233445566778899aabbccddeeff", "0x112233445566778899aabbccddeeff"),
            ("80a7f2c1bcc396c00", "0x80a7f2c1bcc396c00"),
            ("-80a7f2c1bcc396c00", "-0x80a7f2c1bcc396c00"),
        ] {
            assert_eq!(encode_big(&rbig(input)), want);
        }
    }

    #[test]
    fn decode_big_vectors() {
        let invalid: &[(&str, Error)] = &[
            ("0", Error::MissingPrefix),
            ("0x", Error::EmptyNumber),
            ("0x01", Error::LeadingZero),
            ("0xx", Error::Syntax),
            ("0x1zz01", Error::Syntax),
            ("0x10000000000000000000000000000000000000000000000000000000000000000", Error::Big256Range),
        ];
        for (input, err) in invalid {
            assert_eq!(decode_big(input).unwrap_err(), *err, "{input}");
            assert_eq!(decode_u256(input).unwrap_err(), *err, "{input}");
        }
        let valid: &[(&str, &str)] = &[
            ("0x0", "0"),
            ("0x2", "2"),
            ("0x2F2", "2f2"),
            ("0X2F2", "2f2"),
            ("0x1122aaff", "1122aaff"),
            ("0xbBb", "bbb"),
            ("0xfffffffff", "fffffffff"),
            ("0x112233445566778899aabbccddeeff", "112233445566778899aabbccddeeff"),
            ("0xffffffffffffffffffffffffffffffffffff", "ffffffffffffffffffffffffffffffffffff"),
            (
                "0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            ),
        ];
        for (input, want) in valid {
            assert_eq!(decode_big(input).unwrap(), rbig(want), "{input}");
            assert_eq!(decode_u256(input).unwrap(), U256::from_str_radix(want, 16).unwrap(), "{input}");
        }
    }

    #[test]
    fn encode_decode_uint64() {
        for (input, want) in [(0u64, "0x0"), (1, "0x1"), (0xff, "0xff"), (0x1122334455667788, "0x1122334455667788")] {
            assert_eq!(encode_u64(input), want);
        }
        let invalid: &[(&str, Error)] = &[
            ("0", Error::MissingPrefix),
            ("0x", Error::EmptyNumber),
            ("0x01", Error::LeadingZero),
            ("0xfffffffffffffffff", Error::Uint64Range),
            ("0xx", Error::Syntax),
            ("0x1zz01", Error::Syntax),
            // ParseUint reports a syntax error for a bad character within the first 17 digits
            ("0xfffffffffffffffffz", Error::Uint64Range),
            ("0xffffffffffffffffz", Error::Syntax),
            ("0x10000000000000000", Error::Uint64Range),
        ];
        for (input, err) in invalid {
            assert_eq!(decode_u64(input).unwrap_err(), *err, "{input}");
        }
        for (input, want) in [
            ("0x0", 0u64),
            ("0x2", 2),
            ("0x2F2", 0x2f2),
            ("0X2F2", 0x2f2),
            ("0x1122aaff", 0x1122aaff),
            ("0xbbb", 0xbbb),
            ("0xffffffffffffffff", u64::MAX),
        ] {
            assert_eq!(decode_u64(input).unwrap(), want, "{input}");
        }
    }

    // ---- json_test.go ----

    #[test]
    fn unmarshal_bytes_json() {
        for input in ["null", "10"] {
            assert_eq!(Bytes::unmarshal_json(input.as_bytes()).unwrap_err(), JsonError::NonString { typ: "hexutil.Bytes" });
        }
        let t = |e| JsonError::Type { err: e, typ: "hexutil.Bytes" };
        assert_eq!(Bytes::unmarshal_json(br#""0""#).unwrap_err(), t(Error::MissingPrefix));
        assert_eq!(Bytes::unmarshal_json(br#""0x0""#).unwrap_err(), t(Error::OddLength));
        assert_eq!(Bytes::unmarshal_json(br#""0xxx""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(Bytes::unmarshal_json(br#""0x01zz01""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(
            Bytes::unmarshal_json(br#""0""#).unwrap_err().to_string(),
            "json: cannot unmarshal hex string without 0x prefix into Go value of type hexutil.Bytes"
        );
        for (input, want) in [
            (r#""""#, vec![]),
            (r#""0x""#, vec![]),
            (r#""0x02""#, vec![2]),
            (r#""0X02""#, vec![2]),
            (r#""0xffffffffff""#, vec![0xff; 5]),
            (r#""0xffffffffffffffffffffffffffffffffffff""#, vec![0xff; 18]),
        ] {
            assert_eq!(Bytes::unmarshal_json(input.as_bytes()).unwrap().0, want, "{input}");
            assert_eq!(serde_json::from_str::<Bytes>(input).unwrap().0, want, "serde {input}");
        }
        assert!(serde_json::from_str::<Bytes>("10")
            .unwrap_err()
            .to_string()
            .starts_with("json: cannot unmarshal non-string into Go value of type hexutil.Bytes"));
    }

    #[test]
    fn marshal_bytes() {
        for (input, want) in [(vec![], "0x"), (vec![0], "0x00"), (vec![0, 0, 1, 2], "0x00000102")] {
            let b = Bytes(input);
            assert_eq!(serde_json::to_string(&b).unwrap(), format!("\"{want}\""));
            assert_eq!(b.to_string(), want);
        }
    }

    #[test]
    fn unmarshal_big_json() {
        let t = |e| JsonError::Type { err: e, typ: "*hexutil.Big" };
        for input in ["null", "10"] {
            assert_eq!(Big::unmarshal_json(input.as_bytes()).unwrap_err(), JsonError::NonString { typ: "*hexutil.Big" });
        }
        assert_eq!(Big::unmarshal_json(br#""0""#).unwrap_err(), t(Error::MissingPrefix));
        assert_eq!(Big::unmarshal_json(br#""0x""#).unwrap_err(), t(Error::EmptyNumber));
        assert_eq!(Big::unmarshal_json(br#""0x01""#).unwrap_err(), t(Error::LeadingZero));
        assert_eq!(Big::unmarshal_json(br#""0xx""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(Big::unmarshal_json(br#""0x1zz01""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(
            Big::unmarshal_json(br#""0x10000000000000000000000000000000000000000000000000000000000000000""#).unwrap_err(),
            t(Error::Big256Range)
        );
        let valid: &[(&str, &str)] = &[
            (r#""""#, "0"),
            (r#""0x0""#, "0"),
            (r#""0x2""#, "2"),
            (r#""0x2F2""#, "2f2"),
            (r#""0X2F2""#, "2f2"),
            (r#""0x1122aaff""#, "1122aaff"),
            (r#""0xbBb""#, "bbb"),
            (r#""0xfffffffff""#, "fffffffff"),
            (r#""0x112233445566778899aabbccddeeff""#, "112233445566778899aabbccddeeff"),
            (
                r#""0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff""#,
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            ),
        ];
        for (input, want) in valid {
            assert_eq!(Big::unmarshal_json(input.as_bytes()).unwrap().0, rbig(want), "{input}");
            assert_eq!(serde_json::from_str::<Big>(input).unwrap().0, rbig(want), "{input}");
        }
    }

    #[test]
    fn marshal_big() {
        for (input, want) in [
            ("0", "0x0"),
            ("1", "0x1"),
            ("ff", "0xff"),
            ("112233445566778899aabbccddeeff", "0x112233445566778899aabbccddeeff"),
            ("80a7f2c1bcc396c00", "0x80a7f2c1bcc396c00"),
            ("-80a7f2c1bcc396c00", "-0x80a7f2c1bcc396c00"),
        ] {
            let b = Big(rbig(input));
            assert_eq!(serde_json::to_string(&b).unwrap(), format!("\"{want}\""));
            assert_eq!(b.to_string(), want);
        }
    }

    #[test]
    fn unmarshal_uint64_json() {
        let t = |e| JsonError::Type { err: e, typ: "hexutil.Uint64" };
        for input in ["null", "10"] {
            assert_eq!(Uint64::unmarshal_json(input.as_bytes()).unwrap_err(), JsonError::NonString { typ: "hexutil.Uint64" });
        }
        assert_eq!(Uint64::unmarshal_json(br#""0""#).unwrap_err(), t(Error::MissingPrefix));
        assert_eq!(Uint64::unmarshal_json(br#""0x""#).unwrap_err(), t(Error::EmptyNumber));
        assert_eq!(Uint64::unmarshal_json(br#""0x01""#).unwrap_err(), t(Error::LeadingZero));
        assert_eq!(Uint64::unmarshal_json(br#""0xfffffffffffffffff""#).unwrap_err(), t(Error::Uint64Range));
        assert_eq!(Uint64::unmarshal_json(br#""0xx""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(Uint64::unmarshal_json(br#""0x1zz01""#).unwrap_err(), t(Error::Syntax));
        for (input, want) in [
            (r#""""#, 0u64),
            (r#""0x0""#, 0),
            (r#""0x2""#, 2),
            (r#""0x2F2""#, 0x2f2),
            (r#""0X2F2""#, 0x2f2),
            (r#""0x1122aaff""#, 0x1122aaff),
            (r#""0xbbb""#, 0xbbb),
            (r#""0xffffffffffffffff""#, u64::MAX),
        ] {
            assert_eq!(Uint64::unmarshal_json(input.as_bytes()).unwrap().0, want, "{input}");
            assert_eq!(serde_json::from_str::<Uint64>(input).unwrap().0, want);
        }
    }

    #[test]
    fn marshal_uint64_and_uint() {
        for (input, want) in [(0u64, "0x0"), (1, "0x1"), (0xff, "0xff"), (0x1122334455667788, "0x1122334455667788")] {
            assert_eq!(serde_json::to_string(&Uint64(input)).unwrap(), format!("\"{want}\""));
            assert_eq!(Uint64(input).to_string(), want);
        }
        for (input, want) in [(0usize, "0x0"), (1, "0x1"), (0xff, "0xff"), (0x11223344, "0x11223344")] {
            assert_eq!(serde_json::to_string(&Uint(input)).unwrap(), format!("\"{want}\""));
            assert_eq!(Uint(input).to_string(), want);
        }
    }

    #[test]
    fn unmarshal_uint_json() {
        let t = |e| JsonError::Type { err: e, typ: "hexutil.Uint" };
        for input in ["null", "10"] {
            assert_eq!(Uint::unmarshal_json(input.as_bytes()).unwrap_err(), JsonError::NonString { typ: "hexutil.Uint" });
        }
        assert_eq!(Uint::unmarshal_json(br#""0""#).unwrap_err(), t(Error::MissingPrefix));
        assert_eq!(Uint::unmarshal_json(br#""0x""#).unwrap_err(), t(Error::EmptyNumber));
        assert_eq!(Uint::unmarshal_json(br#""0x01""#).unwrap_err(), t(Error::LeadingZero));
        assert_eq!(Uint::unmarshal_json(br#""0xfffffffffffffffff""#).unwrap_err(), t(Error::UintRange));
        assert_eq!(Uint::unmarshal_json(br#""0xx""#).unwrap_err(), t(Error::Syntax));
        assert_eq!(Uint::unmarshal_json(br#""0x1zz01""#).unwrap_err(), t(Error::Syntax));
        for (input, want) in [
            (r#""""#, 0usize),
            (r#""0x0""#, 0),
            (r#""0x2""#, 2),
            (r#""0x2F2""#, 0x2f2),
            (r#""0X2F2""#, 0x2f2),
            (r#""0x1122aaff""#, 0x1122aaff),
            (r#""0xbbb""#, 0xbbb),
            (r#""0xffffffff""#, 0xffffffff),
            (r#""0x100000000""#, 0x100000000),
            (r#""0xffffffffffffffff""#, usize::MAX),
        ] {
            assert_eq!(Uint::unmarshal_json(input.as_bytes()).unwrap().0, want, "{input}");
            assert_eq!(serde_json::from_str::<Uint>(input).unwrap().0, want);
        }
    }

    #[test]
    fn unmarshal_fixed_unprefixed_text_vectors() {
        let cases: &[(&str, Option<[u8; 4]>, Option<&str>)] = &[
            ("0x2", None, Some("hex string of odd length")),
            ("2", None, Some("hex string of odd length")),
            ("4444", None, Some("hex string has length 4, want 8 for x")),
            ("444444gg", Some([0; 4]), Some("invalid hex string")),
            ("0x444444gg", Some([0; 4]), Some("invalid hex string")),
            ("44444444", Some([0x44; 4]), None),
            ("0x44444444", Some([0x44; 4]), None),
        ];
        for (input, want, err) in cases {
            let mut out = [0u8; 4];
            let r = unmarshal_fixed_unprefixed_text("x", input.as_bytes(), &mut out);
            match err {
                Some(e) => assert_eq!(r.unwrap_err().to_string(), *e, "{input}"),
                None => r.unwrap(),
            }
            if let Some(w) = want {
                assert_eq!(out, *w, "{input}");
            }
        }
    }

    #[test]
    fn example_unmarshal_fixed_text() {
        // json_example_test.go
        let mut v1 = [0u8; 5];
        let e = unmarshal_fixed_text("MyType", b"0x01", &mut v1).unwrap_err();
        assert_eq!(e.to_string(), "hex string has length 2, want 10 for MyType");
        let mut v2 = [0u8; 5];
        unmarshal_fixed_text("MyType", b"0x0101010101", &mut v2).unwrap();
        assert_eq!(encode(&v2), "0x0101010101");
    }

    #[test]
    fn must_decode_panics() {
        assert_eq!(must_decode("0x01"), vec![1]);
        assert_eq!(must_decode_u64("0x10"), 16);
        assert_eq!(must_decode_big("0x10"), BigInt::from(16));
        assert!(std::panic::catch_unwind(|| must_decode("zz")).is_err());
    }
}
