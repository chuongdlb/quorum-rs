//! Port of `common/bytes.go`.

use crate::hexutil;
use std::borrow::Cow;

/// Go `common.FromHex`: optional `0x`/`0X` prefix, odd length is left-padded with a zero
/// digit, and invalid input yields the bytes decoded before the first error.
pub fn from_hex(s: &str) -> Vec<u8> {
    hexutil::from_hex_lossy(s)
}

/// Go `common.CopyBytes` (`None` is Go `nil`).
pub fn copy_bytes(b: Option<&[u8]>) -> Option<Vec<u8>> {
    b.map(|b| b.to_vec())
}

/// Go `has0xPrefix`.
pub fn has_0x_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X')
}

/// Go `isHexCharacter`.
pub fn is_hex_character(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

/// Go `isHex`: even length and only hexadecimal characters (no prefix allowed).
pub fn is_hex(s: &str) -> bool {
    s.len() % 2 == 0 && s.bytes().all(is_hex_character)
}

/// Go `common.Bytes2Hex`.
pub fn bytes2hex(d: &[u8]) -> String {
    hex::encode(d)
}

/// Go `common.Hex2Bytes`: `hex.DecodeString` ignoring the error, so invalid input yields the
/// bytes decoded before the first invalid pair (and an odd trailing digit is dropped).
pub fn hex2bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        match (hex_val(pair[0]), hex_val(pair[1])) {
            (Some(h), Some(l)) => out.push(h << 4 | l),
            _ => break,
        }
    }
    out
}

fn hex_val(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Go `common.Hex2BytesFixed`: the decoded bytes cropped from the left or left-padded to `flen`.
pub fn hex2bytes_fixed(s: &str, flen: usize) -> Vec<u8> {
    let h = hex2bytes(s);
    if h.len() == flen {
        return h;
    }
    if h.len() > flen {
        return h[h.len() - flen..].to_vec();
    }
    let mut hh = vec![0u8; flen];
    hh[flen - h.len()..].copy_from_slice(&h);
    hh
}

/// Go `common.RightPadBytes`: the input itself when it is already long enough.
pub fn right_pad_bytes(slice: &[u8], l: usize) -> Cow<'_, [u8]> {
    if l <= slice.len() {
        return Cow::Borrowed(slice);
    }
    let mut padded = vec![0u8; l];
    padded[..slice.len()].copy_from_slice(slice);
    Cow::Owned(padded)
}

/// Go `common.LeftPadBytes`: the input itself when it is already long enough.
pub fn left_pad_bytes(slice: &[u8], l: usize) -> Cow<'_, [u8]> {
    if l <= slice.len() {
        return Cow::Borrowed(slice);
    }
    let mut padded = vec![0u8; l];
    padded[l - slice.len()..].copy_from_slice(slice);
    Cow::Owned(padded)
}

/// Go `common.TrimLeftZeroes`.
pub fn trim_left_zeroes(s: &[u8]) -> &[u8] {
    let idx = s.iter().position(|&b| b != 0).unwrap_or(s.len());
    &s[idx..]
}

/// Go `common.TrimRightZeroes`.
pub fn trim_right_zeroes(s: &[u8]) -> &[u8] {
    let idx = s.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    &s[..idx]
}
