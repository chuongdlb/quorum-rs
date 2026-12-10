use super::{decode_string_bytes, Entry};
use quorum_rlp::{decode, encode, Decodable, Encodable};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

macro_rules! uint_entry {
    ($name:ident, $gname:expr, $key:expr, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct $name(pub u16);

        impl Entry for $name {
            fn enr_key(&self) -> String {
                $key.to_string()
            }
            fn encode_value(&self) -> Result<Vec<u8>, String> {
                Ok(encode(&self.0))
            }
            fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
                self.0 = decode::<u16>(raw).map_err(|e| retype(e, "uint16", $gname))?;
                Ok(())
            }
        }
    };
}

/// Rewrites the Go type name in an RLP decode error ("... for uint16" -> "... for enr.TCP").
pub(crate) fn retype(e: quorum_rlp::Error, from: &str, to: &str) -> String {
    let s = e.to_string();
    match s.find(&format!(" for {from}")) {
        Some(i) => format!("{} for {}{}", &s[..i], to, &s[i + 5 + from.len()..]),
        None => s,
    }
}

uint_entry!(Tcp, "enr.TCP", "tcp", "TCP port (Go `enr.TCP`).");
uint_entry!(Tcp6, "enr.TCP6", "tcp6", "TCP port for IPv6 (Go `enr.TCP6`).");
uint_entry!(Udp, "enr.UDP", "udp", "UDP port (Go `enr.UDP`).");
uint_entry!(Udp6, "enr.UDP6", "udp6", "UDP port for IPv6 (Go `enr.UDP6`).");
uint_entry!(RaftPort, "enr.RaftPort", "raftport", "Quorum raft port (Go `enr.RaftPort`).");

/// The identity scheme name, key "id" (Go `enr.ID`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ID(pub String);

/// The default identity scheme.
pub const ID_V4: &str = "v4";

impl Entry for ID {
    fn enr_key(&self) -> String {
        "id".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(self.0.as_str()))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.0 = decode::<String>(raw).map_err(|e| retype(e, "string", "enr.ID"))?;
        Ok(())
    }
}

/// Quorum hostname entry, key "hostname" (Go `enr.Hostname`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hostname(pub String);

impl Entry for Hostname {
    fn enr_key(&self) -> String {
        "hostname".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(self.0.as_str()))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.0 = decode::<String>(raw).map_err(|e| retype(e, "string", "enr.Hostname"))?;
        Ok(())
    }
}

/// Decodes an RLP string into a Go `[]byte`-kinded type called `gotype` (e.g. `net.IP`).
pub(crate) fn decode_typed_bytes(raw: &[u8], gotype: &str) -> Result<Vec<u8>, String> {
    decode::<Vec<u8>>(raw).map_err(|e| retype(e, "[]uint8", gotype))
}

/// Go `%v` of a `[]byte`-based type without a `String` method (`enr.IP`, `enr.IPv4`, ...).
fn go_bytes_v(b: &[u8]) -> String {
    let parts: Vec<String> = b.iter().map(|x| x.to_string()).collect();
    format!("[{}]", parts.join(" "))
}

/// Go `net.IP.String()` for a raw byte slice (invalid lengths print as `?<hex>`).
pub fn go_ip_string(b: &[u8]) -> String {
    match b.len() {
        4 => Ipv4Addr::new(b[0], b[1], b[2], b[3]).to_string(),
        16 => {
            let a: [u8; 16] = b.try_into().unwrap();
            let v6 = Ipv6Addr::from(a);
            match v6.to_ipv4_mapped() {
                Some(v4) => v4.to_string(),
                None => v6.to_string(),
            }
        }
        _ => format!("?{}", hex::encode(b)),
    }
}

/// Either IPv4 or IPv6 address; the key is "ip" or "ip6" (Go `enr.IP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ip(pub IpAddr);

fn is_v4(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => true,
        IpAddr::V6(a) => a.to_ipv4_mapped().is_some(),
    }
}

fn to_4(ip: &IpAddr) -> Option<[u8; 4]> {
    match ip {
        IpAddr::V4(a) => Some(a.octets()),
        IpAddr::V6(a) => a.to_ipv4_mapped().map(|v| v.octets()),
    }
}

fn to_16(ip: &IpAddr) -> [u8; 16] {
    match ip {
        IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
        IpAddr::V6(a) => a.octets(),
    }
}

impl Entry for Ip {
    fn enr_key(&self) -> String {
        if is_v4(&self.0) { "ip" } else { "ip6" }.into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(match to_4(&self.0) {
            Some(a) => encode(&a[..]),
            None => encode(&to_16(&self.0)[..]),
        })
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let b = decode_typed_bytes(raw, "net.IP")?;
        self.0 = match b.len() {
            4 => IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3])),
            16 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&b[..]).unwrap())),
            _ => return Err(format!("invalid IP address, want 4 or 16 bytes: {}", go_bytes_v(&b))),
        };
        Ok(())
    }
}

/// IPv4 address, key "ip" (Go `enr.IPv4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4(pub Ipv4Addr);

impl Default for Ipv4 {
    fn default() -> Self {
        Ipv4(Ipv4Addr::UNSPECIFIED)
    }
}

impl Entry for Ipv4 {
    fn enr_key(&self) -> String {
        "ip".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(&self.0.octets()[..]))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let b = decode_typed_bytes(raw, "net.IP")?;
        if b.len() != 4 {
            return Err(format!("invalid IPv4 address, want 4 bytes: {}", go_bytes_v(&b)));
        }
        self.0 = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
        Ok(())
    }
}

/// IPv6 address, key "ip6" (Go `enr.IPv6`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv6(pub Ipv6Addr);

impl Default for Ipv6 {
    fn default() -> Self {
        Ipv6(Ipv6Addr::UNSPECIFIED)
    }
}

impl Entry for Ipv6 {
    fn enr_key(&self) -> String {
        "ip6".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(&self.0.octets()[..]))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let b = decode_typed_bytes(raw, "net.IP")?;
        if b.len() != 16 {
            return Err(format!("invalid IPv6 address, want 16 bytes: {}", go_bytes_v(&b)));
        }
        self.0 = Ipv6Addr::from(<[u8; 16]>::try_from(&b[..]).unwrap());
        Ok(())
    }
}

/// A generic entry holding any RLP-codable value under a custom key (Go `enr.WithEntry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithEntry<T> {
    pub key: String,
    pub value: T,
}

impl<T> WithEntry<T> {
    pub fn new(key: impl Into<String>, value: T) -> Self {
        WithEntry { key: key.into(), value }
    }
}

impl<T: Encodable + Decodable> Entry for WithEntry<T> {
    fn enr_key(&self) -> String {
        self.key.clone()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(&self.value))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.value = decode::<T>(raw).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// A raw byte-string entry (e.g. the test identity or `secp256k1` public key bytes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BytesEntry {
    pub key: String,
    pub value: Vec<u8>,
}

impl BytesEntry {
    pub fn new(key: impl Into<String>, value: Vec<u8>) -> Self {
        BytesEntry { key: key.into(), value }
    }
}

impl Entry for BytesEntry {
    fn enr_key(&self) -> String {
        self.key.clone()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(encode(&self.value))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.value = decode_string_bytes(raw)?;
        Ok(())
    }
}
