//! Port of `p2p/peer_error.go`: peer errors and disconnect reasons.

use std::fmt;

pub(crate) const ERR_INVALID_MSG_CODE: i32 = 0;
pub(crate) const ERR_INVALID_MSG: i32 = 1;
// Quorum: constants for peer connection errors.
/// When permissioning is enabled, and node is not permissioned in the network.
pub(crate) const ERR_PERMISSION_DENIED: i32 = 100;
/// Unauthorized node joining existing raft cluster.
pub(crate) const ERR_NOT_IN_RAFT_CLUSTER: i32 = 101;

fn error_to_string(code: i32) -> Option<&'static str> {
    match code {
        ERR_INVALID_MSG_CODE => Some("invalid message code"),
        ERR_INVALID_MSG => Some("invalid message"),
        ERR_PERMISSION_DENIED => Some("permission denied"),
        ERR_NOT_IN_RAFT_CLUSTER => Some("not in raft cluster"),
        _ => None,
    }
}

/// Go `peerError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerError {
    pub(crate) code: i32,
    pub(crate) message: String,
}

impl PeerError {
    /// Go `newPeerError`; `detail` is the already formatted `format, v...` (empty means none).
    pub(crate) fn new(code: i32, detail: &str) -> PeerError {
        let desc = error_to_string(code).expect("invalid error code");
        let mut message = desc.to_string();
        if !detail.is_empty() {
            message.push_str(": ");
            message.push_str(detail);
        }
        PeerError { code, message }
    }
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Go `DiscReason`: the reason for disconnecting a peer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct DiscReason(pub u64);

#[allow(non_upper_case_globals)]
impl DiscReason {
    pub const DiscRequested: DiscReason = DiscReason(0);
    pub const DiscNetworkError: DiscReason = DiscReason(1);
    pub const DiscProtocolError: DiscReason = DiscReason(2);
    pub const DiscUselessPeer: DiscReason = DiscReason(3);
    pub const DiscTooManyPeers: DiscReason = DiscReason(4);
    pub const DiscAlreadyConnected: DiscReason = DiscReason(5);
    pub const DiscIncompatibleVersion: DiscReason = DiscReason(6);
    pub const DiscInvalidIdentity: DiscReason = DiscReason(7);
    pub const DiscQuitting: DiscReason = DiscReason(8);
    pub const DiscUnexpectedIdentity: DiscReason = DiscReason(9);
    pub const DiscSelf: DiscReason = DiscReason(10);
    pub const DiscReadTimeout: DiscReason = DiscReason(11);
    pub const DiscSubprotocolError: DiscReason = DiscReason(0x10);
    // Quorum
    pub const DiscAuthError: DiscReason = DiscReason(0x20);
}

/// Go `discReasonToString`: a `[0x21]string` array literal with holes (empty strings).
fn disc_reason_to_string(d: u64) -> Option<&'static str> {
    Some(match d {
        0 => "disconnect requested",
        1 => "network error",
        2 => "breach of protocol",
        3 => "useless peer",
        4 => "too many peers",
        5 => "already connected",
        6 => "incompatible p2p protocol version",
        7 => "invalid node identity",
        8 => "client quitting",
        9 => "unexpected identity",
        10 => "connected to self",
        11 => "read timeout",
        0x10 => "subprotocol error",
        0x20 => "invalid auth error",
        0..=0x20 => "",
        _ => return None,
    })
}

impl fmt::Display for DiscReason {
    /// Go `DiscReason.String`. Deviation: for exactly 0x21 Go indexes out of range and panics
    /// (its check is `len < d`); here that value prints as unknown like all larger ones.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match disc_reason_to_string(self.0) {
            Some(s) => f.write_str(s),
            None => write!(f, "unknown disconnect reason {}", self.0),
        }
    }
}

impl quorum_rlp::Encodable for DiscReason {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::Encodable::rlp_append(&self.0, out)
    }
    fn rlp_nil_kind() -> quorum_rlp::Kind {
        quorum_rlp::Kind::String
    }
}

impl quorum_rlp::Decodable for DiscReason {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        <u64 as quorum_rlp::Decodable>::rlp_decode(buf).map(DiscReason)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "p2p.DiscReason".into()
    }
    fn rlp_nil_kind() -> quorum_rlp::Kind {
        quorum_rlp::Kind::String
    }
}

/// The error type of the p2p package; one variant per distinct Go error value that callers
/// compare against. `Display` is the Go error text.
#[derive(Clone, Debug)]
pub enum Error {
    /// A `DiscReason` used as an error.
    Disc(DiscReason),
    Peer(PeerError),
    /// Go `errProtocolReturned`.
    ProtocolReturned,
    /// Go `io.EOF`.
    Eof,
    /// Go `io.ErrUnexpectedEOF`.
    UnexpectedEof,
    /// Go `ErrShuttingDown`.
    ShuttingDown,
    /// Go `ErrPipeClosed`.
    PipeClosed,
    /// Go `errServerStopped`.
    ServerStopped,
    /// An I/O error (text as Go prints it).
    Io(String),
    /// Any other error; the text is the Go error text.
    Msg(String),
}

impl Error {
    pub fn msg(s: impl Into<String>) -> Error {
        Error::Msg(s.into())
    }

    /// Go `discReasonForError`.
    pub fn disc_reason(&self) -> DiscReason {
        match self {
            Error::Disc(r) => *r,
            Error::ProtocolReturned => DiscReason::DiscQuitting,
            Error::Peer(pe) => match pe.code {
                ERR_INVALID_MSG_CODE | ERR_INVALID_MSG => DiscReason::DiscProtocolError,
                _ => DiscReason::DiscSubprotocolError,
            },
            _ => DiscReason::DiscSubprotocolError,
        }
    }

    pub fn is_eof(&self) -> bool {
        matches!(self, Error::Eof)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Disc(r) => r.fmt(f),
            Error::Peer(p) => p.fmt(f),
            Error::ProtocolReturned => f.write_str("protocol returned"),
            Error::Eof => f.write_str("EOF"),
            Error::UnexpectedEof => f.write_str("unexpected EOF"),
            Error::ShuttingDown => f.write_str("shutting down"),
            Error::PipeClosed => f.write_str("p2p: read or write on closed message pipe"),
            Error::ServerStopped => f.write_str("server stopped"),
            Error::Io(s) | Error::Msg(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<crate::rlpx::Error> for Error {
    fn from(e: crate::rlpx::Error) -> Self {
        match e {
            crate::rlpx::Error::Eof => Error::Eof,
            crate::rlpx::Error::UnexpectedEof => Error::UnexpectedEof,
            crate::rlpx::Error::Io(e) => Error::Io(go_io_error(&e)),
            crate::rlpx::Error::Msg(m) => Error::Msg(m),
        }
    }
}

impl From<quorum_rlp::Error> for Error {
    fn from(e: quorum_rlp::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::UnexpectedEof,
            _ => Error::Io(go_io_error(&e)),
        }
    }
}

/// Approximates Go's `net` error texts for common kinds (the text is only used in logs and
/// `PeerEvent.Error`).
pub(crate) fn go_io_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionReset => "read: connection reset by peer".into(),
        BrokenPipe => "write: broken pipe".into(),
        TimedOut => "i/o timeout".into(),
        _ => e.to_string(),
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod disc_reason_tests {
    use super::*;

    /// Go's `discReasonToString` is a `[0x21]string` with holes; `String()` checks
    /// `len(table) < d`, so exactly 0x21 indexes out of range in Go (a panic while a log line is
    /// formatted). A reason is only ever produced by this code from the named constants (a
    /// protocol/handshake failure) or decoded from a remote disconnect message
    /// (`decode_disc_reason`), so a Go peer never observes 0x21 from this node; a remote that
    /// sends it is read as an unknown reason without a panic.
    #[test]
    fn reason_strings_and_the_unreachable_0x21() {
        assert_eq!(DiscReason::DiscRequested.to_string(), "disconnect requested");
        assert_eq!(DiscReason::DiscSubprotocolError.to_string(), "subprotocol error");
        assert_eq!(DiscReason::DiscAuthError.to_string(), "invalid auth error");
        // a hole of the table is the empty string, as in Go
        assert_eq!(DiscReason(0x12).to_string(), "");
        assert_eq!(DiscReason(12).to_string(), "");
        // beyond the table: Go formats "unknown disconnect reason N" (and panics at exactly 0x21)
        assert_eq!(DiscReason(0x22).to_string(), "unknown disconnect reason 34");
        assert_eq!(DiscReason(0x21).to_string(), "unknown disconnect reason 33");
        // a remote disconnect message with reason 0x21 decodes and formats without a panic
        let r = crate::transport::decode_disc_reason(&[0xc1, 0x21]);
        assert_eq!(r, DiscReason(0x21));
        assert_eq!(r.to_string(), "unknown disconnect reason 33");
    }
}
