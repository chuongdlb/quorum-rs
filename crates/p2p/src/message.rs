//! Port of `p2p/message.go`: messages, the message reader/writer traits, `MsgPipe`, `send`,
//! `send_items` and `expect_msg`.
//!
//! Deviation from Go: a message payload is an owned buffer instead of an `io.Reader` (the RLPx
//! transport buffers whole messages in Go too). `MsgPipe::write_msg` therefore returns when the
//! reader has taken the message, not when the payload was read to EOF.

use crate::peer_error::{Error, PeerError, Result, ERR_INVALID_MSG};
use crate::protocol::Cap;
use crate::util::{BoxFuture, Signal};
use quorum_rlp::{Decodable, Encodable};
use std::fmt;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot, Mutex};

/// Msg defines the structure of a p2p message.
///
/// Note that a `Msg` can only be sent once since the payload is consumed when written.
#[derive(Clone, Debug, Default)]
pub struct Msg {
    pub code: u64,
    /// Size of the raw payload.
    pub size: u32,
    pub payload: Vec<u8>,
    pub received_at: Option<Instant>,

    pub(crate) meter_cap: Cap,    // Protocol name and version for egress metering
    pub(crate) meter_code: u64,   // Message within protocol for egress metering
    pub(crate) meter_size: u32,   // Compressed message size for ingress metering
}

impl Msg {
    /// Builds a message from an already encoded payload (Go `Msg{Code, Size, Payload}`).
    pub fn new(code: u64, payload: Vec<u8>) -> Msg {
        Msg { code, size: payload.len() as u32, payload, ..Default::default() }
    }

    /// Go `Decode`: parses the RLP content of a message into `T`.
    pub fn decode<T: Decodable>(&self) -> Result<T> {
        let mut s = quorum_rlp::Stream::from_bytes(&self.payload, self.size as u64);
        s.decode::<T>().map_err(|e| {
            Error::Peer(PeerError::new(ERR_INVALID_MSG, &format!("(code {:x}) (size {}) {}", self.code, self.size, e)))
        })
    }

    /// Go `Discard`: discards the payload (a no-op for owned payloads).
    pub fn discard(&self) -> Result<()> {
        Ok(())
    }

    /// Go `Time`.
    pub fn time(&self) -> Option<Instant> {
        self.received_at
    }
}

impl fmt::Display for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "msg #{} ({} bytes)", self.code, self.size)
    }
}

/// MsgReader provides reading of incoming messages. `read_msg` blocks until a message is
/// available and must return an error when the underlying connection is closed.
pub trait MsgReader: Send + Sync {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>>;
}

/// MsgWriter provides writing of outgoing messages. `write_msg` blocks until the message was
/// sent.
pub trait MsgWriter: Send + Sync {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>>;
}

/// MsgReadWriter provides reading and writing of encoded messages.
pub trait MsgReadWriter: MsgReader + MsgWriter {}

impl<T: MsgReader + MsgWriter + ?Sized> MsgReadWriter for T {}

/// Go `Send`: writes an RLP-encoded message with the given code.
pub async fn send<T: Encodable + ?Sized>(w: &dyn MsgWriter, msgcode: u64, data: &T) -> Result<()> {
    w.write_msg(Msg::new(msgcode, quorum_rlp::encode(data))).await
}

/// Go `SendWithNoEncoding`: writes the payload as is.
pub async fn send_with_no_encoding(w: &dyn MsgWriter, msgcode: u64, payload: &[u8]) -> Result<()> {
    w.write_msg(Msg::new(msgcode, payload.to_vec())).await
}

/// Go `SendItems`: writes an RLP list with the given (already encoded) items as message
/// payload. Use [`rlp_item`] to encode each element.
pub async fn send_items(w: &dyn MsgWriter, msgcode: u64, elems: &[Vec<u8>]) -> Result<()> {
    w.write_msg(Msg::new(msgcode, rlp_list(elems))).await
}

/// Wraps already encoded items into an RLP list.
pub fn rlp_list(elems: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    quorum_rlp::encode_list(&mut out, |o| {
        for e in elems {
            o.extend_from_slice(e);
        }
    });
    out
}

/// Encodes one value for [`send_items`].
pub fn rlp_item<T: Encodable + ?Sized>(v: &T) -> Vec<u8> {
    quorum_rlp::encode(v)
}

/// Go `ErrPipeClosed`.
pub const ERR_PIPE_CLOSED: &str = "p2p: read or write on closed message pipe";

struct PipeShared {
    closing: Signal,
    closed: AtomicI32,
}

/// Go `MsgPipeRW`: one end of a [`msg_pipe`].
pub struct MsgPipeRW {
    w: mpsc::Sender<(Msg, oneshot::Sender<()>)>,
    r: Mutex<mpsc::Receiver<(Msg, oneshot::Sender<()>)>>,
    shared: Arc<PipeShared>,
}

/// Go `MsgPipe`: creates a message pipe. Reads on one end are matched with writes on the
/// other. The pipe is full-duplex, both ends implement [`MsgReadWriter`].
pub fn msg_pipe() -> (MsgPipeRW, MsgPipeRW) {
    let (c1_tx, c1_rx) = mpsc::channel(1);
    let (c2_tx, c2_rx) = mpsc::channel(1);
    let shared = Arc::new(PipeShared { closing: Signal::new(), closed: AtomicI32::new(0) });
    (
        MsgPipeRW { w: c1_tx, r: Mutex::new(c2_rx), shared: shared.clone() },
        MsgPipeRW { w: c2_tx, r: Mutex::new(c1_rx), shared },
    )
}

impl MsgPipeRW {
    /// Go `Close`: unblocks any pending reads and writes on both ends. Further calls to
    /// read or write fail with the pipe-closed error.
    pub fn close(&self) {
        if self.shared.closed.fetch_add(1, Ordering::SeqCst) + 1 != 1 {
            self.shared.closed.store(1, Ordering::SeqCst); // avoid overflow
            return;
        }
        self.shared.closing.fire();
    }
}

impl MsgWriter for MsgPipeRW {
    /// Go `WriteMsg`: sends a message on the pipe. It blocks until the receiver has consumed
    /// the message or the pipe is closed.
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if self.shared.closed.load(Ordering::SeqCst) == 0 {
                let (ack_tx, ack_rx) = oneshot::channel();
                tokio::select! {
                    r = self.w.send((msg, ack_tx)) => {
                        // The channel buffers one message; Go's is a rendezvous, so success
                        // is only reported once the reader has taken the message.
                        if r.is_ok() {
                            tokio::select! {
                                a = ack_rx => { if a.is_ok() { return Ok(()); } }
                                _ = self.shared.closing.wait() => {}
                            }
                        }
                    }
                    _ = self.shared.closing.wait() => {}
                }
            }
            Err(Error::PipeClosed)
        })
    }
}

impl MsgReader for MsgPipeRW {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move {
            if self.shared.closed.load(Ordering::SeqCst) == 0 {
                let mut r = self.r.lock().await;
                tokio::select! {
                    m = r.recv() => {
                        if let Some((msg, ack)) = m {
                            let _ = ack.send(());
                            return Ok(msg);
                        }
                    }
                    _ = self.shared.closing.wait() => {}
                }
            }
            Err(Error::PipeClosed)
        })
    }
}

/// Go `ExpectMsg`: reads a message from `r` and verifies that its code and encoded RLP
/// content match the provided values. If `content` is `None`, the payload is discarded and
/// not verified.
pub async fn expect_msg<T: Encodable + ?Sized>(r: &dyn MsgReader, code: u64, content: Option<&T>) -> Result<()> {
    expect_msg_raw(r, code, content.map(|c| quorum_rlp::encode(c))).await
}

/// [`expect_msg`] with an already encoded expected payload.
pub async fn expect_msg_raw(r: &dyn MsgReader, code: u64, content_enc: Option<Vec<u8>>) -> Result<()> {
    let msg = r.read_msg().await?;
    if msg.code != code {
        return Err(Error::Msg(format!("message code mismatch: got {}, expected {}", msg.code, code)));
    }
    let Some(content_enc) = content_enc else {
        return msg.discard();
    };
    if msg.size as usize != content_enc.len() {
        return Err(Error::Msg(format!("message size mismatch: got {}, want {}", msg.size, content_enc.len())));
    }
    if msg.payload != content_enc {
        return Err(Error::Msg(format!("message payload mismatch:\ngot:  {}\nwant: {}", hex::encode(&msg.payload), hex::encode(&content_enc))));
    }
    Ok(())
}
