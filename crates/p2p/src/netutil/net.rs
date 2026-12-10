use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

/// Go `net.IP.To4()` for an address: the 4 bytes of an IPv4 address (or of an IPv4-mapped
/// IPv6 address).
pub fn to4(ip: &IpAddr) -> Option<[u8; 4]> {
    match ip {
        IpAddr::V4(a) => Some(a.octets()),
        IpAddr::V6(a) => a.to_ipv4_mapped().map(|v| v.octets()),
    }
}

/// Go `net.IP.To16()`.
pub fn to16(ip: &IpAddr) -> [u8; 16] {
    match ip {
        IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
        IpAddr::V6(a) => a.octets(),
    }
}

/// Go `net.IP.IsLoopback`.
pub fn is_loopback(ip: &IpAddr) -> bool {
    match to4(ip) {
        Some(b) => b[0] == 127,
        None => matches!(ip, IpAddr::V6(a) if *a == Ipv6Addr::LOCALHOST),
    }
}

/// Go `net.IP.IsMulticast`.
pub fn is_multicast(ip: &IpAddr) -> bool {
    match to4(ip) {
        Some(b) => b[0] & 0xf0 == 0xe0,
        None => matches!(ip, IpAddr::V6(a) if a.octets()[0] == 0xff),
    }
}

/// Go `net.IP.IsUnspecified`.
pub fn is_unspecified(ip: &IpAddr) -> bool {
    match to4(ip) {
        Some(b) => b == [0, 0, 0, 0],
        None => matches!(ip, IpAddr::V6(a) if *a == Ipv6Addr::UNSPECIFIED),
    }
}

/// Go `net.IP.String()`: IPv4 (also IPv4-mapped) in dotted form, IPv6 per RFC 5952.
pub fn ip_string(ip: &IpAddr) -> String {
    match to4(ip) {
        Some(b) => Ipv4Addr::from(b).to_string(),
        None => match ip {
            IpAddr::V6(a) => a.to_string(),
            IpAddr::V4(a) => a.to_string(),
        },
    }
}

/// Go `net.ParseError{Type: "CIDR address"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub typ: String,
    pub text: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.typ, self.text)
    }
}

impl std::error::Error for ParseError {}

/// Go `net.IPNet`: `ip` is already masked; both have 4 (IPv4) or 16 (IPv6) bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpNet {
    pub ip: Vec<u8>,
    pub mask: Vec<u8>,
}

/// Go `net.CIDRMask`.
pub fn cidr_mask(ones: usize, bits: usize) -> Option<Vec<u8>> {
    if bits != 32 && bits != 128 {
        return None;
    }
    if ones > bits {
        return None;
    }
    let mut m = vec![0u8; bits / 8];
    let mut n = ones;
    for b in m.iter_mut() {
        if n >= 8 {
            *b = 0xff;
            n -= 8;
            continue;
        }
        *b = !(0xffu8 >> n);
        n = 0;
    }
    Some(m)
}

/// Go `net.ParseCIDR` (go1.20, `netip` based): returns the address and the network.
pub fn parse_cidr(s: &str) -> Result<(IpAddr, IpNet), ParseError> {
    let err = || ParseError { typ: "CIDR address".into(), text: s.to_string() };
    let i = s.find('/').ok_or_else(err)?;
    let (addr, mask) = (&s[..i], &s[i + 1..]);
    if addr.contains('%') {
        return Err(err());
    }
    let ip: IpAddr = addr.parse().map_err(|_| err())?;
    // Go `dtoi`: leading digits, `big` (0xFFFFFF) cap.
    let digits = mask.bytes().take_while(|c| c.is_ascii_digit()).count();
    let mut n: usize = 0;
    let mut ok = digits > 0;
    for c in mask.bytes().take(digits) {
        n = n * 10 + (c - b'0') as usize;
        if n >= 0xFFFFFF {
            ok = false;
            break;
        }
    }
    let bitlen = if ip.is_ipv4() { 32 } else { 128 };
    if !ok || digits != mask.len() || n > bitlen {
        return Err(err());
    }
    let m = cidr_mask(n, bitlen).unwrap();
    let ip_bytes: Vec<u8> = match ip {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    };
    let masked: Vec<u8> = ip_bytes.iter().zip(m.iter()).map(|(a, b)| a & b).collect();
    Ok((ip, IpNet { ip: masked, mask: m }))
}

fn simple_mask_length(m: &[u8]) -> i32 {
    let mut n = 0;
    for (i, v) in m.iter().enumerate() {
        if *v == 0xff {
            n += 8;
            continue;
        }
        // found non-ff byte: count 1 bits
        let mut v = *v;
        while v & 0x80 != 0 {
            n += 1;
            v <<= 1;
        }
        if v != 0 {
            return -1;
        }
        for b in &m[i + 1..] {
            if *b != 0 {
                return -1;
            }
        }
        break;
    }
    n
}

impl IpNet {
    fn network_number_and_mask(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        let ip: Vec<u8> = if self.ip.len() == 16 && self.ip[..10].iter().all(|b| *b == 0) && self.ip[10] == 0xff && self.ip[11] == 0xff {
            self.ip[12..].to_vec()
        } else if self.ip.len() == 4 {
            self.ip.clone()
        } else if self.ip.len() == 16 {
            self.ip.clone()
        } else {
            return None;
        };
        let m = match self.mask.len() {
            4 => {
                if ip.len() != 4 {
                    return None;
                }
                self.mask.clone()
            }
            16 => {
                if ip.len() == 4 {
                    self.mask[12..].to_vec()
                } else {
                    self.mask.clone()
                }
            }
            _ => return None,
        };
        Some((ip, m))
    }

    /// Go `IPNet.Contains`.
    pub fn contains(&self, ip: &IpAddr) -> bool {
        let (nn, m) = match self.network_number_and_mask() {
            Some(x) => x,
            None => return false,
        };
        let ipb: Vec<u8> = match to4(ip) {
            Some(b) => b.to_vec(),
            None => to16(ip).to_vec(),
        };
        if ipb.len() != nn.len() {
            return false;
        }
        (0..ipb.len()).all(|i| nn[i] & m[i] == ipb[i] & m[i])
    }
}

impl fmt::Display for IpNet {
    /// Go `IPNet.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (nn, m) = match self.network_number_and_mask() {
            Some(x) => x,
            None => return f.write_str("<nil>"),
        };
        let ip = |b: &[u8]| -> String {
            if b.len() == 4 {
                Ipv4Addr::new(b[0], b[1], b[2], b[3]).to_string()
            } else {
                ip_string(&IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(b).unwrap())))
            }
        };
        let l = simple_mask_length(&m);
        if l == -1 {
            write!(f, "{}/{}", ip(&nn), hex::encode(&m))
        } else {
            write!(f, "{}/{}", ip(&nn), l)
        }
    }
}

/// Go `netutil.Netlist`: a list of IP networks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Netlist(pub Vec<IpNet>);

impl Netlist {
    /// Go `ParseNetlist`.
    pub fn parse(s: &str) -> Result<Netlist, ParseError> {
        let cleaned: String = s.chars().filter(|c| !matches!(c, ' ' | '\n' | '\t')).collect();
        let mut l = Vec::new();
        for mask in cleaned.split(',') {
            if mask.is_empty() {
                continue;
            }
            let (_, n) = parse_cidr(mask)?;
            l.push(n);
        }
        Ok(Netlist(l))
    }

    /// Go `MarshalTOML`.
    pub fn marshal_toml(&self) -> Vec<String> {
        self.0.iter().map(|n| n.to_string()).collect()
    }

    /// Go `UnmarshalTOML` (after the string list was decoded).
    pub fn unmarshal_toml(&mut self, masks: &[String]) -> Result<(), ParseError> {
        for mask in masks {
            let (_, n) = parse_cidr(mask)?;
            self.0.push(n);
        }
        Ok(())
    }

    /// Go `Add`: panics on an invalid CIDR.
    pub fn add(&mut self, cidr: &str) {
        let (_, n) = parse_cidr(cidr).unwrap_or_else(|e| panic!("{e}"));
        self.0.push(n);
    }

    /// Go `Contains`.
    pub fn contains(&self, ip: &IpAddr) -> bool {
        self.0.iter().any(|n| n.contains(ip))
    }
}

/// Go `(*Netlist)(nil).Contains`.
pub fn netlist_contains(l: Option<&Netlist>, ip: &IpAddr) -> bool {
    l.is_some_and(|l| l.contains(ip))
}

struct Lists {
    lan4: Netlist,
    lan6: Netlist,
    special4: Netlist,
    special6: Netlist,
}

fn lists() -> &'static Lists {
    static L: OnceLock<Lists> = OnceLock::new();
    L.get_or_init(|| {
        let mut l = Lists {
            lan4: Netlist::default(),
            lan6: Netlist::default(),
            special4: Netlist::default(),
            special6: Netlist::default(),
        };
        for c in ["0.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"] {
            l.lan4.add(c);
        }
        for c in ["fe80::/10", "fc00::/7"] {
            l.lan6.add(c);
        }
        for c in [
            "192.0.0.0/29",
            "192.0.0.9/32",
            "192.0.0.170/32",
            "192.0.0.171/32",
            "192.0.2.0/24",
            "192.31.196.0/24",
            "192.52.193.0/24",
            "192.88.99.0/24",
            "192.175.48.0/24",
            "198.18.0.0/15",
            "198.51.100.0/24",
            "203.0.113.0/24",
            "255.255.255.255/32",
        ] {
            l.special4.add(c);
        }
        for c in [
            "100::/64",
            "2001::/32",
            "2001:1::1/128",
            "2001:2::/48",
            "2001:3::/32",
            "2001:4:112::/48",
            "2001:5::/32",
            "2001:10::/28",
            "2001:20::/28",
            "2001:db8::/32",
            "2002::/16",
        ] {
            l.special6.add(c);
        }
        l
    })
}

/// Go `netutil.IsLAN`: whether an IP is a local network or loopback address.
pub fn is_lan(ip: &IpAddr) -> bool {
    if is_loopback(ip) {
        return true;
    }
    if to4(ip).is_some() {
        return lists().lan4.contains(ip);
    }
    lists().lan6.contains(ip)
}

/// Go `netutil.IsSpecialNetwork`: whether an IP is a special-use network address.
pub fn is_special_network(ip: &IpAddr) -> bool {
    if is_multicast(ip) {
        return true;
    }
    if to4(ip).is_some() {
        return lists().special4.contains(ip);
    }
    lists().special6.contains(ip)
}

/// Errors returned by [`check_relay_ip`]; `Display` is the Go error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayError {
    Invalid,
    Unspecified,
    Special,
    Loopback,
    Lan,
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RelayError::Invalid => "invalid IP",
            RelayError::Unspecified => "zero address",
            RelayError::Special => "special network",
            RelayError::Loopback => "loopback address from non-loopback host",
            RelayError::Lan => "LAN address from WAN host",
        })
    }
}

impl std::error::Error for RelayError {}

/// Go `netutil.CheckRelayIP`: reports whether `addr` is acceptable when announced by
/// `sender`.
pub fn check_relay_ip(sender: &IpAddr, addr: &IpAddr) -> Result<(), RelayError> {
    if is_unspecified(addr) {
        return Err(RelayError::Unspecified);
    }
    if is_special_network(addr) {
        return Err(RelayError::Special);
    }
    if is_loopback(addr) && !is_loopback(sender) {
        return Err(RelayError::Loopback);
    }
    if is_lan(addr) && !is_lan(sender) {
        return Err(RelayError::Lan);
    }
    Ok(())
}

/// Go `CheckRelayIP` for raw byte slices: lengths other than 4 and 16 are `errInvalid`.
pub fn check_relay_ip_bytes(sender: &IpAddr, addr: &[u8]) -> Result<(), RelayError> {
    match addr.len() {
        4 => check_relay_ip(sender, &IpAddr::from(<[u8; 4]>::try_from(addr).unwrap())),
        16 => check_relay_ip(sender, &IpAddr::from(<[u8; 16]>::try_from(addr).unwrap())),
        _ => Err(RelayError::Invalid),
    }
}

fn same_net_bytes(bits: u32, ip: &[u8], other: &[u8]) -> bool {
    let nb = (bits / 8) as usize;
    let mask = !(0xFFu8 >> (bits % 8));
    if mask != 0 && nb < ip.len() && ip[nb] & mask != other[nb] & mask {
        return false;
    }
    nb <= ip.len() && ip[..nb] == other[..nb]
}

/// Go `netutil.SameNet`: reports whether two IP addresses have an equal prefix of the given
/// bit length.
pub fn same_net(bits: u32, ip: &IpAddr, other: &IpAddr) -> bool {
    let (ip4, other4) = (to4(ip), to4(other));
    match (ip4, other4) {
        (None, Some(_)) | (Some(_), None) => false,
        (Some(a), Some(b)) => same_net_bytes(bits, &a, &b),
        (None, None) => same_net_bytes(bits, &to16(ip), &to16(other)),
    }
}

/// Go `netutil.DistinctNetSet`: tracks IPs, ensuring that at most `limit` of them fall into
/// the same network range.
#[derive(Clone, Debug, Default)]
pub struct DistinctNetSet {
    /// Number of common prefix bits.
    pub subnet: u32,
    /// Maximum number of IPs in each subnet.
    pub limit: u32,
    members: HashMap<Vec<u8>, u32>,
}

impl DistinctNetSet {
    pub fn new(subnet: u32, limit: u32) -> DistinctNetSet {
        DistinctNetSet { subnet, limit, members: HashMap::new() }
    }

    /// Go `Add`: adds an IP address to the set. It returns false (and doesn't add the IP) if
    /// the number of existing IPs in the defined range exceeds the limit.
    pub fn add(&mut self, ip: &IpAddr) -> bool {
        let key = self.key(ip);
        let n = self.members.get(&key).copied().unwrap_or(0);
        if n < self.limit {
            self.members.insert(key, n + 1);
            return true;
        }
        false
    }

    /// Go `Remove`.
    pub fn remove(&mut self, ip: &IpAddr) {
        let key = self.key(ip);
        if let Some(&n) = self.members.get(&key) {
            if n == 1 {
                self.members.remove(&key);
            } else {
                self.members.insert(key, n - 1);
            }
        }
    }

    /// Go `Contains`: whether the given IP is contained in the set.
    pub fn contains(&self, ip: &IpAddr) -> bool {
        self.members.contains_key(&self.key(ip))
    }

    /// Go `Len`: the number of tracked IPs.
    pub fn len(&self) -> usize {
        self.members.values().map(|n| *n as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn key(&self, ip: &IpAddr) -> Vec<u8> {
        let (typ, ipb): (u8, Vec<u8>) = match to4(ip) {
            Some(b) => (b'4', b.to_vec()),
            None => (b'6', to16(ip).to_vec()),
        };
        let bits = self.subnet.min((ipb.len() * 8) as u32);
        let nb = (bits / 8) as usize;
        let mask = !(0xFFu8 >> (bits % 8));
        let mut buf = Vec::with_capacity(17);
        buf.push(typ);
        buf.extend_from_slice(&ipb[..nb]);
        if nb < ipb.len() && mask != 0 {
            buf.push(ipb[nb] & mask);
        }
        buf
    }
}

impl fmt::Display for DistinctNetSet {
    /// Go `DistinctNetSet.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut keys: Vec<&Vec<u8>> = self.members.keys().collect();
        keys.sort();
        f.write_str("{")?;
        for (i, k) in keys.iter().enumerate() {
            let ip = if k[0] == b'4' {
                let mut b = [0u8; 4];
                let n = (k.len() - 1).min(4);
                b[..n].copy_from_slice(&k[1..1 + n]);
                Ipv4Addr::from(b).to_string()
            } else {
                let mut b = [0u8; 16];
                let n = (k.len() - 1).min(16);
                b[..n].copy_from_slice(&k[1..1 + n]);
                ip_string(&IpAddr::V6(Ipv6Addr::from(b)))
            };
            write!(f, "{}\u{d7}{}", ip, self.members[*k])?;
            if i != keys.len() - 1 {
                f.write_str(" ")?;
            }
        }
        f.write_str("}")
    }
}

/// Go `netutil.AddrIP`: the IP of a socket address.
pub fn addr_ip(addr: &std::net::SocketAddr) -> IpAddr {
    addr.ip()
}
