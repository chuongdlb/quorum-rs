//! Go `base32.StdEncoding.WithPadding(base32.NoPadding)` as used by `p2p/dnsdisc/tree.go`.
//!
//! Matches Go's decoder: upper-case RFC 4648 alphabet, `\r` and `\n` are ignored, trailing
//! bits of a partial final quantum are not checked, and a final quantum of 1, 3 or 6 symbols is
//! silently dropped (verified against Go: it is not an error).

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Go `base32.CorruptInputError` (the byte offset of the first bad input).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorruptInputError(pub i64);

impl std::fmt::Display for CorruptInputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "illegal base32 data at input byte {}", self.0)
    }
}

/// Go `EncodedLen` for the unpadded encoding.
pub fn encoded_len(n: usize) -> usize {
    (n * 8 + 4) / 5
}

/// Go `DecodedLen` for the unpadded encoding.
pub fn decoded_len(n: usize) -> usize {
    n * 5 / 8
}

/// Go `EncodeToString`.
pub fn encode(src: &[u8]) -> String {
    let mut out = String::with_capacity(encoded_len(src.len()));
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for &b in src {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 31) as usize] as char);
        }
        buf &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn sym(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'2'..=b'7' => Some(c - b'2' + 26),
        _ => None,
    }
}

/// Go `DecodeString`.
pub fn decode(s: &str) -> Result<Vec<u8>, CorruptInputError> {
    let src = s.as_bytes();
    let mut out = Vec::with_capacity(decoded_len(src.len()));
    let mut pos = 0usize;
    while pos < src.len() {
        // read up to 8 symbols, skipping newlines
        let mut dbuf = [0u8; 8];
        let mut j = 0usize;
        let mut end = false;
        while j < 8 {
            // skip \r and \n
            while pos < src.len() && (src[pos] == b'\n' || src[pos] == b'\r') {
                pos += 1;
            }
            if pos >= src.len() {
                end = true;
                break;
            }
            let c = src[pos];
            pos += 1;
            match sym(c) {
                Some(v) => {
                    dbuf[j] = v;
                    j += 1;
                }
                None => return Err(CorruptInputError(pos as i64 - 1)),
            }
        }
        if j == 0 {
            break;
        }
        // Pack the symbols. Valid partial quanta are 2, 4, 5 and 7 symbols.
        let nbytes = match j {
            8 => 5,
            7 => 4,
            5 => 3,
            4 => 2,
            2 => 1,
            // Go quirk: a final quantum of 1, 3 or 6 symbols is silently dropped (no error).
            _ => 0,
        };
        let mut v: u64 = 0;
        for d in dbuf.iter() {
            v = (v << 5) | *d as u64;
        }
        let bytes = v.to_be_bytes(); // 8 symbols = 40 bits in the low bits
        out.extend_from_slice(&bytes[3..3 + nbytes]);
        if end {
            break;
        }
    }
    Ok(out)
}
