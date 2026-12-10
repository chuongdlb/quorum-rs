//! Port of `p2p/discover/v5wire/crypto_test.go` and `encoding_test.go`.

use super::*;
use crate::enode::{hex_id, pubkey_to_id_v4, LocalNode, Node, DB, ID};
use quorum_common::duration::Duration;
use quorum_common::mclock::{Clock, Simulated};
use quorum_crypto::{hex_to_ecdsa, PrivateKey};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

fn test_key_a() -> PrivateKey {
    hex_to_ecdsa("eef77acb6c6a6eebc5b363a475ac583ec7eccdb42b6481424c60f59aa326547f").unwrap()
}
fn test_key_b() -> PrivateKey {
    hex_to_ecdsa("66fb62bfbd66b9177a138c1e5cddbe4f7c30c343e94e68df8769459cb1cde628").unwrap()
}
fn test_eph_key() -> PrivateKey {
    hex_to_ecdsa("0288ef00023598499cb6c940146d050d2b1fb914198c327f76aad590bead68b6").unwrap()
}
const TEST_ID_NONCE: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

fn hx(s: &str) -> Vec<u8> {
    hex::decode(s.trim_start_matches("0x")).unwrap()
}

fn hex_privkey(s: &str) -> PrivateKey {
    hex_to_ecdsa(s.trim_start_matches("0x")).unwrap()
}

// ---- crypto_test.go ----------------------------------------------------------------------

#[test]
fn vector_ecdh() {
    let static_key = hex_privkey("0xfb757dc581730490a1d7a00deea65e9b1936924caaea8f44d476014856b68736");
    let public_key = decode_pubkey(&hx("0x039961e4c2356d61bedb83052c115d311acb3a96f5777296dcf297351130266231")).unwrap();
    let want = hx("0x033b11a2a1f214567e1537ce5e509ffd9b21373247f2a3ff6841f4976f53165e7e");
    assert_eq!(ecdh(&static_key, &public_key).unwrap().to_vec(), want, "shared-secret");
}

#[test]
fn vector_kdf() {
    let eph_key = hex_privkey("0xfb757dc581730490a1d7a00deea65e9b1936924caaea8f44d476014856b68736");
    let cdata = hx("0x000000000000000000000000000000006469736376350001010102030405060708090a0b0c00180102030405060708090a0b0c0d0e0f100000000000000000");
    let net = HandshakeTest::new();
    let dest_key = test_key_b().public_key();
    let s = derive_keys(&eph_key, &dest_key, &net.node_a.id(), &net.node_b.id(), &cdata).unwrap();
    assert_eq!(s.write_key, hx("0xdccc82d81bd610f4f76d3ebe97a40571"), "initiator-key");
    assert_eq!(s.read_key, hx("0xac74bb8773749920b0d3a8881c173ec5"), "recipient-key");
}

#[test]
fn vector_id_signature() {
    let key = hex_privkey("0xfb757dc581730490a1d7a00deea65e9b1936924caaea8f44d476014856b68736");
    let dest_id = hex_id("0xbbbb9d047f0488c0b5a93c1c3f2d8bafc7c8ff337024a55434a0d0555de64db9");
    let ephkey = hx("0x039961e4c2356d61bedb83052c115d311acb3a96f5777296dcf297351130266231");
    let cdata = hx("0x000000000000000000000000000000006469736376350001010102030405060708090a0b0c00180102030405060708090a0b0c0d0e0f100000000000000000");
    let sig = make_id_signature(&key, &cdata, &ephkey, &dest_id).unwrap();
    let expected = "0x94852a1e2318c4e5e9d422c98eaf19d1d90d876b29cd06ca7cb7546d0fff7b484fe86c09a064fe72bdbef73ba8e9c34df0cd2b53e9d65528c2c7f336d5dfc6e6";
    assert_eq!(sig, hx(expected), "id-signature");
}

#[test]
fn derive_keys_agree() {
    let (mut n1, mut n2) = (ID::default(), ID::default());
    n1.0[0] = 1;
    n2.0[0] = 2;
    let cdata = [1u8, 2, 3, 4];
    let (ka, kb) = (test_key_a(), test_key_b());
    let sec1 = derive_keys(&ka, &kb.public_key(), &n1, &n2, &cdata).expect("key agreement failed");
    let sec2 = derive_keys(&kb, &ka.public_key(), &n1, &n2, &cdata).expect("key agreement failed");
    assert_eq!(sec1, sec2, "keys not equal");
}

/// NIST GCM test case 4 (AES-128, 96 bit IV, with AAD) and test case 3 (no AAD).
#[test]
fn gcm_nist_vectors() {
    let key = hx("feffe9928665731c6d6a8f9467308308");
    let iv = hx("cafebabefacedbaddecaf888");
    let pt = hx("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
    let aad = hx("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let want_ct = hx("42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091");
    let want_tag = hx("5bc94fbc3221a5db94fae95ae7121a47");
    let out = encrypt_gcm(&key, &iv, &pt, &aad).unwrap();
    assert_eq!(&out[..pt.len()], &want_ct[..]);
    assert_eq!(&out[pt.len()..], &want_tag[..]);
    assert_eq!(decrypt_gcm(&key, &iv, &out, &aad).unwrap(), pt);
    // tampering is detected
    let mut bad = out.clone();
    bad[3] ^= 1;
    assert!(decrypt_gcm(&key, &iv, &bad, &aad).is_err());
    // empty plaintext, test case 1: K=0, IV=0 -> tag 58e2fccefa7e3061367f1d57a4e7455a
    let out = encrypt_gcm(&[0; 16], &[0; 12], &[], &[]).unwrap();
    assert_eq!(out, hx("58e2fccefa7e3061367f1d57a4e7455a"));
}

// ---- encoding_test.go --------------------------------------------------------------------

/// This test checks that the minPacketSize and randomPacketMsgSize constants are well-defined.
#[test]
fn min_sizes() {
    let gcm_tag_size = 16;
    let empty_msg = SIZEOF_MESSAGE_AUTH_DATA + gcm_tag_size;
    assert_eq!(MIN_MESSAGE_SIZE, empty_msg, "wrong minMessageSize");
    assert!(SIZEOF_MESSAGE_AUTH_DATA + RANDOM_PACKET_MSG_SIZE >= MIN_MESSAGE_SIZE, "randomPacketMsgSize too small");
}

struct TestNode {
    ln: Arc<LocalNode>,
    c: Codec,
}

impl TestNode {
    fn init(key: &PrivateKey, ip: IpAddr, clock: Arc<dyn Clock>) -> TestNode {
        let db = Arc::new(DB::new_memory());
        let ln = Arc::new(LocalNode::new(db, key.clone()));
        ln.set_static_ip(ip);
        assert_eq!(ln.node().seq(), 1, "unexpected seq");
        let c = Codec::new(ln.clone(), key.clone(), clock);
        TestNode { ln, c }
    }
    fn n(&self) -> Node {
        self.ln.node()
    }
    fn addr(&self) -> String {
        self.ln.node().ip().unwrap().to_string()
    }
    fn id(&self) -> ID {
        self.ln.id()
    }
    fn dest(&self) -> Dest {
        Dest { id: self.id(), addr: self.addr(), node: self.n() }
    }
}

struct Dest {
    id: ID,
    addr: String,
    node: Node,
}

struct HandshakeTest {
    node_a: TestNode,
    node_b: TestNode,
    clock: Arc<Simulated>,
}

impl HandshakeTest {
    fn new() -> HandshakeTest {
        let clock = Arc::new(Simulated::new());
        let ip = IpAddr::from([127, 0, 0, 1]);
        let node_a = TestNode::init(&test_key_a(), ip, clock.clone());
        let node_b = TestNode::init(&test_key_b(), ip, clock.clone());
        HandshakeTest { node_a, node_b, clock }
    }
}

impl TestNode {
    fn encode(&mut self, to: &Dest, p: Packet) -> (Vec<u8>, Nonce) {
        self.encode_with_challenge(to, None, p)
    }

    /// Encodes a WHOAREYOU packet; like Go, the challenge object receives the ChallengeData.
    fn encode_challenge(&mut self, to: &Dest, ch: &mut Whoareyou) -> (Vec<u8>, Nonce) {
        let mut p = Packet::Whoareyou(ch.clone());
        let r = self.c.encode(&to.id, &to.addr, &mut p, None).unwrap();
        let Packet::Whoareyou(w) = p else { unreachable!() };
        *ch = w;
        r
    }

    fn encode_with_challenge(&mut self, to: &Dest, c: Option<&Whoareyou>, mut p: Packet) -> (Vec<u8>, Nonce) {
        // Copy challenge and add destination node. This avoids sharing 'c' among the two codecs.
        let challenge = c.map(|c| {
            let mut ch = c.clone();
            ch.node = Some(to.node.clone());
            ch
        });
        self.c.encode(&to.id, &to.addr, &mut p, challenge.as_ref()).unwrap_or_else(|e| panic!("({}) {e}", self.ln.id().terminal_string()))
    }

    fn decode(&mut self, input: &[u8]) -> Result<Packet, Error> {
        let mut buf = input.to_vec();
        self.c.decode(&mut buf, "127.0.0.1").1.map(|(_, p)| p)
    }

    fn expect_decode(&mut self, ptype: u8, p: &[u8]) -> Packet {
        let dec = self.decode(p).unwrap_or_else(|e| panic!("({}) {e}", self.ln.id().terminal_string()));
        assert_eq!(dec.kind(), ptype, "expected packet type {ptype}, got {}", dec.kind());
        dec
    }

    fn expect_decode_err(&mut self, want: Error, p: &[u8]) {
        match self.decode(p) {
            Err(e) => assert_eq!(e, want, "got err {e:?}, want {want:?}"),
            Ok(p) => panic!("got packet {}, want err {want:?}", p.name()),
        }
    }
}

fn whoareyou(nonce: Nonce, record_seq: u64) -> Whoareyou {
    Whoareyou { nonce, id_nonce: TEST_ID_NONCE, record_seq, ..Default::default() }
}

fn findnode() -> Packet {
    Packet::Findnode(Findnode::default())
}

fn nodes_pkt() -> Packet {
    Packet::Nodes(Nodes { total: 1, ..Default::default() })
}

/// This test checks the basic handshake flow where A talks to B and A has no secrets.
#[test]
fn handshake() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    // A -> B   RANDOM PACKET
    let (packet, _) = net.node_a.encode(&db_, findnode());
    let resp = net.node_b.expect_decode(UNKNOWN_PACKET, &packet);

    // A <- B   WHOAREYOU
    let Packet::Unknown(u) = resp else { panic!() };
    let mut challenge = whoareyou(u.nonce, 0);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // A -> B   FINDNODE (handshake packet)
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode(FINDNODE_MSG, &fnode);
    assert_eq!(net.node_b.c.sc.handshake_count(), 0, "node B didn't remove handshake from challenge map");

    // A <- B   NODES
    let (nodes, _) = net.node_b.encode(&da, nodes_pkt());
    net.node_a.expect_decode(NODES_MSG, &nodes);
}

/// This test checks that handshake attempts are removed within the timeout.
#[test]
fn handshake_timeout() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    let (packet, _) = net.node_a.encode(&db_, findnode());
    let Packet::Unknown(u) = net.node_b.expect_decode(UNKNOWN_PACKET, &packet) else { panic!() };

    let mut challenge = whoareyou(u.nonce, 0);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // A -> B   FINDNODE (handshake packet) after timeout
    net.clock.run(Duration(HANDSHAKE_TIMEOUT.0 + 1));
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode_err(Error::UnexpectedHandshake, &fnode);
}

/// This test checks handshake behavior when no record is sent in the auth response.
#[test]
fn handshake_norecord() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    let (packet, _) = net.node_a.encode(&db_, findnode());
    let Packet::Unknown(u) = net.node_b.expect_decode(UNKNOWN_PACKET, &packet) else { panic!() };

    // A <- B   WHOAREYOU
    let node_a = net.node_a.n();
    assert_ne!(node_a.seq(), 0, "need non-zero sequence number");
    let mut challenge = whoareyou(u.nonce, node_a.seq());
    challenge.node = Some(node_a);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // A -> B   FINDNODE
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode(FINDNODE_MSG, &fnode);

    // A <- B   NODES
    let (nodes, _) = net.node_b.encode(&da, nodes_pkt());
    net.node_a.expect_decode(NODES_MSG, &nodes);
}

/// In this test, A tries to send FINDNODE with existing secrets but B doesn't know anything
/// about A.
#[test]
fn handshake_rekey() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    let session = Session { read_key: b"BBBBBBBBBBBBBBBB".to_vec(), write_key: b"AAAAAAAAAAAAAAAA".to_vec(), nonce_counter: 0 };
    net.node_a.c.sc.store_new_session(&db_.id, &db_.addr, session.clone());

    // A -> B   FINDNODE (encrypted with zero keys)
    let (fnode, auth_tag) = net.node_a.encode(&db_, findnode());
    net.node_b.expect_decode(UNKNOWN_PACKET, &fnode);

    // A <- B   WHOAREYOU
    let mut challenge = whoareyou(auth_tag, 0);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // Check that new keys haven't been stored yet.
    let sa = net.node_a.c.sc.session(&db_.id, &db_.addr).unwrap();
    assert!(sa.write_key == session.write_key && sa.read_key == session.read_key, "node A stored keys too early");
    assert!(net.node_b.c.sc.session(&da.id, &da.addr).is_none(), "node B stored keys too early");

    // A -> B   FINDNODE encrypted with new keys
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode(FINDNODE_MSG, &fnode);

    // A <- B   NODES
    let (nodes, _) = net.node_b.encode(&da, nodes_pkt());
    net.node_a.expect_decode(NODES_MSG, &nodes);
}

/// In this test A and B have different keys before the handshake.
#[test]
fn handshake_rekey2() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    let init_keys_a = Session { read_key: b"BBBBBBBBBBBBBBBB".to_vec(), write_key: b"AAAAAAAAAAAAAAAA".to_vec(), nonce_counter: 0 };
    let init_keys_b = Session { read_key: b"CCCCCCCCCCCCCCCC".to_vec(), write_key: b"DDDDDDDDDDDDDDDD".to_vec(), nonce_counter: 0 };
    net.node_a.c.sc.store_new_session(&db_.id, &db_.addr, init_keys_a);
    net.node_b.c.sc.store_new_session(&da.id, &da.addr, init_keys_b);

    // A -> B   FINDNODE encrypted with initKeysA
    let (fnode, auth_tag) = net.node_a.encode(&db_, Packet::Findnode(Findnode { distances: vec![3], ..Default::default() }));
    net.node_b.expect_decode(UNKNOWN_PACKET, &fnode);

    // A <- B   WHOAREYOU
    let mut challenge = whoareyou(auth_tag, 0);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // A -> B   FINDNODE (handshake packet)
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode(FINDNODE_MSG, &fnode);

    // A <- B   NODES
    let (nodes, _) = net.node_b.encode(&da, nodes_pkt());
    net.node_a.expect_decode(NODES_MSG, &nodes);
}

#[test]
fn handshake_bad_handshake_attack() {
    let mut net = HandshakeTest::new();
    let (da, db_) = (net.node_a.dest(), net.node_b.dest());

    // A -> B   RANDOM PACKET
    let (packet, _) = net.node_a.encode(&db_, findnode());
    let Packet::Unknown(u) = net.node_b.expect_decode(UNKNOWN_PACKET, &packet) else { panic!() };

    // A <- B   WHOAREYOU
    let mut challenge = whoareyou(u.nonce, 0);
    let (wru, _) = net.node_b.encode_challenge(&da, &mut challenge);
    net.node_a.expect_decode(WHOAREYOU_PACKET, &wru);

    // A -> B   FINDNODE
    let incorrect_challenge = Whoareyou { id_nonce: [5, 6, 7, 8, 9, 6, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0], record_seq: challenge.record_seq, node: challenge.node.clone(), sent: challenge.sent, ..Default::default() };
    let (incorrect_findnode, _) = net.node_a.encode_with_challenge(&db_, Some(&incorrect_challenge), findnode());
    let incorrect_findnode2 = incorrect_findnode.clone();

    net.node_b.expect_decode_err(Error::InvalidNonceSig, &incorrect_findnode);

    // Reject new findnode as previous handshake is now deleted.
    net.node_b.expect_decode_err(Error::UnexpectedHandshake, &incorrect_findnode2);

    // The findnode packet is again rejected even with a valid challenge this time.
    let (fnode, _) = net.node_a.encode_with_challenge(&db_, Some(&challenge), findnode());
    net.node_b.expect_decode_err(Error::UnexpectedHandshake, &fnode);
}

/// This test checks some malformed packets.
#[test]
fn decode_errors_v5() {
    let mut net = HandshakeTest::new();
    net.node_a.expect_decode_err(Error::TooShort, &[]);
}

fn hex_file(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/v5wire").join(format!("{name}.txt"));
    let content = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    // Gather hex data, ignore comments.
    let mut text = String::new();
    for line in content.split('\n') {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        text.push_str(line);
    }
    hex::decode(text.trim_start_matches("0x")).unwrap_or_else(|_| panic!("invalid hex in {name}"))
}

/// This test checks that all test vectors can be decoded (and, additionally, that re-encoding
/// with the deterministic inputs reproduces the vector byte for byte).
#[test]
fn test_vectors_v5() {
    let (ka, kb) = (test_key_a(), test_key_b());
    let (id_a, id_b) = (pubkey_to_id_v4(&ka.public_key()), pubkey_to_id_v4(&kb.public_key()));
    let addr = "127.0.0.1";
    let session = Session { write_key: hx("0x00000000000000000000000000000000"), read_key: hx("0x01010101010101010101010101010101"), nonce_counter: 0 };

    let c = Whoareyou { nonce: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], id_nonce: TEST_ID_NONCE, ..Default::default() };
    let net0 = HandshakeTest::new();
    let (mut challenge0a, mut challenge1a, mut challenge0b) = (c.clone(), c.clone(), c.clone());
    challenge1a.record_seq = 1;
    challenge0a.node = Some(net0.node_a.n());
    challenge0b.node = Some(net0.node_b.n());
    challenge1a.node = Some(net0.node_a.n());

    struct VectorTest {
        name: &'static str,
        packet: Packet,
        challenge: Option<Whoareyou>,
    }
    let tests = vec![
        VectorTest { name: "v5.1-whoareyou", packet: Packet::Whoareyou(challenge0b), challenge: None },
        VectorTest { name: "v5.1-ping-message", packet: Packet::Ping(Ping { req_id: vec![0, 0, 0, 1], enr_seq: 2 }), challenge: None },
        VectorTest { name: "v5.1-ping-handshake-enr", packet: Packet::Ping(Ping { req_id: vec![0, 0, 0, 1], enr_seq: 1 }), challenge: Some(challenge0a) },
        VectorTest { name: "v5.1-ping-handshake", packet: Packet::Ping(Ping { req_id: vec![0, 0, 0, 1], enr_seq: 1 }), challenge: Some(challenge1a) },
    ];

    for mut test in tests {
        let mut net = HandshakeTest::new();

        // Override all random inputs.
        net.node_a.c.sc.nonce_gen = Box::new(|_| Ok([0xFF; 12]));
        net.node_a.c.sc.masking_iv_gen = Box::new(|_| Ok(())); // all zero
        net.node_a.c.sc.ephemeral_key_gen = Box::new(|| Ok(test_eph_key()));

        // Prime the codec for encoding/decoding.
        match test.name {
            "v5.1-ping-message" => {
                net.node_a.c.sc.store_new_session(&id_b, addr, session.clone());
                net.node_b.c.sc.store_new_session(&id_a, addr, session.keys_flipped());
            }
            "v5.1-ping-handshake-enr" | "v5.1-ping-handshake" => {
                // Update challenge data.
                let mut ch = test.challenge.clone().unwrap();
                let mut p = Packet::Whoareyou(ch.clone());
                net.node_a.c.encode(&id_b, "", &mut p, None).unwrap();
                let Packet::Whoareyou(updated) = p else { unreachable!() };
                ch.challenge_data = updated.challenge_data.clone();
                net.node_b.c.sc.store_sent_handshake(&id_a, addr, &mut ch);
                test.challenge = Some(ch);
            }
            _ => {}
        }

        let enc = hex_file(test.name);
        net.node_b.expect_decode(test.packet.kind(), &enc);

        // Re-encode. (The whoareyou vector is encoded by A towards B.)
        let mut net2 = HandshakeTest::new();
        net2.node_a.c.sc.nonce_gen = Box::new(|_| Ok([0xFF; 12]));
        net2.node_a.c.sc.masking_iv_gen = Box::new(|_| Ok(()));
        net2.node_a.c.sc.ephemeral_key_gen = Box::new(|| Ok(test_eph_key()));
        if test.name == "v5.1-ping-message" {
            net2.node_a.c.sc.store_new_session(&id_b, addr, session.clone());
        }
        let db_ = net2.node_b.dest();
        let challenge = match test.name {
            "v5.1-ping-handshake-enr" | "v5.1-ping-handshake" => test.challenge.clone(),
            _ => None,
        };
        let (re, _) = net2.node_a.encode_with_challenge(&db_, challenge.as_ref(), test.packet.clone());
        assert_eq!(hex::encode(&re), hex::encode(&enc), "{}: re-encoded packet differs from the test vector", test.name);
    }
}
