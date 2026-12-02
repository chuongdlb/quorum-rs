//! Port of `common/hexutil`: the 0x-prefixed hex forms used by JSON-RPC and genesis files.

use crate::U256;

/// Errors mirror the Go sentinel errors (same messages).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("empty hex string")]
    Empty,
    #[error("invalid hex string")]
    Syntax,
    #[error("hex string without 0x prefix")]
    MissingPrefix,
    #[error("hex string of odd length")]
    OddLength,
    #[error("hex string \"0x\"")]
    EmptyNumber,
    #[error("hex number with leading zero digits")]
    LeadingZero,
    #[error("hex number > 64 bits")]
    Uint64Range,
    #[error("hex number > 256 bits")]
    Big256Range,
    #[error("hex string has length {got_hex_chars}, want {} for a {want}-byte value", want * 2)]
    Length { want: usize, got_hex_chars: usize },
}

fn has_prefix(s: &str) -> bool {
    s.len() >= 2 && (s.as_bytes()[1] == b'x' || s.as_bytes()[1] == b'X') && s.as_bytes()[0] == b'0'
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
    let body = &s[2..];
    if body.len() % 2 != 0 {
        return Err(Error::OddLength);
    }
    hex::decode(body).map_err(|_| Error::Syntax)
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

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Go `hexutil.EncodeUint64`: minimal digits, "0x0" for zero.
pub fn encode_u64(v: u64) -> String {
    format!("{v:#x}")
}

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

/// Go `hexutil.DecodeUint64`.
pub fn decode_u64(s: &str) -> Result<u64, Error> {
    let body = check_number(s)?;
    if body.len() > 16 {
        return if body.bytes().all(|c| hex_val(c).is_some()) { Err(Error::Uint64Range) } else { Err(Error::Syntax) };
    }
    u64::from_str_radix(body, 16).map_err(|_| Error::Syntax)
}

/// Go `hexutil.EncodeBig` for non-negative 256-bit values.
pub fn encode_u256(v: &U256) -> String {
    format!("{v:#x}")
}

/// Go `hexutil.DecodeBig` (limited to 256 bits, as Go does).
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
