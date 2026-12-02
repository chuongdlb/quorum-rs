//! Typed decoding of positional arguments with the error texts of Go's `encoding/json`.
//!
//! A callback's parameter types implement [`RpcArg`]. `decode` receives one syntactically
//! valid JSON value and returns the decoded value or the text of the Go error that
//! `json.Decoder.Decode` would have reported (`json: cannot unmarshal string into Go value
//! of type int`, ...). `Option<T>` plays the role of Go pointer types: it may be omitted at
//! the end of the argument list and decodes `null` to `None`.

use crate::json::{array_elements, kind_name, object_members, skip_ws, unquote, ArgSpec};
use quorum_common::hexutil;
use quorum_common::{Address, Hash};
use serde_json::Value;
use std::any::Any;
use std::collections::BTreeMap;

pub trait RpcArg: Sized + Send + 'static {
    /// Decode one JSON value.
    fn decode(raw: &[u8]) -> Result<Self, String>;
    /// The Go type name used in error messages (`int`, `[]string`, `common.Address`, ...).
    fn go_type() -> String;
    /// The value for an omitted trailing argument; `Some` only for pointer-like types.
    fn missing() -> Option<Self> {
        None
    }
}

/// The [`ArgSpec`] of a parameter type.
pub fn arg_spec<T: RpcArg>() -> ArgSpec {
    ArgSpec {
        decode: |raw| T::decode(raw).map(|v| Box::new(v) as Box<dyn Any + Send>),
        missing: if T::missing().is_some() {
            Some(|| Box::new(T::missing().expect("missing() is Some for optional types")) as Box<dyn Any + Send>)
        } else {
            None
        },
    }
}

/// `json: cannot unmarshal <kind> into Go value of type <T>`.
pub fn type_error(kind: &str, go_type: &str) -> String {
    format!("json: cannot unmarshal {} into Go value of type {}", kind, go_type)
}

fn first(raw: &[u8]) -> u8 {
    raw.get(skip_ws(raw, 0)).copied().unwrap_or(b'n')
}

fn text(raw: &[u8]) -> &str {
    std::str::from_utf8(raw).unwrap_or("").trim()
}

impl RpcArg for String {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        match first(raw) {
            b'n' => Ok(String::new()),
            b'"' => Ok(unquote(raw)),
            c => Err(type_error(kind_name(c), "string")),
        }
    }
    fn go_type() -> String {
        "string".into()
    }
}

impl RpcArg for bool {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        match first(raw) {
            b'n' => Ok(false),
            b't' => Ok(true),
            b'f' => Ok(false),
            c => Err(type_error(kind_name(c), "bool")),
        }
    }
    fn go_type() -> String {
        "bool".into()
    }
}

macro_rules! int_arg {
    ($t:ty, $go:expr, $wide:ty) => {
        impl RpcArg for $t {
            fn decode(raw: &[u8]) -> Result<Self, String> {
                match first(raw) {
                    b'n' => Ok(0),
                    b'"' | b't' | b'f' | b'[' | b'{' => Err(type_error(kind_name(first(raw)), $go)),
                    _ => {
                        let s = text(raw);
                        s.parse::<$wide>()
                            .ok()
                            .and_then(|v| <$t>::try_from(v).ok())
                            .ok_or_else(|| type_error(&format!("number {}", s), $go))
                    }
                }
            }
            fn go_type() -> String {
                $go.into()
            }
        }
    };
}

int_arg!(i8, "int8", i64);
int_arg!(i16, "int16", i64);
int_arg!(i32, "int32", i64);
int_arg!(i64, "int64", i64);
int_arg!(isize, "int", i64);
int_arg!(u8, "uint8", u64);
int_arg!(u16, "uint16", u64);
int_arg!(u32, "uint32", u64);
int_arg!(u64, "uint64", u64);
int_arg!(usize, "uint", u64);

macro_rules! float_arg {
    ($t:ty, $go:expr) => {
        impl RpcArg for $t {
            fn decode(raw: &[u8]) -> Result<Self, String> {
                match first(raw) {
                    b'n' => Ok(0.0),
                    b'"' | b't' | b'f' | b'[' | b'{' => Err(type_error(kind_name(first(raw)), $go)),
                    _ => {
                        let s = text(raw);
                        match s.parse::<$t>() {
                            Ok(v) if v.is_finite() => Ok(v),
                            _ => Err(type_error(&format!("number {}", s), $go)),
                        }
                    }
                }
            }
            fn go_type() -> String {
                $go.into()
            }
        }
    };
}

float_arg!(f64, "float64");
float_arg!(f32, "float32");

/// Go `interface{}`.
impl RpcArg for Value {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(raw).map_err(|e| e.to_string())
    }
    fn go_type() -> String {
        "interface {}".into()
    }
}

impl<T: RpcArg> RpcArg for Option<T> {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        if first(raw) == b'n' {
            return Ok(None);
        }
        T::decode(raw).map(Some)
    }
    fn go_type() -> String {
        format!("*{}", T::go_type())
    }
    fn missing() -> Option<Self> {
        Some(None)
    }
}

impl<T: RpcArg> RpcArg for Vec<T> {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        match first(raw) {
            b'n' => Ok(Vec::new()),
            b'[' => array_elements(raw).into_iter().map(T::decode).collect(),
            c => Err(type_error(kind_name(c), &Self::go_type())),
        }
    }
    fn go_type() -> String {
        format!("[]{}", T::go_type())
    }
}

impl<T: RpcArg> RpcArg for BTreeMap<String, T> {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        match first(raw) {
            b'n' => Ok(BTreeMap::new()),
            b'{' => {
                let mut m = BTreeMap::new();
                for (k, v) in object_members(raw) {
                    m.insert(unquote(k), T::decode(v)?);
                }
                Ok(m)
            }
            c => Err(type_error(kind_name(c), &Self::go_type())),
        }
    }
    fn go_type() -> String {
        format!("map[string]{}", T::go_type())
    }
}

/// Implements `RpcArg` for a type with a Go `UnmarshalJSON`-style function that receives the
/// raw JSON text (including `null`).
#[macro_export]
macro_rules! rpc_arg_unmarshaler {
    ($t:ty, $go:expr, $f:expr) => {
        impl $crate::args::RpcArg for $t {
            fn decode(raw: &[u8]) -> Result<Self, String> {
                let f: fn(&[u8]) -> Result<$t, String> = $f;
                f(raw)
            }
            fn go_type() -> String {
                $go.into()
            }
        }
    };
}

/// Implements `RpcArg` for a serde type standing in for a Go struct. `null` decodes to
/// `Default::default()` (Go leaves the zero value). Error texts for mismatching top-level
/// kinds are Go's; deeper (field level) mismatches carry serde's description.
#[macro_export]
macro_rules! rpc_arg_serde {
    ($t:ty, $go:expr) => {
        impl $crate::args::RpcArg for $t {
            fn decode(raw: &[u8]) -> Result<Self, String> {
                $crate::args::decode_serde::<$t>(raw, $go)
            }
            fn go_type() -> String {
                $go.into()
            }
        }
    };
}

/// Helper behind [`rpc_arg_serde!`].
pub fn decode_serde<T: serde::de::DeserializeOwned + Default>(raw: &[u8], go_type: &str) -> Result<T, String> {
    let c = first(raw);
    if c == b'n' {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(raw).map_err(|e| {
        if matches!(c, b'{') {
            format!("{} ({})", type_error("object", go_type), e)
        } else {
            type_error(kind_name(c), go_type)
        }
    })
}

rpc_arg_unmarshaler!(Address, "common.Address", |raw| Address::unmarshal_json(raw).map_err(|e| e.to_string()));
rpc_arg_unmarshaler!(Hash, "common.Hash", |raw| Hash::unmarshal_json(raw).map_err(|e| e.to_string()));
rpc_arg_unmarshaler!(quorum_common::Bytes, "hexutil.Bytes", |raw| quorum_common::Bytes::unmarshal_json(raw).map_err(|e| e.to_string()));
rpc_arg_unmarshaler!(hexutil::Big, "hexutil.Big", |raw| hexutil::Big::unmarshal_json(raw).map_err(|e| e.to_string()));
rpc_arg_unmarshaler!(hexutil::Uint64, "hexutil.Uint64", |raw| hexutil::Uint64::unmarshal_json(raw).map_err(|e| e.to_string()));
rpc_arg_unmarshaler!(hexutil::Uint, "hexutil.Uint", |raw| hexutil::Uint::unmarshal_json(raw).map_err(|e| e.to_string()));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_errors_match_go() {
        assert_eq!(i64::decode(b"12"), Ok(12));
        assert_eq!(i64::decode(b"null"), Ok(0));
        assert_eq!(i64::decode(b"\"x\""), Err("json: cannot unmarshal string into Go value of type int64".into()));
        assert_eq!(isize::decode(b"1.5"), Err("json: cannot unmarshal number 1.5 into Go value of type int".into()));
        assert_eq!(i8::decode(b"300"), Err("json: cannot unmarshal number 300 into Go value of type int8".into()));
        assert_eq!(u64::decode(b"-1"), Err("json: cannot unmarshal number -1 into Go value of type uint64".into()));
        assert_eq!(String::decode(b"5"), Err("json: cannot unmarshal number into Go value of type string".into()));
        assert_eq!(String::decode(b"[1]"), Err("json: cannot unmarshal array into Go value of type string".into()));
        assert_eq!(bool::decode(b"{}"), Err("json: cannot unmarshal object into Go value of type bool".into()));
        assert_eq!(Vec::<String>::decode(b"{}"), Err("json: cannot unmarshal object into Go value of type []string".into()));
        assert_eq!(Vec::<i64>::decode(b"[1,2]"), Ok(vec![1, 2]));
        assert_eq!(Vec::<i64>::decode(b"[1,\"a\"]"), Err("json: cannot unmarshal string into Go value of type int64".into()));
        assert_eq!(Option::<i64>::decode(b"null"), Ok(None));
        assert_eq!(Option::<i64>::decode(b"3"), Ok(Some(3)));
        assert_eq!(f64::decode(b"1e999"), Err("json: cannot unmarshal number 1e999 into Go value of type float64".into()));
    }

    #[test]
    fn unmarshaler_types() {
        let a = Address::decode(b"\"0x0000000000000000000000000000000000000001\"").unwrap();
        assert_eq!(a.0[19], 1);
        assert_eq!(
            Address::decode(b"\"0x01\"").unwrap_err(),
            "hex string has length 2, want 40 for common.Address"
        );
        assert_eq!(
            Address::decode(b"null").unwrap_err(),
            "json: cannot unmarshal non-string into Go value of type common.Address"
        );
        assert_eq!(
            hexutil::Uint64::decode(b"\"12\"").unwrap_err(),
            "json: cannot unmarshal hex string without 0x prefix into Go value of type hexutil.Uint64"
        );
    }

    #[test]
    fn spec_for_optional() {
        let s = arg_spec::<Option<String>>();
        assert!(s.is_optional());
        let v = (s.missing.unwrap())();
        assert_eq!(*v.downcast::<Option<String>>().unwrap(), None);
        assert!(!arg_spec::<String>().is_optional());
    }
}
