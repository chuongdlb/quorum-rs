//! Port of `ibft/types/message.go`.

use crate::Typed;
use quorum_common::Address;
use quorum_consensus::Error;
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};

use crate::errors::ERR_INVALID_SIGNER;

pub const MSG_PREPREPARE: u64 = 0;
pub const MSG_PREPARE: u64 = 1;
pub const MSG_COMMIT: u64 = 2;
pub const MSG_ROUND_CHANGE: u64 = 3;

/// Go `Message`: the signed envelope of an IBFT consensus message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub code: u64,
    pub msg: Vec<u8>,
    pub address: Address,
    pub signature: Vec<u8>,
    pub committed_seal: Vec<u8>,
}

impl Encodable for Message {
    /// Go `EncodeRLP`.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.code.rlp_append(o);
            self.msg.rlp_append(o);
            self.address.rlp_append(o);
            self.signature.rlp_append(o);
            self.committed_seal.rlp_append(o);
        });
    }
}

impl Decodable for Message {
    /// Go `DecodeRLP`: loads the consensus fields from a RLP stream.
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("ibfttypes.Message")?;
        let code: u64 = l.next().typed("ibfttypes.Message")?;
        let msg: Vec<u8> = l.next().typed("ibfttypes.Message")?;
        let address: Address = l.next().typed("ibfttypes.Message")?;
        let signature: Vec<u8> = l.next().typed("ibfttypes.Message")?;
        let committed_seal: Vec<u8> = l.next().typed("ibfttypes.Message")?;
        l.finish()?;
        Ok(Message { code, msg, address, signature, committed_seal })
    }
}

impl Message {
    /// Go `FromPayload`: decodes a message and, when `validate_fn` is given, checks the
    /// signature over the payload without the signature and that it is the sender's.
    pub fn from_payload(
        b: &[u8],
        validate_fn: Option<&dyn Fn(&[u8], &[u8]) -> Result<Address, Error>>,
    ) -> Result<Message, Error> {
        // Decode message
        let m: Message = quorum_rlp::decode(b).map_err(Error::other)?;
        // Validate message (on a message without Signature)
        if let Some(validate) = validate_fn {
            let payload = m.payload_no_sig();
            let signer_add = validate(&payload, &m.signature)?;
            if signer_add.0[..] != m.address.0[..] {
                return Err(ERR_INVALID_SIGNER());
            }
        }
        Ok(m)
    }

    /// Go `Payload`.
    pub fn payload(&self) -> Vec<u8> {
        quorum_rlp::encode(self)
    }

    /// Go `PayloadNoSig`: the encoding with an empty signature.
    pub fn payload_no_sig(&self) -> Vec<u8> {
        // Encode the fields directly: cloning the message (and its byte vectors) just to clear
        // the signature is wasted work on every broadcast and every received message.
        let mut out = Vec::with_capacity(64 + self.msg.len() + self.committed_seal.len());
        encode_list(&mut out, |o| {
            self.code.rlp_append(o);
            self.msg.rlp_append(o);
            self.address.rlp_append(o);
            o.push(0x80); // empty signature string
            self.committed_seal.rlp_append(o);
        });
        out
    }

    /// Go `Decode`: decodes the inner message into `T`.
    pub fn decode<T: Decodable>(&self) -> Result<T, quorum_rlp::Error> {
        quorum_rlp::decode(&self.msg)
    }
}

impl std::fmt::Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{{Code: {}, Address: {}}}", self.code, self.address)
    }
}

/// Go `Encode`.
pub fn encode<T: Encodable + ?Sized>(val: &T) -> Vec<u8> {
    quorum_rlp::encode(val)
}
