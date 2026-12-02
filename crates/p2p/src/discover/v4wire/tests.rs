use super::*;
use quorum_crypto::hex_to_ecdsa;

fn hex_pubkey(h: &str) -> Pubkey {
    let b = hex::decode(h).unwrap();
    let mut k = Pubkey::default();
    assert_eq!(b.len(), 64);
    k.0.copy_from_slice(&b);
    k
}

fn ip(s: &str) -> Vec<u8> {
    match s.parse::<IpAddr>().unwrap() {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    }
}

fn raw(b: &[u8]) -> RawValue {
    RawValue(b.to_vec())
}

const INPUTS: [&str; 6] = [
    "71dbda3a79554728d4f94411e42ee1f8b0d561c10e1e5f5893367948c6a7d70bb87b235fa28a77070271b6c164a2dce8c7e13a5739b53b5e96f2e5acb0e458a02902f5965d55ecbeb2ebb6cabb8b2b232896a36b737666c55265ad0a68412f250001ea04cb847f000001820cfa8215a8d790000000000000000000000000000000018208ae820d058443b9a355",
    "e9614ccfd9fc3e74360018522d30e1419a143407ffcce748de3e22116b7e8dc92ff74788c0b6663aaa3d67d641936511c8f8d6ad8698b820a7cf9e1be7155e9a241f556658c55428ec0563514365799a4be2be5a685a80971ddcfa80cb422cdd0101ec04cb847f000001820cfa8215a8d790000000000000000000000000000000018208ae820d058443b9a3550102",
    "577be4349c4dd26768081f58de4c6f375a7a22f3f7adda654d1428637412c3d7fe917cadc56d4e5e7ffae1dbe3efffb9849feb71b262de37977e7c7a44e677295680e9e38ab26bee2fcbae207fba3ff3d74069a50b902a82c9903ed37cc993c50001f83e82022bd79020010db83c4d001500000000abcdef12820cfa8215a8d79020010db885a308d313198a2e037073488208ae82823a8443b9a355c5010203040531b9019afde696e582a78fa8d95ea13ce3297d4afb8ba6433e4154caa5ac6431af1b80ba76023fa4090c408f6b4bc3701562c031041d4702971d102c9ab7fa5eed4cd6bab8f7af956f7d565ee1917084a95398b6a21eac920fe3dd1345ec0a7ef39367ee69ddf092cbfe5b93e5e568ebc491983c09c76d922dc3",
    "09b2428d83348d27cdf7064ad9024f526cebc19e4958f0fdad87c15eb598dd61d08423e0bf66b2069869e1724125f820d851c136684082774f870e614d95a2855d000f05d1648b2d5945470bc187c2d2216fbe870f43ed0909009882e176a46b0102f846d79020010db885a308d313198a2e037073488208ae82823aa0fbc914b16819237dcd8801d7e53f69e9719adecb3cc0e790c57e91ca4461c9548443b9a355c6010203c2040506a0c969a58f6f9095004c0177a6b47f451530cab38966a25cca5cb58f055542124e",
    "c7c44041b9f7c7e41934417ebac9a8e1a4c6298f74553f2fcfdcae6ed6fe53163eb3d2b52e39fe91831b8a927bf4fc222c3902202027e5e9eb812195f95d20061ef5cd31d502e47ecb61183f74a504fe04c51e73df81f25c4d506b26db4517490103f84eb840ca634cae0d49acb401d8a4c6b6fe8c55b70d115bf400769cc1400f3258cd31387574077f301b421bc84df7266c44e9e6d569fc56be00812904767bf5ccd1fc7f8443b9a35582999983999999280dc62cc8255c73471e0a61da0c89acdc0e035e260add7fc0c04ad9ebf3919644c91cb247affc82b69bd2ca235c71eab8e49737c937a2c396",
    "c679fc8fe0b8b12f06577f2e802d34f6fa257e6137a995f6f4cbfc9ee50ed3710faf6e66f932c4c8d81d64343f429651328758b47d3dbc02c4042f0fff6946a50f4a49037a72bb550f3a7872363a83e1b9ee6469856c24eb4ef80b7535bcf99c0004f9015bf90150f84d846321163782115c82115db8403155e1427f85f10a5c9a7755877748041af1bcd8d474ec065eb33df57a97babf54bfd2103575fa829115d224c523596b401065a97f74010610fce76382c0bf32f84984010203040101b840312c55512422cf9b8a4097e9a6ad79402e87a15ae909a4bfefa22398f03d20951933beea1e4dfa6f968212385e829f04c2d314fc2d4e255e0d3bc08792b069dbf8599020010db83c4d001500000000abcdef12820d05820d05b84038643200b172dcfef857492156971f0e6aa2c538d8b74010f8e140811d53b98c765dd2d96126051913f44582e8c199ad7c6d6819e9a56483f637feaac9448aacf8599020010db885a308d313198a2e037073488203e78203e8b8408dcab8618c3253b558d459da53bd8fa68935a719aff8b811197101a4b2b47dd2d47295286fc00cc081bb542d760717d1bdd6bec2c37cd72eca367d6dd3b9df738443b9a355010203b525a138aa34383fec3d2719a0",
];

/// EIP-8 test vectors: the decoder accepts packets with extra fields (forward compatibility).
#[test]
fn forward_compatibility() {
    let testkey = hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
    let want_node_key = encode_pubkey(&testkey.public_key());
    let want = vec![
        Packet::Ping(Ping {
            version: 4,
            from: Endpoint { ip: ip("127.0.0.1"), udp: 3322, tcp: 5544 },
            to: Endpoint { ip: ip("::1"), udp: 2222, tcp: 3333 },
            expiration: 1136239445,
            rest: vec![],
        }),
        Packet::Ping(Ping {
            version: 4,
            from: Endpoint { ip: ip("127.0.0.1"), udp: 3322, tcp: 5544 },
            to: Endpoint { ip: ip("::1"), udp: 2222, tcp: 3333 },
            expiration: 1136239445,
            rest: vec![raw(&[0x01]), raw(&[0x02])],
        }),
        Packet::Ping(Ping {
            version: 555,
            from: Endpoint { ip: ip("2001:db8:3c4d:15::abcd:ef12"), udp: 3322, tcp: 5544 },
            to: Endpoint { ip: ip("2001:db8:85a3:8d3:1319:8a2e:370:7348"), udp: 2222, tcp: 33338 },
            expiration: 1136239445,
            rest: vec![raw(&[0xC5, 0x01, 0x02, 0x03, 0x04, 0x05])],
        }),
        Packet::Pong(Pong {
            to: Endpoint { ip: ip("2001:db8:85a3:8d3:1319:8a2e:370:7348"), udp: 2222, tcp: 33338 },
            reply_tok: hex::decode("fbc914b16819237dcd8801d7e53f69e9719adecb3cc0e790c57e91ca4461c954").unwrap(),
            expiration: 1136239445,
            rest: vec![raw(&[0xC6, 0x01, 0x02, 0x03, 0xC2, 0x04, 0x05]), raw(&[0x06])],
        }),
        Packet::Findnode(Findnode {
            target: hex_pubkey("ca634cae0d49acb401d8a4c6b6fe8c55b70d115bf400769cc1400f3258cd31387574077f301b421bc84df7266c44e9e6d569fc56be00812904767bf5ccd1fc7f"),
            expiration: 1136239445,
            rest: vec![raw(&[0x82, 0x99, 0x99]), raw(&[0x83, 0x99, 0x99, 0x99])],
        }),
        Packet::Neighbors(Neighbors {
            nodes: vec![
                Node {
                    id: hex_pubkey("3155e1427f85f10a5c9a7755877748041af1bcd8d474ec065eb33df57a97babf54bfd2103575fa829115d224c523596b401065a97f74010610fce76382c0bf32"),
                    ip: ip("99.33.22.55"),
                    udp: 4444,
                    tcp: 4445,
                },
                Node {
                    id: hex_pubkey("312c55512422cf9b8a4097e9a6ad79402e87a15ae909a4bfefa22398f03d20951933beea1e4dfa6f968212385e829f04c2d314fc2d4e255e0d3bc08792b069db"),
                    ip: ip("1.2.3.4"),
                    udp: 1,
                    tcp: 1,
                },
                Node {
                    id: hex_pubkey("38643200b172dcfef857492156971f0e6aa2c538d8b74010f8e140811d53b98c765dd2d96126051913f44582e8c199ad7c6d6819e9a56483f637feaac9448aac"),
                    ip: ip("2001:db8:3c4d:15::abcd:ef12"),
                    udp: 3333,
                    tcp: 3333,
                },
                Node {
                    id: hex_pubkey("8dcab8618c3253b558d459da53bd8fa68935a719aff8b811197101a4b2b47dd2d47295286fc00cc081bb542d760717d1bdd6bec2c37cd72eca367d6dd3b9df73"),
                    ip: ip("2001:db8:85a3:8d3:1319:8a2e:370:7348"),
                    udp: 999,
                    tcp: 1000,
                },
            ],
            expiration: 1136239445,
            rest: vec![raw(&[0x01]), raw(&[0x02]), raw(&[0x03])],
        }),
    ];
    for (i, input) in INPUTS.iter().enumerate() {
        let input = hex::decode(input).unwrap();
        let (packet, nodekey, _) = decode(&input).unwrap_or_else(|e| panic!("did not accept packet {i}: {}", e.err));
        assert_eq!(packet, want[i], "packet {i}");
        assert_eq!(nodekey, want_node_key, "packet {i} key");
    }
}

#[test]
fn encode_decode_roundtrip_and_errors() {
    let key = quorum_crypto::generate_key();
    let p = Packet::Ping(Ping { version: 4, expiration: 1, ..Default::default() });
    let (enc, hash) = encode(&key, &p).unwrap();
    let (dec, from, h2) = decode(&enc).unwrap();
    assert_eq!(dec, p);
    assert_eq!(from, encode_pubkey(&key.public_key()));
    assert_eq!(hash, h2);
    assert_eq!(decode(&enc[..90]).unwrap_err().err.to_string(), "too small");
    let mut bad = enc.clone();
    bad[40] ^= 1;
    assert_eq!(decode(&bad).unwrap_err().err.to_string(), "bad hash");
    assert!(expired(1) && !expired(u32::MAX as u64));
}
