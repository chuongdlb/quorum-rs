//! Helpers reproducing Go `encoding/json` + `common/hexutil` behaviour for the gencodec-style
//! `MarshalJSON`/`UnmarshalJSON` of the consensus types (exact error texts, case-insensitive
//! key matching, `null` as absent, required-field checks).

use quorum_common::{hexutil, Address, Hash, U256};
use serde::Serializer;
use serde_json::{Map, Value};

pub type R<T> = Result<T, String>;

pub fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `json: cannot unmarshal <what> into Go struct field <ty>.<field> of type <gotype>`.
pub fn type_error(what: &str, ty: &str, field: &str, gotype: &str) -> String {
    format!("json: cannot unmarshal {what} into Go struct field {ty}.{field} of type {gotype}")
}

pub fn value_type_error(what: &str, gotype: &str) -> String {
    format!("json: cannot unmarshal {what} into Go value of type {gotype}")
}

/// A JSON object being decoded into the (gencodec local) struct `ty`.
pub struct Obj<'a> {
    m: &'a Map<String, Value>,
    pub ty: &'static str,
}

impl<'a> Obj<'a> {
    pub fn new(v: &'a Value, ty: &'static str) -> R<Obj<'a>> {
        match v {
            Value::Object(m) => Ok(Obj { m, ty }),
            _ => Err(value_type_error(kind(v), &format!("types.{ty}"))),
        }
    }

    /// Go key matching: exact match first, otherwise case-insensitive.
    fn raw(&self, name: &str) -> Option<&'a Value> {
        if let Some(v) = self.m.get(name) {
            return Some(v);
        }
        let l = name.to_lowercase();
        self.m.iter().find(|(k, _)| k.to_lowercase() == l).map(|(_, v)| v)
    }

    /// The value for `name`; a missing key and `null` are both "absent" (nil pointer).
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        match self.raw(name) {
            None | Some(Value::Null) => None,
            Some(v) => Some(v),
        }
    }

    pub fn missing(&self, name: &str) -> String {
        format!("missing required field '{}' for {}", name, self.ty)
    }

    fn wrap<T>(&self, name: &str, gotype: &str, r: Result<T, hexutil::Error>) -> R<T> {
        r.map_err(|e| type_error(&e.to_string(), self.ty, name, gotype))
    }

    fn string(&self, name: &str, gotype: &str, v: &'a Value) -> R<&'a str> {
        match v {
            Value::String(s) => Ok(s),
            _ => Err(type_error("non-string", self.ty, name, gotype)),
        }
    }

    pub fn hex_bytes(&self, name: &str) -> R<Option<Vec<u8>>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => {
                let s = self.string(name, "hexutil.Bytes", v)?;
                self.wrap(name, "hexutil.Bytes", decode_hex_text(s)).map(Some)
            }
        }
    }

    pub fn hex_u64(&self, name: &str, gotype: &str) -> R<Option<u64>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => {
                let s = self.string(name, gotype, v)?;
                self.wrap(name, gotype, hexutil::decode_u64(s)).map(Some)
            }
        }
    }

    pub fn hex_big(&self, name: &str) -> R<Option<U256>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => {
                let s = self.string(name, "*hexutil.Big", v)?;
                self.wrap(name, "*hexutil.Big", hexutil::decode_u256(s)).map(Some)
            }
        }
    }

    pub fn fixed<const N: usize>(&self, name: &str, gotype: &str) -> R<Option<[u8; N]>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => {
                let s = self.string(name, gotype, v)?;
                match unmarshal_fixed_text(gotype, s, N) {
                    Ok(b) => {
                        let mut out = [0u8; N];
                        out.copy_from_slice(&b);
                        Ok(Some(out))
                    }
                    Err(FixedErr::Plain(m)) => Err(m),
                    Err(FixedErr::Dec(e)) => Err(type_error(&e.to_string(), self.ty, name, gotype)),
                }
            }
        }
    }

    pub fn hash(&self, name: &str) -> R<Option<Hash>> {
        Ok(self.fixed::<32>(name, "common.Hash")?.map(Hash))
    }

    pub fn address(&self, name: &str) -> R<Option<Address>> {
        Ok(self.fixed::<20>(name, "common.Address")?.map(Address))
    }

    pub fn bool(&self, name: &str) -> R<Option<bool>> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(v) => Err(type_error(kind(v), self.ty, name, "bool")),
        }
    }

    pub fn string_value(&self, name: &str) -> R<Option<String>> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(v) => Err(type_error(kind(v), self.ty, name, "string")),
        }
    }

    /// A slice: `Ok(None)` when absent/null (nil slice), else the array elements.
    pub fn array(&self, name: &str, gotype: &str) -> R<Option<&'a Vec<Value>>> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Array(a)) => Ok(Some(a)),
            Some(v) => Err(type_error(kind(v), self.ty, name, gotype)),
        }
    }

    /// A slice of hashes, decoded element by element.
    pub fn hash_list(&self, name: &str) -> R<Option<Vec<Hash>>> {
        match self.array(name, "[]common.Hash")? {
            None => Ok(None),
            Some(a) => {
                let mut out = Vec::with_capacity(a.len());
                for v in a {
                    out.push(Hash(decode_fixed_value::<32>(v, "common.Hash", self.ty, name)?));
                }
                Ok(Some(out))
            }
        }
    }
}

/// Decodes an element of a slice of fixed-size byte arrays (error context: the slice field).
pub fn decode_fixed_value<const N: usize>(v: &Value, gotype: &str, ty: &str, field: &str) -> R<[u8; N]> {
    let Value::String(s) = v else {
        return Err(type_error("non-string", ty, field, gotype));
    };
    match unmarshal_fixed_text(gotype, s, N) {
        Ok(b) => {
            let mut out = [0u8; N];
            out.copy_from_slice(&b);
            Ok(out)
        }
        Err(FixedErr::Plain(m)) => Err(m),
        Err(FixedErr::Dec(e)) => Err(type_error(&e.to_string(), ty, field, gotype)),
    }
}

pub enum FixedErr {
    /// An error returned as is (not a `json.UnmarshalTypeError`).
    Plain(String),
    /// A hexutil sentinel error, which Go wraps into an `UnmarshalTypeError`.
    Dec(hexutil::Error),
}

/// Go `hexutil.UnmarshalFixedText` (prefix required; the empty string yields a length error).
pub fn unmarshal_fixed_text(typname: &str, s: &str, out_len: usize) -> Result<Vec<u8>, FixedErr> {
    let raw = check_text(s, true).map_err(FixedErr::Dec)?;
    if raw.len() / 2 != out_len {
        return Err(FixedErr::Plain(format!("hex string has length {}, want {} for {}", raw.len(), out_len * 2, typname)));
    }
    hex::decode(raw).map_err(|_| FixedErr::Dec(hexutil::Error::Syntax))
}

/// Go `hexutil.checkText`.
fn check_text(s: &str, want_prefix: bool) -> Result<&str, hexutil::Error> {
    if s.is_empty() {
        return Ok(s);
    }
    let b = s.as_bytes();
    let body = if b.len() >= 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'X') {
        &s[2..]
    } else if want_prefix {
        return Err(hexutil::Error::MissingPrefix);
    } else {
        s
    };
    if body.len() % 2 != 0 {
        return Err(hexutil::Error::OddLength);
    }
    Ok(body)
}

/// Go `hexutil.Bytes.UnmarshalText` (the empty string is allowed).
pub fn decode_hex_text(s: &str) -> Result<Vec<u8>, hexutil::Error> {
    let raw = check_text(s, true)?;
    hex::decode(raw).map_err(|_| hexutil::Error::Syntax)
}

// --------------------------------------------------------------------------- serialisation

pub fn ser_hex_bytes<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hexutil::encode(v))
}

pub fn ser_hex_u64<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hexutil::encode_u64(*v))
}

pub fn ser_hex_big<S: Serializer>(v: &U256, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hexutil::encode_u256(v))
}

pub fn is_none<T>(v: &Option<T>) -> bool {
    v.is_none()
}
