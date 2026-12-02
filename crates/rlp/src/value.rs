//! Go `interface{}` decoding (`decodeInterface`) and encoding of `[]interface{}` trees.

use crate::raw::stream_kind;
use crate::{append_bytes, decode_bytes, decode_vec, encode_list, Decodable, Encodable, Kind, Result};
use std::borrow::Cow;

/// A generic RLP value: what Go decodes into an `interface{}` (`[]byte` for strings,
/// `[]interface{}` for lists).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Bytes(Vec<u8>),
    List(Vec<Value>),
}

impl Encodable for Value {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        match self {
            Value::Bytes(b) => append_bytes(out, b),
            Value::List(l) => encode_list(out, |o| {
                for v in l {
                    v.rlp_append(o);
                }
            }),
        }
    }
}

impl Decodable for Value {
    /// Go `decodeInterface`: string errors are returned unwrapped; lists are decoded as
    /// `[]interface {}` with "[i]" element context.
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        let (kind, _, _) = stream_kind(buf)?;
        if kind == Kind::List {
            decode_vec::<Value>(buf).map(Value::List)
        } else {
            decode_bytes(buf).map(|b| Value::Bytes(b.to_vec()))
        }
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Borrowed("interface {}")
    }
}
