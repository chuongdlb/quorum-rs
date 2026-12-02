use super::Error;
use std::fmt;

/// Go `enode.ID`: a unique identifier for each node (the Keccak256 of the public key for the
/// v4 scheme).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ID(pub [u8; 32]);

impl ID {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Go `ID.TerminalString`: the first 8 bytes in hex.
    pub fn terminal_string(&self) -> String {
        hex::encode(&self.0[..8])
    }

    /// Go `ID.MarshalText`.
    pub fn marshal_text(&self) -> String {
        hex::encode(self.0)
    }

    /// Go `ID.UnmarshalText`.
    pub fn unmarshal_text(text: &str) -> Result<ID, Error> {
        parse_id(text)
    }
}

impl fmt::Display for ID {
    /// Go `ID.String` (`%x`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for ID {
    /// Go `ID.GoString`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "enode.HexID(\"{}\")", hex::encode(self.0))
    }
}

impl serde::Serialize for ID {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> serde::Deserialize<'de> for ID {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        ID::unmarshal_text(&s).map_err(serde::de::Error::custom)
    }
}

/// Go `enode.EnodeID`: a 64-byte (uncompressed public key) node identifier used by the Quorum
/// raft consensus.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnodeID(pub [u8; 64]);

impl Default for EnodeID {
    fn default() -> Self {
        EnodeID([0; 64])
    }
}

impl fmt::Display for EnodeID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for EnodeID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "enode.HexID(\"{}\")", hex::encode(self.0))
    }
}

impl EnodeID {
    pub fn marshal_text(&self) -> String {
        hex::encode(self.0)
    }
    pub fn unmarshal_text(text: &str) -> Result<EnodeID, Error> {
        raft_hex_id(text)
    }
}

impl serde::Serialize for EnodeID {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.marshal_text())
    }
}

impl<'de> serde::Deserialize<'de> for EnodeID {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        EnodeID::unmarshal_text(&s).map_err(serde::de::Error::custom)
    }
}

/// Go `hex.DecodeString` error texts.
pub(crate) fn go_hex_decode(s: &str) -> Result<Vec<u8>, Error> {
    let b = s.as_bytes();
    let bad = |c: u8| Error(format!("encoding/hex: invalid byte: U+{:04X} {}", c, quorum_common::math::go_quote(&(c as char).to_string()).replace('"', "'")));
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = from_hex_char(b[i]).ok_or_else(|| bad(b[i]))?;
        let lo = from_hex_char(b[i + 1]).ok_or_else(|| bad(b[i + 1]))?;
        out.push(hi << 4 | lo);
        i += 2;
    }
    if b.len() % 2 == 1 {
        if from_hex_char(b[b.len() - 1]).is_none() {
            return Err(bad(b[b.len() - 1]));
        }
        return Err(Error("encoding/hex: odd length hex string".into()));
    }
    Ok(out)
}

fn from_hex_char(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Go `enode.HexID`: panics on invalid input.
pub fn hex_id(s: &str) -> ID {
    parse_id(s).unwrap_or_else(|e| panic!("{e}"))
}

/// Go `enode.RaftHexID`.
pub fn raft_hex_id(s: &str) -> Result<EnodeID, Error> {
    let b = go_hex_decode(s.strip_prefix("0x").unwrap_or(s))?;
    if b.len() != 64 {
        return Err(Error(format!("wrong length, want {} hex chars", 64 * 2)));
    }
    let mut id = EnodeID::default();
    id.0.copy_from_slice(&b);
    Ok(id)
}

/// Go `enode.ParseID`: parses a hex-encoded node ID (an optional `0x` prefix is allowed).
pub fn parse_id(s: &str) -> Result<ID, Error> {
    let b = go_hex_decode(s.strip_prefix("0x").unwrap_or(s))?;
    if b.len() != 32 {
        return Err(Error(format!("wrong length, want {} hex chars", 32 * 2)));
    }
    let mut id = ID::default();
    id.0.copy_from_slice(&b);
    Ok(id)
}

/// Go `enode.DistCmp`: compares the distances a->target and b->target. Returns -1 if a is
/// closer to target, 1 if b is closer to target and 0 if they are equal.
pub fn dist_cmp(target: &ID, a: &ID, b: &ID) -> i32 {
    for i in 0..32 {
        let da = a.0[i] ^ target.0[i];
        let db = b.0[i] ^ target.0[i];
        if da > db {
            return 1;
        } else if da < db {
            return -1;
        }
    }
    0
}

/// Go `enode.LogDist`: the logarithmic distance between a and b, `log2(a ^ b)`.
pub fn log_dist(a: &ID, b: &ID) -> i32 {
    let mut lz = 0;
    for i in 0..32 {
        let x = a.0[i] ^ b.0[i];
        if x == 0 {
            lz += 8;
        } else {
            lz += x.leading_zeros() as i32;
            break;
        }
    }
    32 * 8 - lz
}
