use std::fmt;

/// Errors surfaced by the database layer. The display text of every variant matches
/// the Go error string of the corresponding implementation.
#[derive(Debug)]
pub enum Error {
    /// Key not found. The payload is the Go error text of the backing store
    /// (`"not found"` for memorydb, `"leveldb: not found"` for goleveldb).
    NotFound(&'static str),
    /// Database used after close. The payload is the Go error text.
    Closed(&'static str),
    /// A fixed Go error value (`errOutOfBounds`, `errNotSupported`, ...) identified by its text.
    Static(&'static str),
    /// Any other error, carrying the Go-compatible message.
    Other(String),
    /// I/O failure.
    Io(std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn other(msg: impl Into<String>) -> Error {
        Error::Other(msg.into())
    }

    /// True if this is the fixed Go error value with the given text.
    pub fn is_static(&self, text: &str) -> bool {
        matches!(self, Error::Static(s) if *s == text)
    }

    /// True for the "key not found" family of errors.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::NotFound(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(s) | Error::Closed(s) | Error::Static(s) => f.write_str(s),
            Error::Other(s) => f.write_str(s),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
