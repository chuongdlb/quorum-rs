use super::*;
use quorum_crypto::{hex_to_ecdsa, from_ecdsa_pub};

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s.replace(['\t', ' ', '\n'], "")).unwrap()
}

const AUTH_INPUTS: [&str; 3] = [
    "048ca79ad18e4b0659fab4853fe5bc58eb83992980f4c9cc147d2aa31532efd29a3d3dc6a3d89eaf913150cfc777ce0ce4af2758bf4810235f6e6ceccfee1acc6b22c005e9e3a49d6448610a58e98744ba3ac0399e82692d67c1f58849050b3024e21a52c9d3b01d871ff5f210817912773e610443a9ef142e91cdba0bd77b5fdf0769b05671fc35f83d83e4d3b0b000c6b2a1b1bba89e0fc51bf4e460df3105c444f14be226458940d6061c296350937ffd5e3acaceeaaefd3c6f74be8e23e0f45163cc7ebd76220f0128410fd05250273156d548a414444ae2f7dea4dfca2d43c057adb701a715bf59f6fb66b2d1d20f2c703f851cbf5ac47396d9ca65b6260bd141ac4d53e2de585a73d1750780db4c9ee4cd4d225173a4592ee77e2bd94d0be3691f3b406f9bba9b591fc63facc016bfa8",
    "01b304ab7578555167be8154d5cc456f567d5ba302662433674222360f08d5f1534499d3678b513b0fca474f3a514b18e75683032eb63fccb16c156dc6eb2c0b1593f0d84ac74f6e475f1b8d56116b849634a8c458705bf83a626ea0384d4d7341aae591fae42ce6bd5c850bfe0b999a694a49bbbaf3ef6cda61110601d3b4c02ab6c30437257a6e0117792631a4b47c1d52fc0f8f89caadeb7d02770bf999cc147d2df3b62e1ffb2c9d8c125a3984865356266bca11ce7d3a688663a51d82defaa8aad69da39ab6d5470e81ec5f2a7a47fb865ff7cca21516f9299a07b1bc63ba56c7a1a892112841ca44b6e0034dee70c9adabc15d76a54f443593fafdc3b27af8059703f88928e199cb122362a4b35f62386da7caad09c001edaeb5f8a06d2b26fb6cb93c52a9fca51853b68193916982358fe1e5369e249875bb8d0d0ec36f917bc5e1eafd5896d46bd61ff23f1a863a8a8dcd54c7b109b771c8e61ec9c8908c733c0263440e2aa067241aaa433f0bb053c7b31a838504b148f570c0ad62837129e547678c5190341e4f1693956c3bf7678318e2d5b5340c9e488eefea198576344afbdf66db5f51204a6961a63ce072c8926c",
    "01b8044c6c312173685d1edd268aa95e1d495474c6959bcdd10067ba4c9013df9e40ff45f5bfd6f72471f93a91b493f8e00abc4b80f682973de715d77ba3a005a242eb859f9a211d93a347fa64b597bf280a6b88e26299cf263b01b8dfdb712278464fd1c25840b995e84d367d743f66c0e54a586725b7bbf12acca27170ae3283c1073adda4b6d79f27656993aefccf16e0d0409fe07db2dc398a1b7e8ee93bcd181485fd332f381d6a050fba4c7641a5112ac1b0b61168d20f01b479e19adf7fdbfa0905f63352bfc7e23cf3357657455119d879c78d3cf8c8c06375f3f7d4861aa02a122467e069acaf513025ff196641f6d2810ce493f51bee9c966b15c5043505350392b57645385a18c78f14669cc4d960446c17571b7c5d725021babbcd786957f3d17089c084907bda22c2b2675b4378b114c601d858802a55345a15116bc61da4193996187ed70d16730e9ae6b3bb8787ebcaea1871d850997ddc08b4f4ea668fbf37407ac044b55be0908ecb94d4ed172ece66fd31bfdadf2b97a8bc690163ee11f5b575a4b44e36e2bfb2f0fce91676fd64c7773bac6a003f481fddd0bae0a1f31aa27504e2a533af4cef3b623f4791b2cca6d490",
];
const RESP_INPUTS: [&str; 3] = [
    "049f8abcfa9c0dc65b982e98af921bc0ba6e4243169348a236abe9df5f93aa69d99cadddaa387662b0ff2c08e9006d5a11a278b1b3331e5aaabf0a32f01281b6f4ede0e09a2d5f585b26513cb794d9635a57563921c04a9090b4f14ee42be1a5461049af4ea7a7f49bf4c97a352d39c8d02ee4acc416388c1c66cec761d2bc1c72da6ba143477f049c9d2dde846c252c111b904f630ac98e51609b3b1f58168ddca6505b7196532e5f85b259a20c45e1979491683fee108e9660edbf38f3add489ae73e3dda2c71bd1497113d5c755e942d1",
    "01ea0451958701280a56482929d3b0757da8f7fbe5286784beead59d95089c217c9b917788989470b0e330cc6e4fb383c0340ed85fab836ec9fb8a49672712aeabbdfd1e837c1ff4cace34311cd7f4de05d59279e3524ab26ef753a0095637ac88f2b499b9914b5f64e143eae548a1066e14cd2f4bd7f814c4652f11b254f8a2d0191e2f5546fae6055694aed14d906df79ad3b407d94692694e259191cde171ad542fc588fa2b7333313d82a9f887332f1dfc36cea03f831cb9a23fea05b33deb999e85489e645f6aab1872475d488d7bd6c7c120caf28dbfc5d6833888155ed69d34dbdc39c1f299be1057810f34fbe754d021bfca14dc989753d61c413d261934e1a9c67ee060a25eefb54e81a4d14baff922180c395d3f998d70f46f6b58306f969627ae364497e73fc27f6d17ae45a413d322cb8814276be6ddd13b885b201b943213656cde498fa0e9ddc8e0b8f8a53824fbd82254f3e2c17e8eaea009c38b4aa0a3f306e8797db43c25d68e86f262e564086f59a2fc60511c42abfb3057c247a8a8fe4fb3ccbadde17514b7ac8000cdb6a912778426260c47f38919a91f25f4b5ffb455d6aaaf150f7e5529c100ce62d6d92826a71778d809bdf60232ae21ce8a437eca8223f45ac37f6487452ce626f549b3b5fdee26afd2072e4bc75833c2464c805246155289f4",
    "01f004076e58aae772bb101ab1a8e64e01ee96e64857ce82b1113817c6cdd52c09d26f7b90981cd7ae835aeac72e1573b8a0225dd56d157a010846d888dac7464baf53f2ad4e3d584531fa203658fab03a06c9fd5e35737e417bc28c1cbf5e5dfc666de7090f69c3b29754725f84f75382891c561040ea1ddc0d8f381ed1b9d0d4ad2a0ec021421d847820d6fa0ba66eaf58175f1b235e851c7e2124069fbc202888ddb3ac4d56bcbd1b9b7eab59e78f2e2d400905050f4a92dec1c4bdf797b3fc9b2f8e84a482f3d800386186712dae00d5c386ec9387a5e9c9a1aca5a573ca91082c7d68421f388e79127a5177d4f8590237364fd348c9611fa39f78dcdceee3f390f07991b7b47e1daa3ebcb6ccc9607811cb17ce51f1c8c2c5098dbdd28fca547b3f58c01a424ac05f869f49c6a34672ea2cbbc558428aa1fe48bbfd61158b1b735a65d99f21e70dbc020bfdface9f724a0d1fb5895db971cc81aa7608baa0920abb0a565c9c436e2fd13323428296c86385f2384e408a31e104670df0791d93e743a3a5194ee6b076fb6323ca593011b7348c16cf58f66b9633906ba54a2ee803187344b394f75dd2e663a57b956cb830dd7a908d4f39a2336a61ef9fda549180d4ccde21514d117b6c6fd07a9102b5efe710a32af4eeacae2cb3b1dec035b9593b48b9d3ca4c13d245d5f04169b0b1",
];

fn newkey() -> PrivateKey {
    crypto::generate_key()
}

async fn create_peers() -> (Conn<tokio::io::DuplexStream>, Conn<tokio::io::DuplexStream>) {
    let (c1, c2) = tokio::io::duplex(1 << 16);
    let (key1, key2) = (newkey(), newkey());
    let peer1 = Conn::new(c1, Some(key2.public_key())); // dialer
    let peer2 = Conn::new(c2, None); // listener
    let (r2, r1) = tokio::join!(peer2.handshake(&key2), peer1.handshake(&key1));
    let pub_key1 = r2.expect("peer2 could not do handshake");
    let pub_key2 = r1.expect("peer1 could not do handshake");
    assert!(pub_key1 == key1.public_key() && pub_key2 == key2.public_key(), "unsuccessful handshake");
    (peer1, peer2)
}

#[tokio::test]
async fn handshake() {
    let (p1, p2) = create_peers().await;
    p1.close().await.unwrap();
    p2.close().await.unwrap();
}

async fn check_msg_read_write(p1: &Conn<tokio::io::DuplexStream>, p2: &Conn<tokio::io::DuplexStream>, code: u64, data: &[u8]) {
    let (r, w) = tokio::join!(p1.read(), p2.write(code, data));
    w.unwrap();
    let (c, d, _) = r.unwrap();
    assert_eq!(c, code, "wrong message code returned from ReadMsg");
    assert_eq!(d, data, "wrong message data returned from ReadMsg");
}

#[tokio::test]
async fn read_write_msg() {
    let (p1, p2) = create_peers().await;
    check_msg_read_write(&p1, &p2, 23, b"test").await;
    p1.set_snappy(true);
    p2.set_snappy(true);
    check_msg_read_write(&p1, &p2, 23, b"test").await;
    // large payloads and the snappy size limit
    let big = vec![7u8; 1 << 20];
    check_msg_read_write(&p1, &p2, 9, &big).await;
}

/// A hash whose Sum always returns the fixed bytes (Go `fakeHash`).
#[derive(Clone)]
struct FakeHash(Vec<u8>);

impl MacHash for FakeHash {
    fn write(&mut self, _b: &[u8]) {}
    fn sum(&self) -> Vec<u8> {
        self.0.clone()
    }
}

#[test]
fn frame_read_write() {
    let hash = FakeHash(vec![1u8; 32]);
    let sec = Secrets {
        aes: crypto::keccak256(&[]).0.to_vec(),
        mac: crypto::keccak256(&[]).0.to_vec(),
        ingress_mac: Box::new(hash.clone()),
        egress_mac: Box::new(hash),
        remote: None,
    };
    let mut h = HandshakeState::new(sec);
    let golden = unhex(
        "00828ddae471818bb0bfa6b551d1cb42
		01010101010101010101010101010101
		ba628a4ba590cb43f7848f41c4382885
		01010101010101010101010101010101",
    );
    let msg_code = 8u64;
    let msg_enc = unhex("c401020304");
    let mut buf = Vec::new();
    h.wr.write_frame(&mut buf, msg_code, &msg_enc).unwrap();
    assert_eq!(buf, golden, "output mismatch");

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut rd = &golden[..];
    let content = rt.block_on(h.rd.read_frame(&mut rd)).unwrap();
    assert_eq!(content, unhex("08C401020304"));
}

#[test]
fn frame_read_errors() {
    // truncated and corrupted frames report the Go error texts
    let hash = FakeHash(vec![1u8; 32]);
    let mk = || {
        HandshakeState::new(Secrets {
            aes: crypto::keccak256(&[]).0.to_vec(),
            mac: crypto::keccak256(&[]).0.to_vec(),
            ingress_mac: Box::new(hash.clone()),
            egress_mac: Box::new(hash.clone()),
            remote: None,
        })
    };
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut h = mk();
    let mut empty: &[u8] = &[];
    assert_eq!(rt.block_on(h.rd.read_frame(&mut empty)).unwrap_err().to_string(), "EOF");
    let mut short: &[u8] = &[0u8; 10];
    assert_eq!(rt.block_on(h.rd.read_frame(&mut short)).unwrap_err().to_string(), "unexpected EOF");
    let mut bad = vec![0u8; 32];
    bad[16] = 0xff;
    let mut r = &bad[..];
    assert_eq!(rt.block_on(h.rd.read_frame(&mut r)).unwrap_err().to_string(), "bad header MAC");
    // valid header MAC (golden) but wrong frame MAC
    let mut golden = unhex("00828ddae471818bb0bfa6b551d1cb4201010101010101010101010101010101ba628a4ba590cb43f7848f41c438288501010101010101010101010101010101");
    golden[63] ^= 1;
    let mut h = mk();
    let mut r = &golden[..];
    assert_eq!(rt.block_on(h.rd.read_frame(&mut r)).unwrap_err().to_string(), "bad frame MAC");
}

#[test]
fn handshake_forward_compatibility() {
    let key_a = hex_to_ecdsa("49a7b37aa6f6645917e7b807e9d1c00d4fa71f18343b0d4122a4d2df64dd6fee").unwrap();
    let key_b = hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
    let pub_a = key_a.public_key().to_uncompressed()[1..].to_vec();
    let eph_b = hex_to_ecdsa("e238eb8e04fee6511ab04c6dd3c89ce097b11f25d584863ac2b6d5b35b1847e4").unwrap();
    let eph_pub_b = eph_b.public_key().to_uncompressed()[1..].to_vec();
    let nonce_a = unhex("7e968bba13b6c50e2c4cd7f241cc0d64d1ac25c7f5952df231ac6a2bda8ee5d6");
    let nonce_b = unhex("559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd");
    let auth_signature = unhex("299ca6acfd35e3d72d8ba3d1e2b60b5561d5af5218eb5bc182045769eb4226910a301acae3b369fffc4a4899d6b02531e89fd4fe36a2cf0d93607ba470b50f7800");

    // (is_plain, version, rest) for the three auth and ack inputs
    let raw = |b: &[u8]| RawValue(b.to_vec());
    let auth_want: Vec<(bool, u64, Vec<RawValue>)> = vec![
        (true, 4, vec![]),
        (false, 4, vec![]),
        (false, 56, vec![raw(&[0x01]), raw(&[0x02]), raw(&[0xC2, 0x04, 0x05])]),
    ];
    let ack_want: Vec<(u64, Vec<RawValue>)> = vec![
        (4, vec![]),
        (4, vec![]),
        (57, vec![raw(&[0x06]), raw(&[0xC2, 0x07, 0x08]), raw(&[0x81, 0xFA])]),
    ];
    let make_auth = |(plain, ver, rest): &(bool, u64, Vec<RawValue>)| {
        let mut m = AuthMsgV4 { version: *ver, rest: rest.clone(), got_plain: *plain, ..Default::default() };
        m.signature.copy_from_slice(&auth_signature);
        m.initiator_pubkey.copy_from_slice(&pub_a);
        m.nonce.copy_from_slice(&nonce_a);
        m
    };
    let make_ack = |(ver, rest): &(u64, Vec<RawValue>)| {
        let mut m = AuthRespV4 { version: *ver, rest: rest.clone(), ..Default::default() };
        m.random_pubkey.copy_from_slice(&eph_pub_b);
        m.nonce.copy_from_slice(&nonce_b);
        m
    };

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    for (i, input) in AUTH_INPUTS.iter().enumerate() {
        let input = unhex(input);
        let mut r = &input[..];
        let mut msg = AuthMsgV4::default();
        let ct = rt.block_on(read_handshake_msg(&mut msg, ENC_AUTH_MSG_LEN, &key_b, &mut r)).unwrap_or_else(|e| panic!("auth {i}: {e}"));
        assert_eq!(ct, input, "wrong ciphertext for auth {i}");
        assert_eq!(msg, make_auth(&auth_want[i]), "wrong msg for auth {i}");
    }
    for (i, input) in RESP_INPUTS.iter().enumerate() {
        let input = unhex(input);
        let mut r = &input[..];
        let mut msg = AuthRespV4::default();
        let ct = rt.block_on(read_handshake_msg(&mut msg, ENC_AUTH_RESP_LEN, &key_a, &mut r)).unwrap_or_else(|e| panic!("resp {i}: {e}"));
        assert_eq!(ct, input, "wrong ciphertext for resp {i}");
        assert_eq!(msg, make_ack(&ack_want[i]), "wrong msg for resp {i}");
    }

    let mut hs = EncHandshake::new(false);
    hs.resp_nonce = nonce_b.clone();
    hs.random_priv_key = Some(ecies::PrivateKey::import_ecdsa(&eph_b));
    let auth_ct = unhex(AUTH_INPUTS[1]);
    let resp_ct = unhex(RESP_INPUTS[1]);
    let auth_msg = make_auth(&auth_want[1]);
    hs.handle_auth_msg(&auth_msg, &key_b).unwrap();
    let mut derived = hs.secrets(&auth_ct, &resp_ct).unwrap();
    assert_eq!(hex::encode(&derived.aes), "80e8632c05fed6fc2a13b0f8d31a3cf645366239170ea067065aba8e28bac487");
    assert_eq!(hex::encode(&derived.mac), "2ea74ec5dae199227dff1af715362700e989d889d7a493cb0639691efb8e5f98");
    derived.ingress_mac.write(b"foo");
    assert_eq!(hex::encode(derived.ingress_mac.sum()), "0c7ec6340062cc46f5e9f1e3cf86f8c8c403c5a0964f5df0ebd34a75ddc86db5");
}

#[tokio::test]
async fn snappy_16mib_limit() {
    let (p1, p2) = create_peers().await;
    // Sender writes a raw (uncompressed) payload whose snappy header declares 16 MiB + 1 bytes
    // (varint of 0x1000001); the receiver has snappy enabled and must reject it from the header.
    p2.set_snappy(false);
    p1.set_snappy(true);
    let mut data = vec![0x81, 0x80, 0x80, 0x08]; // varint(0x1000001)
    data.extend_from_slice(b"junk");
    p2.write(5, &data).await.unwrap();
    let e = p1.read().await.unwrap_err();
    assert_eq!(e.to_string(), "message length >= 16MB");
    assert!(e.is_plain_message_too_large());

    // Writing more than 16 MiB - 1 of (uncompressed) data fails before anything is sent.
    p2.set_snappy(false);
    let big = vec![0u8; (1 << 24) + 1];
    let e = p2.write(5, &big).await.unwrap_err();
    assert_eq!(e.to_string(), "message length >= 16MB");
}
