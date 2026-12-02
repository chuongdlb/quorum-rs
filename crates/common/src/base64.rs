//! Go `encoding/base64` `StdEncoding` (padded, non-strict) with Go's exact accept/reject set
//! and `CorruptInputError` offsets. Used by the Quorum `EncryptedPayloadHash` helpers.

use std::fmt;

/// Go `base64.CorruptInputError`: the offset of the offending input byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorruptInputError(pub i64);

impl fmt::Display for CorruptInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "illegal base64 data at input byte {}", self.0)
    }
}

impl std::error::Error for CorruptInputError {}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn decode_map(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Go `base64.StdEncoding.EncodeToString`.
pub fn encode_std(src: &[u8]) -> String {
    let mut out = String::with_capacity(src.len().div_ceil(3) * 4);
    for chunk in src.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let v = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(ALPHABET[(v >> 18 & 63) as usize] as char);
        out.push(ALPHABET[(v >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(v >> 6 & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[(v & 63) as usize] as char } else { '=' });
    }
    out
}

/// Go `base64.StdEncoding.DecodeString` (the bytes decoded before an error are discarded;
/// Go returns them next to the error but every caller in the tree drops them).
pub fn decode_std(src: &[u8]) -> Result<Vec<u8>, CorruptInputError> {
    let mut out = Vec::with_capacity(src.len() / 4 * 3 + 3);
    let mut si = 0usize;
    while si < src.len() {
        si = decode_quantum(&mut out, src, si)?;
    }
    Ok(out)
}

/// Go `decodeQuantum` for the padded standard encoding.
fn decode_quantum(out: &mut Vec<u8>, src: &[u8], mut si: usize) -> Result<usize, CorruptInputError> {
    let mut dbuf = [0u8; 4];
    let mut dlen = 4usize;
    let mut err: Option<CorruptInputError> = None;
    let mut j: i64 = 0;
    while j < 4 {
        let ju = j as usize;
        if src.len() == si {
            if j == 0 {
                return Ok(si);
            }
            // j == 1, or padding is required
            return Err(CorruptInputError(si as i64 - j));
        }
        let c = src[si];
        si += 1;
        if let Some(v) = decode_map(c) {
            dbuf[ju] = v;
            j += 1;
            continue;
        }
        if c == b'\n' || c == b'\r' {
            continue;
        }
        if c != b'=' {
            return Err(CorruptInputError(si as i64 - 1));
        }
        // padding reached
        match j {
            0 | 1 => return Err(CorruptInputError(si as i64 - 1)),
            2 => {
                while si < src.len() && (src[si] == b'\n' || src[si] == b'\r') {
                    si += 1;
                }
                if si == src.len() {
                    return Err(CorruptInputError(src.len() as i64));
                }
                if src[si] != b'=' {
                    return Err(CorruptInputError(si as i64 - 1));
                }
                si += 1;
            }
            _ => {}
        }
        while si < src.len() && (src[si] == b'\n' || src[si] == b'\r') {
            si += 1;
        }
        if si < src.len() {
            err = Some(CorruptInputError(si as i64));
        }
        dlen = ju;
        break;
    }
    let val = (dbuf[0] as u32) << 18 | (dbuf[1] as u32) << 12 | (dbuf[2] as u32) << 6 | dbuf[3] as u32;
    let b = [(val >> 16) as u8, (val >> 8) as u8, val as u8];
    out.extend_from_slice(&b[..dlen - 1]);
    match err {
        Some(e) => Err(e),
        None => Ok(si),
    }
}
