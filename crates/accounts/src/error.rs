//! Port of `accounts/errors.go` plus the keystore error values (`keystore.go`, `passphrase.go`).

use quorum_common::Address;

/// Every error value of the accounts packages. `Display` is Go's `Error()` text.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("unknown account")]
    UnknownAccount,
    #[error("unknown wallet")]
    UnknownWallet,
    #[error("not supported")]
    NotSupported,
    #[error("invalid password")]
    InvalidPassphrase,
    #[error("wallet already open")]
    WalletAlreadyOpen,
    #[error("wallet closed")]
    WalletClosed,
    /// Go `AuthNeededError`: extra authentication the user needs to provide.
    #[error("authentication needed: {0}")]
    AuthNeeded(String),
    /// keystore `ErrLocked`.
    #[error("authentication needed: password or unlock")]
    Locked,
    /// keystore `ErrNoMatch`.
    #[error("no key for given address or file")]
    NoMatch,
    /// keystore `ErrDecrypt`.
    #[error("could not decrypt key with given password")]
    Decrypt,
    /// keystore `ErrAccountAlreadyExists`.
    #[error("account already exists")]
    AccountAlreadyExists,
    /// keystore `AmbiguousAddrError`.
    #[error("multiple keys match address ({0})")]
    AmbiguousAddr(String),
    /// Any other error, carrying Go's message verbatim.
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn other(s: impl Into<String>) -> Error {
        Error::Other(s.into())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Other(crate::error::go_io_error(&e))
    }
}

/// Go-style text of an I/O error (`open /x: no such file or directory` minus the op prefix).
pub fn go_io_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => "no such file or directory".into(),
        PermissionDenied => "permission denied".into(),
        AlreadyExists => "file exists".into(),
        _ => {
            let s = e.to_string();
            // strip " (os error N)" and lower-case like Go's syscall.Errno strings
            let s = match s.find(" (os error") {
                Some(i) => s[..i].to_string(),
                None => s,
            };
            let mut c = s.chars();
            match c.next() {
                Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
                None => s,
            }
        }
    }
}

/// Helper for `AmbiguousAddrError`: its text lists the matches one per line.
pub fn ambiguous_addr_error(addr: Address, matches: &[String]) -> Error {
    let mut files = String::new();
    for (i, a) in matches.iter().enumerate() {
        files.push_str(a);
        if i < matches.len() - 1 {
            files.push_str(", ");
        }
    }
    let _ = addr;
    Error::AmbiguousAddr(files)
}
