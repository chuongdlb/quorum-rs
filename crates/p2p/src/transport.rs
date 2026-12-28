//! Port of `p2p/transport.go`: the RLPx transport and the protocol handshake.

use crate::message::{send, Msg, MsgReadWriter, MsgReader, MsgWriter};
use crate::metrics;
use crate::peer::{BASE_PROTOCOL_MAX_MSG_SIZE, DISC_MSG, HANDSHAKE_MSG, SNAPPY_PROTOCOL_VERSION};
use crate::peer_error::{DiscReason, Error, Result};
use crate::protocol::Cap;
use crate::rlpx;
use crate::util::BoxFuture;
use quorum_crypto::{PrivateKey, PublicKey};
use quorum_rlp::{RawValue, RlpDecodable, RlpEncodable};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DISC_WRITE_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum time to keep draining inbound data after a disconnect frame was written, waiting
/// for the remote peer to read it and close its side of the connection.
pub(crate) const DISC_LINGER_TIMEOUT: Duration = Duration::from_secs(1);
/// Go `frameReadTimeout`: the maximum time a read of a single message may take.
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Go `frameWriteTimeout`.
pub const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(20);

/// A byte stream usable as an RLPx connection (`net.Conn`).
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A boxed connection stream.
pub type BoxStream = Box<dyn Stream>;

/// Go `protoHandshake`: the RLP structure of the protocol handshake (Hello message).
#[derive(Clone, Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "p2p.protoHandshake")]
pub struct ProtoHandshake {
    #[rlp(go_name = "Version")]
    pub version: u64,
    #[rlp(go_name = "Name")]
    pub name: String,
    #[rlp(go_name = "Caps")]
    pub caps: Vec<Cap>,
    #[rlp(go_name = "ListenPort")]
    pub listen_port: u64,
    /// secp256k1 public key
    #[rlp(go_name = "ID")]
    pub id: Vec<u8>,
    /// Ignore additional fields (for forward compatibility).
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `transport`: the connection abstraction used by the server.
pub trait Transport: MsgReadWriter {
    fn do_enc_handshake<'a>(&'a self, prv: &'a PrivateKey) -> BoxFuture<'a, Result<PublicKey>>;
    fn do_proto_handshake<'a>(&'a self, our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake>>;
    /// Go `close(err)`: sends a disconnect message (unless the reason is a network error)
    /// and closes the connection.
    fn close<'a>(&'a self, err: &'a Error) -> BoxFuture<'a, ()>;
}

/// Go `rlpxTransport`.
pub struct RlpxTransport {
    conn: rlpx::Conn<BoxStream>,
}

/// Go `newRLPX`: wraps a stream in an RLPx transport.
pub fn new_rlpx(conn: BoxStream, dial_dest: Option<PublicKey>) -> RlpxTransport {
    RlpxTransport { conn: rlpx::Conn::new(conn, dial_dest) }
}

fn io_timeout() -> Error {
    Error::Io("i/o timeout".into())
}

impl RlpxTransport {
    /// Go `conn.InitWithSecrets` (used by tests to skip the encryption handshake).
    pub async fn init_with_secrets(&self, sec: rlpx::Secrets) {
        self.conn.init_with_secrets(sec).await
    }
}

impl MsgReader for RlpxTransport {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg>> {
        Box::pin(async move {
            // A timed out read leaves the cipher state undefined, so the error is fatal for
            // the connection, as in Go.
            let (code, data, wire_size) = match tokio::time::timeout(FRAME_READ_TIMEOUT, self.conn.read()).await {
                Ok(r) => r?,
                Err(_) => return Err(io_timeout()),
            };
            Ok(Msg {
                received_at: Some(Instant::now()),
                code,
                size: data.len() as u32,
                meter_size: wire_size as u32,
                payload: data,
                ..Default::default()
            })
        })
    }
}

impl MsgWriter for RlpxTransport {
    fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let payload = &msg.payload[..(msg.size as usize).min(msg.payload.len())];
            if payload.len() < msg.size as usize {
                return Err(Error::UnexpectedEof);
            }
            let size = match tokio::time::timeout(FRAME_WRITE_TIMEOUT, self.conn.write(msg.code, payload)).await {
                Ok(r) => r?,
                Err(_) => return Err(io_timeout()),
            };
            if metrics::enabled() && !msg.meter_cap.name.is_empty() {
                // don't meter non-subprotocol messages
                let m = format!("{}/{}/{}/{:#04x}", metrics::EGRESS_METER_NAME, msg.meter_cap.name, msg.meter_cap.version, msg.meter_code);
                metrics::meter(&m).mark(size as i64);
                metrics::meter(&format!("{m}/packets")).mark(1);
            }
            Ok(())
        })
    }
}

impl Transport for RlpxTransport {
    fn do_enc_handshake<'a>(&'a self, prv: &'a PrivateKey) -> BoxFuture<'a, Result<PublicKey>> {
        Box::pin(async move {
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, self.conn.handshake(prv)).await {
                Ok(r) => Ok(r?),
                Err(_) => Err(io_timeout()),
            }
        })
    }

    fn do_proto_handshake<'a>(&'a self, our: &'a ProtoHandshake) -> BoxFuture<'a, Result<ProtoHandshake>> {
        Box::pin(async move {
            // Writing our handshake happens concurrently with reading the remote handshake,
            // because the remote side may not read until it has written its own.
            let (werr, their) = tokio::join!(send(self, HANDSHAKE_MSG, our), read_protocol_handshake(self));
            let their = their?;
            if let Err(e) = werr {
                return Err(Error::Msg(format!("write error: {e}")));
            }
            self.conn.set_snappy(their.version >= SNAPPY_PROTOCOL_VERSION);
            Ok(their)
        })
    }

    fn close<'a>(&'a self, err: &'a Error) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // Tell the remote end why we're disconnecting if possible. We only bother doing
            // this if the underlying connection supports setting a timeout.
            let mut sent_disc = false;
            if let Error::Disc(r) = err {
                if *r != DiscReason::DiscNetworkError {
                    let mut payload = Vec::new();
                    quorum_rlp::encode_list(&mut payload, |o| quorum_rlp::Encodable::rlp_append(r, o));
                    let _ = tokio::time::timeout(DISC_WRITE_TIMEOUT, self.conn.write(DISC_MSG, &payload)).await;
                    sent_disc = true;
                }
            }
            let _ = self.conn.close().await;
            if sent_disc {
                // Half-closing the write side sends the DISC frame followed by FIN, while the
                // socket stays open to consume any input the remote already had in flight.
                // Dropping it with unread data would send RST and could make the remote's
                // in-flight write fail before it reads why it was disconnected.
                let _ = self.conn.drain(DISC_LINGER_TIMEOUT).await;
            }
        })
    }
}

/// Go `rlp.Decode(msg.Payload, &[1]DiscReason)` with ignored errors: a malformed payload
/// yields `DiscRequested`.
pub(crate) fn decode_disc_reason(payload: &[u8]) -> DiscReason {
    let mut s = quorum_rlp::Stream::from_bytes(payload, 0);
    if s.list().is_err() {
        return DiscReason(0);
    }
    s.decode::<DiscReason>().unwrap_or(DiscReason(0))
}

/// Go `readProtocolHandshake`.
pub(crate) async fn read_protocol_handshake(rw: &dyn MsgReader) -> Result<ProtoHandshake> {
    let msg = rw.read_msg().await?;
    if msg.size > BASE_PROTOCOL_MAX_MSG_SIZE {
        return Err(Error::msg("message too big"));
    }
    if msg.code == DISC_MSG {
        // Disconnect before protocol handshake is valid according to the spec and we send it
        // ourself if the post-handshake checks fail. We can't return the reason directly,
        // because it is returned as an error from Peer.run.
        return Err(Error::Disc(decode_disc_reason(&msg.payload)));
    }
    if msg.code != HANDSHAKE_MSG {
        return Err(Error::Msg(format!("expected handshake, got {:x}", msg.code)));
    }
    let hs: ProtoHandshake = msg.decode()?;
    if hs.id.len() != 64 || !quorum_common::bitutil::test_bytes(&hs.id) {
        return Err(Error::Disc(DiscReason::DiscInvalidIdentity));
    }
    Ok(hs)
}
