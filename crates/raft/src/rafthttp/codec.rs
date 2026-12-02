//! `rafthttp/msg_codec.go` and `msgappv2_codec.go`: the two stream framings.

use crate::pb::{Entry, Message, MessageType};
use std::io::{self, Read, Write};

pub const MSG_TYPE_LINK_HEARTBEAT: u8 = 0;
pub const MSG_TYPE_APP_ENTRIES: u8 = 1;
pub const MSG_TYPE_APP: u8 = 2;
pub const MSG_APPV2_BUF_SIZE: u64 = 1024 * 1024;
/// `readBytesLimit`
pub const READ_BYTES_LIMIT: u64 = 512 * 1024 * 1024;

/// `linkHeartbeatMessage`
pub fn link_heartbeat_message() -> Message {
    Message { typ: MessageType::MsgHeartbeat, ..Default::default() }
}

pub fn is_link_heartbeat_message(m: &Message) -> bool {
    m.typ == MessageType::MsgHeartbeat && m.from == 0 && m.to == 0
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

pub trait Encoder: Send {
    fn encode(&mut self, w: &mut dyn Write, m: &Message) -> io::Result<()>;
}

pub trait Decoder: Send {
    fn decode(&mut self, r: &mut dyn Read) -> io::Result<Message>;
}

/// `messageEncoder`: u64 big endian length, then the protobuf.
#[derive(Default)]
pub struct MessageEncoder;

impl Encoder for MessageEncoder {
    fn encode(&mut self, w: &mut dyn Write, m: &Message) -> io::Result<()> {
        let b = m.marshal();
        w.write_all(&(m.size() as u64).to_be_bytes())?;
        w.write_all(&b)
    }
}

#[derive(Default)]
pub struct MessageDecoder;

impl MessageDecoder {
    /// `decodeLimit`
    pub fn decode_limit(r: &mut dyn Read, num_bytes: u64) -> io::Result<Message> {
        let mut l = [0u8; 8];
        r.read_exact(&mut l)?;
        let l = u64::from_be_bytes(l);
        if l > num_bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "rafthttp: error limit exceeded"));
        }
        let mut buf = vec![0u8; l as usize];
        r.read_exact(&mut buf)?;
        Message::unmarshal(&buf).map_err(|e| bad(format!("unmarshal: {:?}", e)))
    }
}

impl Decoder for MessageDecoder {
    fn decode(&mut self, r: &mut dyn Read) -> io::Result<Message> {
        MessageDecoder::decode_limit(r, READ_BYTES_LIMIT)
    }
}

/// `msgAppV2Encoder`: MsgApp messages that continue the previous one (same index, log term ==
/// term) are sent as a bare list of entries.
pub struct MsgAppV2Encoder {
    term: u64,
    index: u64,
}

impl Default for MsgAppV2Encoder {
    fn default() -> Self {
        MsgAppV2Encoder { term: 0, index: 0 }
    }
}

impl Encoder for MsgAppV2Encoder {
    fn encode(&mut self, w: &mut dyn Write, m: &Message) -> io::Result<()> {
        if is_link_heartbeat_message(m) {
            w.write_all(&[MSG_TYPE_LINK_HEARTBEAT])?;
        } else if self.index == m.index && self.term == m.log_term && m.log_term == m.term {
            w.write_all(&[MSG_TYPE_APP_ENTRIES])?;
            w.write_all(&(m.entries.len() as u64).to_be_bytes())?;
            for e in &m.entries {
                w.write_all(&(e.size() as u64).to_be_bytes())?;
                w.write_all(&e.marshal())?;
                self.index += 1;
            }
            w.write_all(&m.commit.to_be_bytes())?;
        } else {
            w.write_all(&[MSG_TYPE_APP])?;
            w.write_all(&(m.size() as u64).to_be_bytes())?;
            w.write_all(&m.marshal())?;
            self.term = m.term;
            self.index = m.index;
            if let Some(l) = m.entries.last() {
                self.index = l.index;
            }
        }
        Ok(())
    }
}

pub struct MsgAppV2Decoder {
    local: u64,
    remote: u64,
    term: u64,
    index: u64,
}

impl MsgAppV2Decoder {
    pub fn new(local: u64, remote: u64) -> MsgAppV2Decoder {
        MsgAppV2Decoder { local, remote, term: 0, index: 0 }
    }
}

fn read_u64(r: &mut dyn Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_be_bytes(b))
}

impl Decoder for MsgAppV2Decoder {
    fn decode(&mut self, r: &mut dyn Read) -> io::Result<Message> {
        let mut t = [0u8; 1];
        r.read_exact(&mut t)?;
        match t[0] {
            MSG_TYPE_LINK_HEARTBEAT => Ok(link_heartbeat_message()),
            MSG_TYPE_APP_ENTRIES => {
                let mut m = Message {
                    typ: MessageType::MsgApp,
                    from: self.remote,
                    to: self.local,
                    term: self.term,
                    log_term: self.term,
                    index: self.index,
                    ..Default::default()
                };
                let l = read_u64(r)?;
                // Go allocates `make([]Entry, l)` up front; do not trust a huge count
                m.entries = Vec::with_capacity(l.min(1024) as usize);
                for _ in 0..l {
                    let size = read_u64(r)?;
                    if size > READ_BYTES_LIMIT {
                        return Err(bad(format!("entry of {} bytes", size)));
                    }
                    let mut buf = vec![0u8; size as usize];
                    r.read_exact(&mut buf)?;
                    self.index += 1;
                    m.entries.push(Entry::unmarshal(&buf).map_err(|e| bad(format!("unmarshal entry: {:?}", e)))?);
                }
                m.commit = read_u64(r)?;
                Ok(m)
            }
            MSG_TYPE_APP => {
                let size = read_u64(r)?;
                if size > READ_BYTES_LIMIT {
                    return Err(bad(format!("message of {} bytes", size)));
                }
                let mut buf = vec![0u8; size as usize];
                r.read_exact(&mut buf)?;
                let m = Message::unmarshal(&buf).map_err(|e| bad(format!("unmarshal message: {:?}", e)))?;
                self.term = m.term;
                self.index = m.index;
                if let Some(l) = m.entries.last() {
                    self.index = l.index;
                }
                Ok(m)
            }
            other => Err(bad(format!("failed to parse type {} in msgappv2 stream", other))),
        }
    }
}
