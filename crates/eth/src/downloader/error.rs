//! The sentinel errors of `eth/downloader` (`errors.New` values) and Go's `%w` wrapping.

use std::fmt;

/// The sentinel errors; `Other` is an error that no caller matches with `errors.Is`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    Busy,
    UnknownPeer,
    BadPeer,
    StallingPeer,
    UnsyncedPeer,
    NoPeers,
    Timeout,
    EmptyHeaderSet,
    PeersUnavailable,
    InvalidAncestor,
    InvalidChain,
    InvalidBody,
    InvalidReceipt,
    CancelStateFetch,
    CancelHeaderFetch,
    CancelBlockFetch,
    CancelContentProcessing,
    Canceled,
    /// Go `snap.ErrCancelled`
    SnapCancelled,
    NoSyncActive,
    TooOld,
    NoAncestorFound,
    NoFetchesPending,
    StaleDelivery,
    AlreadyFetching,
    AlreadyRegistered,
    NotRegistered,
    Other,
}

impl ErrKind {
    /// The text of the Go sentinel.
    pub fn text(&self) -> &'static str {
        match self {
            ErrKind::Busy => "busy",
            ErrKind::UnknownPeer => "peer is unknown or unhealthy",
            ErrKind::BadPeer => "action from bad peer ignored",
            ErrKind::StallingPeer => "peer is stalling",
            ErrKind::UnsyncedPeer => "unsynced peer",
            ErrKind::NoPeers => "no peers to keep download active",
            ErrKind::Timeout => "timeout",
            ErrKind::EmptyHeaderSet => "empty header set by peer",
            ErrKind::PeersUnavailable => "no peers available or all tried for download",
            ErrKind::InvalidAncestor => "retrieved ancestor is invalid",
            ErrKind::InvalidChain => "retrieved hash chain is invalid",
            ErrKind::InvalidBody => "retrieved block body is invalid",
            ErrKind::InvalidReceipt => "retrieved receipt is invalid",
            ErrKind::CancelStateFetch => "state data download canceled (requested)",
            ErrKind::CancelHeaderFetch => "block header download canceled (requested)",
            ErrKind::CancelBlockFetch => "block download canceled (requested)",
            ErrKind::CancelContentProcessing => "content processing canceled (requested)",
            ErrKind::Canceled => "syncing canceled (requested)",
            ErrKind::SnapCancelled => "sync cancelled",
            ErrKind::NoSyncActive => "no sync active",
            ErrKind::TooOld => "peer's protocol version too old",
            ErrKind::NoAncestorFound => "no common ancestor found",
            ErrKind::NoFetchesPending => "no fetches pending",
            ErrKind::StaleDelivery => "stale delivery",
            ErrKind::AlreadyFetching => "already fetching blocks from peer",
            ErrKind::AlreadyRegistered => "peer is already registered",
            ErrKind::NotRegistered => "peer is not registered",
            ErrKind::Other => "",
        }
    }
}

/// A downloader error: a sentinel with the optional text of Go's `fmt.Errorf("%w: %v", ..)`.
#[derive(Clone, Debug)]
pub struct Error {
    pub kind: ErrKind,
    pub detail: Option<String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrKind) -> Error {
        Error { kind, detail: None }
    }

    /// `fmt.Errorf("%w: %v", sentinel, detail)`.
    pub fn wrap(kind: ErrKind, detail: impl fmt::Display) -> Error {
        Error { kind, detail: Some(detail.to_string()) }
    }

    /// An error that is no sentinel (`errors.New`/`fmt.Errorf` without `%w`).
    pub fn other(msg: impl Into<String>) -> Error {
        Error { kind: ErrKind::Other, detail: Some(msg.into()) }
    }

    /// Go `errors.Is(err, sentinel)`.
    pub fn is(&self, kind: ErrKind) -> bool {
        self.kind == kind
    }
}

impl From<ErrKind> for Error {
    fn from(kind: ErrKind) -> Error {
        Error::new(kind)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.kind, &self.detail) {
            (ErrKind::Other, Some(d)) => f.write_str(d),
            (k, None) => f.write_str(k.text()),
            (k, Some(d)) => write!(f, "{}: {}", k.text(), d),
        }
    }
}

impl std::error::Error for Error {}
