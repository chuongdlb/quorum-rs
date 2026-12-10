//! Port of `consensus/errors.go`.
//!
//! Go compares errors by identity (`err == consensus.ErrFutureBlock`, `errors.Is`). The four
//! sentinels are variants (compared by variant); any other error is wrapped as
//! `Other(Arc<dyn Error>)`, which compares by pointer, so a sentinel created once and cloned
//! keeps its identity. [`Error::is`] / [`Error::downcast_ref`] recover the concrete type.

use std::fmt;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Error {
    /// ErrUnknownAncestor is returned when validating a block requires an ancestor that is
    /// unknown.
    UnknownAncestor,
    /// ErrPrunedAncestor is returned when validating a block requires an ancestor that is
    /// known, but the state of which is not available.
    PrunedAncestor,
    /// ErrFutureBlock is returned when a block's timestamp is in the future according to the
    /// current node.
    FutureBlock,
    /// ErrInvalidNumber is returned if a block's number doesn't equal its parent's plus one.
    InvalidNumber,
    /// Any other error (`errors.New`, `fmt.Errorf`, engine specific sentinels).
    Other(Arc<dyn std::error::Error + Send + Sync>),
}

pub const ERR_UNKNOWN_ANCESTOR: Error = Error::UnknownAncestor;
pub const ERR_PRUNED_ANCESTOR: Error = Error::PrunedAncestor;
pub const ERR_FUTURE_BLOCK: Error = Error::FutureBlock;
pub const ERR_INVALID_NUMBER: Error = Error::InvalidNumber;

/// A plain message error (Go `errors.New` / `fmt.Errorf` without a wrapped error).
#[derive(Debug)]
pub struct Message(pub String);

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Message {}

impl Error {
    /// `fmt.Errorf(...)`: a fresh error with its own identity.
    pub fn msg(s: impl Into<String>) -> Error {
        Error::Other(Arc::new(Message(s.into())))
    }

    /// Wraps a concrete error type (engine specific sentinels are usually unit structs).
    pub fn other<E: std::error::Error + Send + Sync + 'static>(e: E) -> Error {
        Error::Other(Arc::new(e))
    }

    /// Whether the error is (a wrapper of) the concrete type `E`.
    pub fn is<E: std::error::Error + 'static>(&self) -> bool {
        self.downcast_ref::<E>().is_some()
    }

    pub fn downcast_ref<E: std::error::Error + 'static>(&self) -> Option<&E> {
        match self {
            Error::Other(e) => {
                let r: &(dyn std::error::Error + 'static) = e.as_ref();
                r.downcast_ref::<E>()
            }
            _ => None,
        }
    }
}

impl PartialEq for Error {
    fn eq(&self, other: &Error) -> bool {
        match (self, other) {
            (Error::UnknownAncestor, Error::UnknownAncestor)
            | (Error::PrunedAncestor, Error::PrunedAncestor)
            | (Error::FutureBlock, Error::FutureBlock)
            | (Error::InvalidNumber, Error::InvalidNumber) => true,
            (Error::Other(a), Error::Other(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownAncestor => f.write_str("unknown ancestor"),
            Error::PrunedAncestor => f.write_str("pruned ancestor"),
            Error::FutureBlock => f.write_str("block in the future"),
            Error::InvalidNumber => f.write_str("invalid block number"),
            Error::Other(e) => fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error::msg(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Error {
        Error::msg(s)
    }
}

/// Declares a sentinel error with Go's `errors.New` identity: every call returns a clone of
/// the same instance, so `==` behaves like Go's `err == errX`.
#[macro_export]
macro_rules! sentinel_error {
    ($(#[$m:meta])* $vis:vis $name:ident, $text:expr) => {
        $(#[$m])*
        $vis fn $name() -> $crate::Error {
            static E: ::std::sync::OnceLock<$crate::Error> = ::std::sync::OnceLock::new();
            E.get_or_init(|| $crate::Error::msg($text)).clone()
        }
    };
}
