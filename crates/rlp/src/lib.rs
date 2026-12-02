//! Port of go-ethereum `rlp`: canonical RLP encoding and strict decoding.
//!
//! Go drives RLP by reflection; here types implement [`Encodable`] / [`Decodable`].
//! The byte-level rules (canonical sizes, canonical integers, size limits) are the Go rules
//! and the error variants carry the Go error strings.
//!
//! Conventions (frozen):
//! - `Vec<u8>`, `[u8]`, `[u8; N]`, `Bytes`, `Hash`, `Address` are RLP *strings*.
//! - Unsigned integers and `U256` are big-endian strings without leading zeros.
//! - There is deliberately no blanket `Vec<T>` impl; lists are written with
//!   [`encode_list`] / [`encode_slice`] and read with [`ListDecoder`] / [`decode_vec`].

mod raw;

pub use raw::{count_values, split, split_list, split_string, Kind};

use quorum_common::{Address, Bytes, EncryptedPayloadHash, Hash, U256};

/// Decoding errors. Messages match go-ethereum `rlp` so RPC/p2p error text stays the same.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("rlp: expected input list")]
    ExpectedList,
    #[error("rlp: expected input string or byte")]
    ExpectedString,
    #[error("rlp: non-canonical integer format")]
    CanonInt,
    #[error("rlp: non-canonical size information")]
    CanonSize,
    #[error("rlp: element is larger than containing list")]
    ElemTooLarge,
    #[error("rlp: value size exceeds available input length")]
    ValueTooLarge,
    #[error("rlp: input contains more than one value")]
    MoreThanOneValue,
    #[error("rlp: input list has too many elements")]
    ListTooManyElements,
    #[error("rlp: too few elements")]
    TooFewElements,
    #[error("rlp: input string too long")]
    StringTooLong,
    #[error("rlp: input string too short")]
    StringTooShort,
    #[error("rlp: input is too large for uint{0}")]
    UintOverflow(u32),
    #[error("rlp: invalid boolean value: {0}")]
    InvalidBool(u64),
    #[error("unexpected EOF")]
    UnexpectedEof,
    #[error("EOF")]
    Eof,
    #[error("{0}")]
    Custom(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A value that can be appended to an RLP output buffer.
pub trait Encodable {
    fn rlp_append(&self, out: &mut Vec<u8>);
}

/// A value that can be decoded from the front of `buf`; on success `buf` is advanced
/// past exactly one RLP value.
pub trait Decodable: Sized {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self>;
}

/// Go `rlp.EncodeToBytes`.
pub fn encode<T: Encodable + ?Sized>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    v.rlp_append(&mut out);
    out
}

/// Go `rlp.DecodeBytes`: exactly one value, trailing bytes are an error.
pub fn decode<T: Decodable>(mut b: &[u8]) -> Result<T> {
    if b.is_empty() {
        return Err(Error::Eof);
    }
    let v = T::rlp_decode(&mut b)?;
    if !b.is_empty() {
        return Err(Error::MoreThanOneValue);
    }
    Ok(v)
}

// ---------------------------------------------------------------- encoding helpers

/// Appends the header for a string (`list == false`) or list payload of `len` bytes.
pub fn append_header(out: &mut Vec<u8>, len: usize, list: bool) {
    let (short, long) = if list { (0xc0u8, 0xf7u8) } else { (0x80u8, 0xb7u8) };
    if len < 56 {
        out.push(short + len as u8);
    } else {
        let be = (len as u64).to_be_bytes();
        let skip = be.iter().take_while(|b| **b == 0).count();
        out.push(long + (8 - skip) as u8);
        out.extend_from_slice(&be[skip..]);
    }
}

/// Appends `b` as an RLP string.
pub fn append_bytes(out: &mut Vec<u8>, b: &[u8]) {
    if b.len() == 1 && b[0] < 0x80 {
        out.push(b[0]);
    } else {
        append_header(out, b.len(), false);
        out.extend_from_slice(b);
    }
}

/// Appends an unsigned integer given as big-endian bytes (leading zeros are stripped).
pub fn append_uint_be(out: &mut Vec<u8>, be: &[u8]) {
    let skip = be.iter().take_while(|b| **b == 0).count();
    append_bytes(out, &be[skip..]);
}

/// Appends a list whose payload is produced by `f`.
pub fn encode_list<F: FnOnce(&mut Vec<u8>)>(out: &mut Vec<u8>, f: F) {
    let start = out.len();
    f(out);
    let payload = out.len() - start;
    let mut hdr = Vec::with_capacity(9);
    append_header(&mut hdr, payload, true);
    out.splice(start..start, hdr);
}

/// Appends every element of `items` as one list.
pub fn encode_slice<T: Encodable>(out: &mut Vec<u8>, items: &[T]) {
    encode_list(out, |o| {
        for it in items {
            it.rlp_append(o);
        }
    });
}

/// An already-encoded value that is copied verbatim (Go `rlp.RawValue`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawValue(pub Vec<u8>);

impl Encodable for RawValue {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

impl Decodable for RawValue {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let total = raw::value_len(buf)?;
        let (v, rest) = buf.split_at(total);
        *buf = rest;
        Ok(RawValue(v.to_vec()))
    }
}

// ---------------------------------------------------------------- decoding helpers

/// Reads one string value and returns its content.
pub fn decode_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (content, rest) = split_string(buf)?;
    *buf = rest;
    Ok(content)
}

/// Reads a canonical unsigned integer of at most `max_bytes` bytes, returned as content bytes.
pub fn decode_uint_bytes<'a>(buf: &mut &'a [u8], max_bytes: usize, bits: u32) -> Result<&'a [u8]> {
    let (kind, content, rest) = split(buf)?;
    match kind {
        Kind::List => return Err(Error::ExpectedString),
        Kind::Byte => {
            if content[0] == 0 {
                return Err(Error::CanonInt);
            }
        }
        Kind::String => {
            if content.len() > max_bytes {
                return Err(Error::UintOverflow(bits));
            }
            if !content.is_empty() && content[0] == 0 {
                return Err(Error::CanonInt);
            }
        }
    }
    *buf = rest;
    Ok(content)
}

/// Cursor over the elements of one list (Go `Stream.List()` ... `ListEnd()`).
pub struct ListDecoder<'a> {
    payload: &'a [u8],
}

impl<'a> ListDecoder<'a> {
    /// Consumes one list from `buf`.
    pub fn new(buf: &mut &'a [u8]) -> Result<Self> {
        let (payload, rest) = split_list(buf)?;
        *buf = rest;
        Ok(ListDecoder { payload })
    }

    /// Decodes the next element; `Error::TooFewElements` if the list is exhausted.
    pub fn next<T: Decodable>(&mut self) -> Result<T> {
        if self.payload.is_empty() {
            return Err(Error::TooFewElements);
        }
        T::rlp_decode(&mut self.payload)
    }

    /// Decodes the next element if any is left (Go `rlp:"optional"`).
    pub fn next_optional<T: Decodable>(&mut self) -> Result<Option<T>> {
        if self.payload.is_empty() {
            Ok(None)
        } else {
            T::rlp_decode(&mut self.payload).map(Some)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }

    /// Remaining undecoded payload (Go `rlp:"tail"`).
    pub fn remaining(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.payload)
    }

    /// Mutable access for hand-written element decoding.
    pub fn buf(&mut self) -> &mut &'a [u8] {
        &mut self.payload
    }

    /// Go `ListEnd`: errors if elements remain.
    pub fn finish(self) -> Result<()> {
        if self.payload.is_empty() {
            Ok(())
        } else {
            Err(Error::ListTooManyElements)
        }
    }
}

/// Decodes a homogeneous list.
pub fn decode_vec<T: Decodable>(buf: &mut &[u8]) -> Result<Vec<T>> {
    let mut l = ListDecoder::new(buf)?;
    let mut out = Vec::new();
    while !l.is_empty() {
        out.push(l.next()?);
    }
    Ok(out)
}

// ---------------------------------------------------------------- impls

macro_rules! uint_impl {
    ($t:ty, $bits:expr) => {
        impl Encodable for $t {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                append_uint_be(out, &self.to_be_bytes());
            }
        }
        impl Decodable for $t {
            fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
                let c = decode_uint_bytes(buf, std::mem::size_of::<$t>(), $bits)?;
                let mut be = [0u8; std::mem::size_of::<$t>()];
                be[std::mem::size_of::<$t>() - c.len()..].copy_from_slice(c);
                Ok(<$t>::from_be_bytes(be))
            }
        }
    };
}
uint_impl!(u8, 8);
uint_impl!(u16, 16);
uint_impl!(u32, 32);
uint_impl!(u64, 64);

impl Encodable for usize {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        (*self as u64).rlp_append(out)
    }
}

impl Decodable for usize {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        u64::rlp_decode(buf).map(|v| v as usize)
    }
}

impl Encodable for bool {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.push(if *self { 0x01 } else { 0x80 });
    }
}

impl Decodable for bool {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        match u64::rlp_decode(buf)? {
            0 => Ok(false),
            1 => Ok(true),
            n => Err(Error::InvalidBool(n)),
        }
    }
}

impl Encodable for U256 {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_uint_be(out, &self.to_be_bytes::<32>());
    }
}

impl Decodable for U256 {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let c = decode_uint_bytes(buf, 32, 256)?;
        Ok(U256::from_be_slice(c))
    }
}

impl Encodable for [u8] {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self);
    }
}

impl Encodable for Vec<u8> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self);
    }
}

impl Decodable for Vec<u8> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_bytes(buf).map(|b| b.to_vec())
    }
}

impl Encodable for Bytes {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, &self.0);
    }
}

impl Decodable for Bytes {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_bytes(buf).map(|b| Bytes(b.to_vec()))
    }
}

impl Encodable for str {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self.as_bytes());
    }
}

impl Encodable for String {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self.as_bytes());
    }
}

impl Decodable for String {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        // Go strings are arbitrary bytes; invalid UTF-8 is replaced rather than rejected.
        decode_bytes(buf).map(|b| String::from_utf8_lossy(b).into_owned())
    }
}

/// Go byte arrays: the string must have exactly the array length.
pub fn decode_fixed<const N: usize>(buf: &mut &[u8]) -> Result<[u8; N]> {
    let (content, rest) = split_string(buf)?;
    if content.len() > N {
        return Err(Error::StringTooLong);
    }
    if content.len() < N {
        return Err(Error::StringTooShort);
    }
    *buf = rest;
    let mut out = [0u8; N];
    out.copy_from_slice(content);
    Ok(out)
}

impl<const N: usize> Encodable for [u8; N] {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self);
    }
}

impl<const N: usize> Decodable for [u8; N] {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_fixed::<N>(buf)
    }
}

macro_rules! fixed_impl {
    ($t:ty) => {
        impl Encodable for $t {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                append_bytes(out, &self.0);
            }
        }
        impl Decodable for $t {
            fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
                decode_fixed(buf).map(Self)
            }
        }
    };
}
fixed_impl!(Hash);
fixed_impl!(Address);
fixed_impl!(EncryptedPayloadHash);

impl<T: Encodable + ?Sized> Encodable for &T {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        (**self).rlp_append(out)
    }
}

impl<T: Encodable + ?Sized> Encodable for Box<T> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        (**self).rlp_append(out)
    }
}

impl<T: Decodable> Decodable for Box<T> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        T::rlp_decode(buf).map(Box::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    #[test]
    fn encode_vectors() {
        assert_eq!(encode(&0u64), h("80"));
        assert_eq!(encode(&127u64), h("7f"));
        assert_eq!(encode(&128u64), h("8180"));
        assert_eq!(encode(&0xffff_ffffu32), h("84ffffffff"));
        assert_eq!(encode(&true), h("01"));
        assert_eq!(encode(&false), h("80"));
        assert_eq!(encode("dog"), h("83646f67"));
        assert_eq!(encode(&Vec::<u8>::new()), h("80"));
        let mut out = Vec::new();
        encode_list(&mut out, |o| {
            "cat".rlp_append(o);
            "dog".rlp_append(o);
        });
        assert_eq!(out, h("c88363617483646f67"));
        let long = "Lorem ipsum dolor sit amet, consectetur adipisicing elit";
        let mut want = h("b838");
        want.extend_from_slice(long.as_bytes());
        assert_eq!(encode(long), want);
        assert_eq!(encode(&U256::from(1024u64)), h("820400"));
    }

    #[test]
    fn decode_vectors() {
        assert_eq!(decode::<u64>(&h("820400")).unwrap(), 1024);
        assert_eq!(decode::<u64>(&h("00")), Err(Error::CanonInt));
        assert_eq!(decode::<u64>(&h("820004")), Err(Error::CanonInt));
        assert_eq!(decode::<u64>(&h("8105")), Err(Error::CanonSize));
        assert_eq!(decode::<u64>(&h("c0")), Err(Error::ExpectedString));
        assert_eq!(decode::<u8>(&h("820400")), Err(Error::UintOverflow(8)));
        assert_eq!(decode::<Vec<u8>>(&h("b800")), Err(Error::CanonSize));
        assert_eq!(decode::<Vec<u8>>(&h("8401")), Err(Error::ValueTooLarge));
        assert_eq!(decode::<u64>(&h("0101")), Err(Error::MoreThanOneValue));
        assert_eq!(decode::<bool>(&h("02")), Err(Error::InvalidBool(2)));
        let v: Vec<u64> = decode_vec(&mut &h("c3010203")[..]).unwrap();
        assert_eq!(v, vec![1, 2, 3]);
        let mut b = &h("c20102")[..];
        let mut l = ListDecoder::new(&mut b).unwrap();
        assert_eq!(l.next::<u8>().unwrap(), 1);
        assert_eq!(l.finish(), Err(Error::ListTooManyElements));
        assert_eq!(decode::<[u8; 2]>(&h("83010203")), Err(Error::StringTooLong));
    }
}
