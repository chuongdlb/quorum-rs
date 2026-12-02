//! Hand written, byte-exact equivalents of the gogoproto generated `raftpb`, `walpb` and
//! `snappb` messages of etcd 3.3.13 (Consensys fork).
//!
//! Marshalling follows the gogo generated `MarshalTo`: fields are written in tag order,
//! non-nullable scalars and embedded messages are always written (zeros included), `bytes`
//! fields are written iff they are `Some` (Go: `!= nil`), repeated fields once per element.
//! Unmarshalling follows the generated `Unmarshal`: unknown fields are skipped (Go keeps them in
//! `XXX_unrecognized`), a present `bytes` field is
//! always `Some` even when empty. Unknown fields are kept in `unknown` (`XXX_unrecognized`) and
//! re-emitted last, as the generated code does, except in `HardState` and `WalSnapshot`
//! (kept `Copy`): there they are dropped.

use std::fmt;

/// Decoding errors; the messages mirror the Go ones where tests compare them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PbError {
    UnexpectedEof,
    IntOverflow,
    InvalidLength,
    Msg(String),
}

impl fmt::Display for PbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PbError::UnexpectedEof => write!(f, "unexpected EOF"),
            PbError::IntOverflow => write!(f, "proto: integer overflow"),
            PbError::InvalidLength => write!(f, "proto: negative length found during unmarshaling"),
            PbError::Msg(m) => write!(f, "{}", m),
        }
    }
}

impl std::error::Error for PbError {}

pub type Bytes = Option<Vec<u8>>;

// ---------------------------------------------------------------------------------------------
// low level helpers

#[inline]
pub fn sov(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

#[inline]
pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn put_bytes(out: &mut Vec<u8>, tag: u8, b: &[u8]) {
    out.push(tag);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// Cursor over a buffer, reading protobuf primitives with the generated code's error behaviour.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }
    pub fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }
    pub fn pos(&self) -> usize {
        self.pos
    }
    /// The bytes consumed since `start` (a value of `pos()`).
    pub fn since(&self, start: usize) -> &'a [u8] {
        &self.buf[start..self.pos]
    }
    pub fn varint(&mut self) -> Result<u64, PbError> {
        let mut v: u64 = 0;
        let mut shift = 0u32;
        loop {
            if shift >= 64 {
                return Err(PbError::IntOverflow);
            }
            if self.pos >= self.buf.len() {
                return Err(PbError::UnexpectedEof);
            }
            let b = self.buf[self.pos];
            self.pos += 1;
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Ok(v);
            }
            shift += 7;
        }
    }
    /// Reads a length prefix and returns the end position of the body (checked against the
    /// buffer) without consuming the body.
    pub fn packed_end(&mut self) -> Result<usize, PbError> {
        let mut len: i64 = 0;
        let mut shift = 0u32;
        loop {
            if shift >= 64 {
                return Err(PbError::IntOverflow);
            }
            if self.pos >= self.buf.len() {
                return Err(PbError::UnexpectedEof);
            }
            let b = self.buf[self.pos];
            self.pos += 1;
            len |= ((b & 0x7f) as i64) << shift;
            if b < 0x80 {
                break;
            }
            shift += 7;
        }
        if len < 0 {
            return Err(PbError::InvalidLength);
        }
        let post = self.pos.checked_add(len as usize).ok_or(PbError::UnexpectedEof)?;
        if post > self.buf.len() {
            return Err(PbError::UnexpectedEof);
        }
        Ok(post)
    }
    /// A length delimited field body.
    pub fn len_delimited(&mut self) -> Result<&'a [u8], PbError> {
        let mut len: i64 = 0;
        let mut shift = 0u32;
        loop {
            if shift >= 64 {
                return Err(PbError::IntOverflow);
            }
            if self.pos >= self.buf.len() {
                return Err(PbError::UnexpectedEof);
            }
            let b = self.buf[self.pos];
            self.pos += 1;
            len |= (((b & 0x7f) as i64) << shift) as i64;
            if b < 0x80 {
                break;
            }
            shift += 7;
        }
        if len < 0 {
            return Err(PbError::InvalidLength);
        }
        let post = self.pos.checked_add(len as usize).ok_or(PbError::UnexpectedEof)?;
        if post > self.buf.len() {
            return Err(PbError::UnexpectedEof);
        }
        let s = &self.buf[self.pos..post];
        self.pos = post;
        Ok(s)
    }
    /// Reads a tag and returns (field number, wire type).
    pub fn tag(&mut self, msg: &str) -> Result<(u32, u8), PbError> {
        let wire = self.varint()?;
        let field = (wire >> 3) as i32;
        let wt = (wire & 7) as u8;
        if wt == 4 {
            return Err(PbError::Msg(format!("proto: {}: wiretype end group for non-group", msg)));
        }
        if field <= 0 {
            return Err(PbError::Msg(format!("proto: {}: illegal tag {} (wire type {})", msg, field, wire)));
        }
        Ok((field as u32, wt))
    }
    /// `skipRaft`: skips one unknown field whose tag has just been read.
    pub fn skip(&mut self, wt: u8) -> Result<(), PbError> {
        match wt {
            0 => {
                self.varint()?;
                Ok(())
            }
            1 => self.advance(8),
            2 => {
                self.len_delimited()?;
                Ok(())
            }
            3 => loop {
                let w = self.varint()?;
                let it = (w & 7) as u8;
                if it == 4 {
                    return Ok(());
                }
                self.skip(it)?;
            },
            5 => self.advance(4),
            t => Err(PbError::Msg(format!("proto: illegal wireType {}", t))),
        }
    }
    fn advance(&mut self, n: usize) -> Result<(), PbError> {
        if self.pos + n > self.buf.len() {
            return Err(PbError::UnexpectedEof);
        }
        self.pos += n;
        Ok(())
    }
}

fn wrong_wt(wt: u8, field: &str) -> PbError {
    PbError::Msg(format!("proto: wrong wireType = {} for field {}", wt, field))
}

// ---------------------------------------------------------------------------------------------
// raftpb enums (kept as newtypes: Go keeps unknown values as is)

macro_rules! enum_type {
    ($name:ident { $($var:ident = $val:expr => $str:expr),+ $(,)? }) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
        pub struct $name(pub i32);
        #[allow(non_upper_case_globals)]
        impl $name { $(pub const $var: $name = $name($val);)+ }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.0 { $($val => write!(f, "{}", $str),)+ n => write!(f, "{}", n) }
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(self, f) }
        }
    };
}

enum_type!(EntryType {
    EntryNormal = 0 => "EntryNormal",
    EntryConfChange = 1 => "EntryConfChange",
});

enum_type!(MessageType {
    MsgHup = 0 => "MsgHup",
    MsgBeat = 1 => "MsgBeat",
    MsgProp = 2 => "MsgProp",
    MsgApp = 3 => "MsgApp",
    MsgAppResp = 4 => "MsgAppResp",
    MsgVote = 5 => "MsgVote",
    MsgVoteResp = 6 => "MsgVoteResp",
    MsgSnap = 7 => "MsgSnap",
    MsgHeartbeat = 8 => "MsgHeartbeat",
    MsgHeartbeatResp = 9 => "MsgHeartbeatResp",
    MsgUnreachable = 10 => "MsgUnreachable",
    MsgSnapStatus = 11 => "MsgSnapStatus",
    MsgCheckQuorum = 12 => "MsgCheckQuorum",
    MsgTransferLeader = 13 => "MsgTransferLeader",
    MsgTimeoutNow = 14 => "MsgTimeoutNow",
    MsgReadIndex = 15 => "MsgReadIndex",
    MsgReadIndexResp = 16 => "MsgReadIndexResp",
    MsgPreVote = 17 => "MsgPreVote",
    MsgPreVoteResp = 18 => "MsgPreVoteResp",
});

enum_type!(ConfChangeType {
    ConfChangeAddNode = 0 => "ConfChangeAddNode",
    ConfChangeRemoveNode = 1 => "ConfChangeRemoveNode",
    ConfChangeUpdateNode = 2 => "ConfChangeUpdateNode",
    ConfChangeAddLearnerNode = 3 => "ConfChangeAddLearnerNode",
});

// ---------------------------------------------------------------------------------------------
// raftpb messages

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    pub term: u64,
    pub index: u64,
    pub typ: EntryType,
    pub data: Bytes,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl Entry {
    pub fn size(&self) -> usize {
        let mut n = 1 + sov(self.typ.0 as i64 as u64) + 1 + sov(self.term) + 1 + sov(self.index);
        if let Some(d) = &self.data {
            n += 1 + d.len() + sov(d.len() as u64);
        }
        n + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        out.push(0x08);
        put_varint(out, self.typ.0 as i64 as u64);
        out.push(0x10);
        put_varint(out, self.term);
        out.push(0x18);
        put_varint(out, self.index);
        if let Some(d) = &self.data {
            put_bytes(out, 0x22, d);
        }
        out.extend_from_slice(&self.unknown);
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        self.marshal_to(&mut v);
        v
    }
    pub fn unmarshal(buf: &[u8]) -> Result<Entry, PbError> {
        let mut e = Entry::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("Entry")?;
            match f {
                1 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Type"));
                    }
                    e.typ = EntryType(r.varint()? as i32);
                }
                2 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Term"));
                    }
                    e.term = r.varint()?;
                }
                3 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Index"));
                    }
                    e.index = r.varint()?;
                }
                4 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Data"));
                    }
                    e.data = Some(r.len_delimited()?.to_vec());
                }
                _ => {
                    r.skip(wt)?;
                    e.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(e)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ConfState {
    pub nodes: Vec<u64>,
    pub learners: Vec<u64>,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl ConfState {
    pub fn size(&self) -> usize {
        self.nodes.iter().map(|n| 1 + sov(*n)).sum::<usize>()
            + self.learners.iter().map(|n| 1 + sov(*n)).sum::<usize>()
            + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        for n in &self.nodes {
            out.push(0x08);
            put_varint(out, *n);
        }
        for n in &self.learners {
            out.push(0x10);
            put_varint(out, *n);
        }
        out.extend_from_slice(&self.unknown);
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        self.marshal_to(&mut v);
        v
    }
    pub fn unmarshal(buf: &[u8]) -> Result<ConfState, PbError> {
        let mut c = ConfState::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("ConfState")?;
            match f {
                1 | 2 => {
                    let dst = if f == 1 { &mut c.nodes } else { &mut c.learners };
                    match wt {
                        0 => dst.push(r.varint()?),
                        2 => {
                            // Go bounds the element reads by the whole buffer, not by the
                            // packed length: a last varint may run past it
                            let post = r.packed_end()?;
                            while r.pos() < post {
                                dst.push(r.varint()?);
                            }
                        }
                        _ => return Err(wrong_wt(wt, if f == 1 { "Nodes" } else { "Learners" })),
                    }
                }
                _ => {
                    r.skip(wt)?;
                    c.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(c)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SnapshotMetadata {
    pub conf_state: ConfState,
    pub index: u64,
    pub term: u64,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl SnapshotMetadata {
    pub fn size(&self) -> usize {
        let l = self.conf_state.size();
        1 + l + sov(l as u64) + 1 + sov(self.index) + 1 + sov(self.term) + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        out.push(0x0a);
        put_varint(out, self.conf_state.size() as u64);
        self.conf_state.marshal_to(out);
        out.push(0x10);
        put_varint(out, self.index);
        out.push(0x18);
        put_varint(out, self.term);
        out.extend_from_slice(&self.unknown);
    }
    pub fn unmarshal(buf: &[u8]) -> Result<SnapshotMetadata, PbError> {
        let mut m = SnapshotMetadata::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("SnapshotMetadata")?;
            match f {
                1 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "ConfState"));
                    }
                    m.conf_state = ConfState::unmarshal(r.len_delimited()?)?;
                }
                2 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Index"));
                    }
                    m.index = r.varint()?;
                }
                3 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Term"));
                    }
                    m.term = r.varint()?;
                }
                _ => {
                    r.skip(wt)?;
                    m.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub data: Bytes,
    pub metadata: SnapshotMetadata,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl Snapshot {
    pub fn size(&self) -> usize {
        let mut n = 0;
        if let Some(d) = &self.data {
            n += 1 + d.len() + sov(d.len() as u64);
        }
        let l = self.metadata.size();
        n + 1 + l + sov(l as u64) + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        if let Some(d) = &self.data {
            put_bytes(out, 0x0a, d);
        }
        out.push(0x12);
        put_varint(out, self.metadata.size() as u64);
        self.metadata.marshal_to(out);
        out.extend_from_slice(&self.unknown);
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        self.marshal_to(&mut v);
        v
    }
    pub fn unmarshal(buf: &[u8]) -> Result<Snapshot, PbError> {
        let mut s = Snapshot::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("Snapshot")?;
            match f {
                1 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Data"));
                    }
                    s.data = Some(r.len_delimited()?.to_vec());
                }
                2 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Metadata"));
                    }
                    s.metadata = SnapshotMetadata::unmarshal(r.len_delimited()?)?;
                }
                _ => {
                    r.skip(wt)?;
                    s.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Message {
    pub typ: MessageType,
    pub to: u64,
    pub from: u64,
    pub term: u64,
    pub log_term: u64,
    pub index: u64,
    pub entries: Vec<Entry>,
    pub commit: u64,
    pub snapshot: Snapshot,
    pub reject: bool,
    pub reject_hint: u64,
    pub context: Bytes,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl Message {
    pub fn size(&self) -> usize {
        let mut n = 1 + sov(self.typ.0 as i64 as u64)
            + 1 + sov(self.to)
            + 1 + sov(self.from)
            + 1 + sov(self.term)
            + 1 + sov(self.log_term)
            + 1 + sov(self.index);
        for e in &self.entries {
            let l = e.size();
            n += 1 + l + sov(l as u64);
        }
        n += 1 + sov(self.commit);
        let l = self.snapshot.size();
        n += 1 + l + sov(l as u64);
        n += 2; // reject
        n += 1 + sov(self.reject_hint);
        if let Some(c) = &self.context {
            n += 1 + c.len() + sov(c.len() as u64);
        }
        n + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        out.push(0x08);
        put_varint(out, self.typ.0 as i64 as u64);
        out.push(0x10);
        put_varint(out, self.to);
        out.push(0x18);
        put_varint(out, self.from);
        out.push(0x20);
        put_varint(out, self.term);
        out.push(0x28);
        put_varint(out, self.log_term);
        out.push(0x30);
        put_varint(out, self.index);
        for e in &self.entries {
            out.push(0x3a);
            put_varint(out, e.size() as u64);
            e.marshal_to(out);
        }
        out.push(0x40);
        put_varint(out, self.commit);
        out.push(0x4a);
        put_varint(out, self.snapshot.size() as u64);
        self.snapshot.marshal_to(out);
        out.push(0x50);
        out.push(self.reject as u8);
        out.push(0x58);
        put_varint(out, self.reject_hint);
        if let Some(c) = &self.context {
            put_bytes(out, 0x62, c);
        }
        out.extend_from_slice(&self.unknown);
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        self.marshal_to(&mut v);
        v
    }
    pub fn unmarshal(buf: &[u8]) -> Result<Message, PbError> {
        let mut m = Message::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("Message")?;
            let varint_field = |wt: u8, name: &str| -> Result<(), PbError> {
                if wt != 0 {
                    Err(wrong_wt(wt, name))
                } else {
                    Ok(())
                }
            };
            match f {
                1 => {
                    varint_field(wt, "Type")?;
                    m.typ = MessageType(r.varint()? as i32);
                }
                2 => {
                    varint_field(wt, "To")?;
                    m.to = r.varint()?;
                }
                3 => {
                    varint_field(wt, "From")?;
                    m.from = r.varint()?;
                }
                4 => {
                    varint_field(wt, "Term")?;
                    m.term = r.varint()?;
                }
                5 => {
                    varint_field(wt, "LogTerm")?;
                    m.log_term = r.varint()?;
                }
                6 => {
                    varint_field(wt, "Index")?;
                    m.index = r.varint()?;
                }
                7 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Entries"));
                    }
                    m.entries.push(Entry::unmarshal(r.len_delimited()?)?);
                }
                8 => {
                    varint_field(wt, "Commit")?;
                    m.commit = r.varint()?;
                }
                9 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Snapshot"));
                    }
                    m.snapshot = Snapshot::unmarshal(r.len_delimited()?)?;
                }
                10 => {
                    varint_field(wt, "Reject")?;
                    m.reject = r.varint()? != 0;
                }
                11 => {
                    varint_field(wt, "RejectHint")?;
                    m.reject_hint = r.varint()?;
                }
                12 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Context"));
                    }
                    m.context = Some(r.len_delimited()?.to_vec());
                }
                _ => {
                    r.skip(wt)?;
                    m.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(m)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HardState {
    pub term: u64,
    pub vote: u64,
    pub commit: u64,
}

impl HardState {
    pub fn size(&self) -> usize {
        1 + sov(self.term) + 1 + sov(self.vote) + 1 + sov(self.commit)
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.size());
        out.push(0x08);
        put_varint(&mut out, self.term);
        out.push(0x10);
        put_varint(&mut out, self.vote);
        out.push(0x18);
        put_varint(&mut out, self.commit);
        out
    }
    pub fn unmarshal(buf: &[u8]) -> Result<HardState, PbError> {
        let mut h = HardState::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let _start = r.pos();
            let (f, wt) = r.tag("HardState")?;
            match f {
                1 | 2 | 3 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, ["Term", "Vote", "Commit"][f as usize - 1]));
                    }
                    let v = r.varint()?;
                    match f {
                        1 => h.term = v,
                        2 => h.vote = v,
                        _ => h.commit = v,
                    }
                }
                _ => r.skip(wt)?,
            }
        }
        Ok(h)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ConfChange {
    pub id: u64,
    pub typ: ConfChangeType,
    pub node_id: u64,
    pub context: Bytes,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl ConfChange {
    pub fn size(&self) -> usize {
        let mut n = 1 + sov(self.id) + 1 + sov(self.typ.0 as i64 as u64) + 1 + sov(self.node_id);
        if let Some(c) = &self.context {
            n += 1 + c.len() + sov(c.len() as u64);
        }
        n + self.unknown.len()
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.size());
        out.push(0x08);
        put_varint(&mut out, self.id);
        out.push(0x10);
        put_varint(&mut out, self.typ.0 as i64 as u64);
        out.push(0x18);
        put_varint(&mut out, self.node_id);
        if let Some(c) = &self.context {
            put_bytes(&mut out, 0x22, c);
        }
        out.extend_from_slice(&self.unknown);
        out
    }
    pub fn unmarshal(buf: &[u8]) -> Result<ConfChange, PbError> {
        let mut c = ConfChange::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("ConfChange")?;
            match f {
                1 | 2 | 3 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, ["ID", "Type", "NodeID"][f as usize - 1]));
                    }
                    let v = r.varint()?;
                    match f {
                        1 => c.id = v,
                        2 => c.typ = ConfChangeType(v as i32),
                        _ => c.node_id = v,
                    }
                }
                4 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Context"));
                    }
                    c.context = Some(r.len_delimited()?.to_vec());
                }
                _ => {
                    r.skip(wt)?;
                    c.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(c)
    }
}

// ---------------------------------------------------------------------------------------------
// walpb

/// `walpb.Record`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Record {
    pub typ: i64,
    pub crc: u32,
    pub data: Bytes,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl Record {
    pub fn size(&self) -> usize {
        let mut n = 1 + sov(self.typ as u64) + 1 + sov(self.crc as u64);
        if let Some(d) = &self.data {
            n += 1 + d.len() + sov(d.len() as u64);
        }
        n + self.unknown.len()
    }
    pub fn marshal_to(&self, out: &mut Vec<u8>) {
        out.push(0x08);
        put_varint(out, self.typ as u64);
        out.push(0x10);
        put_varint(out, self.crc as u64);
        if let Some(d) = &self.data {
            put_bytes(out, 0x1a, d);
        }
        out.extend_from_slice(&self.unknown);
    }
    pub fn marshal(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.size());
        self.marshal_to(&mut v);
        v
    }
    pub fn unmarshal(buf: &[u8]) -> Result<Record, PbError> {
        let mut rec = Record::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("Record")?;
            match f {
                1 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Type"));
                    }
                    rec.typ = r.varint()? as i64;
                }
                2 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Crc"));
                    }
                    rec.crc = r.varint()? as u32;
                }
                3 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Data"));
                    }
                    rec.data = Some(r.len_delimited()?.to_vec());
                }
                _ => {
                    r.skip(wt)?;
                    rec.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(rec)
    }
}

/// `walpb.Snapshot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WalSnapshot {
    pub index: u64,
    pub term: u64,
}

impl WalSnapshot {
    pub fn marshal(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0x08);
        put_varint(&mut out, self.index);
        out.push(0x10);
        put_varint(&mut out, self.term);
        out
    }
    pub fn unmarshal(buf: &[u8]) -> Result<WalSnapshot, PbError> {
        let mut s = WalSnapshot::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let _start = r.pos();
            let (f, wt) = r.tag("Snapshot")?;
            match f {
                1 | 2 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, if f == 1 { "Index" } else { "Term" }));
                    }
                    let v = r.varint()?;
                    if f == 1 {
                        s.index = v
                    } else {
                        s.term = v
                    }
                }
                _ => r.skip(wt)?,
            }
        }
        Ok(s)
    }
}

// ---------------------------------------------------------------------------------------------
// snappb

/// `snappb.snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SnapFile {
    pub crc: u32,
    pub data: Bytes,
    /// `XXX_unrecognized`: unknown fields seen while decoding, re-emitted by `marshal`.
    pub unknown: Vec<u8>,
}

impl SnapFile {
    pub fn marshal(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0x08);
        put_varint(&mut out, self.crc as u64);
        if let Some(d) = &self.data {
            put_bytes(&mut out, 0x12, d);
        }
        out.extend_from_slice(&self.unknown);
        out
    }
    pub fn unmarshal(buf: &[u8]) -> Result<SnapFile, PbError> {
        let mut s = SnapFile::default();
        let mut r = Reader::new(buf);
        while !r.done() {
            let start = r.pos();
            let (f, wt) = r.tag("snapshot")?;
            match f {
                1 => {
                    if wt != 0 {
                        return Err(wrong_wt(wt, "Crc"));
                    }
                    s.crc = r.varint()? as u32;
                }
                2 => {
                    if wt != 2 {
                        return Err(wrong_wt(wt, "Data"));
                    }
                    s.data = Some(r.len_delimited()?.to_vec());
                }
                _ => {
                    r.skip(wt)?;
                    s.unknown.extend_from_slice(r.since(start));
                }
            }
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_roundtrip_and_nil_vs_empty() {
        let e = Entry { term: 3, index: 300, typ: EntryType::EntryConfChange, data: Some(vec![]), ..Default::default() };
        let b = e.marshal();
        assert_eq!(b, vec![0x08, 1, 0x10, 3, 0x18, 0xac, 0x02, 0x22, 0]);
        assert_eq!(Entry::unmarshal(&b).unwrap(), e);
        let e = Entry { term: 0, index: 0, typ: EntryType::EntryNormal, data: None, ..Default::default() };
        assert_eq!(e.marshal(), vec![0x08, 0, 0x10, 0, 0x18, 0]);
        assert_eq!(e.size(), 6);
    }

    #[test]
    fn message_size_matches_marshal() {
        let m = Message {
            typ: MessageType::MsgApp,
            to: 2,
            from: 1,
            term: 5,
            log_term: 5,
            index: 77,
            entries: vec![Entry { term: 5, index: 78, typ: EntryType::EntryNormal, data: Some(b"abc".to_vec()), ..Default::default() }],
            commit: 70,
            snapshot: Snapshot::default(),
            reject: true,
            reject_hint: 9,
            context: Some(vec![1, 2]),
            ..Default::default()
        };
        let b = m.marshal();
        assert_eq!(b.len(), m.size());
        assert_eq!(Message::unmarshal(&b).unwrap(), m);
    }

    #[test]
    fn conf_state_packed_accepted() {
        // nodes as one packed field
        let b = [0x0a, 0x03, 1, 2, 3, 0x10, 9];
        let c = ConfState::unmarshal(&b).unwrap();
        assert_eq!(c.nodes, vec![1, 2, 3]);
        assert_eq!(c.learners, vec![9]);
        assert_eq!(c.marshal(), vec![0x08, 1, 0x08, 2, 0x08, 3, 0x10, 9]);
    }

    #[test]
    fn unknown_fields_skipped_and_errors() {
        // unknown varint field 15 then Term=7
        let b = [0x78, 0x05, 0x10, 7];
        let e = Entry::unmarshal(&b).unwrap();
        assert_eq!(e.term, 7);
        // kept as XXX_unrecognized and re-emitted after the known fields
        assert_eq!(e.marshal(), vec![0x08, 0, 0x10, 7, 0x18, 0, 0x78, 0x05]);
        assert_eq!(Entry::unmarshal(&[0x22, 5, 1]).unwrap_err(), PbError::UnexpectedEof);
        assert!(Entry::unmarshal(&[0x0a, 0]).is_err()); // wrong wire type for Type
    }

    #[test]
    fn record_negative_type_is_ten_bytes() {
        let r = Record { typ: -1, crc: 0, data: None, ..Default::default() };
        let b = r.marshal();
        assert_eq!(b.len(), 1 + 10 + 2);
        assert_eq!(Record::unmarshal(&b).unwrap(), r);
    }
}
