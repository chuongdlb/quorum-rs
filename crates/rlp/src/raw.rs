//! Port of `rlp/raw.go`: header parsing with the canonical-encoding checks.

use crate::{Error, Result};

/// Kind of an encoded value (Go `rlp.Kind`). `Byte` is a single byte below 0x80.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Byte,
    String,
    List,
}

/// Returns (kind, tag size, content size).
fn read_kind(buf: &[u8]) -> Result<(Kind, usize, usize)> {
    if buf.is_empty() {
        return Err(Error::UnexpectedEof);
    }
    let b = buf[0];
    let (kind, tagsize, contentsize) = match b {
        0x00..=0x7f => (Kind::Byte, 0usize, 1u64),
        0x80..=0xb7 => {
            let size = (b - 0x80) as u64;
            // Reject strings that should have been single bytes.
            if size == 1 && buf.len() > 1 && buf[1] < 0x80 {
                return Err(Error::CanonSize);
            }
            (Kind::String, 1, size)
        }
        0xb8..=0xbf => {
            let ll = (b - 0xb7) as usize;
            (Kind::String, ll + 1, read_size(&buf[1..], ll)?)
        }
        0xc0..=0xf7 => (Kind::List, 1, (b - 0xc0) as u64),
        0xf8..=0xff => {
            let ll = (b - 0xf7) as usize;
            (Kind::List, ll + 1, read_size(&buf[1..], ll)?)
        }
    };
    // Reject values larger than the input slice.
    if contentsize > (buf.len() - tagsize.min(buf.len())) as u64 || tagsize > buf.len() {
        return Err(Error::ValueTooLarge);
    }
    Ok((kind, tagsize, contentsize as usize))
}

fn read_size(b: &[u8], slen: usize) -> Result<u64> {
    if b.len() < slen {
        return Err(Error::UnexpectedEof);
    }
    let mut s: u64 = 0;
    for &x in &b[..slen] {
        s = s << 8 | x as u64;
    }
    // Reject sizes < 56 (shouldn't have separate size) and sizes with leading zeros.
    if s < 56 || b[0] == 0 {
        return Err(Error::CanonSize);
    }
    Ok(s)
}

/// Total encoded length (header + content) of the first value in `buf`.
pub(crate) fn value_len(buf: &[u8]) -> Result<usize> {
    let (kind, tag, content) = read_kind(buf)?;
    Ok(if kind == Kind::Byte { 1 } else { tag + content })
}

/// Go `rlp.Split`: returns the kind and content of the first value and the rest of the input.
pub fn split(b: &[u8]) -> Result<(Kind, &[u8], &[u8])> {
    let (kind, tag, content) = read_kind(b)?;
    Ok((kind, &b[tag..tag + content], &b[tag + content..]))
}

/// Go `rlp.SplitString`.
pub fn split_string(b: &[u8]) -> Result<(&[u8], &[u8])> {
    let (kind, content, rest) = split(b)?;
    if kind == Kind::List {
        return Err(Error::ExpectedString);
    }
    Ok((content, rest))
}

/// Go `rlp.SplitList`.
pub fn split_list(b: &[u8]) -> Result<(&[u8], &[u8])> {
    let (kind, content, rest) = split(b)?;
    if kind != Kind::List {
        return Err(Error::ExpectedList);
    }
    Ok((content, rest))
}

/// Go `rlp.CountValues`: number of encoded values in `b`.
pub fn count_values(mut b: &[u8]) -> Result<usize> {
    let mut n = 0;
    while !b.is_empty() {
        let len = value_len(b)?;
        b = &b[len..];
        n += 1;
    }
    Ok(n)
}
