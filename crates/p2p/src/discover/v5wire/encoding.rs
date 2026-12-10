//! Port of `p2p/discover/v5wire/encoding.go`.

use super::crypto::*;
use super::msg::*;
use super::session::*;
use super::Error;
use crate::enode::{self, LocalNode, Node, Secp256k1, ID};
use crate::enr::Record;
use aes::cipher::{KeyIvInit, StreamCipher};
use aes::Aes128;
use quorum_common::mclock::Clock;
use quorum_crypto::PrivateKey;
use std::sync::Arc;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

// Packet header flag values.
const FLAG_MESSAGE: u8 = 0;
const FLAG_WHOAREYOU: u8 = 1;
const FLAG_HANDSHAKE: u8 = 2;

// Protocol constants.
const VERSION: u16 = 1;
const MIN_VERSION: u16 = 1;
pub const SIZEOF_MASKING_IV: usize = 16;

/// this refers to data after static headers
pub const MIN_MESSAGE_SIZE: usize = 48;
pub const RANDOM_PACKET_MSG_SIZE: usize = 20;

const PROTOCOL_ID: [u8; 6] = *b"discv5";

// Packet sizes.
pub const SIZEOF_STATIC_HEADER: usize = 6 + 2 + 1 + 12 + 2;
pub const SIZEOF_WHOAREYOU_AUTH_DATA: usize = 16 + 8;
pub const SIZEOF_HANDSHAKE_AUTH_DATA: usize = 32 + 1 + 1;
pub const SIZEOF_MESSAGE_AUTH_DATA: usize = 32;
pub const SIZEOF_STATIC_PACKET_DATA: usize = SIZEOF_MASKING_IV + SIZEOF_STATIC_HEADER;

/// Go `StaticHeader`: the static fields of a packet header.
#[derive(Clone, Debug, Default)]
pub struct StaticHeader {
    pub protocol_id: [u8; 6],
    pub version: u16,
    pub flag: u8,
    pub nonce: Nonce,
    pub auth_size: u16,
}

/// Go `Header`: represents a packet header.
#[derive(Clone, Debug, Default)]
pub struct Header {
    pub iv: [u8; SIZEOF_MASKING_IV],
    pub static_header: StaticHeader,
    pub auth_data: Vec<u8>,
    /// used by decoder
    src: ID,
}

impl StaticHeader {
    fn to_bytes(&self) -> [u8; SIZEOF_STATIC_HEADER] {
        let mut b = [0u8; SIZEOF_STATIC_HEADER];
        b[..6].copy_from_slice(&self.protocol_id);
        b[6..8].copy_from_slice(&self.version.to_be_bytes());
        b[8] = self.flag;
        b[9..21].copy_from_slice(&self.nonce);
        b[21..23].copy_from_slice(&self.auth_size.to_be_bytes());
        b
    }

    fn from_bytes(b: &[u8]) -> StaticHeader {
        let mut h = StaticHeader::default();
        h.protocol_id.copy_from_slice(&b[..6]);
        h.version = u16::from_be_bytes([b[6], b[7]]);
        h.flag = b[8];
        h.nonce.copy_from_slice(&b[9..21]);
        h.auth_size = u16::from_be_bytes([b[21], b[22]]);
        h
    }

    /// Go `checkValid`: performs some basic validity checks on the header. The packet_len here
    /// is the length remaining after the static header.
    fn check_valid(&self, packet_len: usize) -> Result<(), Error> {
        if self.protocol_id != PROTOCOL_ID {
            return Err(Error::InvalidHeader);
        }
        if self.version < MIN_VERSION {
            return Err(Error::MinVersion);
        }
        if self.flag != FLAG_WHOAREYOU && packet_len < MIN_MESSAGE_SIZE {
            return Err(Error::MsgTooShort);
        }
        if self.auth_size as usize > packet_len {
            return Err(Error::AuthSize);
        }
        Ok(())
    }
}

impl Header {
    /// Go `mask`: returns a cipher for 'masking' / 'unmasking' packet headers.
    fn mask(&self, dest_id: &ID) -> Aes128Ctr {
        Aes128Ctr::new_from_slices(&dest_id.0[..16], &self.iv).expect("valid key and iv sizes")
    }
}

/// Go `handshakeAuthData`.
#[derive(Default)]
struct HandshakeAuthData {
    src_id: ID,
    sig_size: u8,
    pubkey_size: u8,
    // Trailing variable-size data.
    signature: Vec<u8>,
    pubkey: Vec<u8>,
    record: Vec<u8>,
}

/// Go `codecV5`: implemented by [`Codec`] (and the test codec of the UDPv5 tests). The UDPv5
/// transport is split into two objects: the codec object deals with encoding/decoding and
/// with the handshake; the UDPv5 object handles higher-level concerns.
pub trait CodecV5: Send {
    /// Encodes a packet.
    fn encode(&mut self, id: &ID, addr: &str, packet: &mut Packet, challenge: Option<&Whoareyou>) -> Result<(Vec<u8>, Nonce), Error>;

    /// Decodes a packet. It returns a `Packet::Unknown` if decryption fails. The Node return
    /// value is Some when the input contains a handshake response. The source ID is returned
    /// even if decoding fails after it was determined.
    fn decode(&mut self, input: &mut [u8], addr: &str) -> (ID, Result<(Option<Node>, Packet), Error>);
}

/// Go `Codec`: encodes and decodes Discovery v5 packets. This type is not safe for concurrent
/// use.
pub struct Codec {
    localnode: Arc<LocalNode>,
    privkey: PrivateKey,
    pub sc: SessionCache,
}

impl Codec {
    /// Go `NewCodec`: creates a wire codec.
    pub fn new(ln: Arc<LocalNode>, key: PrivateKey, clock: Arc<dyn Clock>) -> Codec {
        Codec { localnode: ln, privkey: key, sc: SessionCache::new(1024, clock) }
    }

    /// Go `Encode`: encodes a packet to a node. 'id' and 'addr' specify the destination node.
    /// The 'challenge' parameter should be the most recently received WHOAREYOU packet from
    /// that node.
    pub fn encode(&mut self, id: &ID, addr: &str, packet: &mut Packet, challenge: Option<&Whoareyou>) -> Result<(Vec<u8>, Nonce), Error> {
        // Create the packet header.
        let mut head;
        let mut session: Option<Session> = None;
        let mut msg_data: Option<Vec<u8>> = None;
        match (&*packet, challenge) {
            (Packet::Whoareyou(w), _) => {
                head = self.encode_whoareyou(w)?;
            }
            (_, Some(challenge)) => {
                // We have an unanswered challenge, send handshake.
                let (h, s) = self.encode_handshake_header(id, addr, challenge)?;
                head = h;
                session = Some(s);
            }
            _ => {
                if let Some(s) = self.sc.session_mut(id, addr) {
                    // There is a session, use it.
                    let mut tmp = s.clone();
                    let nonce = self.sc.next_nonce(&mut tmp).map_err(|e| Error::Other(format!("can't generate nonce: {e}")))?;
                    // The cached session is shared state: record the new counter.
                    if let Some(s) = self.sc.session_mut(id, addr) {
                        s.nonce_counter = tmp.nonce_counter;
                    }
                    head = self.make_header(FLAG_MESSAGE, 0);
                    head.auth_data = self.localnode.id().0.to_vec();
                    head.static_header.nonce = nonce;
                    session = Some(tmp);
                } else {
                    // No keys, send random data to kick off the handshake.
                    let (h, m) = self.encode_random()?;
                    head = h;
                    msg_data = Some(m);
                }
            }
        }

        // Generate masking IV.
        (self.sc.masking_iv_gen)(&mut head.iv).map_err(|e| Error::Other(format!("can't generate masking IV: {e}")))?;

        // Encode header data.
        let header_data = write_headers(&head);

        // Store sent WHOAREYOU challenges.
        if let Packet::Whoareyou(w) = packet {
            w.challenge_data = header_data.clone();
            self.sc.store_sent_handshake(id, addr, w);
        } else if msg_data.is_none() {
            let s = session.as_ref().expect("session set for message packets");
            msg_data = Some(self.encrypt_message(s, packet, &head, &header_data)?);
        }

        let enc = self.encode_raw(id, &head, msg_data.as_deref().unwrap_or(&[]));
        Ok((enc, head.static_header.nonce))
    }

    /// Go `EncodeRaw`: encodes a packet with the given header.
    pub fn encode_raw(&self, id: &ID, head: &Header, msgdata: &[u8]) -> Vec<u8> {
        let mut buf = write_headers(head);

        // Apply masking.
        let mut mask = head.mask(id);
        mask.apply_keystream(&mut buf[SIZEOF_MASKING_IV..]);

        // Write message data.
        buf.extend_from_slice(msgdata);
        buf
    }

    /// Go `makeHeader`: creates a packet header.
    fn make_header(&self, flag: u8, authsize_extra: usize) -> Header {
        let mut authsize = match flag {
            FLAG_MESSAGE => SIZEOF_MESSAGE_AUTH_DATA,
            FLAG_WHOAREYOU => SIZEOF_WHOAREYOU_AUTH_DATA,
            FLAG_HANDSHAKE => SIZEOF_HANDSHAKE_AUTH_DATA,
            _ => panic!("BUG: invalid packet header flag {flag:x}"),
        };
        authsize += authsize_extra;
        if authsize > u16::MAX as usize {
            panic!("BUG: auth size {authsize} overflows uint16");
        }
        Header {
            static_header: StaticHeader { protocol_id: PROTOCOL_ID, version: VERSION, flag, nonce: [0; 12], auth_size: authsize as u16 },
            ..Default::default()
        }
    }

    /// Go `encodeRandom`: encodes a packet with random content.
    fn encode_random(&self) -> Result<(Header, Vec<u8>), Error> {
        let mut head = self.make_header(FLAG_MESSAGE, 0);

        // Encode auth data.
        getrandom::fill(&mut head.static_header.nonce).map_err(|e| Error::Other(format!("can't get random data: {e}")))?;
        head.auth_data = self.localnode.id().0.to_vec();

        // Fill message ciphertext buffer with random bytes.
        let mut msg = vec![0u8; RANDOM_PACKET_MSG_SIZE];
        let _ = getrandom::fill(&mut msg);
        Ok((head, msg))
    }

    /// Go `encodeWhoareyou`: encodes a WHOAREYOU packet.
    fn encode_whoareyou(&self, packet: &Whoareyou) -> Result<Header, Error> {
        // Sanity check node field to catch misbehaving callers.
        if packet.record_seq > 0 && packet.node.is_none() {
            panic!("BUG: missing node in whoareyou with non-zero seq");
        }

        // Create header.
        let mut head = self.make_header(FLAG_WHOAREYOU, 0);
        head.static_header.nonce = packet.nonce;

        // Encode auth data.
        let mut auth = Vec::with_capacity(SIZEOF_WHOAREYOU_AUTH_DATA);
        auth.extend_from_slice(&packet.id_nonce);
        auth.extend_from_slice(&packet.record_seq.to_be_bytes());
        head.auth_data = auth;
        Ok(head)
    }

    /// Go `encodeHandshakeHeader`: encodes the handshake message packet header.
    fn encode_handshake_header(&mut self, to_id: &ID, addr: &str, challenge: &Whoareyou) -> Result<(Header, Session), Error> {
        // Ensure calling code sets challenge.node.
        if challenge.node.is_none() {
            panic!("BUG: missing challenge.Node in encode");
        }

        // Generate new secrets.
        let (auth, mut session) = self.make_handshake_auth(challenge)?;

        // Generate nonce for message.
        let nonce = self.sc.next_nonce(&mut session).map_err(|e| Error::Other(format!("can't generate nonce: {e}")))?;

        // TODO: this should happen when the first authenticated message is received
        self.sc.store_new_session(to_id, addr, session.clone());

        // Encode the auth header.
        let authsize_extra = auth.pubkey.len() + auth.signature.len() + auth.record.len();
        let mut head = self.make_header(FLAG_HANDSHAKE, authsize_extra);
        let mut ad = Vec::with_capacity(SIZEOF_HANDSHAKE_AUTH_DATA + authsize_extra);
        ad.extend_from_slice(&auth.src_id.0);
        ad.push(auth.sig_size);
        ad.push(auth.pubkey_size);
        ad.extend_from_slice(&auth.signature);
        ad.extend_from_slice(&auth.pubkey);
        ad.extend_from_slice(&auth.record);
        head.auth_data = ad;
        head.static_header.nonce = nonce;
        Ok((head, session))
    }

    /// Go `makeHandshakeAuth`: creates the auth header on a request packet following
    /// WHOAREYOU.
    fn make_handshake_auth(&self, challenge: &Whoareyou) -> Result<(HandshakeAuthData, Session), Error> {
        let mut auth = HandshakeAuthData { src_id: self.localnode.id(), ..Default::default() };
        let cnode = challenge.node.as_ref().expect("checked by caller");

        // Create the ephemeral key. This needs to be first because the key is part of the ID
        // nonce signature.
        let mut remote = Secp256k1(None);
        if cnode.load(&mut remote).is_err() || remote.0.is_none() {
            return Err(Error::Other("can't find secp256k1 key for recipient".into()));
        }
        let remote_pubkey = remote.0.unwrap();
        let ephkey = (self.sc.ephemeral_key_gen)().map_err(|_| Error::Other("can't generate ephemeral key".into()))?;
        let ephpubkey = encode_pubkey(&ephkey.public_key());
        auth.pubkey = ephpubkey.to_vec();
        auth.pubkey_size = auth.pubkey.len() as u8;

        // Add ID nonce signature to response.
        let cdata = &challenge.challenge_data;
        let idsig = make_id_signature(&self.privkey, cdata, &ephpubkey, &cnode.id()).map_err(|e| Error::Other(format!("can't sign: {e}")))?;
        auth.signature = idsig;
        auth.sig_size = auth.signature.len() as u8;

        // Add our record to response if it's newer than what remote side has.
        let ln = self.localnode.node();
        if challenge.record_seq < ln.seq() {
            auth.record = quorum_rlp::encode(&ln.record());
        }

        // Create session keys.
        let sec = derive_keys(&ephkey, &remote_pubkey, &self.localnode.id(), &cnode.id(), cdata).ok_or_else(|| Error::Other("key derivation failed".into()))?;
        Ok((auth, sec))
    }

    /// Go `encryptMessage`.
    fn encrypt_message(&self, s: &Session, p: &Packet, head: &Header, header_data: &[u8]) -> Result<Vec<u8>, Error> {
        // Encode message plaintext.
        let body = p.encode_body().expect("message packet");
        let mut pt = Vec::with_capacity(1 + body.len());
        pt.push(p.kind());
        pt.extend_from_slice(&body);

        // Encrypt into message ciphertext buffer.
        encrypt_gcm(&s.write_key, &head.static_header.nonce, &pt, header_data).map_err(Error::Other)
    }

    /// Go `Decode`: decodes a discovery packet. The input is modified (header unmasking).
    pub fn decode(&mut self, input: &mut [u8], addr: &str) -> (ID, Result<(Option<Node>, Packet), Error>) {
        let mut src = ID::default();
        let r = self.decode_inner(input, addr, &mut src);
        (src, r)
    }

    fn decode_inner(&mut self, input: &mut [u8], addr: &str, src: &mut ID) -> Result<(Option<Node>, Packet), Error> {
        // Unmask the static header.
        if input.len() < SIZEOF_STATIC_PACKET_DATA {
            return Err(Error::TooShort);
        }
        let mut head = Header::default();
        head.iv.copy_from_slice(&input[..SIZEOF_MASKING_IV]);
        let mut mask = head.mask(&self.localnode.id());
        mask.apply_keystream(&mut input[SIZEOF_MASKING_IV..SIZEOF_STATIC_PACKET_DATA]);

        // Decode and verify the static header.
        head.static_header = StaticHeader::from_bytes(&input[SIZEOF_MASKING_IV..SIZEOF_STATIC_PACKET_DATA]);
        let remaining_input = input.len() - SIZEOF_STATIC_PACKET_DATA;
        head.static_header.check_valid(remaining_input)?;

        // Unmask auth data.
        let auth_data_end = SIZEOF_STATIC_PACKET_DATA + head.static_header.auth_size as usize;
        mask.apply_keystream(&mut input[SIZEOF_STATIC_PACKET_DATA..auth_data_end]);
        head.auth_data = input[SIZEOF_STATIC_PACKET_DATA..auth_data_end].to_vec();

        // Delete timed-out handshakes. This must happen before decoding to avoid processing the
        // same handshake twice.
        self.sc.handshake_gc();

        // Decode auth part and message.
        let header_data = input[..auth_data_end].to_vec();
        let msg_data = &input[auth_data_end..];
        match head.static_header.flag {
            FLAG_WHOAREYOU => self.decode_whoareyou(&head, &header_data).map(|p| (None, p)),
            FLAG_HANDSHAKE => self.decode_handshake_message(addr, &mut head, &header_data, msg_data, src).map(|(n, p)| (Some(n), p)),
            FLAG_MESSAGE => self.decode_message(addr, &mut head, &header_data, msg_data, src).map(|p| (None, p)),
            _ => Err(Error::InvalidFlag),
        }
    }

    /// Go `decodeWhoareyou`: reads packet data after the header as a WHOAREYOU packet.
    fn decode_whoareyou(&self, head: &Header, header_data: &[u8]) -> Result<Packet, Error> {
        if head.auth_data.len() != SIZEOF_WHOAREYOU_AUTH_DATA {
            return Err(Error::Other(format!("invalid auth size {} for WHOAREYOU", head.auth_data.len())));
        }
        let mut id_nonce = [0u8; 16];
        id_nonce.copy_from_slice(&head.auth_data[..16]);
        let record_seq = u64::from_be_bytes(head.auth_data[16..24].try_into().unwrap());
        Ok(Packet::Whoareyou(Whoareyou { nonce: head.static_header.nonce, id_nonce, record_seq, challenge_data: header_data.to_vec(), ..Default::default() }))
    }

    fn decode_handshake_message(&mut self, from_addr: &str, head: &mut Header, header_data: &[u8], msg_data: &[u8], src: &mut ID) -> Result<(Node, Packet), Error> {
        let (node, auth_src, session) = match self.decode_handshake(from_addr, head, src) {
            Ok(r) => r,
            Err((e, auth_src)) => {
                self.sc.delete_handshake(&auth_src, from_addr);
                return Err(e);
            }
        };

        // Decrypt the message using the new session keys.
        let msg = match decrypt_message(msg_data, &head.static_header.nonce, header_data, &session.read_key) {
            Ok(m) => m,
            Err(e) => {
                self.sc.delete_handshake(&auth_src, from_addr);
                return Err(e);
            }
        };

        // Handshake OK, drop the challenge and store the new session keys.
        self.sc.store_new_session(&auth_src, from_addr, session);
        self.sc.delete_handshake(&auth_src, from_addr);
        Ok((node, msg))
    }

    #[allow(clippy::type_complexity)]
    fn decode_handshake(&mut self, from_addr: &str, head: &mut Header, src: &mut ID) -> Result<(Node, ID, Session), (Error, ID)> {
        let auth = self.decode_handshake_auth_data(head, src).map_err(|(e, s)| (e, s))?;
        let auth_src = auth.src_id;

        // Verify against our last WHOAREYOU.
        let challenge = match self.sc.get_handshake(&auth_src, from_addr) {
            Some(c) => c.clone(),
            None => return Err((Error::UnexpectedHandshake, auth_src)),
        };
        // Get node record.
        let n = self.decode_handshake_record(challenge.node.as_ref(), &auth_src, &auth.record).map_err(|e| (e, auth_src))?;
        // Verify ID nonce signature.
        let cdata = &challenge.challenge_data;
        verify_id_signature(&auth.signature, &n, cdata, &auth.pubkey, &self.localnode.id()).map_err(|e| (e, auth_src))?;
        // Verify ephemeral key is on curve.
        let ephkey = decode_pubkey(&auth.pubkey).map_err(|_| (Error::InvalidAuthKey, auth_src))?;
        // Derive sesssion keys.
        let session = derive_keys(&self.privkey, &ephkey, &auth_src, &self.localnode.id(), cdata).ok_or_else(|| (Error::Other("key derivation failed".into()), auth_src))?;
        Ok((n, auth_src, session.keys_flipped()))
    }

    /// Go `decodeHandshakeAuthData`: reads the authdata section of a handshake packet. On error
    /// the second value is the source ID decoded so far (zero if none).
    fn decode_handshake_auth_data(&self, head: &mut Header, src: &mut ID) -> Result<HandshakeAuthData, (Error, ID)> {
        // Decode fixed size part.
        if head.auth_data.len() < SIZEOF_HANDSHAKE_AUTH_DATA {
            return Err((Error::Other(format!("header authsize {} too low for handshake", head.static_header.auth_size)), ID::default()));
        }
        let mut auth = HandshakeAuthData::default();
        auth.src_id.0.copy_from_slice(&head.auth_data[..32]);
        auth.sig_size = head.auth_data[32];
        auth.pubkey_size = head.auth_data[33];
        head.src = auth.src_id;
        *src = auth.src_id;

        // Decode variable-size part.
        let vardata = &head.auth_data[SIZEOF_HANDSHAKE_AUTH_DATA..];
        let sig_and_key_size = auth.sig_size as usize + auth.pubkey_size as usize;
        let key_offset = auth.sig_size as usize;
        let rec_offset = key_offset + auth.pubkey_size as usize;
        if vardata.len() < sig_and_key_size {
            return Err((Error::TooShort, auth.src_id));
        }
        auth.signature = vardata[..key_offset].to_vec();
        auth.pubkey = vardata[key_offset..rec_offset].to_vec();
        auth.record = vardata[rec_offset..].to_vec();
        Ok(auth)
    }

    /// Go `decodeHandshakeRecord`: verifies the node record contained in a handshake packet.
    /// The remote node should include the record if we don't have one or if ours is older than
    /// the latest sequence number.
    fn decode_handshake_record(&self, local: Option<&Node>, want_id: &ID, remote: &[u8]) -> Result<Node, Error> {
        let mut node = local.cloned();
        if !remote.is_empty() {
            let record: Record = quorum_rlp::decode(remote).map_err(|e| Error::Other(e.to_string()))?;
            if local.is_none() || local.unwrap().seq() < record.seq() {
                let n = Node::new(enode::valid_schemes(), &record).map_err(|e| Error::Other(format!("invalid node record: {e}")))?;
                if n.id() != *want_id {
                    return Err(Error::Other(format!("record in handshake has wrong ID: {}", n.id())));
                }
                node = Some(n);
            }
        }
        node.ok_or(Error::NoRecord)
    }

    /// Go `decodeMessage`: reads packet data following the header as an ordinary message packet.
    fn decode_message(&mut self, from_addr: &str, head: &mut Header, header_data: &[u8], msg_data: &[u8], src: &mut ID) -> Result<Packet, Error> {
        if head.auth_data.len() != SIZEOF_MESSAGE_AUTH_DATA {
            return Err(Error::Other(format!("invalid auth size {} for message packet", head.auth_data.len())));
        }
        let mut auth_src = ID::default();
        auth_src.0.copy_from_slice(&head.auth_data);
        head.src = auth_src;
        *src = auth_src;

        // Try decrypting the message.
        let key = self.sc.read_key(&auth_src, from_addr).unwrap_or_default();
        match decrypt_message(msg_data, &head.static_header.nonce, header_data, &key) {
            Err(Error::MessageDecrypt) => {
                // It didn't work. Start the handshake since this is an ordinary message packet.
                Ok(Packet::Unknown(Unknown { nonce: head.static_header.nonce }))
            }
            r => r,
        }
    }
}

impl CodecV5 for Codec {
    fn encode(&mut self, id: &ID, addr: &str, packet: &mut Packet, challenge: Option<&Whoareyou>) -> Result<(Vec<u8>, Nonce), Error> {
        Codec::encode(self, id, addr, packet, challenge)
    }

    fn decode(&mut self, input: &mut [u8], addr: &str) -> (ID, Result<(Option<Node>, Packet), Error>) {
        Codec::decode(self, input, addr)
    }
}

/// Go `decryptMessage`.
fn decrypt_message(input: &[u8], nonce: &[u8], header_data: &[u8], read_key: &[u8]) -> Result<Packet, Error> {
    let msgdata = decrypt_gcm(read_key, nonce, input, header_data).map_err(|_| Error::MessageDecrypt)?;
    if msgdata.is_empty() {
        return Err(Error::MessageTooShort);
    }
    decode_message(msgdata[0], &msgdata[1..])
}

/// Go `writeHeaders`: IV, static header and auth data (unmasked).
fn write_headers(head: &Header) -> Vec<u8> {
    let mut buf = Vec::with_capacity(SIZEOF_STATIC_PACKET_DATA + head.auth_data.len());
    buf.extend_from_slice(&head.iv);
    buf.extend_from_slice(&head.static_header.to_bytes());
    buf.extend_from_slice(&head.auth_data);
    buf
}
