//! The dynamic value type that stands in for Go's reflection based ABI argument values.

use num_bigint::BigInt;
use quorum_common::{Address, Hash};

/// A dynamically typed ABI value. Where Go uses `interface{}` holding `int8`..`int64`,
/// `uint8`..`uint64` or `*big.Int`, `Value::Int`/`Value::Uint` hold the number as a `BigInt`;
/// the size comes from the ABI [`super::Type`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Int(BigInt),
    Uint(BigInt),
    Bool(bool),
    String(String),
    Address(Address),
    Hash(Hash),
    /// `bytes`
    Bytes(Vec<u8>),
    /// `bytesN`
    FixedBytes(Vec<u8>),
    /// `function`: 20 byte address followed by the 4 byte selector
    Function([u8; 24]),
    /// `T[]`
    Slice(Vec<Value>),
    /// `T[k]`
    Array(Vec<Value>),
    /// `(T1,...,Tk)`: the elements in declaration order
    Tuple(Vec<Value>),
}

impl Value {
    pub fn int(v: i64) -> Value {
        Value::Int(BigInt::from(v))
    }

    pub fn uint(v: u64) -> Value {
        Value::Uint(BigInt::from(v))
    }

    /// The Go reflect kind name used by the type check error messages.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Int(_) | Value::Uint(_) => "ptr",
            Value::Bool(_) => "bool",
            Value::String(_) => "string",
            Value::Address(_) | Value::Hash(_) | Value::FixedBytes(_) | Value::Function(_) | Value::Array(_) => "array",
            Value::Bytes(_) | Value::Slice(_) => "slice",
            Value::Tuple(_) => "struct",
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(s.to_string())
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<Address> for Value {
    fn from(a: Address) -> Value {
        Value::Address(a)
    }
}
