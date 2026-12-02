//! Port of `rlp/raw.go` (header parsing with the canonical-encoding checks) plus the
//! `Stream.Kind` header rules used by typed decoding.

use crate::{Error, Result};

/// Kind of an encoded value (Go `rlp.Kind`). `Byte` is a single byte below 0x80.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Byte,
    String,
    List,
}

impl std::fmt::Display for Kind {
    /// Go `Kind.String()`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Byte => "Byte",
            Kind::String => "String",
            Kind::List => "List",
        })
    }
}

/// Go `readKind` (raw.go): returns (kind, tag size, content size).
pub(crate) fn read_kind(buf: &[u8]) -> Result<(Kind, usize, usize)> {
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
    // Reject values larger than the input slice (read_size guarantees tagsize <= len).
    if contentsize > (buf.len() - tagsize) as u64 {
        return Err(Error::ValueTooLarge);
    }
    Ok((kind, tagsize, contentsize as usize))
}

/// Go `readSize`.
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

/// Header of the next value with Go `Stream.Kind` semantics on a bounded input
/// (`DecodeBytes`, or a list payload). Returns (kind, tag size, content size); for
/// `Kind::Byte` the "content" is the tag byte itself (tag 0, size 1).
///
/// Differences from [`split`] (raw.go), matching the Go stream decoder:
/// - empty input is `EOL` ([`Error::TooFewElements`]);
/// - header or content running past the input is [`Error::ValueTooLarge`] (list
///   decoders turn it into [`Error::ElemTooLarge`] for their elements);
/// - the "single byte encoded as string" check is *not* done here; content readers
///   (`Stream.Bytes`, `Stream.uint`, byte arrays) do it after their own size checks.
pub(crate) fn stream_kind(buf: &[u8]) -> Result<(Kind, usize, usize)> {
    let Some(&b) = buf.first() else {
        return Err(Error::TooFewElements);
    };
    let (kind, tag, size) = match b {
        0x00..=0x7f => return Ok((Kind::Byte, 0, 1)),
        0x80..=0xb7 => (Kind::String, 1usize, (b - 0x80) as u64),
        0xc0..=0xf7 => (Kind::List, 1usize, (b - 0xc0) as u64),
        _ => {
            let (kind, ll) =
                if b < 0xc0 { (Kind::String, (b - 0xb7) as usize) } else { (Kind::List, (b - 0xf7) as usize) };
            if buf.len() - 1 < ll {
                // Go: readUint -> readFull -> willRead fails on the input limit.
                return Err(Error::ValueTooLarge);
            }
            let sb = &buf[1..1 + ll];
            let mut s: u64 = 0;
            for &x in sb {
                s = s << 8 | x as u64;
            }
            if (ll > 1 && sb[0] == 0) || s < 56 {
                return Err(Error::CanonSize);
            }
            (kind, 1 + ll, s)
        }
    };
    if size > (buf.len() - tag) as u64 {
        return Err(Error::ValueTooLarge);
    }
    Ok((kind, tag, size as usize))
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

/// Go `rlp.SplitUint64`: decodes an integer at the beginning of `b` and returns it with
/// the remaining data.
pub fn split_uint64(b: &[u8]) -> Result<(u64, &[u8])> {
    let (content, rest) = split_string(b)?;
    match content.len() {
        0 => Ok((0, rest)),
        1 => {
            if content[0] == 0 {
                return Err(Error::CanonInt);
            }
            Ok((content[0] as u64, rest))
        }
        n if n > 8 => Err(Error::UintOverflow(64)),
        n => {
            // Go readSize: leading zero (or value < 56) is reported as ErrCanonInt here.
            match read_size(content, n) {
                Ok(x) => Ok((x, rest)),
                Err(_) => Err(Error::CanonInt),
            }
        }
    }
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

/// Go `intsize` (encode.go): minimum number of bytes needed to store `i` (at least 1).
pub fn int_size(mut i: u64) -> usize {
    let mut size = 1;
    loop {
        i >>= 8;
        if i == 0 {
            return size;
        }
        size += 1;
    }
}

/// Go `headsize`: size of a string or list header for a payload of `size` bytes.
pub fn head_size(size: u64) -> usize {
    if size < 56 {
        1
    } else {
        1 + int_size(size)
    }
}

/// Go `rlp.ListSize`: encoded size of a list with the given content size.
pub fn list_size(content_size: u64) -> u64 {
    head_size(content_size) as u64 + content_size
}

/// Go `rlp.AppendUint64`: appends the RLP encoding of `i` to `b`.
pub fn append_uint64(b: &mut Vec<u8>, i: u64) {
    if i == 0 {
        b.push(0x80);
    } else if i < 128 {
        b.push(i as u8);
    } else {
        let n = int_size(i);
        b.push(0x80 + n as u8);
        b.extend_from_slice(&i.to_be_bytes()[8 - n..]);
    }
}

#[cfg(test)]
mod read_size_tests {
    use super::*;

    /// Go `TestReadSize`.
    #[test]
    fn read_size_vectors() {
        let h = |s: &str| hex::decode(s).unwrap();
        let cases: [(&str, usize, std::result::Result<u64, Error>); 21] = [
            ("", 1, Err(Error::UnexpectedEof)),
            ("FF", 2, Err(Error::UnexpectedEof)),
            ("00", 1, Err(Error::CanonSize)),
            ("36", 1, Err(Error::CanonSize)),
            ("37", 1, Err(Error::CanonSize)),
            ("38", 1, Ok(0x38)),
            ("FF", 1, Ok(0xFF)),
            ("FFFF", 2, Ok(0xFFFF)),
            ("FFFFFF", 3, Ok(0xFFFFFF)),
            ("FFFFFFFF", 4, Ok(0xFFFFFFFF)),
            ("FFFFFFFFFF", 5, Ok(0xFFFFFFFFFF)),
            ("FFFFFFFFFFFF", 6, Ok(0xFFFFFFFFFFFF)),
            ("FFFFFFFFFFFFFF", 7, Ok(0xFFFFFFFFFFFFFF)),
            ("FFFFFFFFFFFFFFFF", 8, Ok(0xFFFFFFFFFFFFFFFF)),
            ("0102", 2, Ok(0x0102)),
            ("010203", 3, Ok(0x010203)),
            ("01020304", 4, Ok(0x01020304)),
            ("0102030405", 5, Ok(0x0102030405)),
            ("010203040506", 6, Ok(0x010203040506)),
            ("01020304050607", 7, Ok(0x01020304050607)),
            ("0102030405060708", 8, Ok(0x0102030405060708)),
        ];
        for (input, slen, want) in cases {
            assert_eq!(read_size(&h(input), slen), want, "readSize({input}, {slen})");
        }
    }
}
