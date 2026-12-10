//! Port of `p2p/enode`: node identities, node URLs, the local node record and the node
//! database.

mod idscheme;
mod id;
mod iter;
mod localnode;
mod node;
mod nodedb;
mod urlv4;

pub use id::*;
pub use idscheme::*;
pub use iter::*;
pub use localnode::*;
pub use node::*;
pub use nodedb::*;
pub use urlv4::*;

use std::fmt;

/// Error type of this package; `Display` is the Go error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub fn new(s: impl Into<String>) -> Error {
        Error(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<crate::enr::Error> for Error {
    fn from(e: crate::enr::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<quorum_rlp::Error> for Error {
    fn from(e: quorum_rlp::Error) -> Self {
        Error(e.to_string())
    }
}

#[cfg(test)]
mod tests;
