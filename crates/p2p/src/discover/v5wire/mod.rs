//! Port of `p2p/discover/v5wire`: the Discovery v5 wire protocol (packet encoding, handshake and
//! session cache).

mod crypto;
mod encoding;
mod msg;
mod session;

#[cfg(test)]
mod tests;

pub use crypto::*;
pub use encoding::*;
pub use msg::*;
pub use session::*;

use std::fmt;

/// Errors of the v5 wire protocol; `Display` is the Go error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Go `errTooShort`.
    TooShort,
    /// Go `errInvalidHeader`.
    InvalidHeader,
    /// Go `errInvalidFlag`.
    InvalidFlag,
    /// Go `errMinVersion`.
    MinVersion,
    /// Go `errMsgTooShort`.
    MsgTooShort,
    /// Go `errAuthSize`.
    AuthSize,
    /// Go `errUnexpectedHandshake`.
    UnexpectedHandshake,
    /// Go `errInvalidAuthKey`.
    InvalidAuthKey,
    /// Go `errNoRecord`.
    NoRecord,
    /// Go `errInvalidNonceSig`.
    InvalidNonceSig,
    /// Go `errMessageTooShort`.
    MessageTooShort,
    /// Go `errMessageDecrypt`.
    MessageDecrypt,
    /// Go `ErrInvalidReqID`.
    InvalidReqId,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::TooShort => "packet too short",
            Error::InvalidHeader => "invalid packet header",
            Error::InvalidFlag => "invalid flag value in header",
            Error::MinVersion => "version of packet header below minimum",
            Error::MsgTooShort => "message/handshake packet below minimum size",
            Error::AuthSize => "declared auth size is beyond packet length",
            Error::UnexpectedHandshake => "unexpected auth response, not in handshake",
            Error::InvalidAuthKey => "invalid ephemeral pubkey",
            Error::NoRecord => "expected ENR in handshake but none sent",
            Error::InvalidNonceSig => "invalid ID nonce signature",
            Error::MessageTooShort => "message contains no data",
            Error::MessageDecrypt => "cannot decrypt message",
            Error::InvalidReqId => "request ID larger than 8 bytes",
            Error::Other(s) => s,
        })
    }
}

impl std::error::Error for Error {}
