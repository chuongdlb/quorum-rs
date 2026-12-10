//! Support code for `quorum-rlp-derive` (not a public API).

pub use std::borrow::Cow;

use crate::{decode_elems, elem_error, raw, Decodable, Error, Kind, ListDecoder, Result};

/// Decodes one struct field with `f` (Go `makeStructDecoder` loop body). `Ok(None)` is
/// Go's `EOL` from the field decoder (the list ended before this field); other errors
/// get ".name" context.
#[inline]
pub fn field<T>(
    l: &mut ListDecoder<'_>,
    name: &str,
    f: impl FnOnce(&mut &[u8]) -> Result<T>,
) -> Result<Option<T>> {
    if l.payload.is_empty() {
        return Ok(None);
    }
    match f(&mut l.payload) {
        Ok(v) => Ok(Some(v)),
        // input was left, so the field's own list ran short: a malformed element, not EOL
        Err(e) => Err(crate::inner_error(e, || "struct field").with_context(|| format!(".{name}"))),
    }
}

/// "rlp: too few elements for S".
#[cold]
pub fn too_few(typ: Cow<'static, str>) -> Error {
    Error::decode_error("too few elements", typ)
}

/// Go `decodeSliceElems` for a `rlp:"tail"` field: all remaining elements.
pub fn tail<T: Decodable>(buf: &mut &[u8]) -> Result<Vec<T>> {
    let mut out = Vec::new();
    decode_elems(buf, &mut out)?;
    Ok(out)
}

/// Go `makeNilPtrDecoder` with an explicit element decoder and Go element type name.
pub fn decode_nil_with<T>(
    buf: &mut &[u8],
    nil_kind: Kind,
    elem_name: impl Fn() -> Cow<'static, str>,
    f: impl FnOnce(&mut &[u8]) -> Result<T>,
) -> Result<Option<T>> {
    let ptr_name = || format!("*{}", elem_name());
    let (kind, tag, size) = raw::stream_kind(buf).map_err(|e| e.wrap_for(ptr_name))?;
    if kind != Kind::Byte && size == 0 {
        if kind != nil_kind {
            return Err(Error::decode_error(
                format!("wrong kind of empty value (got {kind}, want {nil_kind})"),
                ptr_name(),
            ));
        }
        *buf = &buf[tag..];
        return Ok(None);
    }
    f(buf).map(Some)
}

/// `[]T` Go type name.
pub fn slice_name<T: Decodable>() -> Cow<'static, str> {
    Cow::Owned(format!("[]{}", T::rlp_type_name()))
}

/// Struct field of type `Vec<T>` (Go `[]T`): end of list is "too few elements for S".
pub fn field_vec<T: Decodable, S: Decodable>(l: &mut ListDecoder<'_>, name: &str) -> Result<Vec<T>> {
    match l.next_vec::<T>() {
        Ok(v) => Ok(v),
        Err(Error::TooFewElements) => Err(too_few(S::rlp_type_name())),
        Err(e) => Err(e.with_context(|| format!(".{name}"))),
    }
}

/// Struct field with `rlp:"nil"`/`nilString`/`nilList` (Go `makeNilPtrDecoder`).
pub fn field_nil<T: Decodable, S: Decodable>(
    l: &mut ListDecoder<'_>,
    name: &str,
    nil_kind: Kind,
) -> Result<Option<T>> {
    if l.payload.is_empty() {
        return Err(too_few(S::rlp_type_name()));
    }
    crate::decode_nil::<T>(&mut l.payload, nil_kind).map_err(|e| elem_error(e).with_context(|| format!(".{name}")))
}

/// Struct field with `rlp:"tail"`: swallows all remaining elements.
pub fn field_tail<T: Decodable>(l: &mut ListDecoder<'_>, name: &str) -> Result<Vec<T>> {
    tail::<T>(&mut l.payload).map_err(|e| e.with_context(|| format!(".{name}")))
}
