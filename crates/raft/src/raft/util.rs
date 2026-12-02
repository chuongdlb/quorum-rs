//! `raft/util.go`

use crate::pb::{Entry, Message, MessageType, Snapshot};

pub fn is_local_msg(t: MessageType) -> bool {
    t == MessageType::MsgHup
        || t == MessageType::MsgBeat
        || t == MessageType::MsgUnreachable
        || t == MessageType::MsgSnapStatus
        || t == MessageType::MsgCheckQuorum
}

pub fn is_response_msg(t: MessageType) -> bool {
    t == MessageType::MsgAppResp
        || t == MessageType::MsgVoteResp
        || t == MessageType::MsgHeartbeatResp
        || t == MessageType::MsgUnreachable
        || t == MessageType::MsgPreVoteResp
}

pub fn vote_resp_msg_type(t: MessageType) -> MessageType {
    match t {
        MessageType::MsgVote => MessageType::MsgVoteResp,
        MessageType::MsgPreVote => MessageType::MsgPreVoteResp,
        _ => panic!("not a vote message: {}", t),
    }
}

/// `limitSize`: the longest prefix of `ents` whose total size is within `max_size` (at least
/// one entry).
pub fn limit_size(ents: &[Entry], max_size: u64) -> &[Entry] {
    if ents.is_empty() {
        return ents;
    }
    let mut size = ents[0].size();
    let mut limit = 1;
    while limit < ents.len() {
        size += ents[limit].size();
        if size as u64 > max_size {
            break;
        }
        limit += 1;
    }
    &ents[..limit]
}

pub fn describe_entry(e: &Entry) -> String {
    let formatted = match &e.data {
        Some(d) => format!("{:?}", String::from_utf8_lossy(d)),
        None => "\"\"".to_string(),
    };
    format!("{}/{} {} {}", e.term, e.index, e.typ, formatted)
}

/// `DescribeMessage` (without an entry formatter).
pub fn describe_message(m: &Message) -> String {
    let mut s = format!("{:x}->{:x} {} Term:{} Log:{}/{}", m.from, m.to, m.typ, m.term, m.log_term, m.index);
    if m.reject {
        s.push_str(" Rejected");
        if m.reject_hint != 0 {
            s.push_str(&format!("(Hint:{})", m.reject_hint));
        }
    }
    if m.commit != 0 {
        s.push_str(&format!(" Commit:{}", m.commit));
    }
    if !m.entries.is_empty() {
        s.push_str(" Entries:[");
        for (i, e) in m.entries.iter().enumerate() {
            if i != 0 {
                s.push_str(", ");
            }
            s.push_str(&describe_entry(e));
        }
        s.push(']');
    }
    if !is_empty_snap(&m.snapshot) {
        s.push_str(&format!(" Snapshot:{:?}", m.snapshot));
    }
    s
}

pub fn is_empty_snap(sp: &Snapshot) -> bool {
    sp.metadata.index == 0
}
