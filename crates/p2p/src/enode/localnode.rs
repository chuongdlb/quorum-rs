use super::{pubkey_to_id_v4, sign_v4, valid_schemes, Node, DB, ID};
use crate::enr::{self, Entry, Record};
use crate::netutil::{ip_string, is_unspecified, to4, IPTracker};
use quorum_common::duration::Duration;
use quorum_crypto::PrivateKey;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

/// Go `iptrackMinStatements`.
pub const IPTRACK_MIN_STATEMENTS: usize = 10;
const IPTRACK_WINDOW: Duration = Duration(5 * 60 * 1_000_000_000);
const IPTRACK_CONTACT_WINDOW: Duration = Duration(10 * 60 * 1_000_000_000);

/// An already RLP-encoded entry value, used to hold `LocalNode` entries.
struct RawEntry {
    key: String,
    value: Vec<u8>,
}

impl Entry for RawEntry {
    fn enr_key(&self) -> String {
        self.key.clone()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(self.value.clone())
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.value = raw.to_vec();
        Ok(())
    }
}

struct LnEndpoint {
    track: IPTracker,
    static_ip: Option<IpAddr>,
    fallback_ip: Option<IpAddr>,
    fallback_udp: u16,
}

impl LnEndpoint {
    fn new() -> LnEndpoint {
        LnEndpoint {
            track: IPTracker::new(IPTRACK_WINDOW, IPTRACK_CONTACT_WINDOW, IPTRACK_MIN_STATEMENTS),
            static_ip: None,
            fallback_ip: None,
            fallback_udp: 0,
        }
    }

    /// Go `lnEndpoint.get`.
    fn get(&mut self) -> (Option<IpAddr>, u16) {
        let mut new_port = self.fallback_udp;
        let mut new_ip = self.fallback_ip;
        if self.static_ip.is_some() {
            new_ip = self.static_ip;
        } else if let Some((ip, port)) = predict_addr(&mut self.track) {
            new_ip = Some(ip);
            new_port = port;
        }
        (new_ip, new_port)
    }
}

/// Go `predictAddr`.
fn predict_addr(t: &mut IPTracker) -> Option<(IpAddr, u16)> {
    let ep = t.predict_endpoint();
    if ep.is_empty() {
        return None;
    }
    // Go: net.SplitHostPort, net.ParseIP and strconv.Atoi, ignoring errors.
    let (host, port) = split_host_port(&ep).unwrap_or_default();
    let ip: IpAddr = host.parse().ok()?;
    let port: u16 = port.parse().unwrap_or(0);
    Some((ip, port))
}

/// Go `net.SplitHostPort` (accepts the forms produced by `join_host_port`).
pub(crate) fn split_host_port(hostport: &str) -> Option<(String, String)> {
    if let Some(rest) = hostport.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port = rest[end + 1..].strip_prefix(':')?;
        return Some((host.to_string(), port.to_string()));
    }
    let i = hostport.rfind(':')?;
    let host = &hostport[..i];
    if host.contains(':') {
        return None;
    }
    Some((host.to_string(), hostport[i + 1..].to_string()))
}

/// Go `net.UDPAddr.String`.
pub fn udp_addr_string(a: &SocketAddr) -> String {
    super::join_host_port(&ip_string(&a.ip()), &a.port().to_string())
}

struct LnState {
    cur: Option<Node>,
    seq: u64,
    entries: BTreeMap<String, Vec<u8>>,
    endpoint4: LnEndpoint,
    endpoint6: LnEndpoint,
}

/// Go `enode.LocalNode`: produces the signed node record of a local node, i.e. a node run in
/// the current process. Setting ENR entries via the `set` method updates the record. A new
/// version of the record is signed on demand when the `node` method is called after an update.
///
/// Nodes with the same ID share a record sequence number persisted in the node database.
pub struct LocalNode {
    id: ID,
    key: PrivateKey,
    db: Arc<DB>,
    st: Mutex<LnState>,
}

impl LocalNode {
    /// Go `NewLocalNode`: creates a local node.
    pub fn new(db: Arc<DB>, key: PrivateKey) -> LocalNode {
        let id = pubkey_to_id_v4(&key.public_key());
        let seq = db.local_seq(&id);
        LocalNode {
            id,
            key,
            db,
            st: Mutex::new(LnState {
                cur: None,
                seq,
                entries: BTreeMap::new(),
                endpoint4: LnEndpoint::new(),
                endpoint6: LnEndpoint::new(),
            }),
        }
    }

    /// Go `Database`: returns the node database associated with the local node.
    pub fn database(&self) -> &Arc<DB> {
        &self.db
    }

    /// Go `Node`: returns the current version of the local node record.
    pub fn node(&self) -> Node {
        let mut st = self.st.lock().unwrap();
        if let Some(n) = &st.cur {
            return n.clone();
        }
        self.sign(&mut st);
        st.cur.clone().expect("signed")
    }

    /// Go `ID`: returns the local node ID.
    pub fn id(&self) -> ID {
        self.id
    }

    /// The node key (Go tests read the unexported `key` field).
    pub fn key(&self) -> &PrivateKey {
        &self.key
    }

    /// Go `Seq`: returns the current sequence number of the local node record.
    pub fn seq(&self) -> u64 {
        self.st.lock().unwrap().seq
    }

    /// Go `Set`: puts the given entry into the local record, overwriting any existing value.
    pub fn set<E: Entry + ?Sized>(&self, e: &E) {
        let mut st = self.st.lock().unwrap();
        Self::set_locked(&mut st, e);
    }

    fn set_locked<E: Entry + ?Sized>(st: &mut LnState, e: &E) {
        let key = e.enr_key();
        let val = e.encode_value().unwrap_or_else(|err| panic!("enr: can't encode {key}: {err}"));
        if st.entries.get(&key) != Some(&val) {
            st.entries.insert(key, val);
            st.cur = None;
        }
    }

    /// Go `Delete`: removes the given entry from the local record.
    pub fn delete<E: Entry + ?Sized>(&self, e: &E) {
        let mut st = self.st.lock().unwrap();
        Self::delete_locked(&mut st, &e.enr_key());
    }

    fn delete_locked(st: &mut LnState, key: &str) {
        if st.entries.remove(key).is_some() {
            st.cur = None;
        }
    }

    fn endpoint_for_ip<'a>(st: &'a mut LnState, ip: &IpAddr) -> &'a mut LnEndpoint {
        if to4(ip).is_some() {
            &mut st.endpoint4
        } else {
            &mut st.endpoint6
        }
    }

    /// Go `SetStaticIP`: sets the local IP to the given one unconditionally. This disables
    /// endpoint prediction.
    pub fn set_static_ip(&self, ip: IpAddr) {
        let mut st = self.st.lock().unwrap();
        Self::endpoint_for_ip(&mut st, &ip).static_ip = Some(ip);
        Self::update_endpoints(&mut st);
    }

    /// Go `SetFallbackIP`: sets the last-resort IP address. This address is used if no
    /// endpoint prediction can be made and no static IP is set.
    pub fn set_fallback_ip(&self, ip: IpAddr) {
        let mut st = self.st.lock().unwrap();
        Self::endpoint_for_ip(&mut st, &ip).fallback_ip = Some(ip);
        Self::update_endpoints(&mut st);
    }

    /// Go `SetFallbackUDP`: sets the last-resort UDP-on-IPv4 port. This port is used if no
    /// endpoint prediction can be made.
    pub fn set_fallback_udp(&self, port: u16) {
        let mut st = self.st.lock().unwrap();
        st.endpoint4.fallback_udp = port;
        st.endpoint6.fallback_udp = port;
        Self::update_endpoints(&mut st);
    }

    /// Go `UDPEndpointStatement`: should be called whenever a statement about the local node's
    /// UDP endpoint is received. It feeds the local endpoint predictor.
    pub fn udp_endpoint_statement(&self, fromaddr: &SocketAddr, endpoint: &SocketAddr) {
        let mut st = self.st.lock().unwrap();
        Self::endpoint_for_ip(&mut st, &endpoint.ip())
            .track
            .add_statement(&udp_addr_string(fromaddr), &udp_addr_string(endpoint));
        Self::update_endpoints(&mut st);
    }

    /// Go `UDPContact`: should be called whenever the local node sends a UDP packet to
    /// another node. It feeds the local endpoint predictor.
    pub fn udp_contact(&self, toaddr: &SocketAddr) {
        let mut st = self.st.lock().unwrap();
        Self::endpoint_for_ip(&mut st, &toaddr.ip()).track.add_contact(&udp_addr_string(toaddr));
        Self::update_endpoints(&mut st);
    }

    /// Go `updateEndpoints`: updates the record with predicted endpoints.
    fn update_endpoints(st: &mut LnState) {
        let (ip4, udp4) = st.endpoint4.get();
        let (ip6, udp6) = st.endpoint6.get();

        match ip4 {
            Some(ip) if !is_unspecified(&ip) => {
                let b = to4(&ip).unwrap_or([0; 4]);
                Self::set_locked(st, &enr::Ipv4(Ipv4Addr::from(b)));
            }
            _ => Self::delete_locked(st, "ip"),
        }
        match ip6 {
            Some(ip) if !is_unspecified(&ip) => {
                let b = crate::netutil::to16(&ip);
                Self::set_locked(st, &enr::Ipv6(std::net::Ipv6Addr::from(b)));
            }
            _ => Self::delete_locked(st, "ip6"),
        }
        if udp4 != 0 {
            Self::set_locked(st, &enr::Udp(udp4));
        } else {
            Self::delete_locked(st, "udp");
        }
        if udp6 != 0 && udp6 != udp4 {
            Self::set_locked(st, &enr::Udp6(udp6));
        } else {
            Self::delete_locked(st, "udp6");
        }
    }

    /// Go `sign`: signs and sets the current record (the lock must be held).
    fn sign(&self, st: &mut LnState) {
        if st.cur.is_some() {
            return; // no changes
        }
        let mut r = Record::new();
        for (key, value) in &st.entries {
            r.set(&RawEntry { key: key.clone(), value: value.clone() });
        }
        // bumpSeq
        st.seq += 1;
        self.db.store_local_seq(&self.id, st.seq);
        r.set_seq(st.seq);
        if let Err(e) = sign_v4(&mut r, &self.key) {
            panic!("enode: can't sign record: {e}");
        }
        let n = match Node::new(valid_schemes(), &r) {
            Ok(n) => n,
            Err(e) => panic!("enode: can't verify local record: {e}"),
        };
        crate::log::info_v(
            "New local node record",
            &[
                ("seq", crate::log::LogVal::uint(st.seq)),
                ("id", crate::log::LogVal::id(&n.id())),
                ("ip", (n.ip().map(|i| ip_string(&i)).unwrap_or_else(|| "<nil>".into())).into()),
                ("udp", (n.udp().to_string()).into()),
                ("tcp", (n.tcp().to_string()).into()),
            ],
        );
        st.cur = Some(n);
    }
}
