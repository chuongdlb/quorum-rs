//! Port of `node/errors.go`.

use std::collections::BTreeMap;
use std::fmt;

/// Go `ErrDatadirUsed` and the other sentinel errors, plus the wrapped lower level errors.
#[derive(Debug, Clone)]
pub enum Error {
    /// "datadir already used by another process"
    DatadirUsed,
    /// "node not started"
    NodeStopped,
    /// "node already running"
    NodeRunning,
    /// "unknown service"
    ServiceUnknown,
    /// Go `*StopError`
    Stop(StopError),
    /// An error from the RPC layer (keeps its JSON-RPC error code and data).
    Rpc(quorum_rpc::Error),
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DatadirUsed => f.write_str("datadir already used by another process"),
            Error::NodeStopped => f.write_str("node not started"),
            Error::NodeRunning => f.write_str("node already running"),
            Error::ServiceUnknown => f.write_str("unknown service"),
            Error::Stop(e) => e.fmt(f),
            Error::Rpc(e) => e.fmt(f),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<quorum_rpc::Error> for Error {
    fn from(e: quorum_rpc::Error) -> Error {
        Error::Rpc(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Other(go_io_error(&e))
    }
}

/// The text Go prints for an `*os.PathError`-less I/O failure (the OS error message).
pub fn go_io_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => {
            let s = e.to_string();
            // "No such file or directory (os error 2)" -> Go: "no such file or directory"
            let s = s.split(" (os error").next().unwrap_or(&s).to_string();
            let _ = code;
            let mut cs = s.chars();
            match cs.next() {
                Some(c) => c.to_lowercase().chain(cs).collect(),
                None => s,
            }
        }
        None => e.to_string(),
    }
}

/// Go `StopError`: returned if a Node fails to stop either any of its registered services or
/// itself.
#[derive(Debug, Clone, Default)]
pub struct StopError {
    pub server: Option<String>,
    /// Service type name -> error text (Go keys by `reflect.Type`).
    pub services: BTreeMap<String, String>,
}

impl fmt::Display for StopError {
    /// Go: `server: %v, services: %v` with a `map[reflect.Type]error`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let server = self.server.as_deref().unwrap_or("<nil>");
        let services: Vec<String> = self.services.iter().map(|(k, v)| format!("{}:{}", k, v)).collect();
        write!(f, "server: {}, services: map[{}]", server, services.join(" "))
    }
}

/// Go `datadirInUseErrnos`: EAGAIN (11), EPIPE-like 32 and EWOULDBLOCK (35 on BSD).
pub fn convert_file_lock_error(e: std::io::Error) -> Error {
    match e.raw_os_error() {
        Some(11) | Some(32) | Some(35) => Error::DatadirUsed,
        _ => e.into(),
    }
}
