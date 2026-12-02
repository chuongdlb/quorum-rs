//! Port of `p2p/discover/v5wire/msg.go`.

use super::crypto::Nonce;
use super::Error;
use crate::enode::Node;
use crate::enr::Record;
use quorum_common::mclock::AbsTime;
use quorum_rlp::{Decodable, Encodable, RlpDecodable, RlpEncodable};

// Message types.
pub const PING_MSG: u8 = 1;
pub const PONG_MSG: u8 = 2;
pub const FINDNODE_MSG: u8 = 3;
pub const NODES_MSG: u8 = 4;
pub const TALK_REQUEST_MSG: u8 = 5;
pub const TALK_RESPONSE_MSG: u8 = 6;
pub const REQUEST_TICKET_MSG: u8 = 7;
pub const TICKET_MSG: u8 = 8;
pub const REGTOPIC_MSG: u8 = 9;
pub const REGCONFIRMATION_MSG: u8 = 10;
pub const TOPIC_QUERY_MSG: u8 = 11;

/// any non-decryptable packet
pub const UNKNOWN_PACKET: u8 = 255;
/// the WHOAREYOU packet
pub const WHOAREYOU_PACKET: u8 = 254;

/// Go `Unknown`: represents any packet that can't be decrypted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unknown {
    pub nonce: Nonce,
}

/// Go `Whoareyou`: contains the handshake challenge.
#[derive(Clone, Debug)]
pub struct Whoareyou {
    /// Encoded challenge
    pub challenge_data: Vec<u8>,
    /// Nonce of request packet
    pub nonce: Nonce,
    /// Identity proof data
    pub id_nonce: [u8; 16],
    /// ENR sequence number of recipient
    pub record_seq: u64,
    /// Node is the locally known node record of recipient. This must be set by the caller of
    /// Encode.
    pub node: Option<Node>,
    /// for handshake GC.
    pub sent: AbsTime,
}

impl Default for Whoareyou {
    fn default() -> Self {
        Whoareyou { challenge_data: vec![], nonce: [0; 12], id_nonce: [0; 16], record_seq: 0, node: None, sent: AbsTime(0) }
    }
}

/// Go `Ping`: sent during liveness checks.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Ping")]
pub struct Ping {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "ENRSeq")]
    pub enr_seq: u64,
}

/// Go `Pong`: the reply to PING.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Pong")]
pub struct Pong {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "ENRSeq")]
    pub enr_seq: u64,
    /// These fields should mirror the UDP envelope address of the ping packet, which provides
    /// a way to discover the the external address (after NAT).
    #[rlp(go_name = "ToIP")]
    pub to_ip: Vec<u8>,
    #[rlp(go_name = "ToPort")]
    pub to_port: u16,
}

/// Go `Findnode`: a query for nodes in the given bucket.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Findnode")]
pub struct Findnode {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Distances")]
    pub distances: Vec<usize>,
}

/// Go `Nodes`: the reply to FINDNODE and TOPICQUERY.
#[derive(Clone, Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Nodes")]
pub struct Nodes {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Total")]
    pub total: u8,
    #[rlp(go_name = "Nodes")]
    pub nodes: Vec<Record>,
}

/// Go `TalkRequest`: an application-level request.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.TalkRequest")]
pub struct TalkRequest {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Protocol")]
    pub protocol: String,
    #[rlp(go_name = "Message")]
    pub message: Vec<u8>,
}

/// Go `TalkResponse`: the reply to TALKREQ.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.TalkResponse")]
pub struct TalkResponse {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Message")]
    pub message: Vec<u8>,
}

/// Go `RequestTicket`: requests a ticket for a topic queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.RequestTicket")]
pub struct RequestTicket {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Topic")]
    pub topic: Vec<u8>,
}

/// Go `Ticket`: the response to REQUESTTICKET.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Ticket")]
pub struct Ticket {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Ticket")]
    pub ticket: Vec<u8>,
}

/// Go `Regtopic`: registers the sender in a topic queue using a ticket.
#[derive(Clone, Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Regtopic")]
pub struct Regtopic {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Ticket")]
    pub ticket: Vec<u8>,
    #[rlp(go_name = "ENR")]
    pub enr: Record,
}

/// Go `Regconfirmation`: the reply to REGTOPIC.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.Regconfirmation")]
pub struct Regconfirmation {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Registered")]
    pub registered: bool,
}

/// Go `TopicQuery`: asks for nodes with the given topic.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "v5wire.TopicQuery")]
pub struct TopicQuery {
    #[rlp(go_name = "ReqID")]
    pub req_id: Vec<u8>,
    #[rlp(go_name = "Topic")]
    pub topic: Vec<u8>,
}

/// Go `Packet`: implemented by all message types.
#[derive(Clone, Debug)]
pub enum Packet {
    Unknown(Unknown),
    Whoareyou(Whoareyou),
    Ping(Ping),
    Pong(Pong),
    Findnode(Findnode),
    Nodes(Nodes),
    TalkRequest(TalkRequest),
    TalkResponse(TalkResponse),
    RequestTicket(RequestTicket),
    Ticket(Ticket),
    Regtopic(Regtopic),
    Regconfirmation(Regconfirmation),
    TopicQuery(TopicQuery),
}

macro_rules! each_msg {
    ($self:expr, $p:ident => $e:expr, $other:expr) => {
        match $self {
            Packet::Ping($p) => $e,
            Packet::Pong($p) => $e,
            Packet::Findnode($p) => $e,
            Packet::Nodes($p) => $e,
            Packet::TalkRequest($p) => $e,
            Packet::TalkResponse($p) => $e,
            Packet::RequestTicket($p) => $e,
            Packet::Ticket($p) => $e,
            Packet::Regtopic($p) => $e,
            Packet::Regconfirmation($p) => $e,
            Packet::TopicQuery($p) => $e,
            Packet::Unknown(_) | Packet::Whoareyou(_) => $other,
        }
    };
}

impl Packet {
    /// Go `Name`: a string corresponding to the message type.
    pub fn name(&self) -> &'static str {
        match self {
            Packet::Whoareyou(_) => "WHOAREYOU/v5",
            Packet::Unknown(_) => "UNKNOWN/v5",
            Packet::Ping(_) => "PING/v5",
            Packet::Pong(_) => "PONG/v5",
            Packet::Findnode(_) => "FINDNODE/v5",
            Packet::Nodes(_) => "NODES/v5",
            Packet::TalkRequest(_) => "TALKREQ/v5",
            Packet::TalkResponse(_) => "TALKRESP/v5",
            Packet::RequestTicket(_) => "REQTICKET/v5",
            Packet::Regtopic(_) => "REGTOPIC/v5",
            Packet::Ticket(_) => "TICKET/v5",
            Packet::Regconfirmation(_) => "REGCONFIRMATION/v5",
            Packet::TopicQuery(_) => "TOPICQUERY/v5",
        }
    }

    /// Go `Kind`: the message type.
    pub fn kind(&self) -> u8 {
        match self {
            Packet::Whoareyou(_) => WHOAREYOU_PACKET,
            Packet::Unknown(_) => UNKNOWN_PACKET,
            Packet::Ping(_) => PING_MSG,
            Packet::Pong(_) => PONG_MSG,
            Packet::Findnode(_) => FINDNODE_MSG,
            Packet::Nodes(_) => NODES_MSG,
            Packet::TalkRequest(_) => TALK_REQUEST_MSG,
            Packet::TalkResponse(_) => TALK_RESPONSE_MSG,
            Packet::RequestTicket(_) => REQUEST_TICKET_MSG,
            Packet::Ticket(_) => TICKET_MSG,
            Packet::Regtopic(_) => REGTOPIC_MSG,
            Packet::Regconfirmation(_) => REGCONFIRMATION_MSG,
            Packet::TopicQuery(_) => TOPIC_QUERY_MSG,
        }
    }

    /// Go `RequestID`: the request ID (`None` for WHOAREYOU and unknown packets).
    pub fn request_id(&self) -> Option<&[u8]> {
        each_msg!(self, p => Some(&p.req_id[..]), None)
    }

    /// Go `SetRequestID`.
    pub fn set_request_id(&mut self, id: Vec<u8>) {
        each_msg!(self, p => p.req_id = id, ())
    }

    /// The RLP encoding of the message body (messages only).
    pub fn encode_body(&self) -> Option<Vec<u8>> {
        each_msg!(self, p => Some(quorum_rlp::encode(p)), None)
    }
}

/// Go `DecodeMessage`: decodes the message body of a packet.
pub fn decode_message(ptype: u8, body: &[u8]) -> Result<Packet, Error> {
    fn dec<T: Decodable>(body: &[u8]) -> Result<T, Error> {
        quorum_rlp::decode::<T>(body).map_err(|e| Error::Other(e.to_string()))
    }
    let dec: Packet = match ptype {
        PING_MSG => Packet::Ping(dec(body)?),
        PONG_MSG => Packet::Pong(dec(body)?),
        FINDNODE_MSG => Packet::Findnode(dec(body)?),
        NODES_MSG => Packet::Nodes(dec(body)?),
        TALK_REQUEST_MSG => Packet::TalkRequest(dec(body)?),
        TALK_RESPONSE_MSG => Packet::TalkResponse(dec(body)?),
        REQUEST_TICKET_MSG => Packet::RequestTicket(dec(body)?),
        TICKET_MSG => Packet::Ticket(dec(body)?),
        REGTOPIC_MSG => Packet::Regtopic(dec(body)?),
        REGCONFIRMATION_MSG => Packet::Regconfirmation(dec(body)?),
        TOPIC_QUERY_MSG => Packet::TopicQuery(dec(body)?),
        _ => return Err(Error::Other(format!("unknown packet type {ptype}"))),
    };
    if let Some(id) = dec.request_id() {
        if id.len() > 8 {
            return Err(Error::InvalidReqId);
        }
    }
    Ok(dec)
}

#[allow(dead_code)]
fn _assert_traits<T: Encodable>() {}
