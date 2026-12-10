//! The dynamic context value model. Go passes `interface{}` values to the logger and the
//! formatters switch on their dynamic type (`formatLogfmtValue`, `formatShared`,
//! `formatJSONValue`); [`Value`] carries exactly the distinctions those switches make.

use crate::time::Time;
use crate::Lvl;
use std::sync::Arc;

/// A deferred value (Go `log.Lazy`): evaluated by the `LazyHandler` just before formatting.
pub type LazyFn = Arc<dyn Fn() -> Value + Send + Sync>;

#[derive(Clone)]
pub enum Value {
    /// Go `nil`.
    Nil,
    Bool(bool),
    /// Go `int8`, `uint8`, `int16`, `uint16`: printed without thousands separators.
    Small(i64),
    /// Go `int`, `int32`, `int64`: thousands separators from 100,000.
    Int(i64),
    /// Go `uint`, `uint32`, `uint64`.
    Uint(u64),
    F32(f32),
    F64(f64),
    /// Go `string`.
    Str(String),
    Time(Time),
    /// A `*big.Int` in decimal.
    BigInt(String),
    /// A Go `error` (its `Error()` text).
    Error(String),
    /// A `fmt.Stringer` (its `String()` text).
    Stringer(String),
    /// A `TerminalStringer` that is also a `Stringer`: the short text is used by the terminal
    /// formats, the full text everywhere else.
    Terminal { short: String, full: String },
    /// A value that is neither error nor Stringer: its `%+v` rendering (Go's `fmt.Sprintf("%+v")`).
    Plain(String),
    /// A `log.Lvl` (a Stringer).
    Lvl(Lvl),
    /// A `log.Lazy`.
    Lazy(LazyFn),
    /// The result of a `Lazy` returning several values (Go `[]interface{}`), printed `[a b]`.
    List(Vec<Value>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Nil, Nil) => true,
            (Bool(a), Bool(b)) => a == b,
            (Small(a), Small(b)) | (Int(a), Int(b)) => a == b,
            (Uint(a), Uint(b)) => a == b,
            (F32(a), F32(b)) => a == b,
            (F64(a), F64(b)) => a == b,
            (Str(a), Str(b)) | (BigInt(a), BigInt(b)) | (Error(a), Error(b)) | (Stringer(a), Stringer(b)) | (Plain(a), Plain(b)) => a == b,
            (Time(a), Time(b)) => a == b,
            (Terminal { full: a, short: s }, Terminal { full: b, short: t }) => a == b && s == t,
            (Lvl(a), Lvl(b)) => a == b,
            (List(a), List(b)) => a == b,
            (Lazy(a), Lazy(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::format::format_logfmt_value(self, false))
    }
}

impl Value {
    pub fn lazy<F: Fn() -> Value + Send + Sync + 'static>(f: F) -> Value {
        Value::Lazy(Arc::new(f))
    }

    pub fn error<E: std::fmt::Display + ?Sized>(e: &E) -> Value {
        Value::Error(e.to_string())
    }

    pub fn stringer<E: std::fmt::Display + ?Sized>(e: &E) -> Value {
        Value::Stringer(e.to_string())
    }

    pub fn plain<E: std::fmt::Debug + ?Sized>(e: &E) -> Value {
        Value::Plain(format!("{e:?}"))
    }

    /// The Go `string` type of a key, if the value is one.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Conversion of Rust values to the Go dynamic type they stand for.
pub trait ToLogValue {
    fn to_log_value(&self) -> Value;
}

macro_rules! impl_val {
    ($variant:ident, $conv:ty, $($t:ty),*) => {
        $(impl ToLogValue for $t {
            fn to_log_value(&self) -> Value {
                Value::$variant(*self as $conv)
            }
        })*
    };
}
impl_val!(Small, i64, i8, u8, i16, u16);
impl_val!(Int, i64, i32, i64, isize);
impl_val!(Uint, u64, u32, u64, usize);

impl ToLogValue for bool {
    fn to_log_value(&self) -> Value {
        Value::Bool(*self)
    }
}
impl ToLogValue for f32 {
    fn to_log_value(&self) -> Value {
        Value::F32(*self)
    }
}
impl ToLogValue for f64 {
    fn to_log_value(&self) -> Value {
        Value::F64(*self)
    }
}
impl ToLogValue for str {
    fn to_log_value(&self) -> Value {
        Value::Str(self.to_string())
    }
}
impl ToLogValue for String {
    fn to_log_value(&self) -> Value {
        Value::Str(self.clone())
    }
}
impl ToLogValue for Value {
    fn to_log_value(&self) -> Value {
        self.clone()
    }
}
impl ToLogValue for Time {
    fn to_log_value(&self) -> Value {
        Value::Time(*self)
    }
}
impl ToLogValue for Lvl {
    fn to_log_value(&self) -> Value {
        Value::Lvl(*self)
    }
}
impl<T: ToLogValue + ?Sized> ToLogValue for &T {
    fn to_log_value(&self) -> Value {
        (**self).to_log_value()
    }
}
impl<T: ToLogValue + ?Sized> ToLogValue for Box<T> {
    fn to_log_value(&self) -> Value {
        (**self).to_log_value()
    }
}
impl<T: ToLogValue + ?Sized> ToLogValue for Arc<T> {
    fn to_log_value(&self) -> Value {
        (**self).to_log_value()
    }
}
/// `None` is Go's `nil`.
impl<T: ToLogValue> ToLogValue for Option<T> {
    fn to_log_value(&self) -> Value {
        match self {
            Some(v) => v.to_log_value(),
            None => Value::Nil,
        }
    }
}
/// Go formats `time.Duration` through its `String` method.
impl ToLogValue for std::time::Duration {
    fn to_log_value(&self) -> Value {
        Value::Stringer(crate::format::go_duration_string(self.as_nanos().min(i64::MAX as u128) as i64))
    }
}
