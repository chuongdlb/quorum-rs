//! Ports of p2p/enr/enr_test.go.

use quorum_p2p::enr::*;
use quorum_rlp::{decode, encode};

struct TestSig;

/// Go `[]uint` list value.
#[derive(Default)]
struct UintList(Vec<u64>);
impl quorum_rlp::Encodable for UintList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        quorum_rlp::encode_slice(out, &self.0);
    }
}
impl quorum_rlp::Decodable for UintList {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(UintList(quorum_rlp::decode_vec(buf)?))
    }
}

fn make_test_sig(id: &[u8], seq: u64) -> Vec<u8> {
    let mut sig = seq.to_be_bytes().to_vec();
    sig.extend_from_slice(id);
    sig
}

impl IdentityScheme for TestSig {
    fn verify(&self, r: &Record, sig: &[u8]) -> Result<(), Error> {
        let mut id = BytesEntry::new("testid", vec![]);
        r.load(&mut id)?;
        if sig != make_test_sig(&id.value, r.seq()) {
            return Err(Error::InvalidSig);
        }
        Ok(())
    }
    fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        let mut id = BytesEntry::new("testid", vec![]);
        r.load(&mut id).ok()?;
        Some(id.value)
    }
}

fn sign_test(id: &[u8], r: &mut Record) -> Result<(), Error> {
    r.set(&ID("test".into()));
    r.set(&BytesEntry::new("testid", id.to_vec()));
    let sig = make_test_sig(id, r.seq());
    r.set_sig(Some((&TestSig, &sig)))
}

#[test]
fn get_set_id() {
    let mut r = Record::new();
    r.set(&ID("someid".into()));
    let mut id2 = ID::default();
    r.load(&mut id2).unwrap();
    assert_eq!(id2, ID("someid".into()));
}

#[test]
fn get_set_ips_and_ports() {
    let mut r = Record::new();
    let ip = Ipv4("192.168.0.3".parse().unwrap());
    r.set(&ip);
    let mut ip2 = Ipv4::default();
    r.load(&mut ip2).unwrap();
    assert_eq!(ip, ip2);

    let mut r = Record::new();
    let ip = Ipv6("2001:4860:0:2001::68".parse().unwrap());
    r.set(&ip);
    let mut ip2 = Ipv6::default();
    r.load(&mut ip2).unwrap();
    assert_eq!(ip, ip2);

    let mut r = Record::new();
    r.set(&Udp(30309));
    let mut p = Udp::default();
    r.load(&mut p).unwrap();
    assert_eq!(p, Udp(30309));
}

#[test]
fn load_errors() {
    let mut r = Record::new();
    r.set(&Ipv4("127.0.0.1".parse().unwrap()));
    let mut udp = Udp::default();
    let err = r.load(&mut udp).unwrap_err();
    assert!(is_not_found(&err));
    assert_eq!(err.to_string(), "missing ENR key \"udp\"");

    // decoding the 4-byte string as a list fails with a KeyError that is not "not found"
    let mut bad = WithEntry::new("ip", UintList::default());
    let err = r.load(&mut bad).unwrap_err();
    assert!(!is_not_found(&err));
    assert!(matches!(err, Error::Key(_)));
}

#[test]
fn sorted_get_and_set() {
    let cases: [(Vec<(&str, u32)>, Vec<(&str, u32)>); 3] = [
        (vec![("a", 1), ("c", 2), ("b", 3)], vec![("a", 1), ("b", 3), ("c", 2)]),
        (
            vec![("a", 1), ("c", 2), ("b", 3), ("d", 4), ("a", 5), ("bb", 6)],
            vec![("a", 5), ("b", 3), ("bb", 6), ("c", 2), ("d", 4)],
        ),
        (
            vec![("c", 2), ("b", 3), ("d", 4), ("a", 5), ("bb", 6)],
            vec![("a", 5), ("b", 3), ("bb", 6), ("c", 2), ("d", 4)],
        ),
    ];
    for (input, want) in cases {
        let mut r = Record::new();
        for (k, v) in input {
            r.set(&WithEntry::new(k, v));
        }
        for (i, (k, v)) in want.iter().enumerate() {
            assert_eq!(r.pairs()[i].0, *k);
            let mut got = WithEntry::new(*k, 0u32);
            r.load(&mut got).unwrap();
            assert_eq!(got.value, *v);
        }
    }
}

#[test]
fn dirty() {
    let mut r = Record::new();
    assert_eq!(r.encode().unwrap_err(), Error::EncodeUnsigned);
    sign_test(&[5], &mut r).unwrap();
    assert!(r.signature().is_some_and(|s| !s.is_empty()));
    r.encode().unwrap();
    r.set_seq(3);
    assert!(r.signature().is_none());
    assert_eq!(r.encode().unwrap_err(), Error::EncodeUnsigned);
}

#[test]
fn seq() {
    let mut r = Record::new();
    assert_eq!(r.seq(), 0);
    r.set(&Udp(1));
    assert_eq!(r.seq(), 0);
    sign_test(&[5], &mut r).unwrap();
    assert_eq!(r.seq(), 0);
    r.set(&Udp(2));
    assert_eq!(r.seq(), 1);
}

#[test]
fn get_set_overwrite() {
    let mut r = Record::new();
    r.set(&Ipv4("192.168.0.3".parse().unwrap()));
    let ip2 = Ipv4("192.168.0.4".parse().unwrap());
    r.set(&ip2);
    let mut ip3 = Ipv4::default();
    r.load(&mut ip3).unwrap();
    assert_eq!(ip2, ip3);
}

#[test]
fn sign_encode_and_decode() {
    let mut r = Record::new();
    r.set(&Udp(30303));
    r.set(&Ipv4("127.0.0.1".parse().unwrap()));
    sign_test(&[5], &mut r).unwrap();
    let blob = r.encode().unwrap();
    let r2: Record = decode(&blob).unwrap();
    assert_eq!(r, r2);
    assert_eq!(encode(&r2), blob);
}

#[test]
fn record_too_big() {
    let mut r = Record::new();
    let key = "abcdefghij";
    r.set(&BytesEntry::new(key, vec![b'x'; SIZE_LIMIT]));
    assert_eq!(sign_test(&[5], &mut r).unwrap_err(), Error::TooBig);
    r.set(&BytesEntry::new(key, vec![b'x'; 100]));
    sign_test(&[5], &mut r).unwrap();
}

#[test]
fn decode_incomplete() {
    let tests: [(&[u8], Option<Error>); 6] = [
        (&[0xC0], Some(Error::IncompleteList)),
        (&[0xC1, 0x1], Some(Error::IncompleteList)),
        (&[0xC2, 0x1, 0x2], None),
        (&[0xC3, 0x1, 0x2, 0x3], Some(Error::IncompletePair)),
        (&[0xC4, 0x1, 0x2, 0x3, 0x4], None),
        (&[0xC5, 0x1, 0x2, 0x3, 0x4, 0x5], Some(Error::IncompletePair)),
    ];
    for (input, err) in tests {
        assert_eq!(Record::decode(input).err(), err, "{input:x?}");
    }
}

#[test]
fn sign_encode_and_decode_random() {
    let mut r = Record::new();
    let mut pairs = Vec::new();
    for i in 0..10u32 {
        let key = format!("key{i:04}");
        let value = i.wrapping_mul(2654435761);
        pairs.push((key.clone(), value));
        r.set(&WithEntry::new(key, value));
    }
    sign_test(&[5], &mut r).unwrap();
    r.encode().unwrap();
    for (k, v) in pairs {
        let mut got = WithEntry::new(k, 0u32);
        r.load(&mut got).unwrap();
        assert_eq!(got.value, v);
    }
}

#[test]
fn scheme_map() {
    let mut m = SchemeMap::default();
    m.0.insert("test".into(), Box::new(TestSig));
    let mut r = Record::new();
    sign_test(&[7], &mut r).unwrap();
    m.verify(&r, r.signature().unwrap()).unwrap();
    assert_eq!(m.node_addr(&r), Some(vec![7]));
    let r2 = Record::new();
    assert_eq!(m.verify(&r2, &[]).unwrap_err(), Error::InvalidSig);
}
