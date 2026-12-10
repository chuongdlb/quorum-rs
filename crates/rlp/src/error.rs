//! Error values of go-ethereum `rlp` (rlp/decode.go, rlp/encode.go).
//!
//! Go has two error layers and both are reproduced here:
//! - *stream sentinels* (`ErrExpectedList`, `ErrCanonSize`, `EOL`, ...) returned by
//!   `Split*`, the list iterator and the `Stream` methods; they are the unit variants of
//!   [`Error`] and their `Display` is the Go sentinel text;
//! - *typed decode errors* (Go `decodeError`): "rlp: <msg> for <GoType>, decoding into
//!   (Root).Field[i]", produced by [`Decodable`](crate::Decodable) impls via
//!   [`Error::wrap_for`] (Go `wrapStreamError`) and [`Error::with_context`]
//!   (Go `addErrorContext`). They are carried by [`Error::Decode`].

use std::borrow::Cow;
use std::fmt;

/// Go `*decodeError`: `rlp: {msg} for {typ}{ctx}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// Message without the `rlp: ` prefix, e.g. `"input string too long"`.
    pub msg: Cow<'static, str>,
    /// Go `reflect.Type` string of the decode target, e.g. `"uint32"`, `"[]uint8"`.
    pub typ: Cow<'static, str>,
    /// Context stack, innermost first (Go appends; printing walks it backwards).
    pub ctx: Vec<String>,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rlp: {} for {}", self.msg, self.typ)?;
        if !self.ctx.is_empty() {
            f.write_str(", decoding into ")?;
            for c in self.ctx.iter().rev() {
                f.write_str(c)?;
            }
        }
        Ok(())
    }
}

/// Decoding/encoding errors. `Display` of every variant equals the Go error string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Go `ErrExpectedList`.
    #[error("rlp: expected List")]
    ExpectedList,
    /// Go `ErrExpectedString`.
    #[error("rlp: expected String or Byte")]
    ExpectedString,
    /// Go `ErrCanonInt`.
    #[error("rlp: non-canonical integer format")]
    CanonInt,
    /// Go `ErrCanonSize`.
    #[error("rlp: non-canonical size information")]
    CanonSize,
    /// Go `ErrElemTooLarge`.
    #[error("rlp: element is larger than containing list")]
    ElemTooLarge,
    /// Go `ErrValueTooLarge`.
    #[error("rlp: value size exceeds available input length")]
    ValueTooLarge,
    /// Go `ErrMoreThanOneValue`.
    #[error("rlp: input contains more than one value")]
    MoreThanOneValue,
    /// Go `errNotAtEOL` (a list was closed before all of its elements were read).
    /// Typed decoders report it as "input list has too many elements for T".
    #[error("rlp: call of ListEnd not positioned at EOL")]
    ListTooManyElements,
    /// Go `EOL`: the end of the current list was reached. Struct decoders report it as
    /// "too few elements for T".
    #[error("rlp: end of list")]
    TooFewElements,
    /// Byte-array length mismatch without type context (kept for API compatibility;
    /// typed decoding reports "input string too long for [N]uint8").
    #[error("rlp: input string too long")]
    StringTooLong,
    /// See [`Error::StringTooLong`].
    #[error("rlp: input string too short")]
    StringTooShort,
    /// Go `errUintOverflow`; the field is the bit size of the target.
    #[error("rlp: uint overflow")]
    UintOverflow(u32),
    /// Go `fmt.Errorf("rlp: invalid boolean value: %d")`.
    #[error("rlp: invalid boolean value: {0}")]
    InvalidBool(u64),
    /// Go `io.ErrUnexpectedEOF`.
    #[error("unexpected EOF")]
    UnexpectedEof,
    /// Go `io.EOF`.
    #[error("EOF")]
    Eof,
    /// Free-form error (Go `errors.New` in custom decoders).
    #[error("{0}")]
    Custom(String),
    /// Go `errNotInList`.
    #[error("rlp: call of ListEnd outside of any list")]
    NotInList,
    /// Go `writeBigInt` error for negative numbers.
    #[error("rlp: cannot encode negative *big.Int")]
    NegativeBigInt,
    /// Go `*decodeError`.
    #[error("{0}")]
    Decode(Box<DecodeError>),
    /// An I/O error from the reader behind a [`Stream`](crate::Stream).
    #[error("{1}")]
    Io(std::io::ErrorKind, String),
}

/// Go `rlp.EOL`.
pub const EOL: Error = Error::TooFewElements;

impl Error {
    /// Builds a Go `decodeError{msg, typ}`.
    pub fn decode_error(msg: impl Into<Cow<'static, str>>, typ: impl Into<Cow<'static, str>>) -> Error {
        Error::Decode(Box::new(DecodeError { msg: msg.into(), typ: typ.into(), ctx: Vec::new() }))
    }

    /// Go `wrapStreamError(err, typ)`: turns stream sentinels into a typed decode error;
    /// all other errors are returned unchanged. `typ` is only evaluated when wrapping.
    pub fn wrap_for<S: Into<Cow<'static, str>>>(self, typ: impl FnOnce() -> S) -> Error {
        let msg = match self {
            Error::CanonInt => "non-canonical integer (leading zero bytes)",
            Error::CanonSize => "non-canonical size information",
            Error::ExpectedList => "expected input list",
            Error::ExpectedString => "expected input string or byte",
            Error::UintOverflow(_) => "input string too long",
            Error::ListTooManyElements => "input list has too many elements",
            other => return other,
        };
        Error::decode_error(msg, typ())
    }

    /// Go `addErrorContext(err, ctx)`: appends `ctx` to typed decode errors only.
    pub fn with_context<S: Into<String>>(mut self, ctx: impl FnOnce() -> S) -> Error {
        if let Error::Decode(d) = &mut self {
            d.ctx.push(ctx().into());
        }
        self
    }

    /// The typed decode error, if this is one.
    pub fn as_decode_error(&self) -> Option<&DecodeError> {
        match self {
            Error::Decode(d) => Some(d),
            _ => None,
        }
    }

    pub(crate) fn from_io(e: std::io::Error) -> Error {
        match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::UnexpectedEof,
            k => Error::Io(k, e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
