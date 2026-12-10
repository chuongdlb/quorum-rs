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

const STD_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Go `base64.Encoding` (non-strict): an alphabet and an optional pad character.
#[derive(Debug, Clone, Copy)]
pub struct Encoding {
    alphabet: &'static [u8; 64],
    pad: Option<u8>,
}

/// Go `base64.StdEncoding`.
pub const STD: Encoding = Encoding { alphabet: STD_ALPHABET, pad: Some(b'=') };
/// Go `base64.URLEncoding`.
pub const URL: Encoding = Encoding { alphabet: URL_ALPHABET, pad: Some(b'=') };
/// Go `base64.RawStdEncoding`.
pub const RAW_STD: Encoding = Encoding { alphabet: STD_ALPHABET, pad: None };
/// Go `base64.RawURLEncoding`.
pub const RAW_URL: Encoding = Encoding { alphabet: URL_ALPHABET, pad: None };

impl Encoding {
    fn decode_map(&self, c: u8) -> Option<u8> {
        self.alphabet.iter().position(|&a| a == c).map(|p| p as u8)
    }

    /// Go `EncodeToString`.
    pub fn encode(&self, src: &[u8]) -> String {
        let mut out = String::with_capacity(src.len().div_ceil(3) * 4);
        for chunk in src.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let v = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
            out.push(self.alphabet[(v >> 18 & 63) as usize] as char);
            out.push(self.alphabet[(v >> 12 & 63) as usize] as char);
            if chunk.len() > 1 {
                out.push(self.alphabet[(v >> 6 & 63) as usize] as char);
            } else if let Some(p) = self.pad {
                out.push(p as char);
            }
            if chunk.len() > 2 {
                out.push(self.alphabet[(v & 63) as usize] as char);
            } else if let Some(p) = self.pad {
                out.push(p as char);
            }
        }
        out
    }

    /// Go `DecodeString` (bytes decoded before an error are discarded).
    pub fn decode(&self, src: &[u8]) -> Result<Vec<u8>, CorruptInputError> {
        let mut out = Vec::with_capacity(src.len() / 4 * 3 + 3);
        let mut si = 0usize;
        while si < src.len() {
            si = self.decode_quantum(&mut out, src, si)?;
        }
        Ok(out)
    }

    /// Go `decodeQuantum`.
    fn decode_quantum(&self, out: &mut Vec<u8>, src: &[u8], mut si: usize) -> Result<usize, CorruptInputError> {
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
                if j == 1 || self.pad.is_some() {
                    return Err(CorruptInputError(si as i64 - j));
                }
                dlen = ju;
                break;
            }
            let c = src[si];
            si += 1;
            if let Some(v) = self.decode_map(c) {
                dbuf[ju] = v;
                j += 1;
                continue;
            }
            if c == b'\n' || c == b'\r' {
                continue;
            }
            if Some(c) != self.pad {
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
                    if Some(src[si]) != self.pad {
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
}

/// Go `base64.StdEncoding.EncodeToString`.
pub fn encode_std(src: &[u8]) -> String {
    STD.encode(src)
}

/// Go `base64.StdEncoding.DecodeString` (the bytes decoded before an error are discarded;
/// Go returns them next to the error but every caller in the tree drops them).
pub fn decode_std(src: &[u8]) -> Result<Vec<u8>, CorruptInputError> {
    STD.decode(src)
}
