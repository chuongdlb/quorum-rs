//! Helpers that reproduce the parts of Go `encoding/json` struct decoding the chain config
//! relies on: case-insensitive key matching, `null` as a no-op/nil, unknown keys ignored and
//! `*big.Int` as a plain JSON number.

use quorum_common::{Address, Hash, U256};
use serde::de::DeserializeOwned;
use serde::Serializer;
use serde_json::{Map, Value};

pub(crate) type R<T> = Result<T, String>;

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn mismatch(v: &Value, ty: &str, field: &str, gotype: &str) -> String {
    format!("json: cannot unmarshal {} into Go struct field {}.{} of type {}", kind(v), ty, field, gotype)
}

/// A JSON object being decoded into the Go struct `ty`.
pub(crate) struct Obj<'a> {
    m: &'a Map<String, Value>,
    ty: &'static str,
}

impl<'a> Obj<'a> {
    /// `Ok(None)` for JSON `null` (Go leaves the destination untouched).
    pub fn new(v: &'a Value, ty: &'static str) -> R<Option<Obj<'a>>> {
        match v {
            Value::Null => Ok(None),
            Value::Object(m) => Ok(Some(Obj { m, ty })),
            _ => Err(format!("json: cannot unmarshal {} into Go value of type params.{}", kind(v), ty)),
        }
    }

    /// Go key matching: exact match first, otherwise case-insensitive.
    fn raw(&self, name: &str) -> Option<&'a Value> {
        if let Some(v) = self.m.get(name) {
            return Some(v);
        }
        let lname = name.to_lowercase();
        self.m.iter().find(|(k, _)| k.to_lowercase() == lname).map(|(_, v)| v)
    }

    /// Whether the key is present at all (even with a `null` value).
    pub fn has(&self, name: &str) -> bool {
        self.raw(name).is_some()
    }

    /// The value for `name`, treating a missing key and `null` alike.
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        match self.raw(name) {
            None | Some(Value::Null) => None,
            Some(v) => Some(v),
        }
    }

    pub fn big(&self, name: &str) -> R<Option<U256>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => big(v).map(Some).ok_or_else(|| mismatch(v, self.ty, name, "big.Int")),
        }
    }

    pub fn u64(&self, name: &str) -> R<u64> {
        match self.get(name) {
            None => Ok(0),
            Some(v) => v.as_u64().ok_or_else(|| mismatch(v, self.ty, name, "uint64")),
        }
    }

    pub fn opt_u64(&self, name: &str) -> R<Option<u64>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| mismatch(v, self.ty, name, "uint64")),
        }
    }

    pub fn bool(&self, name: &str) -> R<bool> {
        match self.get(name) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(v) => Err(mismatch(v, self.ty, name, "bool")),
        }
    }

    pub fn opt_bool(&self, name: &str) -> R<Option<bool>> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(v) => Err(mismatch(v, self.ty, name, "bool")),
        }
    }

    pub fn string(&self, name: &str) -> R<String> {
        match self.get(name) {
            None => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(v) => Err(mismatch(v, self.ty, name, "string")),
        }
    }

    pub fn opt_string(&self, name: &str) -> R<Option<String>> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(v) => Err(mismatch(v, self.ty, name, "string")),
        }
    }

    /// A type with a Go `UnmarshalJSON`/`UnmarshalText` that we model with serde
    /// (`Hash`, `Address`, `HexOrDecimal256`).
    pub fn parsed<T: DeserializeOwned>(&self, name: &str) -> R<Option<T>> {
        match self.get(name) {
            None => Ok(None),
            Some(v) => serde_json::from_value(v.clone())
                .map(Some)
                .map_err(|e| format!("json: cannot unmarshal {} into Go struct field {}.{}: {}", kind(v), self.ty, name, e)),
        }
    }

    pub fn hash(&self, name: &str) -> R<Hash> {
        Ok(self.parsed(name)?.unwrap_or_default())
    }

    pub fn address(&self, name: &str) -> R<Address> {
        Ok(self.parsed(name)?.unwrap_or_default())
    }

    /// A Go slice of addresses: `null`/missing is `nil`, `[]` is an empty non-nil slice.
    pub fn address_list(&self, name: &str) -> R<Option<Vec<Address>>> {
        self.parsed(name)
    }

    /// A slice decoded element by element with `f`; `null`/missing yields an empty vector.
    pub fn list<T>(&self, name: &str, f: impl Fn(&Value) -> R<T>) -> R<Vec<T>> {
        match self.get(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(a)) => a.iter().map(f).collect(),
            Some(v) => Err(mismatch(v, self.ty, name, "slice")),
        }
    }
}

/// `*big.Int` from a JSON number (Go also accepts any integer literal; values above 2^64 are
/// not representable through `serde_json::Value` without `arbitrary_precision`).
pub(crate) fn big(v: &Value) -> Option<U256> {
    v.as_u64().map(U256::from)
}

/// Serialise a `*big.Int` as a JSON number.
pub(crate) fn ser_big<S: Serializer>(v: &U256, s: S) -> Result<S::Ok, S::Error> {
    let x: u128 = (*v).try_into().map_err(|_| serde::ser::Error::custom("big.Int does not fit in 128 bits"))?;
    s.serialize_u128(x)
}

pub(crate) fn ser_opt_big<S: Serializer>(v: &Option<U256>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        None => s.serialize_none(),
        Some(v) => ser_big(v, s),
    }
}

pub(crate) fn is_none<T>(v: &Option<T>) -> bool {
    v.is_none()
}
pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}
pub(crate) fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
pub(crate) fn is_empty_slice<T>(v: &[T]) -> bool {
    v.is_empty()
}
pub(crate) fn is_empty_str(v: &str) -> bool {
    v.is_empty()
}
