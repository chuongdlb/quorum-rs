//! Port of `rpc/errors.go` plus the sentinel errors of `client.go` and `subscription.go`.

use serde_json::Value;
use std::fmt;

/// Go `defaultErrorCode`.
pub const DEFAULT_ERROR_CODE: i32 = -32000;

/// The JSON-RPC error object (Go `jsonError`).
#[derive(Debug, Clone, PartialEq)]
pub struct JsonError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "json-rpc error {}", self.code)
        } else {
            f.write_str(&self.message)
        }
    }
}

/// Go `HTTPError`: returned when the HTTP status code of the response is not 2xx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError {
    pub status_code: u16,
    pub status: String,
    pub body: Vec<u8>,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.body.is_empty() {
            f.write_str(&self.status)
        } else {
            write!(f, "{}: {}", self.status, String::from_utf8_lossy(&self.body))
        }
    }
}

/// Go `context.Canceled` / `context.DeadlineExceeded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextError {
    Canceled,
    DeadlineExceeded,
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContextError::Canceled => f.write_str("context canceled"),
            ContextError::DeadlineExceeded => f.write_str("context deadline exceeded"),
        }
    }
}

/// Every error value that crosses the RPC API. It plays the role of Go's `error` plus the
/// optional `rpc.Error` (code) and `rpc.DataError` interfaces.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// `ErrClientQuit`.
    ClientQuit,
    /// `ErrNoResult`.
    NoResult,
    /// `ErrSubscriptionQueueOverflow`.
    SubscriptionQueueOverflow,
    /// `errClientReconnected`.
    ClientReconnected,
    /// `errDead`.
    Dead,
    /// `ErrNotificationsUnsupported`.
    NotificationsUnsupported,
    /// `ErrSubscriptionNotFound`.
    SubscriptionNotFound,
    /// An error object received from or sent to the peer (code, message, data).
    Rpc(JsonError),
    Http(HttpError),
    Context(ContextError),
    /// `*json.SyntaxError`.
    Syntax(String),
    /// `io.EOF`.
    Eof,
    /// `io.ErrUnexpectedEOF`.
    UnexpectedEof,
    /// Transport (I/O) failures, with the text Go's `net` package would produce.
    Io(String),
    /// Go `wsHandshakeError`.
    WsHandshake { err: String, status: String },
    /// Any other error with default code -32000.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::ClientQuit => f.write_str("client is closed"),
            Error::NoResult => f.write_str("no result in JSON-RPC response"),
            Error::SubscriptionQueueOverflow => f.write_str("subscription queue overflow"),
            Error::ClientReconnected => f.write_str("client reconnected"),
            Error::Dead => f.write_str("connection lost"),
            Error::NotificationsUnsupported => f.write_str("notifications not supported"),
            Error::SubscriptionNotFound => f.write_str("subscription not found"),
            Error::Rpc(e) => e.fmt(f),
            Error::Http(e) => e.fmt(f),
            Error::Context(e) => e.fmt(f),
            Error::Syntax(s) | Error::Io(s) | Error::Other(s) => f.write_str(s),
            Error::Eof => f.write_str("EOF"),
            Error::UnexpectedEof => f.write_str("unexpected EOF"),
            Error::WsHandshake { err, status } => {
                f.write_str(err)?;
                if !status.is_empty() {
                    write!(f, " (HTTP status {})", status)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error::Other(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Error {
        Error::Other(s.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e.to_string())
    }
}

impl From<JsonError> for Error {
    fn from(e: JsonError) -> Error {
        Error::Rpc(e)
    }
}

impl From<HttpError> for Error {
    fn from(e: HttpError) -> Error {
        Error::Http(e)
    }
}

impl Error {
    /// An error carrying a JSON-RPC code (a Go error implementing `rpc.Error`).
    pub fn with_code(code: i32, message: impl Into<String>) -> Error {
        Error::Rpc(JsonError { code, message: message.into(), data: None })
    }

    /// An error carrying a code and data (a Go error implementing `rpc.DataError`).
    pub fn with_data(code: i32, message: impl Into<String>, data: Value) -> Error {
        Error::Rpc(JsonError { code, message: message.into(), data: Some(data) })
    }

    /// Go `rpc.Error.ErrorCode`; `None` when the error does not implement the interface.
    pub fn error_code(&self) -> Option<i32> {
        match self {
            Error::Rpc(e) => Some(e.code),
            _ => None,
        }
    }

    /// Go `rpc.DataError.ErrorData`.
    pub fn error_data(&self) -> Option<&Value> {
        match self {
            Error::Rpc(e) => e.data.as_ref(),
            _ => None,
        }
    }

    /// Go `methodNotFoundError` (-32601).
    pub fn method_not_found(method: &str) -> Error {
        Error::with_code(-32601, format!("the method {} does not exist/is not available", method))
    }

    /// Go `subscriptionNotFoundError` (-32601).
    pub fn subscription_not_found(namespace: &str, subscription: &str) -> Error {
        Error::with_code(-32601, format!("no {} subscription in {} namespace", go_quote(subscription), namespace))
    }

    /// Go `parseError` (-32700).
    pub fn parse_error(msg: impl Into<String>) -> Error {
        Error::with_code(-32700, msg)
    }

    /// Go `invalidRequestError` (-32600).
    pub fn invalid_request(msg: impl Into<String>) -> Error {
        Error::with_code(-32600, msg)
    }

    /// Go `invalidMessageError` (-32700).
    pub fn invalid_message(msg: impl Into<String>) -> Error {
        Error::with_code(-32700, msg)
    }

    /// Go `invalidParamsError` (-32602).
    pub fn invalid_params(msg: impl Into<String>) -> Error {
        Error::with_code(-32602, msg)
    }

    /// Go `securityError` (-32001).
    pub fn security(msg: impl Into<String>) -> Error {
        Error::with_code(-32001, msg)
    }
}

/// Go `strconv.Quote` (the subset of escapes used by `%q` on method names).
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() || c == '\u{a0}' || c == '\u{ad}' => {
                if (c as u32) < 0x10000 {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                } else {
                    out.push_str(&format!("\\U{:08x}", c as u32));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_error_texts_and_codes() {
        let e = Error::method_not_found("foo_bar");
        assert_eq!(e.to_string(), "the method foo_bar does not exist/is not available");
        assert_eq!(e.error_code(), Some(-32601));
        let e = Error::subscription_not_found("eth", "newHeads");
        assert_eq!(e.to_string(), "no \"newHeads\" subscription in eth namespace");
        assert_eq!(Error::invalid_params("x").error_code(), Some(-32602));
        assert_eq!(Error::parse_error("x").error_code(), Some(-32700));
        assert_eq!(Error::invalid_request("x").error_code(), Some(-32600));
        assert_eq!(Error::invalid_message("x").error_code(), Some(-32700));
        assert_eq!(Error::security("x").error_code(), Some(-32001));
        assert_eq!(Error::Other("x".into()).error_code(), None);
    }

    #[test]
    fn http_error_message() {
        let e = HttpError { status_code: 418, status: "418 I'm a teapot".into(), body: b"error has occurred!\n".to_vec() };
        assert_eq!(e.to_string(), "418 I'm a teapot: error has occurred!\n");
        let e = HttpError { status_code: 500, status: "500 Internal Server Error".into(), body: vec![] };
        assert_eq!(e.to_string(), "500 Internal Server Error");
    }

    #[test]
    fn json_error_without_message() {
        let e = JsonError { code: -1, message: String::new(), data: None };
        assert_eq!(e.to_string(), "json-rpc error -1");
    }
}
