//! Go `p2p/dnsdisc/error.go`.

use std::fmt;

/// All error values of the dnsdisc package, including the sentinel `errors.New` values.
/// Equality is structural (Go compares `entryError`/`nameError` values with `==`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    // Entry parse errors.
    UnknownEntry,
    NoPubkey,
    BadPubkey,
    InvalidEnr,
    InvalidChild,
    InvalidSig,
    Syntax,
    // Resolver/sync errors.
    NoRoot,
    NoEntry,
    HashMismatch,
    EnrInLinkTree,
    LinkInEnrTree,
    /// Go `entryError`.
    Entry { typ: String, err: Box<Error> },
    /// Go `nameError`.
    Name { name: String, err: Box<Error> },
    /// `context.Canceled`.
    Canceled,
    /// `context.DeadlineExceeded`.
    DeadlineExceeded,
    /// An error from the resolver or any other `fmt.Errorf`/foreign error, as its text.
    Other(String),
}

impl Error {
    /// Go `entryError{typ, err}`.
    pub fn entry(typ: &str, err: Error) -> Error {
        Error::Entry { typ: typ.to_string(), err: Box::new(err) }
    }

    /// Go `nameError{name, err}`.
    pub fn name(name: &str, err: Error) -> Error {
        Error::Name { name: name.to_string(), err: Box::new(err) }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownEntry => f.write_str("unknown entry type"),
            Error::NoPubkey => f.write_str("missing public key"),
            Error::BadPubkey => f.write_str("invalid public key"),
            Error::InvalidEnr => f.write_str("invalid node record"),
            Error::InvalidChild => f.write_str("invalid child hash"),
            Error::InvalidSig => f.write_str("invalid base64 signature"),
            Error::Syntax => f.write_str("invalid syntax"),
            Error::NoRoot => f.write_str("no valid root found"),
            Error::NoEntry => f.write_str("no valid tree entry found"),
            Error::HashMismatch => f.write_str("hash mismatch"),
            Error::EnrInLinkTree => f.write_str("enr entry in link tree"),
            Error::LinkInEnrTree => f.write_str("link entry in ENR tree"),
            // Go `entryError.Error`.
            Error::Entry { typ, err } => write!(f, "invalid {typ} entry: {err}"),
            // Go `nameError.Error`.
            Error::Name { name, err } => match &**err {
                Error::Entry { typ, err } => write!(f, "invalid {typ} entry at {name}: {err}"),
                other => write!(f, "{name}: {other}"),
            },
            Error::Canceled => f.write_str("context canceled"),
            Error::DeadlineExceeded => f.write_str("context deadline exceeded"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}
