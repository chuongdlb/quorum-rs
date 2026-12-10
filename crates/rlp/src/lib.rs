//! Port of go-ethereum `rlp`: canonical RLP encoding and strict decoding.
//!
//! Go drives RLP by reflection; here types implement [`Encodable`] / [`Decodable`].
//! The byte-level rules (canonical sizes, canonical integers, size limits) are the Go rules
//! and the errors carry the Go error strings:
//! - raw helpers ([`split`], [`count_values`], [`ListIterator`], [`Stream`] methods) return
//!   the Go sentinels (`rlp: expected List`, `rlp: non-canonical size information`, ...);
//! - typed decoding ([`decode`], [`Stream::decode`], [`Decodable`] impls) follows Go
//!   `DecodeBytes`: same check order as `rlp.Stream`, and errors such as
//!   `rlp: input string too long for uint32` or
//!   `rlp: expected input string or byte for uint, decoding into (rlp.recstruct).Child.I`.
//!
//! Conventions (frozen):
//! - `Vec<u8>`, `[u8]`, `[u8; N]`, `Bytes`, `Hash`, `Address` are RLP *strings*.
//! - Unsigned integers and `U256` are big-endian strings without leading zeros.
//! - There is deliberately no blanket `Vec<T>` impl; lists are written with
//!   [`encode_list`] / [`encode_slice`] and read with [`ListDecoder`] / [`decode_vec`].
//!   `#[derive(RlpEncodable, RlpDecodable)]` handles `Vec<T>` fields itself.

extern crate self as quorum_rlp;

mod bigint;
mod error;
mod iterator;
mod raw;
mod stream;
mod value;

#[doc(hidden)]
pub mod __private;

pub use bigint::{append_big_int, encode_big_int};
pub use error::{DecodeError, Error, Result, EOL};
pub use iterator::ListIterator;
pub use raw::{
    append_uint64, count_values, head_size, int_size, list_size, split, split_list, split_string,
    split_uint64, Kind,
};
pub use stream::Stream;
pub use value::Value;

#[cfg(feature = "derive")]
pub use quorum_rlp_derive::{RlpDecodable, RlpEncodable};

pub use num_bigint;

use quorum_common::{Address, Bytes, EncryptedPayloadHash, EncryptedPayloadHashes, Hash, U256};
use std::borrow::Cow;

/// Go `rlp.EmptyString`.
pub const EMPTY_STRING: [u8; 1] = [0x80];
/// Go `rlp.EmptyList`.
pub const EMPTY_LIST: [u8; 1] = [0xC0];

/// A value that can be appended to an RLP output buffer.
pub trait Encodable {
    fn rlp_append(&self, out: &mut Vec<u8>);

    /// Go `defaultNilKind`: whether a nil pointer to this type encodes as an empty string
    /// (`Kind::String`: unsigned integers, bool, string, byte arrays/slices) or an empty
    /// list (`Kind::List`: everything else). Used for `#[rlp(nil)]` fields.
    fn rlp_nil_kind() -> Kind
    where
        Self: Sized,
    {
        Kind::List
    }
}

/// A value that can be decoded from the front of `buf`; on success `buf` is advanced
/// past exactly one RLP value.
///
/// Implementations should follow the Go decoder (see the crate docs): use the helpers
/// [`decode_bytes`], [`decode_uint`], [`ListDecoder`] and wrap stream errors with
/// [`Error::wrap_for`] so error text matches Go's `decodeError`.
pub trait Decodable: Sized {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self>;

    /// Go `reflect.Type.String()` of the corresponding Go type, used in error messages
    /// ("rlp: ... for <name>"). Defaults to the Rust type name.
    fn rlp_type_name() -> Cow<'static, str> {
        let full = std::any::type_name::<Self>();
        if full.contains('<') {
            Cow::Borrowed(full)
        } else {
            Cow::Borrowed(full.rsplit("::").next().unwrap_or(full))
        }
    }

    /// Go `defaultNilKind` for this type (see [`Encodable::rlp_nil_kind`]).
    fn rlp_nil_kind() -> Kind {
        Kind::List
    }
}

/// Go `rlp.EncodeToBytes`.
pub fn encode<T: Encodable + ?Sized>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    v.rlp_append(&mut out);
    out
}

/// Go `rlp.Encode(w, val)`.
pub fn encode_to_writer<T: Encodable + ?Sized, W: std::io::Write>(w: &mut W, v: &T) -> std::io::Result<()> {
    w.write_all(&encode(v))
}

/// Go `rlp.EncodeToReader`: the total encoded size and a reader over the encoding.
pub fn encode_to_reader<T: Encodable + ?Sized>(v: &T) -> (usize, std::io::Cursor<Vec<u8>>) {
    let b = encode(v);
    (b.len(), std::io::Cursor::new(b))
}

/// Go `rlp.DecodeBytes`: exactly one value, trailing bytes are an error.
pub fn decode<T: Decodable>(mut b: &[u8]) -> Result<T> {
    if b.is_empty() {
        return Err(Error::Eof);
    }
    let v = T::rlp_decode(&mut b).map_err(top_level_error::<T>)?;
    if !b.is_empty() {
        return Err(Error::MoreThanOneValue);
    }
    Ok(v)
}

/// Go `Stream.Decode` post-processing: adds the root type to the error context and maps
/// truncation reported by raw helpers to the stream's input-limit error.
pub(crate) fn top_level_error<T: Decodable>(e: Error) -> Error {
    match e {
        Error::UnexpectedEof => Error::ValueTooLarge,
        e => top_level_ctx::<T>(e),
    }
}

/// Go `Stream.Decode`: "add decode target type to error so context has more meaning".
pub(crate) fn top_level_ctx<T: Decodable>(e: Error) -> Error {
    match e {
        Error::Decode(mut d) => {
            if !d.ctx.is_empty() {
                d.ctx.push(format!("({})", T::rlp_type_name()));
            }
            Error::Decode(d)
        }
        e => e,
    }
}

/// Error of an element decoded from a list payload: running past the payload is Go's
/// `ErrElemTooLarge` (the payload bound is the enclosing list, not the input).
#[inline]
pub(crate) fn elem_error(e: Error) -> Error {
    match e {
        Error::ValueTooLarge | Error::UnexpectedEof => Error::ElemTooLarge,
        e => e,
    }
}

/// Error of an element decoder that was called on NON-empty input.
///
/// The bare end-of-list sentinel ([`EOL`]) means "the enclosing list is exhausted" only when
/// it comes from the list being iterated. If an element decoder returns it although input
/// was left, the element's own list ran short (hand-written struct decoders built on
/// [`ListDecoder::next`] report it that way). Go's struct decoder turns that into
/// "too few elements for T", so the element is malformed and the whole decode fails; it must
/// never be mistaken for the end of the outer list.
#[cold]
pub(crate) fn inner_error<S: Into<std::borrow::Cow<'static, str>>>(e: Error, typ: impl FnOnce() -> S) -> Error {
    match e {
        Error::TooFewElements => Error::decode_error("too few elements", typ()),
        e => elem_error(e),
    }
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
    let mut hdr = [0u8; 9];
    let n = if payload < 56 {
        hdr[0] = 0xc0 + payload as u8;
        1
    } else {
        let sz = int_size(payload as u64);
        hdr[0] = 0xf7 + sz as u8;
        hdr[1..1 + sz].copy_from_slice(&(payload as u64).to_be_bytes()[8 - sz..]);
        1 + sz
    };
    out.splice(start..start, hdr[..n].iter().copied());
}

/// Appends every element of `items` as one list.
pub fn encode_slice<T: Encodable>(out: &mut Vec<u8>, items: &[T]) {
    encode_list(out, |o| {
        for it in items {
            it.rlp_append(o);
        }
    });
}

/// Appends the encoding of a nil pointer of the given nil kind (Go `makePtrWriter`):
/// `0x80` for `Kind::String`, `0xC0` otherwise.
pub fn append_nil(out: &mut Vec<u8>, nil_kind: Kind) {
    out.push(if nil_kind == Kind::String { 0x80 } else { 0xC0 });
}

/// Encodes an optional value like a Go pointer field: `None` is the empty value of
/// `nil_kind` (Go `rlp:"nil"`, `rlp:"nilString"`, `rlp:"nilList"`).
pub fn append_option<T: Encodable>(out: &mut Vec<u8>, v: &Option<T>, nil_kind: Kind) {
    match v {
        Some(v) => v.rlp_append(out),
        None => append_nil(out, nil_kind),
    }
}

/// An already-encoded value that is copied verbatim (Go `rlp.RawValue`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RawValue(pub Vec<u8>);

impl Encodable for RawValue {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for RawValue {
    /// Go `decodeRawValue` (`Stream.Raw`): no canonical single-byte check, errors unwrapped.
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_raw(buf).map(|r| RawValue(r.to_vec()))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("rlp.RawValue")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

// ---------------------------------------------------------------- decoding helpers

/// Go `Stream.Raw` on a slice: the complete encoding (header included) of the next value.
pub fn decode_raw<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (_, tag, size) = raw::stream_kind(buf)?;
    let (v, rest) = buf.split_at(tag + size);
    *buf = rest;
    Ok(v)
}

/// Go `Stream.Bytes` on a slice: reads one string value and returns its content.
/// Errors are the bare stream sentinels (use [`Error::wrap_for`] for typed errors).
pub fn decode_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (kind, tag, size) = raw::stream_kind(buf)?;
    match kind {
        Kind::Byte => {
            let (v, rest) = buf.split_at(1);
            *buf = rest;
            Ok(v)
        }
        Kind::String => {
            let content = &buf[tag..tag + size];
            if size == 1 && content[0] < 128 {
                return Err(Error::CanonSize);
            }
            *buf = &buf[tag + size..];
            Ok(content)
        }
        Kind::List => Err(Error::ExpectedString),
    }
}

/// Go `Stream.uint(bits)` generalised to `max_bytes`: reads a canonical unsigned integer
/// and returns its content bytes (big-endian, no leading zeros). Bare stream errors.
pub fn decode_uint_bytes<'a>(buf: &mut &'a [u8], max_bytes: usize, bits: u32) -> Result<&'a [u8]> {
    let (kind, tag, size) = raw::stream_kind(buf)?;
    match kind {
        Kind::Byte => {
            if buf[0] == 0 {
                return Err(Error::CanonInt);
            }
            let (v, rest) = buf.split_at(1);
            *buf = rest;
            Ok(v)
        }
        Kind::String => {
            if size > max_bytes {
                return Err(Error::UintOverflow(bits));
            }
            let content = &buf[tag..tag + size];
            if size == 1 && content[0] < 128 {
                return Err(Error::CanonSize);
            }
            if size > 1 && content[0] == 0 {
                return Err(Error::CanonInt);
            }
            *buf = &buf[tag + size..];
            Ok(content)
        }
        Kind::List => Err(Error::ExpectedString),
    }
}

/// Go `Stream.uint(bits)` on a slice (bits <= 64). Bare stream errors.
pub fn decode_uint(buf: &mut &[u8], bits: u32) -> Result<u64> {
    let c = decode_uint_bytes(buf, (bits / 8) as usize, bits)?;
    let mut v = 0u64;
    for &b in c {
        v = v << 8 | b as u64;
    }
    Ok(v)
}

/// Go `Stream.Bool` on a slice. Bare stream errors.
pub fn decode_bool(buf: &mut &[u8]) -> Result<bool> {
    match decode_uint(buf, 8)? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(Error::InvalidBool(n)),
    }
}

/// Go `Stream.List` + element decoding + `Stream.ListEnd` over one list.
pub struct ListDecoder<'a> {
    payload: &'a [u8],
}

impl<'a> ListDecoder<'a> {
    /// Consumes one list from `buf` (Go `Stream.List`; bare errors such as
    /// `rlp: expected List`).
    pub fn new(buf: &mut &'a [u8]) -> Result<Self> {
        let (kind, tag, size) = raw::stream_kind(buf)?;
        if kind != Kind::List {
            return Err(Error::ExpectedList);
        }
        let payload = &buf[tag..tag + size];
        *buf = &buf[tag + size..];
        Ok(ListDecoder { payload })
    }

    /// Like [`ListDecoder::new`] for decoding a value of type `T` (usually `Self` of a
    /// struct decoder): errors are wrapped as Go does, e.g.
    /// `rlp: expected input list for types.AccessTuple`.
    pub fn new_for<T: Decodable>(buf: &mut &'a [u8]) -> Result<Self> {
        Self::new(buf).map_err(|e| e.wrap_for(T::rlp_type_name))
    }

    /// Decodes the next element; [`EOL`] (`Error::TooFewElements`) if the list is exhausted.
    pub fn next<T: Decodable>(&mut self) -> Result<T> {
        if self.payload.is_empty() {
            return Err(Error::TooFewElements);
        }
        T::rlp_decode(&mut self.payload).map_err(|e| inner_error(e, T::rlp_type_name))
    }

    /// Decodes the next struct field of struct `S` (Go `makeStructDecoder` field step):
    /// end of list is "too few elements for S", other typed errors get ".name" context.
    pub fn field<T: Decodable, S: Decodable>(&mut self, name: &str) -> Result<T> {
        match self.next::<T>() {
            Ok(v) => Ok(v),
            Err(Error::TooFewElements) => Err(Error::decode_error("too few elements", S::rlp_type_name())),
            Err(e) => Err(e.with_context(|| format!(".{name}"))),
        }
    }

    /// Decodes the next element if any is left (Go `rlp:"optional"`).
    pub fn next_optional<T: Decodable>(&mut self) -> Result<Option<T>> {
        if self.payload.is_empty() {
            Ok(None)
        } else {
            T::rlp_decode(&mut self.payload).map(Some).map_err(|e| inner_error(e, T::rlp_type_name))
        }
    }

    /// Decodes the next element as a list of `T` (Go `[]T` field), see [`decode_vec`].
    pub fn next_vec<T: Decodable>(&mut self) -> Result<Vec<T>> {
        if self.payload.is_empty() {
            return Err(Error::TooFewElements);
        }
        decode_vec(&mut self.payload).map_err(elem_error)
    }

    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }

    /// Remaining undecoded payload (Go `rlp:"tail"`).
    pub fn remaining(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.payload)
    }

    /// Mutable access for hand-written element decoding. Errors produced through this
    /// buffer are not mapped to Go's `ErrElemTooLarge`; prefer [`ListDecoder::next`].
    pub fn buf(&mut self) -> &mut &'a [u8] {
        &mut self.payload
    }

    /// Go `ListEnd`: errors (`errNotAtEOL`) if elements remain.
    pub fn finish(self) -> Result<()> {
        if self.payload.is_empty() {
            Ok(())
        } else {
            Err(Error::ListTooManyElements)
        }
    }

    /// [`ListDecoder::finish`] for a struct `S`: "input list has too many elements for S".
    pub fn finish_for<S: Decodable>(self) -> Result<()> {
        self.finish().map_err(|e| e.wrap_for(S::rlp_type_name))
    }
}

/// Go `decodeSliceElems`: decodes elements until the end of the payload; element errors
/// get "[i]" context.
pub(crate) fn decode_elems<T: Decodable>(payload: &mut &[u8], out: &mut Vec<T>) -> Result<()> {
    let mut i = 0usize;
    loop {
        if payload.is_empty() {
            return Ok(());
        }
        match T::rlp_decode(payload) {
            Ok(v) => out.push(v),
            Err(e) => return Err(inner_error(e, T::rlp_type_name).with_context(|| format!("[{i}]"))),
        }
        i += 1;
    }
}

/// Decodes a homogeneous list (Go `decodeListSlice` for `[]T`).
pub fn decode_vec<T: Decodable>(buf: &mut &[u8]) -> Result<Vec<T>> {
    let mut l = ListDecoder::new(buf).map_err(|e| e.wrap_for(|| format!("[]{}", T::rlp_type_name())))?;
    let mut out = Vec::new();
    decode_elems(&mut l.payload, &mut out)?;
    l.finish()?;
    Ok(out)
}

/// Decodes a list into a fixed-size array (Go `decodeListArray` for `[N]T`).
pub fn decode_array<T: Decodable, const N: usize>(buf: &mut &[u8]) -> Result<[T; N]> {
    let typ = || format!("[{}]{}", N, T::rlp_type_name());
    let mut l = ListDecoder::new(buf).map_err(|e| e.wrap_for(typ))?;
    let mut out = Vec::with_capacity(N);
    for i in 0..N {
        if l.payload.is_empty() {
            break;
        }
        match T::rlp_decode(&mut l.payload) {
            Ok(v) => out.push(v),
            Err(e) => return Err(inner_error(e, T::rlp_type_name).with_context(|| format!("[{i}]"))),
        }
    }
    if out.len() < N {
        return Err(Error::decode_error("input list has too few elements", typ()));
    }
    l.finish().map_err(|e| e.wrap_for(typ))?;
    match out.try_into() {
        Ok(a) => Ok(a),
        Err(_) => unreachable!("length checked above"),
    }
}

/// Go `makeNilPtrDecoder` (struct tags `nil`, `nilString`, `nilList`): an empty string or
/// empty list of kind `nil_kind` decodes to `None`; an empty value of the other kind is
/// "wrong kind of empty value (got K, want N) for *T"; anything else decodes as `T`.
pub fn decode_nil<T: Decodable>(buf: &mut &[u8], nil_kind: Kind) -> Result<Option<T>> {
    __private::decode_nil_with(buf, nil_kind, T::rlp_type_name, T::rlp_decode)
}

// ---------------------------------------------------------------- impls

macro_rules! uint_impl {
    ($t:ty, $bits:expr, $name:expr) => {
        impl Encodable for $t {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                append_uint64(out, *self as u64);
            }
            fn rlp_nil_kind() -> Kind {
                Kind::String
            }
        }
        impl Decodable for $t {
            fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
                decode_uint(buf, $bits).map(|v| v as $t).map_err(|e| e.wrap_for(|| $name))
            }
            fn rlp_type_name() -> Cow<'static, str> {
                Cow::Borrowed($name)
            }
            fn rlp_nil_kind() -> Kind {
                Kind::String
            }
        }
    };
}
uint_impl!(u8, 8, "uint8");
uint_impl!(u16, 16, "uint16");
uint_impl!(u32, 32, "uint32");
uint_impl!(u64, 64, "uint64");
// Go `uint` (64-bit platforms).
uint_impl!(usize, 64, "uint");

impl Encodable for bool {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.push(if *self { 0x01 } else { 0x80 });
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for bool {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_bool(buf).map_err(|e| e.wrap_for(|| "bool"))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("bool")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Encodable for U256 {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_uint_be(out, &self.to_be_bytes::<32>());
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for U256 {
    /// Decodes like Go `*big.Int` (`decodeBigInt`), plus a 256-bit range check that Go's
    /// `*big.Int` does not have ("input string too long for *big.Int").
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let before = *buf;
        let c = decode_bytes(buf).map_err(|e| e.wrap_for(|| "*big.Int"))?;
        if !c.is_empty() && c[0] == 0 {
            *buf = before;
            return Err(Error::CanonInt.wrap_for(|| "*big.Int"));
        }
        if c.len() > 32 {
            *buf = before;
            return Err(Error::UintOverflow(256).wrap_for(|| "*big.Int"));
        }
        Ok(U256::from_be_slice(c))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("*big.Int")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

macro_rules! bytes_like {
    ($t:ty) => {
        impl Encodable for $t {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                append_bytes(out, self.as_ref());
            }
            fn rlp_nil_kind() -> Kind {
                Kind::String
            }
        }
    };
}

impl Encodable for [u8] {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self);
    }
}

bytes_like!(Vec<u8>);

impl Decodable for Vec<u8> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_bytes(buf).map(|b| b.to_vec()).map_err(|e| e.wrap_for(|| "[]uint8"))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("[]uint8")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Encodable for Bytes {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, &self.0);
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for Bytes {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_bytes(buf).map(|b| Bytes(b.to_vec())).map_err(|e| e.wrap_for(|| "[]uint8"))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("[]uint8")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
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
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl Decodable for String {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        // Go strings are arbitrary bytes; invalid UTF-8 is replaced rather than rejected.
        decode_bytes(buf)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .map_err(|e| e.wrap_for(|| "string"))
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("string")
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

/// Go `decodeByteArray` for a Go type named `name` (e.g. "[32]uint8", "common.Hash",
/// "types.Bloom"): the string must have exactly the array length.
pub fn decode_fixed_named<const N: usize, S: Into<Cow<'static, str>>>(
    buf: &mut &[u8],
    name: impl Fn() -> S,
) -> Result<[u8; N]> {
    // Header errors are returned unwrapped, as Go does here.
    let (kind, tag, size) = raw::stream_kind(buf)?;
    let mut out = [0u8; N];
    match kind {
        Kind::Byte => {
            if N == 0 {
                return Err(Error::decode_error("input string too long", name()));
            }
            if N > 1 {
                return Err(Error::decode_error("input string too short", name()));
            }
            out[0] = buf[0];
            *buf = &buf[1..];
        }
        Kind::String => {
            if N < size {
                return Err(Error::decode_error("input string too long", name()));
            }
            if N > size {
                return Err(Error::decode_error("input string too short", name()));
            }
            let content = &buf[tag..tag + size];
            // Reject cases where single byte encoding should have been used.
            if size == 1 && content[0] < 128 {
                return Err(Error::CanonSize.wrap_for(name));
            }
            out.copy_from_slice(content);
            *buf = &buf[tag + size..];
        }
        Kind::List => return Err(Error::ExpectedString.wrap_for(name)),
    }
    Ok(out)
}

/// Go byte arrays (`[N]byte`): the string must have exactly the array length.
pub fn decode_fixed<const N: usize>(buf: &mut &[u8]) -> Result<[u8; N]> {
    decode_fixed_named::<N, String>(buf, || format!("[{N}]uint8"))
}

impl<const N: usize> Encodable for [u8; N] {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, self);
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

impl<const N: usize> Decodable for [u8; N] {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_fixed::<N>(buf)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("[{N}]uint8"))
    }
    fn rlp_nil_kind() -> Kind {
        Kind::String
    }
}

macro_rules! fixed_impl {
    ($t:ty, $name:expr) => {
        impl Encodable for $t {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                append_bytes(out, &self.0);
            }
            fn rlp_nil_kind() -> Kind {
                Kind::String
            }
        }
        impl Decodable for $t {
            fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
                decode_fixed_named(buf, || $name).map(Self)
            }
            fn rlp_type_name() -> Cow<'static, str> {
                Cow::Borrowed($name)
            }
            fn rlp_nil_kind() -> Kind {
                Kind::String
            }
        }
    };
}
fixed_impl!(Hash, "common.Hash");
fixed_impl!(Address, "common.Address");
fixed_impl!(EncryptedPayloadHash, "common.EncryptedPayloadHash");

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
    /// Go pointer decoding (`makeSimplePtrDecoder`): decodes the element type.
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        T::rlp_decode(buf).map(Box::new)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("*{}", T::rlp_type_name()))
    }
    fn rlp_nil_kind() -> Kind {
        T::rlp_nil_kind()
    }
}

/// A Go pointer (`*T`) encoded without a struct tag: nil is the empty value of `T`'s default
/// nil kind (Go `makePtrWriter`), otherwise the pointee is encoded.
impl<T: Encodable> Encodable for Option<T> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_option(out, self, T::rlp_nil_kind())
    }
    fn rlp_nil_kind() -> Kind {
        T::rlp_nil_kind()
    }
}

/// A Go pointer (`*T`) decoded without a struct tag: the pointee is always decoded, so the
/// result is `Some` (Go `makePtrDecoder`; use a `nil` struct tag to decode empty values to nil).
impl<T: Decodable> Decodable for Option<T> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        T::rlp_decode(buf).map(Some)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("*{}", T::rlp_type_name()))
    }
    fn rlp_nil_kind() -> Kind {
        T::rlp_nil_kind()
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

    // Expected values are Go's DecodeBytes results (rlp/decode_test.go), which report
    // typed errors ("... for uint64") rather than bare sentinels.
    #[test]
    fn decode_vectors() {
        let s = |r: Result<u64>| r.unwrap_err().to_string();
        assert_eq!(decode::<u64>(&h("820400")).unwrap(), 1024);
        assert_eq!(s(decode::<u64>(&h("00"))), "rlp: non-canonical integer (leading zero bytes) for uint64");
        assert_eq!(s(decode::<u64>(&h("820004"))), "rlp: non-canonical integer (leading zero bytes) for uint64");
        assert_eq!(s(decode::<u64>(&h("8105"))), "rlp: non-canonical size information for uint64");
        assert_eq!(s(decode::<u64>(&h("c0"))), "rlp: expected input string or byte for uint64");
        assert_eq!(decode::<u8>(&h("820400")).unwrap_err().to_string(), "rlp: input string too long for uint8");
        assert_eq!(decode::<Vec<u8>>(&h("b800")).unwrap_err().to_string(), "rlp: non-canonical size information for []uint8");
        assert_eq!(decode::<Vec<u8>>(&h("8401")), Err(Error::ValueTooLarge));
        assert_eq!(decode::<u64>(&h("0101")), Err(Error::MoreThanOneValue));
        assert_eq!(decode::<bool>(&h("02")), Err(Error::InvalidBool(2)));
        let v: Vec<u64> = decode_vec(&mut &h("c3010203")[..]).unwrap();
        assert_eq!(v, vec![1, 2, 3]);
        let mut b = &h("c20102")[..];
        let mut l = ListDecoder::new(&mut b).unwrap();
        assert_eq!(l.next::<u8>().unwrap(), 1);
        assert_eq!(l.finish(), Err(Error::ListTooManyElements));
        assert_eq!(decode::<[u8; 2]>(&h("83010203")).unwrap_err().to_string(), "rlp: input string too long for [2]uint8");
    }
}

/// Go `EncryptedPayloadHashes.EncodeRLP`: the members as an RLP list (map iteration order).
impl Encodable for EncryptedPayloadHashes {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            for e in self.iter() {
                e.rlp_append(o);
            }
        });
    }
}

/// Go `EncryptedPayloadHashes.DecodeRLP`: decodes `[]EncryptedPayloadHash` into the set
/// (duplicates collapse).
impl Decodable for EncryptedPayloadHashes {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        // Go's inner `stream.Decode(&[]EncryptedPayloadHash)` appends the target type to errors
        // that already carry a context.
        let v = decode_vec::<EncryptedPayloadHash>(buf).map_err(|mut e| {
            if let Error::Decode(d) = &mut e {
                if !d.ctx.is_empty() {
                    d.ctx.push("([]common.EncryptedPayloadHash)".to_string());
                }
            }
            e
        })?;
        Ok(v.into_iter().collect())
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("common.EncryptedPayloadHashes")
    }
}
