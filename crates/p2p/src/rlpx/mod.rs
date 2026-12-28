//! Port of `p2p/rlpx`: the RLPx transport protocol (frame cipher, MAC and the EIP-8 / legacy
//! encryption handshake) on top of tokio streams.

use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use aes::{Aes128, Aes192, Aes256};
use quorum_crypto::{self as crypto, ecies, PrivateKey, PublicKey};
use quorum_rlp::{RawValue, RlpDecodable, RlpEncodable};
use std::fmt;
use std::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use tiny_keccak::{Hasher, Keccak};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::Mutex;

/// An AES block cipher of any key size accepted by Go's `aes.NewCipher` (16, 24 or 32 bytes).
#[derive(Clone)]
pub(crate) enum AesBlock {
    A128(Aes128),
    A192(Aes192),
    A256(Aes256),
}

impl AesBlock {
    fn new(key: &[u8]) -> Option<AesBlock> {
        Some(match key.len() {
            16 => AesBlock::A128(Aes128::new_from_slice(key).ok()?),
            24 => AesBlock::A192(Aes192::new_from_slice(key).ok()?),
            32 => AesBlock::A256(Aes256::new_from_slice(key).ok()?),
            _ => return None,
        })
    }

    fn encrypt_block(&self, b: &mut aes::Block) {
        match self {
            AesBlock::A128(c) => c.encrypt_block(b),
            AesBlock::A192(c) => c.encrypt_block(b),
            AesBlock::A256(c) => c.encrypt_block(b),
        }
    }
}

/// AES-CTR with a zero IV (Go `cipher.NewCTR(block, iv)`).
pub(crate) enum Ctr {
    A128(ctr::Ctr128BE<Aes128>),
    A192(ctr::Ctr128BE<Aes192>),
    A256(ctr::Ctr128BE<Aes256>),
}

impl Ctr {
    fn new(key: &[u8], iv: &[u8; 16]) -> Option<Ctr> {
        Some(match key.len() {
            16 => Ctr::A128(ctr::Ctr128BE::<Aes128>::new_from_slices(key, iv).ok()?),
            24 => Ctr::A192(ctr::Ctr128BE::<Aes192>::new_from_slices(key, iv).ok()?),
            32 => Ctr::A256(ctr::Ctr128BE::<Aes256>::new_from_slices(key, iv).ok()?),
            _ => return None,
        })
    }

    fn apply_keystream(&mut self, data: &mut [u8]) {
        match self {
            Ctr::A128(c) => c.apply_keystream(data),
            Ctr::A192(c) => c.apply_keystream(data),
            Ctr::A256(c) => c.apply_keystream(data),
        }
    }
}

const MAX_UINT24: usize = (u32::MAX >> 8) as usize;

const SSK_LEN: usize = 16; // ecies.MaxSharedKeyLength(pubKey) / 2
const SIG_LEN: usize = crypto::SIGNATURE_LENGTH;
const PUB_LEN: usize = 64; // 512 bit pubkey in uncompressed representation without format byte
const SHA_LEN: usize = 32; // hash length (for nonce etc)

const AUTH_MSG_LEN: usize = SIG_LEN + SHA_LEN + PUB_LEN + SHA_LEN + 1;
const AUTH_RESP_LEN: usize = PUB_LEN + SHA_LEN + 1;
const ECIES_OVERHEAD: usize = 65 /* pubkey */ + 16 /* IV */ + 32 /* MAC */;
/// Size of the encrypted pre-EIP-8 initiator handshake.
pub(crate) const ENC_AUTH_MSG_LEN: usize = AUTH_MSG_LEN + ECIES_OVERHEAD;
/// Size of the encrypted pre-EIP-8 handshake reply.
pub(crate) const ENC_AUTH_RESP_LEN: usize = AUTH_RESP_LEN + ECIES_OVERHEAD;

const ZERO_HEADER: [u8; 3] = [0xC2, 0x80, 0x80];

/// Errors of the transport; `Display` is the Go error text.
#[derive(Debug)]
pub enum Error {
    /// Go `io.EOF`.
    Eof,
    /// Go `io.ErrUnexpectedEOF`.
    UnexpectedEof,
    Io(std::io::Error),
    Msg(String),
}

impl Error {
    pub fn msg(s: impl Into<String>) -> Error {
        Error::Msg(s.into())
    }
    /// Go `errPlainMessageTooLarge`.
    pub fn is_plain_message_too_large(&self) -> bool {
        matches!(self, Error::Msg(m) if m == "message length >= 16MB")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Eof => f.write_str("EOF"),
            Error::UnexpectedEof => f.write_str("unexpected EOF"),
            Error::Io(e) => e.fmt(f),
            Error::Msg(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::UnexpectedEof,
            _ => Error::Io(e),
        }
    }
}

impl From<crypto::Error> for Error {
    fn from(e: crypto::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

impl From<ecies::Error> for Error {
    fn from(e: ecies::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

impl From<quorum_rlp::Error> for Error {
    fn from(e: quorum_rlp::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

/// Go `io.ReadFull` over an async reader: `Eof` when nothing was read, `UnexpectedEof` when
/// the stream ended in the middle of the buffer.
pub(crate) async fn read_full<R: AsyncRead + Unpin + ?Sized>(r: &mut R, buf: &mut [u8]) -> Result<(), Error> {
    let mut n = 0;
    while n < buf.len() {
        let m = r.read(&mut buf[n..]).await?;
        if m == 0 {
            return Err(if n == 0 { Error::Eof } else { Error::UnexpectedEof });
        }
        n += m;
    }
    Ok(())
}

/// An incremental hash whose running digest can be read without finalizing (Go `hash.Hash`).
pub trait MacHash: Send {
    fn write(&mut self, b: &[u8]);
    fn sum(&self) -> Vec<u8>;
}

/// Legacy Keccak-256 (`sha3.NewLegacyKeccak256`).
#[derive(Clone)]
pub struct Keccak256Mac(Keccak);

impl Default for Keccak256Mac {
    fn default() -> Self {
        Keccak256Mac(Keccak::v256())
    }
}

impl MacHash for Keccak256Mac {
    fn write(&mut self, b: &[u8]) {
        self.0.update(b);
    }
    fn sum(&self) -> Vec<u8> {
        let mut out = [0u8; 32];
        self.0.clone().finalize(&mut out);
        out.to_vec()
    }
}

/// Go `rlpx.Secrets`: the result of the encryption handshake.
pub struct Secrets {
    pub aes: Vec<u8>,
    pub mac: Vec<u8>,
    pub egress_mac: Box<dyn MacHash>,
    pub ingress_mac: Box<dyn MacHash>,
    pub remote: Option<PublicKey>,
}

/// Go `updateMAC`: reseeds the MAC and returns the first 16 bytes of the new digest.
fn update_mac(mac: &mut dyn MacHash, block: &AesBlock, seed: &[u8]) -> Vec<u8> {
    let mut aesbuf = aes::Block::clone_from_slice(&mac.sum()[..16]);
    block.encrypt_block(&mut aesbuf);
    for i in 0..16 {
        aesbuf[i] ^= seed[i];
    }
    mac.write(&aesbuf);
    mac.sum()[..16].to_vec()
}

/// The read half of Go's `handshakeState`.
pub(crate) struct ReadState {
    dec: Ctr,
    mac_cipher: AesBlock,
    ingress_mac: Box<dyn MacHash>,
}

/// The write half of Go's `handshakeState`.
pub(crate) struct WriteState {
    enc: Ctr,
    mac_cipher: AesBlock,
    egress_mac: Box<dyn MacHash>,
}

fn read_int24(b: &[u8]) -> u32 {
    (b[2] as u32) | (b[1] as u32) << 8 | (b[0] as u32) << 16
}

fn put_int24(v: u32, b: &mut [u8]) {
    b[0] = (v >> 16) as u8;
    b[1] = (v >> 8) as u8;
    b[2] = v as u8;
}

impl ReadState {
    /// Verifies the header MAC and decrypts the header; returns the frame size.
    pub(crate) fn read_header(&mut self, headbuf: &mut [u8; 32]) -> Result<usize, Error> {
        let should_mac = update_mac(&mut *self.ingress_mac, &self.mac_cipher, &headbuf[..16]);
        if !ct_eq(&should_mac, &headbuf[16..]) {
            return Err(Error::msg("bad header MAC"));
        }
        self.dec.apply_keystream(&mut headbuf[..16]); // first half is now decrypted
        Ok(read_int24(headbuf) as usize)
    }

    /// Verifies the frame MAC and decrypts the (padded) frame; returns the first `fsize` bytes.
    pub(crate) fn finish_frame(&mut self, mut framebuf: Vec<u8>, fsize: usize, mac: &[u8]) -> Result<Vec<u8>, Error> {
        self.ingress_mac.write(&framebuf);
        let fmacseed = self.ingress_mac.sum();
        let should_mac = update_mac(&mut *self.ingress_mac, &self.mac_cipher, &fmacseed);
        if !ct_eq(&should_mac, mac) {
            return Err(Error::msg("bad frame MAC"));
        }
        self.dec.apply_keystream(&mut framebuf);
        framebuf.truncate(fsize);
        Ok(framebuf)
    }

    /// Go `readFrame`.
    pub(crate) async fn read_frame<R: AsyncRead + Unpin + ?Sized>(&mut self, conn: &mut R) -> Result<Vec<u8>, Error> {
        let mut headbuf = [0u8; 32];
        read_full(conn, &mut headbuf).await?;
        let fsize = self.read_header(&mut headbuf)?;
        let mut rsize = fsize; // frame size rounded up to 16 byte boundary
        let padding = fsize % 16;
        if padding > 0 {
            rsize += 16 - padding;
        }
        let mut framebuf = vec![0u8; rsize];
        read_full(conn, &mut framebuf).await?;
        let mut mac = [0u8; 16];
        read_full(conn, &mut mac).await?;
        self.finish_frame(framebuf, fsize, &mac)
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

impl WriteState {
    /// Go `writeFrame`, producing the bytes to put on the wire.
    pub(crate) fn write_frame(&mut self, out: &mut Vec<u8>, code: u64, data: &[u8]) -> Result<(), Error> {
        let ptype = quorum_rlp::encode(&code);
        let fsize = ptype.len() + data.len();
        if fsize > MAX_UINT24 {
            return Err(Error::msg("message length >= 16MB"));
        }
        let mut headbuf = [0u8; 32];
        put_int24(fsize as u32, &mut headbuf);
        headbuf[3..6].copy_from_slice(&ZERO_HEADER);
        self.enc.apply_keystream(&mut headbuf[..16]); // first half is now encrypted

        let mac = update_mac(&mut *self.egress_mac, &self.mac_cipher, &headbuf[..16]);
        headbuf[16..].copy_from_slice(&mac);
        out.extend_from_slice(&headbuf);

        // Frame body: encrypted ptype + data + padding, with the ciphertext fed into the MAC.
        let start = out.len();
        out.extend_from_slice(&ptype);
        out.extend_from_slice(data);
        let padding = fsize % 16;
        if padding > 0 {
            out.extend(std::iter::repeat(0u8).take(16 - padding));
        }
        self.enc.apply_keystream(&mut out[start..]);
        self.egress_mac.write(&out[start..]);

        let fmacseed = self.egress_mac.sum();
        let mac = update_mac(&mut *self.egress_mac, &self.mac_cipher, &fmacseed);
        out.extend_from_slice(&mac);
        Ok(())
    }
}

/// Go `handshakeState`: the frame cipher and MAC state after the encryption handshake.
pub(crate) struct HandshakeState {
    pub(crate) rd: ReadState,
    pub(crate) wr: WriteState,
}

impl HandshakeState {
    /// Go `InitWithSecrets` (without the connection).
    pub(crate) fn new(sec: Secrets) -> HandshakeState {
        let macc = AesBlock::new(&sec.mac).expect("invalid MAC secret: crypto/aes: invalid key size");
        let iv = [0u8; 16];
        let enc = Ctr::new(&sec.aes, &iv).expect("invalid AES secret: crypto/aes: invalid key size");
        let dec = Ctr::new(&sec.aes, &iv).expect("invalid AES secret: crypto/aes: invalid key size");
        HandshakeState {
            rd: ReadState { dec, mac_cipher: macc.clone(), ingress_mac: sec.ingress_mac },
            wr: WriteState { enc, mac_cipher: macc, egress_mac: sec.egress_mac },
        }
    }
}

/// Go `snappy.Decode` / `snappy.DecodedLen` errors.
const SNAPPY_CORRUPT: &str = "snappy: corrupt input";

fn snappy_decoded_len(data: &[u8]) -> Result<usize, Error> {
    snap::raw::decompress_len(data).map_err(|_| Error::msg(SNAPPY_CORRUPT))
}

/// An RLPx connection: the frame/message layer on top of a byte stream. Reads and writes may
/// happen concurrently from different tasks.
pub struct Conn<T> {
    dial_dest: Option<PublicKey>,
    pre: Mutex<Option<T>>,
    rd: Mutex<Option<(ReadHalf<T>, ReadState)>>,
    wr: Mutex<Option<(WriteHalf<T>, WriteState)>>,
    snappy: AtomicBool,
}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Conn<T> {
    /// Go `NewConn`: wraps the stream. A `dial_dest` makes this the initiator side.
    pub fn new(conn: T, dial_dest: Option<PublicKey>) -> Conn<T> {
        Conn { dial_dest, pre: Mutex::new(Some(conn)), rd: Mutex::new(None), wr: Mutex::new(None), snappy: AtomicBool::new(false) }
    }

    /// Go `SetSnappy`: enables or disables snappy compression of messages.
    pub fn set_snappy(&self, snappy: bool) {
        self.snappy.store(snappy, Ordering::SeqCst);
    }

    /// Go `Handshake`: performs the handshake. This must be called before any data is written
    /// or read from the connection. Returns the remote static public key.
    pub async fn handshake(&self, prv: &PrivateKey) -> Result<PublicKey, Error> {
        let mut guard = self.pre.lock().await;
        let conn = guard.as_mut().expect("can't handshake twice");
        let sec = match &self.dial_dest {
            Some(dest) => initiator_enc_handshake(conn, prv, dest).await?,
            None => receiver_enc_handshake(conn, prv).await?,
        };
        let remote = sec.remote.expect("handshake yields the remote key");
        let stream = guard.take().unwrap();
        drop(guard);
        self.install(stream, HandshakeState::new(sec)).await;
        Ok(remote)
    }

    /// Go `InitWithSecrets`: installs the frame secrets, skipping the handshake.
    pub async fn init_with_secrets(&self, sec: Secrets) {
        let stream = self.pre.lock().await.take().expect("can't handshake twice");
        self.install(stream, HandshakeState::new(sec)).await;
    }

    async fn install(&self, stream: T, hs: HandshakeState) {
        let (r, w) = tokio::io::split(stream);
        *self.rd.lock().await = Some((r, hs.rd));
        *self.wr.lock().await = Some((w, hs.wr));
    }

    /// Go `Read`: reads a message from the connection. The returned data buffer is valid
    /// until the next call to `read`. Also returns the on-wire size of the message data.
    pub async fn read(&self) -> Result<(u64, Vec<u8>, usize), Error> {
        let mut g = self.rd.lock().await;
        let (conn, st) = g.as_mut().expect("can't ReadMsg before handshake");
        let frame = st.read_frame(conn).await?;
        let (code, data) = quorum_rlp::split_uint64(&frame).map_err(|e| Error::Msg(format!("invalid message code: {e}")))?;
        let wire_size = data.len();
        let mut data = data.to_vec();
        if self.snappy.load(Ordering::SeqCst) {
            let actual = snappy_decoded_len(&data)?;
            if actual > MAX_UINT24 {
                return Err(Error::msg("message length >= 16MB"));
            }
            data = snap::raw::Decoder::new().decompress_vec(&data).map_err(|_| Error::msg(SNAPPY_CORRUPT))?;
        }
        Ok((code, data, wire_size))
    }

    /// Go `Write`: writes a message to the connection. Returns the written size of the
    /// message data.
    pub async fn write(&self, code: u64, data: &[u8]) -> Result<u32, Error> {
        let mut g = self.wr.lock().await;
        let (conn, st) = g.as_mut().expect("can't WriteMsg before handshake");
        if data.len() > MAX_UINT24 {
            return Err(Error::msg("message length >= 16MB"));
        }
        let compressed;
        let data = if self.snappy.load(Ordering::SeqCst) {
            compressed = snap::raw::Encoder::new().compress_vec(data).map_err(|e| Error::Msg(e.to_string()))?;
            &compressed[..]
        } else {
            data
        };
        let wire_size = data.len() as u32;
        let mut out = Vec::with_capacity(data.len() + 64);
        st.write_frame(&mut out, code, data)?;
        conn.write_all(&out).await?;
        Ok(wire_size)
    }

    /// Go `Close`: shuts the connection down. The socket itself is released when the `Conn`
    /// is dropped.
    pub async fn close(&self) -> Result<(), Error> {
        if let Some((w, _)) = self.wr.lock().await.as_mut() {
            w.shutdown().await?;
        } else if let Some(c) = self.pre.lock().await.as_mut() {
            c.shutdown().await?;
        }
        Ok(())
    }

    /// Reads and discards raw bytes from the read half until the remote closes the connection
    /// (EOF or a read error) or `timeout` elapses. Returns true if the remote closed first.
    ///
    /// Go's `Peer.readLoop` keeps reading until the socket is closed, so an arriving message
    /// is consumed even while `rlpxTransport.close` is writing the disconnect frame and
    /// closing the connection. Rust's peer read loop exits as soon as `closed` fires, leaving
    /// any in-flight input unread in the kernel receive queue; closing the socket then makes
    /// Linux send RST instead of a clean FIN, and the peer's in-flight write fails (e.g.
    /// `broken pipe`) before it observes the disconnect reason. Draining after the DISC frame
    /// and half-close keeps the socket open until the peer has read the frame and closed.
    pub async fn drain(&self, timeout: Duration) -> bool {
        let mut g = self.rd.lock().await;
        let Some((conn, _)) = g.as_mut() else {
            return true;
        };
        let mut buf = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, conn.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return true,
                Ok(Ok(_)) => continue,
                Err(_) => return false,
            }
        }
    }
}

/// Go `encHandshake`: the state of an ongoing handshake.
struct EncHandshake {
    initiator: bool,
    remote: Option<ecies::PublicKey>, // remote-pubk
    init_nonce: Vec<u8>,
    resp_nonce: Vec<u8>, // nonce
    random_priv_key: Option<ecies::PrivateKey>, // ecdhe-random
    remote_random_pub: Option<ecies::PublicKey>, // ecdhe-random-pubk
}

/// Go `authMsgV4`: the RLPx v4 authentication message (EIP-8 forward compatible).
#[derive(Clone, Debug, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlpx.authMsgV4")]
pub(crate) struct AuthMsgV4 {
    /// Whether the read packet had plain (pre-EIP-8) format.
    #[rlp(skip)]
    pub(crate) got_plain: bool,
    #[rlp(go_name = "Signature")]
    pub(crate) signature: [u8; SIG_LEN],
    #[rlp(go_name = "InitiatorPubkey")]
    pub(crate) initiator_pubkey: [u8; PUB_LEN],
    #[rlp(go_name = "Nonce")]
    pub(crate) nonce: [u8; SHA_LEN],
    #[rlp(go_name = "Version")]
    pub(crate) version: u64,
    /// Ignore additional fields (forward-compatibility).
    #[rlp(tail, go_name = "Rest")]
    pub(crate) rest: Vec<RawValue>,
}

/// Go `authRespV4`: the RLPx v4 handshake response.
#[derive(Clone, Debug, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlpx.authRespV4")]
pub(crate) struct AuthRespV4 {
    #[rlp(go_name = "RandomPubkey")]
    pub(crate) random_pubkey: [u8; PUB_LEN],
    #[rlp(go_name = "Nonce")]
    pub(crate) nonce: [u8; SHA_LEN],
    #[rlp(go_name = "Version")]
    pub(crate) version: u64,
    #[rlp(tail, go_name = "Rest")]
    pub(crate) rest: Vec<RawValue>,
}

impl Default for AuthMsgV4 {
    fn default() -> Self {
        AuthMsgV4 { got_plain: false, signature: [0; SIG_LEN], initiator_pubkey: [0; PUB_LEN], nonce: [0; SHA_LEN], version: 0, rest: vec![] }
    }
}

impl Default for AuthRespV4 {
    fn default() -> Self {
        AuthRespV4 { random_pubkey: [0; PUB_LEN], nonce: [0; SHA_LEN], version: 0, rest: vec![] }
    }
}

/// Go `plainDecoder`.
pub(crate) trait PlainDecoder: quorum_rlp::Decodable {
    fn decode_plain(&mut self, input: &[u8]);
}

impl PlainDecoder for AuthMsgV4 {
    /// Go `authMsgV4.decodePlain`: decodes the pre-EIP-8 format.
    fn decode_plain(&mut self, input: &[u8]) {
        let mut n = SIG_LEN.min(input.len());
        self.signature[..n].copy_from_slice(&input[..n]);
        n += SHA_LEN; // skip sha3(initiator-ephemeral-pubk)
        let k = PUB_LEN.min(input.len().saturating_sub(n));
        self.initiator_pubkey[..k].copy_from_slice(&input[n..n + k]);
        n += k;
        let k = SHA_LEN.min(input.len().saturating_sub(n));
        self.nonce[..k].copy_from_slice(&input[n..n + k]);
        self.version = 4;
        self.got_plain = true;
    }
}

impl PlainDecoder for AuthRespV4 {
    fn decode_plain(&mut self, input: &[u8]) {
        let n = PUB_LEN.min(input.len());
        self.random_pubkey[..n].copy_from_slice(&input[..n]);
        let k = SHA_LEN.min(input.len().saturating_sub(n));
        self.nonce[..k].copy_from_slice(&input[n..n + k]);
        self.version = 4;
    }
}

fn xor(one: &[u8], other: &[u8]) -> Vec<u8> {
    one.iter().zip(other.iter()).map(|(a, b)| a ^ b).collect()
}

fn keccak(parts: &[&[u8]]) -> Vec<u8> {
    crypto::keccak256_concat(parts).0.to_vec()
}

impl EncHandshake {
    fn new(initiator: bool) -> EncHandshake {
        EncHandshake { initiator, remote: None, init_nonce: vec![], resp_nonce: vec![], random_priv_key: None, remote_random_pub: None }
    }

    /// Go `secrets`: extracts the connection secrets from the handshake values.
    fn secrets(&self, auth: &[u8], auth_resp: &[u8]) -> Result<Secrets, Error> {
        let ecdhe_secret = self
            .random_priv_key
            .as_ref()
            .ok_or_else(|| Error::msg("no ephemeral key"))?
            .generate_shared(self.remote_random_pub.as_ref().ok_or_else(|| Error::msg("no remote ephemeral key"))?, SSK_LEN, SSK_LEN)?;

        // derive base secrets from ephemeral key agreement
        let shared_secret = keccak(&[&ecdhe_secret, &keccak(&[&self.resp_nonce, &self.init_nonce])]);
        let aes_secret = keccak(&[&ecdhe_secret, &shared_secret]);
        let mac = keccak(&[&ecdhe_secret, &aes_secret]);
        let remote = self.remote.as_ref().map(|r| r.export_ecdsa());

        // setup sha3 instances for the MACs
        let mut mac1 = Keccak256Mac::default();
        mac1.write(&xor(&mac, &self.resp_nonce));
        mac1.write(auth);
        let mut mac2 = Keccak256Mac::default();
        mac2.write(&xor(&mac, &self.init_nonce));
        mac2.write(auth_resp);
        let (egress, ingress): (Box<dyn MacHash>, Box<dyn MacHash>) =
            if self.initiator { (Box::new(mac1), Box::new(mac2)) } else { (Box::new(mac2), Box::new(mac1)) };
        Ok(Secrets { aes: aes_secret, mac, egress_mac: egress, ingress_mac: ingress, remote })
    }

    /// Go `staticSharedSecret`: returns the static shared secret, the result of key agreement
    /// between the local and remote static node key.
    fn static_shared_secret(&self, prv: &PrivateKey) -> Result<Vec<u8>, Error> {
        Ok(ecies::PrivateKey::import_ecdsa(prv).generate_shared(self.remote.as_ref().ok_or_else(|| Error::msg("no remote key"))?, SSK_LEN, SSK_LEN)?)
    }

    /// Go `handleAuthMsg`: the receiver side.
    fn handle_auth_msg(&mut self, msg: &AuthMsgV4, prv: &PrivateKey) -> Result<(), Error> {
        // Import the remote identity.
        let rpub = import_public_key(&msg.initiator_pubkey)?;
        self.init_nonce = msg.nonce.to_vec();
        self.remote = Some(rpub);

        // Generate random keypair for ECDH. If a private key is already set, the handshake is
        // being driven by a test.
        if self.random_priv_key.is_none() {
            self.random_priv_key = Some(ecies::PrivateKey::generate(None));
        }

        // Check the signature.
        let token = self.static_shared_secret(prv)?;
        let signed_msg = xor(&token, &self.init_nonce);
        let remote_random_pub = crypto::ecrecover(&signed_msg, &msg.signature)?;
        self.remote_random_pub = import_public_key(&remote_random_pub).ok();
        Ok(())
    }

    /// Go `makeAuthMsg`: the initiator side.
    fn make_auth_msg(&mut self, prv: &PrivateKey) -> Result<AuthMsgV4, Error> {
        // Generate random initiator nonce.
        let mut nonce = vec![0u8; SHA_LEN];
        getrandom::fill(&mut nonce).map_err(|e| Error::Msg(e.to_string()))?;
        self.init_nonce = nonce;
        // Generate random keypair to for ECDH.
        self.random_priv_key = Some(ecies::PrivateKey::generate(None));

        // Sign known message: static-shared-secret ^ nonce
        let token = self.static_shared_secret(prv)?;
        let signed = xor(&token, &self.init_nonce);
        let signature = crypto::sign(&signed, &self.random_priv_key.as_ref().unwrap().export_ecdsa())?;

        let mut msg = AuthMsgV4::default();
        msg.signature = signature;
        msg.initiator_pubkey.copy_from_slice(&prv.public_key().to_uncompressed()[1..]);
        msg.nonce.copy_from_slice(&self.init_nonce);
        msg.version = 4;
        Ok(msg)
    }

    fn handle_auth_resp(&mut self, msg: &AuthRespV4) -> Result<(), Error> {
        self.resp_nonce = msg.nonce.to_vec();
        self.remote_random_pub = Some(import_public_key(&msg.random_pubkey)?);
        Ok(())
    }

    fn make_auth_resp(&mut self) -> Result<AuthRespV4, Error> {
        // Generate random nonce.
        let mut nonce = vec![0u8; SHA_LEN];
        getrandom::fill(&mut nonce).map_err(|e| Error::Msg(e.to_string()))?;
        self.resp_nonce = nonce;

        let mut msg = AuthRespV4::default();
        msg.nonce.copy_from_slice(&self.resp_nonce);
        msg.random_pubkey.copy_from_slice(&self.random_priv_key.as_ref().unwrap().public.key.to_uncompressed()[1..]);
        msg.version = 4;
        Ok(msg)
    }
}

impl AuthRespV4 {
    /// Go `authRespV4.sealPlain`.
    fn seal_plain(&self, hs: &EncHandshake) -> Result<Vec<u8>, Error> {
        let mut buf = vec![0u8; AUTH_RESP_LEN];
        buf[..PUB_LEN].copy_from_slice(&self.random_pubkey);
        buf[PUB_LEN..PUB_LEN + SHA_LEN].copy_from_slice(&self.nonce);
        Ok(ecies::encrypt(hs.remote.as_ref().ok_or_else(|| Error::msg("no remote key"))?, &buf, &[], &[])?)
    }
}

/// Go `sealEIP8`: encodes and encrypts the message with random padding.
fn seal_eip8<M: quorum_rlp::Encodable>(msg: &M, h: &EncHandshake) -> Result<Vec<u8>, Error> {
    let mut buf = quorum_rlp::encode(msg);
    // Pad with random amount of data. the amount needs to be at least 100 bytes to make the
    // message distinguishable from pre-EIP-8 handshakes.
    let mut r = [0u8; 2];
    getrandom::fill(&mut r).map_err(|e| Error::Msg(e.to_string()))?;
    let pad_len = 100 + (u16::from_be_bytes(r) as usize) % 200;
    buf.extend(std::iter::repeat(0u8).take(pad_len));
    let prefix = ((buf.len() + ECIES_OVERHEAD) as u16).to_be_bytes();
    let enc = ecies::encrypt(h.remote.as_ref().ok_or_else(|| Error::msg("no remote key"))?, &buf, &[], &prefix)?;
    let mut out = prefix.to_vec();
    out.extend_from_slice(&enc);
    Ok(out)
}

/// Go `readHandshakeMsg`: reads an encrypted handshake message, decoding it into `msg`.
/// Returns the raw bytes read (the ciphertext needed for MAC setup).
async fn read_handshake_msg<M: PlainDecoder + Default, R: AsyncRead + Unpin + ?Sized>(
    msg: &mut M,
    plain_size: usize,
    prv: &PrivateKey,
    r: &mut R,
) -> Result<Vec<u8>, Error> {
    let mut buf = vec![0u8; plain_size];
    read_full(r, &mut buf).await?;
    // Attempt decoding pre-EIP-8 "plain" format.
    let key = ecies::PrivateKey::import_ecdsa(prv);
    if let Ok(dec) = key.decrypt(&buf, &[], &[]) {
        msg.decode_plain(&dec);
        return Ok(buf);
    }
    // Could be EIP-8 format, try that.
    let prefix = [buf[0], buf[1]];
    let size = u16::from_be_bytes(prefix) as usize;
    if size < plain_size {
        return Err(Error::Msg(format!("size underflow, need at least {plain_size} bytes")));
    }
    buf.resize(size + 2, 0);
    read_full(r, &mut buf[plain_size..]).await?;
    let dec = key.decrypt(&buf[2..], &[], &prefix)?;
    // Can't use rlp.DecodeBytes here because it rejects trailing data (forward-compatibility).
    let mut s = quorum_rlp::Stream::from_bytes(&dec, 0);
    *msg = s.decode::<M>()?;
    Ok(buf)
}

/// Go `importPublicKey`: converts the given 64 or 65 byte slice into a public key.
fn import_public_key(pub_key: &[u8]) -> Result<ecies::PublicKey, Error> {
    let pub65: Vec<u8> = match pub_key.len() {
        64 => {
            // pubkey is 64 bytes: prepend 0x04 for the uncompressed format
            let mut v = vec![0x04];
            v.extend_from_slice(pub_key);
            v
        }
        65 => pub_key.to_vec(),
        n => return Err(Error::Msg(format!("invalid public key length {n} (expect 64/65)"))),
    };
    // TODO: fewer pointless conversions (Go comment)
    let pub_ = crypto::unmarshal_pubkey(&pub65)?;
    Ok(ecies::PublicKey::import_ecdsa(&pub_))
}

/// Go `initiatorEncHandshake`.
async fn initiator_enc_handshake<T: AsyncRead + AsyncWrite + Unpin + ?Sized>(
    conn: &mut T,
    prv: &PrivateKey,
    remote: &PublicKey,
) -> Result<Secrets, Error> {
    let mut h = EncHandshake::new(true);
    h.remote = Some(ecies::PublicKey::import_ecdsa(remote));
    let auth_msg = h.make_auth_msg(prv)?;
    let auth_packet = seal_eip8(&auth_msg, &h)?;
    conn.write_all(&auth_packet).await?;

    let mut auth_resp_msg = AuthRespV4::default();
    let auth_resp_packet = read_handshake_msg(&mut auth_resp_msg, ENC_AUTH_RESP_LEN, prv, conn).await?;
    h.handle_auth_resp(&auth_resp_msg)?;
    h.secrets(&auth_packet, &auth_resp_packet)
}

/// Go `receiverEncHandshake`.
async fn receiver_enc_handshake<T: AsyncRead + AsyncWrite + Unpin + ?Sized>(conn: &mut T, prv: &PrivateKey) -> Result<Secrets, Error> {
    let mut auth_msg = AuthMsgV4::default();
    let auth_packet = read_handshake_msg(&mut auth_msg, ENC_AUTH_MSG_LEN, prv, conn).await?;
    let mut h = EncHandshake::new(false);
    h.handle_auth_msg(&auth_msg, prv)?;

    let auth_resp_msg = h.make_auth_resp()?;
    let auth_resp_packet = if auth_msg.got_plain { auth_resp_msg.seal_plain(&h)? } else { seal_eip8(&auth_resp_msg, &h)? };
    conn.write_all(&auth_resp_packet).await?;
    h.secrets(&auth_packet, &auth_resp_packet)
}

#[cfg(test)]
mod tests;
