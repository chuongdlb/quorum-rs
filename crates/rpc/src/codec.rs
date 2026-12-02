//! Port of the `ServerCodec`/`jsonCodec` part of `rpc/json.go` and `rpc/types.go`.

use crate::context::Context;
use crate::error::Error;
use crate::json::{parse_message, Message};
use crate::scanner::{finish_at_eof, scan_value, Scan, Scanner};
use crate::security::SecurityContext;
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Go `defaultWriteTimeout`: used if the context has no deadline.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Go `ServerCodec` (which doubles as the `jsonWriter` and the Quorum
/// `securityContextConfigurer`/`SecurityContextResolver` interfaces). Implementations are
/// used from several tasks concurrently, except `read_batch`, which has one reader.
#[async_trait]
pub trait Codec: Send + Sync + 'static {
    /// Reads the next message or batch. Returns the messages and whether they were sent as a
    /// batch.
    async fn read_batch(&self) -> Result<(Vec<Message>, bool), Error>;

    /// Writes one JSON document (a message or an array of messages). The codec appends the
    /// line terminator of Go's `json.Encoder`.
    async fn write_json(&self, ctx: &Context, data: &[u8]) -> Result<(), Error>;

    /// Closes the connection; safe to call repeatedly.
    fn close(&self);

    /// Cancelled when `close` is called.
    fn closed(&self) -> CancellationToken;

    /// The peer address, for logging; empty if unknown.
    fn remote_addr(&self) -> String;

    /// Quorum: stores the security context of the connection.
    fn configure(&self, sec_ctx: SecurityContext);

    /// Quorum: the security context of the connection.
    fn resolve(&self) -> SecurityContext;

    /// True for the client side of an HTTP connection, which `Client` handles specially.
    fn is_http_conn(&self) -> bool {
        false
    }
}

/// The decoder half of `json.Decoder` for a byte stream.
struct StreamReader {
    reader: Box<dyn AsyncRead + Send + Unpin>,
    buf: Vec<u8>,
    scanner: Scanner,
    err: Option<Error>,
}

impl StreamReader {
    /// `Decoder.Decode(&json.RawMessage)`: the next JSON value of the stream.
    async fn read_value(&mut self) -> Result<Vec<u8>, Error> {
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        self.scanner.reset();
        let mut scanned = 0usize;
        loop {
            match scan_value(&mut self.scanner, &self.buf, scanned) {
                Scan::Done(end) => {
                    let raw: Vec<u8> = self.buf.drain(..end).collect();
                    let start = raw.iter().position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n')).unwrap_or(raw.len());
                    return Ok(if start == 0 { raw } else { raw[start..].to_vec() });
                }
                Scan::Err(m) => {
                    let e = Error::Syntax(m);
                    self.err = Some(e.clone());
                    return Err(e);
                }
                Scan::More => scanned = self.buf.len(),
            }
            self.buf.reserve(512);
            let n = match self.reader.read_buf(&mut self.buf).await {
                Ok(n) => n,
                Err(e) => {
                    let e = Error::Io(e.to_string());
                    self.err = Some(e.clone());
                    return Err(e);
                }
            };
            if n == 0 {
                // EOF: a trailing top-level number is complete, whitespace only is a clean EOF.
                let non_space = self.buf.iter().any(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'));
                let e = match finish_at_eof(&mut self.scanner, non_space) {
                    Ok(true) => {
                        let raw: Vec<u8> = std::mem::take(&mut self.buf);
                        let start = raw.iter().position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n')).unwrap_or(0);
                        return Ok(raw[start..].to_vec());
                    }
                    Ok(false) => Error::Eof,
                    Err(()) => Error::UnexpectedEof,
                };
                self.err = Some(e.clone());
                return Err(e);
            }
        }
    }
}

/// Go `jsonCodec` over a byte stream (`NewCodec`): newline-agnostic JSON values read from
/// and written to a connection (unix socket, TCP, in-process pipe, stdio).
pub struct StreamCodec {
    remote: String,
    reader: AsyncMutex<StreamReader>,
    writer: Arc<AsyncMutex<Box<dyn AsyncWrite + Send + Unpin>>>,
    closed: CancellationToken,
    sec_ctx: Mutex<SecurityContext>,
}

impl StreamCodec {
    /// Builds a codec from the two halves of a connection.
    pub fn new(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        remote: impl Into<String>,
    ) -> StreamCodec {
        StreamCodec {
            remote: remote.into(),
            reader: AsyncMutex::new(StreamReader { reader: Box::new(reader), buf: Vec::new(), scanner: Scanner::new(), err: None }),
            writer: Arc::new(AsyncMutex::new(Box::new(writer))),
            closed: CancellationToken::new(),
            sec_ctx: Mutex::new(SecurityContext::default()),
        }
    }

    /// Splits a duplex stream (any `AsyncRead + AsyncWrite`).
    pub fn from_stream<S>(stream: S, remote: impl Into<String>) -> StreamCodec
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let (r, w) = tokio::io::split(stream);
        StreamCodec::new(r, w, remote)
    }

    /// Go `NewCodec(tcpConn)`.
    pub fn from_tcp(stream: tokio::net::TcpStream) -> StreamCodec {
        let remote = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        let (r, w) = stream.into_split();
        StreamCodec::new(r, w, remote)
    }

    /// Go `NewCodec(unixConn)`.
    #[cfg(unix)]
    pub fn from_unix(stream: tokio::net::UnixStream) -> StreamCodec {
        let (r, w) = stream.into_split();
        StreamCodec::new(r, w, "")
    }
}

#[async_trait]
impl Codec for StreamCodec {
    async fn read_batch(&self) -> Result<(Vec<Message>, bool), Error> {
        let mut reader = self.reader.lock().await;
        let raw = tokio::select! {
            r = reader.read_value() => r?,
            _ = self.closed.cancelled() => return Err(Error::Io("use of closed network connection".to_string())),
        };
        // A JSON `null` element becomes a zero message in `parse_message` already.
        Ok(parse_message(&raw))
    }

    async fn write_json(&self, ctx: &Context, data: &[u8]) -> Result<(), Error> {
        let mut out = Vec::with_capacity(data.len() + 1);
        out.extend_from_slice(data);
        out.push(b'\n');
        let deadline = ctx.deadline().unwrap_or_else(|| tokio::time::Instant::now() + DEFAULT_WRITE_TIMEOUT);
        let mut w = tokio::select! {
            w = self.writer.lock() => w,
            _ = self.closed.cancelled() => return Err(Error::Io("use of closed network connection".to_string())),
        };
        let res = tokio::select! {
            r = tokio::time::timeout_at(deadline, async {
                w.write_all(&out).await?;
                w.flush().await
            }) => r,
            _ = self.closed.cancelled() => return Err(Error::Io("use of closed network connection".to_string())),
        };
        match res {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(Error::Io(e.to_string())),
            Err(_) => Err(Error::Io("i/o timeout".to_string())),
        }
    }

    fn close(&self) {
        if self.closed.is_cancelled() {
            return;
        }
        self.closed.cancel();
        // Shut down the write side so the peer sees EOF. Pending writes are aborted by the
        // `closed` token and release the lock.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let w = self.writer.clone();
            handle.spawn(async move {
                let mut w = w.lock().await;
                let _ = w.shutdown().await;
            });
        }
    }

    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }

    fn remote_addr(&self) -> String {
        self.remote.clone()
    }

    fn configure(&self, sec_ctx: SecurityContext) {
        *self.sec_ctx.lock().unwrap() = sec_ctx;
    }

    fn resolve(&self) -> SecurityContext {
        self.sec_ctx.lock().unwrap().clone()
    }
}
