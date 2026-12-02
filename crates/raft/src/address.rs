//! GoQuorum `raft/peer.go` `Address` and the snapshot payload of `raft/snapshot.go`, byte
//! compatible with the Go RLP encodings (the "new" struct format with a hostname and the legacy
//! IP-only format that Go still writes when every address is an IP).

use quorum_rlp::{self as rlp, Decodable, Encodable, ListDecoder, RawValue};
use std::net::{Ipv4Addr, Ipv6Addr};

pub type NodeId = [u8; 64];

/// Serializable information about a peer (`raft.Address`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub raft_id: u16,
    pub node_id: NodeId,
    /// Go `net.IP`; empty in everything the Go node writes, kept for byte-exact re-encoding.
    pub ip: Vec<u8>,
    pub p2p_port: u16,
    pub raft_port: u16,
    /// Go `string`: arbitrary bytes (normally a DNS name or an IP literal).
    pub hostname: Vec<u8>,
    /// Additional fields (forward compatibility, `rlp:"tail"`).
    pub rest: Vec<RawValue>,
}

impl Default for Address {
    fn default() -> Self {
        Address { raft_id: 0, node_id: [0; 64], ip: Vec::new(), p2p_port: 0, raft_port: 0, hostname: Vec::new(), rest: Vec::new() }
    }
}

/// Go `net.ParseIP`: the 16 byte form of an IPv4 or IPv6 literal.
pub fn parse_ip(s: &[u8]) -> Option<[u8; 16]> {
    let s = std::str::from_utf8(s).ok()?;
    if let Ok(v4) = s.parse::<Ipv4Addr>() {
        return Some(v4.to_ipv6_mapped().octets());
    }
    // Go rejects zones ("fe80::1%eth0"); Rust's parser does as well
    s.parse::<Ipv6Addr>().ok().map(|a| a.octets())
}

/// Go `net.IP.String` (Go 1.20 formatting).
pub fn go_ip_string(ip: &[u8]) -> String {
    if ip.is_empty() {
        return "<nil>".into();
    }
    if ip.len() != 4 && ip.len() != 16 {
        return format!("?{}", ip.iter().map(|b| format!("{:02x}", b)).collect::<String>());
    }
    // To4
    let v4 = if ip.len() == 4 {
        Some([ip[0], ip[1], ip[2], ip[3]])
    } else if ip[..10].iter().all(|b| *b == 0) && ip[10] == 0xff && ip[11] == 0xff {
        Some([ip[12], ip[13], ip[14], ip[15]])
    } else {
        None
    };
    if let Some(p) = v4 {
        return format!("{}.{}.{}.{}", p[0], p[1], p[2], p[3]);
    }
    // IPv6: find the longest run of zeros (the first one on a tie)
    let (mut e0, mut e1): (i32, i32) = (-1, -1);
    let mut i = 0usize;
    while i < 16 {
        let mut j = i;
        while j < 16 && ip[j] == 0 && ip[j + 1] == 0 {
            j += 2;
        }
        if j > i && (j - i) as i32 > e1 - e0 {
            e0 = i as i32;
            e1 = j as i32;
            i = j;
        }
        i += 2;
    }
    // "::" MUST NOT be used to shorten just one 16 bit 0 field
    if e1 - e0 <= 2 {
        e0 = -1;
        e1 = -1;
    }
    let mut out = String::new();
    let mut i = 0usize;
    while i < 16 {
        if i as i32 == e0 {
            out.push_str("::");
            i = e1 as usize;
            if i >= 16 {
                break;
            }
        } else if i > 0 {
            out.push(':');
        }
        out.push_str(&format!("{:x}", (ip[i] as u16) << 8 | ip[i + 1] as u16));
        i += 2;
    }
    out
}

impl Encodable for Address {
    /// The struct (new) format: `[raftId, nodeId, ip, p2pPort, raftPort, hostname, rest...]`.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        rlp::encode_list(out, |o| {
            self.raft_id.rlp_append(o);
            self.node_id.rlp_append(o);
            rlp::append_bytes(o, &self.ip);
            self.p2p_port.rlp_append(o);
            self.raft_port.rlp_append(o);
            rlp::append_bytes(o, &self.hostname);
            for r in &self.rest {
                r.rlp_append(o);
            }
        });
    }
}

impl Decodable for Address {
    fn rlp_decode(buf: &mut &[u8]) -> rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Address>(buf)?;
        let raft_id = l.field::<u16, Address>("RaftId")?;
        let node_id = l.field::<NodeId, Address>("NodeId")?;
        let ip = l.field::<Vec<u8>, Address>("Ip")?;
        let p2p_port = l.field::<u16, Address>("P2pPort")?;
        let raft_port = l.field::<u16, Address>("RaftPort")?;
        let hostname = l.field::<Vec<u8>, Address>("Hostname")?;
        let mut rest = Vec::new();
        while !l.is_empty() {
            rest.push(l.next::<RawValue>()?);
        }
        Ok(Address { raft_id, node_id, ip, p2p_port, raft_port, hostname, rest })
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("raft.Address")
    }
}

/// `AddressWithoutHostname`, the legacy layout.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AddressWithoutHostname {
    raft_id: u16,
    node_id: NodeId,
    ip: Vec<u8>,
    p2p_port: u16,
    raft_port: u16,
}

impl Encodable for AddressWithoutHostname {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        rlp::encode_list(out, |o| {
            self.raft_id.rlp_append(o);
            self.node_id.rlp_append(o);
            rlp::append_bytes(o, &self.ip);
            self.p2p_port.rlp_append(o);
            self.raft_port.rlp_append(o);
        });
    }
}

impl Decodable for AddressWithoutHostname {
    fn rlp_decode(buf: &mut &[u8]) -> rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<AddressWithoutHostname>(buf)?;
        let a = AddressWithoutHostname {
            raft_id: l.field::<u16, AddressWithoutHostname>("RaftId")?,
            node_id: l.field::<NodeId, AddressWithoutHostname>("NodeId")?,
            ip: l.field::<Vec<u8>, AddressWithoutHostname>("Ip")?,
            p2p_port: l.field::<u16, AddressWithoutHostname>("P2pPort")?,
            raft_port: l.field::<u16, AddressWithoutHostname>("RaftPort")?,
        };
        l.finish_for::<AddressWithoutHostname>()?;
        Ok(a)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("struct { RaftId uint16; ... }")
    }
}

impl Address {
    /// The hostname as text (lossy for non-UTF-8 bytes).
    pub fn hostname_str(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.hostname)
    }

    /// `addr.toBytes()`: the legacy five-element list when `hostname` is an IP literal, the
    /// struct format otherwise.
    pub fn to_bytes(&self) -> Vec<u8> {
        match parse_ip(&self.hostname) {
            None => rlp::encode(self),
            Some(ip) => {
                let mut out = Vec::new();
                rlp::encode_list(&mut out, |o| {
                    self.raft_id.rlp_append(o);
                    self.node_id.rlp_append(o);
                    rlp::append_bytes(o, &ip);
                    self.p2p_port.rlp_append(o);
                    self.raft_port.rlp_append(o);
                });
                out
            }
        }
    }

    /// `bytesToAddress`: tries the new format first, then the legacy one. Trailing bytes after
    /// the first value are ignored like Go's `Stream.Decode`.
    pub fn from_bytes(input: &[u8]) -> Result<Address, rlp::Error> {
        let mut b = input;
        if let Ok(a) = Address::rlp_decode(&mut b) {
            return Ok(a);
        }
        let mut b = input;
        let old = AddressWithoutHostname::rlp_decode(&mut b)?;
        Ok(Address {
            raft_id: old.raft_id,
            node_id: old.node_id,
            ip: Vec::new(),
            p2p_port: old.p2p_port,
            raft_port: old.raft_port,
            hostname: go_ip_string(&old.ip).into_bytes(),
            rest: Vec::new(),
        })
    }
}

/// `SnapshotWithHostnames`: the payload of a raft snapshot (`raftpb.Snapshot.Data`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotPayload {
    pub addresses: Vec<Address>,
    pub removed_raft_ids: Vec<u16>,
    pub head_block_hash: [u8; 32],
}

impl SnapshotPayload {
    /// `toBytes`: the legacy layout when every address is an IP literal, else the new one.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut old = Vec::with_capacity(self.addresses.len());
        let mut use_old = true;
        for a in &self.addresses {
            match parse_ip(&a.hostname) {
                None => {
                    use_old = false;
                    break;
                }
                Some(ip) => old.push(AddressWithoutHostname {
                    raft_id: a.raft_id,
                    node_id: a.node_id,
                    ip: ip.to_vec(),
                    p2p_port: a.p2p_port,
                    raft_port: a.raft_port,
                }),
            }
        }
        let mut out = Vec::new();
        rlp::encode_list(&mut out, |o| {
            if use_old {
                rlp::encode_slice(o, &old);
            } else {
                rlp::encode_slice(o, &self.addresses);
            }
            rlp::encode_slice(o, &self.removed_raft_ids);
            self.head_block_hash.rlp_append(o);
        });
        out
    }

    /// `bytesToSnapshot`
    pub fn from_bytes(input: &[u8]) -> Result<SnapshotPayload, String> {
        let new = (|| -> rlp::Result<SnapshotPayload> {
            let mut b = input;
            let mut l = ListDecoder::new(&mut b)?;
            let addresses = l.next_vec::<Address>()?;
            let removed_raft_ids = l.next_vec::<u16>()?;
            let head_block_hash = l.next::<[u8; 32]>()?;
            l.finish()?;
            Ok(SnapshotPayload { addresses, removed_raft_ids, head_block_hash })
        })();
        let err_new = match new {
            Ok(s) => return Ok(s),
            Err(e) => e,
        };
        let old = (|| -> rlp::Result<SnapshotPayload> {
            let mut b = input;
            let mut l = ListDecoder::new(&mut b)?;
            let addresses = l.next_vec::<AddressWithoutHostname>()?;
            let removed_raft_ids = l.next_vec::<u16>()?;
            let head_block_hash = l.next::<[u8; 32]>()?;
            l.finish()?;
            Ok(SnapshotPayload {
                addresses: addresses
                    .into_iter()
                    .map(|a| Address {
                        raft_id: a.raft_id,
                        node_id: a.node_id,
                        ip: Vec::new(),
                        p2p_port: a.p2p_port,
                        raft_port: a.raft_port,
                        hostname: go_ip_string(&a.ip).into_bytes(),
                        rest: Vec::new(),
                    })
                    .collect(),
                removed_raft_ids,
                head_block_hash,
            })
        })();
        match old {
            Ok(s) => Ok(s),
            Err(e) => Err(format!("failed to RLP-decode Snapshot: {}, {}", err_new, e)),
        }
    }
}
