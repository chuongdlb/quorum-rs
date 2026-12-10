//! Port of `p2p/discover/v4wire`: the Node Discovery Protocol v4 wire format.

use crate::enode::ID;
use crate::enr::Record;
use quorum_crypto::{self as crypto, PrivateKey, PublicKey};
use quorum_rlp::{Decodable, Encodable, RawValue, RlpDecodable, RlpEncodable};
use std::net::{IpAddr, SocketAddr};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PING_PACKET: u8 = 1; // zero is 'reserved'
pub const PONG_PACKET: u8 = 2;
pub const FINDNODE_PACKET: u8 = 3;
pub const NEIGHBORS_PACKET: u8 = 4;
pub const ENR_REQUEST_PACKET: u8 = 5;
pub const ENR_RESPONSE_PACKET: u8 = 6;

/// Go `MaxNeighbors`: the maximum number of neighbors in a single packet (keeps it below 1280
/// bytes).
pub const MAX_NEIGHBORS: usize = 12;

/// Go `Pubkey`: an encoded 64-byte secp256k1 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Pubkey(pub [u8; 64]);

impl Default for Pubkey {
    fn default() -> Self {
        Pubkey([0; 64])
    }
}

impl Pubkey {
    /// Go `Pubkey.ID`: the node ID derived from the key.
    pub fn id(&self) -> ID {
        ID(crypto::keccak256(&self.0).0)
    }
}

impl Encodable for Pubkey {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        Encodable::rlp_append(&self.0, out)
    }
    fn rlp_nil_kind() -> quorum_rlp::Kind {
        quorum_rlp::Kind::String
    }
}

impl Decodable for Pubkey {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        <[u8; 64] as Decodable>::rlp_decode(buf).map(Pubkey)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "v4wire.Pubkey".into()
    }
    fn rlp_nil_kind() -> quorum_rlp::Kind {
        quorum_rlp::Kind::String
    }
}

/// Go `Endpoint`: an IP address and ports; the IP has length 4 (IPv4) or 16 (IPv6).
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Endpoint")]
pub struct Endpoint {
    #[rlp(go_name = "IP")]
    pub ip: Vec<u8>,
    /// for discovery protocol
    #[rlp(go_name = "UDP")]
    pub udp: u16,
    /// for RLPx protocol
    #[rlp(go_name = "TCP")]
    pub tcp: u16,
}

impl Endpoint {
    /// Go `NewEndpoint`.
    pub fn new(addr: &SocketAddr, tcp_port: u16) -> Endpoint {
        let ip = match addr.ip() {
            IpAddr::V4(a) => a.octets().to_vec(),
            IpAddr::V6(a) => match a.to_ipv4_mapped() {
                Some(v4) => v4.octets().to_vec(),
                None => a.octets().to_vec(),
            },
        };
        Endpoint { ip, udp: addr.port(), tcp: tcp_port }
    }

    /// The IP as an address, when it has a valid length.
    pub fn ip_addr(&self) -> Option<IpAddr> {
        ip_from_bytes(&self.ip)
    }
}

/// Go `net.IP` bytes to an address (4 -> IPv4, 16 -> IPv6 as is, other lengths invalid).
pub fn ip_from_bytes(b: &[u8]) -> Option<IpAddr> {
    match b.len() {
        4 => Some(IpAddr::from(<[u8; 4]>::try_from(b).unwrap())),
        16 => Some(IpAddr::from(<[u8; 16]>::try_from(b).unwrap())),
        _ => None,
    }
}

/// Go `Node`: an entry of a Neighbors packet.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Node")]
pub struct Node {
    #[rlp(go_name = "IP")]
    pub ip: Vec<u8>,
    #[rlp(go_name = "UDP")]
    pub udp: u16,
    #[rlp(go_name = "TCP")]
    pub tcp: u16,
    #[rlp(go_name = "ID")]
    pub id: Pubkey,
}

/// Go `Ping`.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Ping")]
pub struct Ping {
    #[rlp(go_name = "Version")]
    pub version: u64,
    #[rlp(go_name = "From")]
    pub from: Endpoint,
    #[rlp(go_name = "To")]
    pub to: Endpoint,
    #[rlp(go_name = "Expiration")]
    pub expiration: u64,
    /// Ignore additional fields (for forward compatibility).
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `Pong`.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Pong")]
pub struct Pong {
    #[rlp(go_name = "To")]
    pub to: Endpoint,
    /// This contains the hash of the ping packet.
    #[rlp(go_name = "ReplyTok")]
    pub reply_tok: Vec<u8>,
    /// Absolute timestamp at which the packet becomes invalid.
    #[rlp(go_name = "Expiration")]
    pub expiration: u64,
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `Findnode`.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Findnode")]
pub struct Findnode {
    #[rlp(go_name = "Target")]
    pub target: Pubkey,
    #[rlp(go_name = "Expiration")]
    pub expiration: u64,
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `Neighbors`.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.Neighbors")]
pub struct Neighbors {
    #[rlp(go_name = "Nodes")]
    pub nodes: Vec<Node>,
    #[rlp(go_name = "Expiration")]
    pub expiration: u64,
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `ENRRequest`.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.ENRRequest")]
pub struct EnrRequest {
    #[rlp(go_name = "Expiration")]
    pub expiration: u64,
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `ENRResponse`.
#[derive(Clone, Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v4wire.ENRResponse")]
pub struct EnrResponse {
    /// Hash of the enrRequest packet.
    #[rlp(go_name = "ReplyTok")]
    pub reply_tok: Vec<u8>,
    #[rlp(go_name = "Record")]
    pub record: Record,
    #[rlp(tail, go_name = "Rest")]
    pub rest: Vec<RawValue>,
}

/// Go `Packet`.
#[derive(Clone, Debug, PartialEq)]
pub enum Packet {
    Ping(Ping),
    Pong(Pong),
    Findnode(Findnode),
    Neighbors(Neighbors),
    EnrRequest(EnrRequest),
    EnrResponse(EnrResponse),
}

impl Packet {
    /// Go `Name`.
    pub fn name(&self) -> &'static str {
        match self {
            Packet::Ping(_) => "PING/v4",
            Packet::Pong(_) => "PONG/v4",
            Packet::Findnode(_) => "FINDNODE/v4",
            Packet::Neighbors(_) => "NEIGHBORS/v4",
            Packet::EnrRequest(_) => "ENRREQUEST/v4",
            Packet::EnrResponse(_) => "ENRRESPONSE/v4",
        }
    }

    /// Go `Kind`.
    pub fn kind(&self) -> u8 {
        match self {
            Packet::Ping(_) => PING_PACKET,
            Packet::Pong(_) => PONG_PACKET,
            Packet::Findnode(_) => FINDNODE_PACKET,
            Packet::Neighbors(_) => NEIGHBORS_PACKET,
            Packet::EnrRequest(_) => ENR_REQUEST_PACKET,
            Packet::EnrResponse(_) => ENR_RESPONSE_PACKET,
        }
    }

    fn encode_body(&self) -> Vec<u8> {
        match self {
            Packet::Ping(p) => quorum_rlp::encode(p),
            Packet::Pong(p) => quorum_rlp::encode(p),
            Packet::Findnode(p) => quorum_rlp::encode(p),
            Packet::Neighbors(p) => quorum_rlp::encode(p),
            Packet::EnrRequest(p) => quorum_rlp::encode(p),
            Packet::EnrResponse(p) => quorum_rlp::encode(p),
        }
    }
}

impl Ping {
    /// Go `ENRSeq`.
    pub fn enr_seq(&self) -> u64 {
        seq_from_tail(&self.rest)
    }
}

impl Pong {
    /// Go `ENRSeq`.
    pub fn enr_seq(&self) -> u64 {
        seq_from_tail(&self.rest)
    }
}

/// Go `Expired`: `time.Unix(int64(ts), 0).Before(time.Now())`.
pub fn expired(ts: u64) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i128).unwrap_or(0);
    (ts as i64 as i128) * 1_000_000_000 < now
}

fn seq_from_tail(tail: &[RawValue]) -> u64 {
    if tail.is_empty() {
        return 0;
    }
    quorum_rlp::decode::<u64>(&tail[0].0).unwrap_or(0)
}

const MAC_SIZE: usize = 32;
const SIG_SIZE: usize = crypto::SIGNATURE_LENGTH;
/// Space of packet frame data.
pub const HEAD_SIZE: usize = MAC_SIZE + SIG_SIZE;

/// Errors of [`decode`] / [`encode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Go `ErrPacketTooSmall`.
    PacketTooSmall,
    /// Go `ErrBadHash`.
    BadHash,
    /// Go `ErrBadPoint`.
    BadPoint,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::PacketTooSmall => f.write_str("too small"),
            Error::BadHash => f.write_str("bad hash"),
            Error::BadPoint => f.write_str("invalid curve point"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

/// The result of a failed [`decode`] carries the sender key / hash when they were already known
/// (Go returns them alongside the error).
#[derive(Clone, Debug)]
pub struct DecodeError {
    pub err: Error,
    pub from_key: Pubkey,
    pub hash: Vec<u8>,
}

/// Go `Decode`: reads a discovery v4 packet. Returns the packet, the sender's public key and
/// the packet hash.
pub fn decode(input: &[u8]) -> Result<(Packet, Pubkey, Vec<u8>), DecodeError> {
    if input.len() < HEAD_SIZE + 1 {
        return Err(DecodeError { err: Error::PacketTooSmall, from_key: Pubkey::default(), hash: vec![] });
    }
    let (hash, sig, sigdata) = (&input[..MAC_SIZE], &input[MAC_SIZE..HEAD_SIZE], &input[HEAD_SIZE..]);
    let shouldhash = crypto::keccak256(&input[MAC_SIZE..]);
    if hash != shouldhash.0 {
        return Err(DecodeError { err: Error::BadHash, from_key: Pubkey::default(), hash: vec![] });
    }
    let from_key = recover_node_key(&crypto::keccak256(&input[HEAD_SIZE..]).0, sig)
        .map_err(|e| DecodeError { err: Error::Other(e.to_string()), from_key: Pubkey::default(), hash: hash.to_vec() })?;

    let fail = |e: String| DecodeError { err: Error::Other(e), from_key, hash: hash.to_vec() };
    let ptype = sigdata[0];
    let mut s = quorum_rlp::Stream::from_bytes(&sigdata[1..], 0);
    let packet = match ptype {
        PING_PACKET => Packet::Ping(s.decode().map_err(|e| fail(e.to_string()))?),
        PONG_PACKET => Packet::Pong(s.decode().map_err(|e| fail(e.to_string()))?),
        FINDNODE_PACKET => Packet::Findnode(s.decode().map_err(|e| fail(e.to_string()))?),
        NEIGHBORS_PACKET => Packet::Neighbors(s.decode().map_err(|e| fail(e.to_string()))?),
        ENR_REQUEST_PACKET => Packet::EnrRequest(s.decode().map_err(|e| fail(e.to_string()))?),
        ENR_RESPONSE_PACKET => Packet::EnrResponse(s.decode().map_err(|e| fail(e.to_string()))?),
        t => return Err(fail(format!("unknown type: {t}"))),
    };
    Ok((packet, from_key, hash.to_vec()))
}

/// Go `Encode`: encodes and signs a packet. Returns the packet bytes and its hash.
pub fn encode(priv_: &PrivateKey, req: &Packet) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let mut packet = vec![0u8; HEAD_SIZE];
    packet.push(req.kind());
    packet.extend_from_slice(&req.encode_body());
    let sig = crypto::sign(&crypto::keccak256(&packet[HEAD_SIZE..]).0, priv_).map_err(|e| Error::Other(e.to_string()))?;
    packet[MAC_SIZE..HEAD_SIZE].copy_from_slice(&sig);
    let hash = crypto::keccak256(&packet[MAC_SIZE..]).0.to_vec();
    packet[..MAC_SIZE].copy_from_slice(&hash);
    Ok((packet, hash))
}

/// Go `recoverNodeKey`.
fn recover_node_key(hash: &[u8], sig: &[u8]) -> Result<Pubkey, crypto::Error> {
    let pubkey = crypto::ecrecover(hash, sig)?;
    let mut key = Pubkey::default();
    key.0.copy_from_slice(&pubkey[1..]);
    Ok(key)
}

/// Go `EncodePubkey`.
pub fn encode_pubkey(key: &PublicKey) -> Pubkey {
    let mut e = Pubkey::default();
    e.0.copy_from_slice(&key.to_uncompressed()[1..]);
    e
}

/// Go `DecodePubkey`.
pub fn decode_pubkey(e: &Pubkey) -> Result<PublicKey, Error> {
    let mut b = [0u8; 65];
    b[0] = 4;
    b[1..].copy_from_slice(&e.0);
    crypto::unmarshal_pubkey(&b).map_err(|_| Error::BadPoint)
}

#[cfg(test)]
mod tests;
