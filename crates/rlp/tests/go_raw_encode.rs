//! Ports of rlp/raw_test.go, rlp/encode_test.go (reflection-free cases) and
//! rlp/iterator_test.go.

use num_bigint::{BigInt, BigUint};
use quorum_common::U256;
use quorum_rlp::*;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s.replace(' ', "")).unwrap()
}

#[test]
fn count_values_vectors() {
    let tests: &[(&str, usize, Option<Error>)] = &[
        ("", 0, None),
        ("00", 1, None),
        ("80", 1, None),
        ("C0", 1, None),
        ("01 02 03", 3, None),
        ("01 C406070809 02", 3, None),
        ("820101 820202 8403030303 04", 4, None),
        ("8142", 0, Some(Error::CanonSize)),
        ("01 01 8142", 0, Some(Error::CanonSize)),
        ("02 84020202", 0, Some(Error::ValueTooLarge)),
        (
            "A12000BF49F440A1CD0527E4D06E2765654C0F56452257516D793A9B8D604DCFDF2AB853F851808D10000000000000000000000000A056E81F171BCC55A6FF8345E692C0F86E5B48E01B996CADC001622FB5E363B421A0C5D2460186F7233C927E7DB2DCC703C0E500B653CA82273B7BFAD8045D85A470",
            2,
            None,
        ),
    ];
    for (i, (input, count, err)) in tests.iter().enumerate() {
        match count_values(&unhex(input)) {
            Ok(n) => {
                assert!(err.is_none(), "test {i}: want error {err:?}");
                assert_eq!(n, *count, "test {i}");
            }
            Err(e) => assert_eq!(Some(e), err.clone(), "test {i}"),
        }
    }
}

#[test]
fn split_types() {
    assert_eq!(split_string(&unhex("C100")), Err(Error::ExpectedString));
    assert_eq!(split_list(&unhex("01")), Err(Error::ExpectedList));
    assert_eq!(split_list(&unhex("81FF")), Err(Error::ExpectedList));
    assert_eq!(Error::ExpectedString.to_string(), "rlp: expected String or Byte");
    assert_eq!(Error::ExpectedList.to_string(), "rlp: expected List");
}

#[test]
fn split_uint64_vectors() {
    let tests: &[(&str, u64, &str, Option<Error>)] = &[
        ("01", 1, "", None),
        ("7FFF", 0x7F, "FF", None),
        ("80FF", 0, "FF", None),
        ("81FAFF", 0xFA, "FF", None),
        ("82FAFAFF", 0xFAFA, "FF", None),
        ("83FAFAFAFF", 0xFAFAFA, "FF", None),
        ("84FAFAFAFAFF", 0xFAFAFAFA, "FF", None),
        ("85FAFAFAFAFAFF", 0xFAFAFAFAFA, "FF", None),
        ("86FAFAFAFAFAFAFF", 0xFAFAFAFAFAFA, "FF", None),
        ("87FAFAFAFAFAFAFAFF", 0xFAFAFAFAFAFAFA, "FF", None),
        ("88FAFAFAFAFAFAFAFAFF", 0xFAFAFAFAFAFAFAFA, "FF", None),
        ("", 0, "", Some(Error::UnexpectedEof)),
        ("00", 0, "00", Some(Error::CanonInt)),
        ("81", 0, "81", Some(Error::ValueTooLarge)),
        ("8100", 0, "8100", Some(Error::CanonSize)),
        ("8200FF", 0, "8200FF", Some(Error::CanonInt)),
        ("8103FF", 0, "8103FF", Some(Error::CanonSize)),
        ("89FAFAFAFAFAFAFAFAFAFF", 0, "89FAFAFAFAFAFAFAFAFAFF", Some(Error::UintOverflow(64))),
    ];
    for (i, (input, val, rest, err)) in tests.iter().enumerate() {
        match split_uint64(&unhex(input)) {
            Ok((v, r)) => {
                assert!(err.is_none(), "test {i}");
                assert_eq!(v, *val, "test {i}");
                assert_eq!(r, &unhex(rest)[..], "test {i}");
            }
            Err(e) => {
                assert_eq!(Some(e.clone()), err.clone(), "test {i}");
                if e == Error::UintOverflow(64) {
                    assert_eq!(e.to_string(), "rlp: uint overflow");
                }
            }
        }
    }
}

#[test]
fn split_vectors() {
    let big1 = "F90211A060EF29F20CC1007AE6E9530AEE16F4B31F8F1769A2D1264EC995C6D1241868D6A07C62AB8AC9838F5F5877B20BB37B387BC2106E97A3D52172CBEDB5EE17C36008A00EAB6B7324AADC0F6047C6AFC8229F09F7CF451B51D67C8DFB08D49BA8C3C626A04453343B2F3A6E42FCF87948F88AF7C8FC16D0C2735CBA7F026836239AB2C15FA024635C7291C882CE4C0763760C1A362DFC3FFCD802A55722236DE058D74202ACA0A220C808DE10F55E40AB25255201CFF009EA181D3906638E944EE2BF34049984A08D325AB26796F1CCB470F69C0F842501DC35D368A0C2575B2D243CFD1E8AB0FDA0B5298FF60DA5069463D610513C9F04F24051348391A143AFFAB7197DFACDEA72A02D2A7058A4463F8FB69378369E11EF33AE3252E2DB86CB545B36D3C26DDECE5AA0888F97BCA8E0BD83DC5B3B91CFF5FAF2F66F9501010682D67EF4A3B4E66115FBA0E8175A60C93BE9ED02921958F0EA55DA0FB5E4802AF5846147BAD92BC2D8AF26A08B3376FF433F3A4250FA64B7F804004CAC5807877D91C4427BD1CD05CF912ED8A09B32EF0F03BD13C37FF950C0CCCEFCCDD6669F2E7F2AA5CB859928E84E29763EA09BBA5E46610C8C8B1F8E921E5691BF8C7E40D75825D5EA3217AA9C3A8A355F39A0EEB95BC78251CCCEC54A97F19755C4A59A293544EEE6119AFA50531211E53C4FA00B6E86FE150BF4A9E0FEEE9C90F5465E617A861BB5E357F942881EE762212E2580";
    let big2 = "F877A12000BF49F440A1CD0527E4D06E2765654C0F56452257516D793A9B8D604DCFDF2AB853F851808D10000000000000000000000000A056E81F171BCC55A6FF8345E692C0F86E5B48E01B996CADC001622FB5E363B421A0C5D2460186F7233C927E7DB2DCC703C0E500B653CA82273B7BFAD8045D85A470";
    let ff56 = "FF".repeat(56);
    let ff57 = "FF".repeat(57);
    let b838 = format!("B838{}", &ff56[..110]); // 55 bytes of content: too short
    let f838 = format!("F838{}", &ff56[..110]);
    let f839 = format!("F839{ff57}");
    let ok: Vec<(String, Kind, String, String)> = vec![
        ("00FFFF".into(), Kind::Byte, "00".into(), "FFFF".into()),
        ("01FFFF".into(), Kind::Byte, "01".into(), "FFFF".into()),
        ("7FFFFF".into(), Kind::Byte, "7F".into(), "FFFF".into()),
        ("80FFFF".into(), Kind::String, "".into(), "FFFF".into()),
        ("C3010203".into(), Kind::List, "010203".into(), "".into()),
        (f839, Kind::List, ff57.clone(), "".into()),
        (big1.into(), Kind::List, big1[6..].into(), "".into()),
        (big2.into(), Kind::List, big2[4..].into(), "".into()),
    ];
    for (input, kind, val, rest) in ok {
        let b = unhex(&input);
        let (k, v, r) = split(&b).unwrap();
        assert_eq!((k, v, r), (kind, &unhex(&val)[..], &unhex(&rest)[..]), "input {input}");
    }
    let errs: Vec<(String, Error)> = vec![
        ("".into(), Error::UnexpectedEof),
        ("8141".into(), Error::CanonSize),
        ("B800".into(), Error::CanonSize),
        ("B802FFFF".into(), Error::CanonSize),
        ("B90000".into(), Error::CanonSize),
        ("B90055".into(), Error::CanonSize),
        ("BA0002FFFF".into(), Error::CanonSize),
        ("F800".into(), Error::CanonSize),
        ("F90000".into(), Error::CanonSize),
        ("F90055".into(), Error::CanonSize),
        ("FA0002FFFF".into(), Error::CanonSize),
        ("81".into(), Error::ValueTooLarge),
        ("8501010101".into(), Error::ValueTooLarge),
        ("C60607080902".into(), Error::ValueTooLarge),
        ("BFFFFFFFFFFFFFFFFF".into(), Error::ValueTooLarge),
        ("FFFFFFFFFFFFFFFFFF".into(), Error::ValueTooLarge),
        (b838, Error::ValueTooLarge),
        (f838, Error::ValueTooLarge),
    ];
    for (input, e) in errs {
        assert_eq!(split(&unhex(&input)), Err(e), "input {input}");
    }
}

#[test]
fn append_uint64_vectors() {
    let tests: &[(u64, &[u8], &str)] = &[
        (0, &[], "80"),
        (1, &[], "01"),
        (2, &[], "02"),
        (127, &[], "7F"),
        (128, &[], "8180"),
        (129, &[], "8181"),
        (0xFFFFFF, &[], "83FFFFFF"),
        (127, &[1, 2, 3], "0102037F"),
        (0xFFFFFF, &[1, 2, 3], "01020383FFFFFF"),
    ];
    for (i, prefix, want) in tests {
        let mut b = prefix.to_vec();
        append_uint64(&mut b, *i);
        assert_eq!(b, unhex(want));
    }
    // TestAppendUint64Random: same as EncodeToBytes(uint64).
    let mut x = 0x9E3779B97F4A7C15u64;
    for _ in 0..10_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        for v in [x, x >> 7, x >> 31, x >> 50, x & 0xff] {
            let mut b = Vec::new();
            append_uint64(&mut b, v);
            assert_eq!(b, encode(&v));
        }
    }
}

#[test]
fn sizes() {
    assert_eq!(int_size(0), 1);
    assert_eq!(int_size(0xff), 1);
    assert_eq!(int_size(0x100), 2);
    assert_eq!(int_size(0x12345678), 4);
    assert_eq!(int_size(u64::MAX), 8);
    assert_eq!(list_size(0), 1);
    assert_eq!(list_size(55), 56);
    assert_eq!(list_size(56), 58);
    assert_eq!(list_size(1024), 1027);
    assert_eq!(EMPTY_STRING, [0x80]);
    assert_eq!(EMPTY_LIST, [0xC0]);
}

fn enc_ok<T: Encodable + ?Sized>(v: &T, want: &str) {
    assert_eq!(hex::encode_upper(encode(v)), want.to_uppercase());
    // TestEncodeToReader / TestEncode
    let (n, mut r) = encode_to_reader(v);
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut r, &mut out).unwrap();
    assert_eq!(n, out.len());
    assert_eq!(out, unhex(want));
    let mut w = Vec::new();
    encode_to_writer(&mut w, v).unwrap();
    assert_eq!(w, unhex(want));
    // TestEncodeToReaderPiecewise: read the output three bytes at a time
    let (size, mut r) = encode_to_reader(v);
    let mut output = vec![0u8; size];
    let mut start = 0;
    while start < size {
        let end = (start + 3).min(size);
        let n = std::io::Read::read(&mut r, &mut output[start..end]).unwrap();
        if n == 0 {
            break;
        }
        start += n;
    }
    assert_eq!(output, unhex(want));
}

#[test]
fn encode_vectors() {
    // booleans
    enc_ok(&true, "01");
    enc_ok(&false, "80");
    // integers
    enc_ok(&0u32, "80");
    enc_ok(&127u32, "7F");
    enc_ok(&128u32, "8180");
    enc_ok(&256u32, "820100");
    enc_ok(&1024u32, "820400");
    enc_ok(&0xFFFFFFu32, "83FFFFFF");
    enc_ok(&0xFFFFFFFFu32, "84FFFFFFFF");
    enc_ok(&0xFFFFFFFFu64, "84FFFFFFFF");
    enc_ok(&0xFFFFFFFFFFu64, "85FFFFFFFFFF");
    enc_ok(&0xFFFFFFFFFFFFu64, "86FFFFFFFFFFFF");
    enc_ok(&0xFFFFFFFFFFFFFFu64, "87FFFFFFFFFFFFFF");
    enc_ok(&0xFFFFFFFFFFFFFFFFu64, "88FFFFFFFFFFFFFFFF");
    // big integers (should match uint for small values)
    for (v, want) in [
        (0u64, "80"),
        (1, "01"),
        (127, "7F"),
        (128, "8180"),
        (256, "820100"),
        (1024, "820400"),
        (0xFFFFFF, "83FFFFFF"),
        (0xFFFFFFFF, "84FFFFFFFF"),
        (0xFFFFFFFFFF, "85FFFFFFFFFF"),
        (0xFFFFFFFFFFFF, "86FFFFFFFFFFFF"),
        (0xFFFFFFFFFFFFFF, "87FFFFFFFFFFFFFF"),
    ] {
        enc_ok(&BigUint::from(v), want);
        enc_ok(&U256::from(v), want);
        assert_eq!(hex::encode_upper(encode_big_int(&BigInt::from(v)).unwrap()), want);
    }
    for want in [
        "8F102030405060708090A0B0C0D0E0F2",
        "9C0100020003000400050006000700080009000A000B000C000D000E01",
        "A1010000000000000000000000000000000000000000000000000000000000000000",
    ] {
        let v = BigUint::from_bytes_be(&unhex(&want[2..]));
        enc_ok(&v, want);
    }
    // negative ints are not supported
    assert_eq!(encode_big_int(&BigInt::from(-1)).unwrap_err().to_string(), "rlp: cannot encode negative *big.Int");
    // byte arrays
    enc_ok(&[0u8; 0], "80");
    enc_ok(&[0u8], "00");
    enc_ok(&[1u8], "01");
    enc_ok(&[0x7Fu8], "7F");
    enc_ok(&[0x80u8], "8180");
    enc_ok(&[0xFFu8], "81FF");
    enc_ok(&[1u8, 2, 3], "83010203");
    let mut a57 = [0u8; 57];
    a57[..3].copy_from_slice(&[1, 2, 3]);
    enc_ok(&a57, "B839010203000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000");
    // byte slices
    enc_ok(&Vec::<u8>::new(), "80");
    enc_ok(&vec![0u8], "00");
    enc_ok(&vec![0x7Eu8], "7E");
    enc_ok(&vec![0x7Fu8], "7F");
    enc_ok(&vec![0x80u8], "8180");
    enc_ok(&vec![1u8, 2, 3], "83010203");
    // strings
    enc_ok("", "80");
    enc_ok("\x7E", "7E");
    enc_ok("\x7F", "7F");
    enc_ok(&[0x80u8][..], "8180");
    enc_ok("dog", "83646F67");
    enc_ok(
        "Lorem ipsum dolor sit amet, consectetur adipisicing eli",
        "B74C6F72656D20697073756D20646F6C6F722073697420616D65742C20636F6E7365637465747572206164697069736963696E6720656C69",
    );
    enc_ok(
        "Lorem ipsum dolor sit amet, consectetur adipisicing elit",
        "B8384C6F72656D20697073756D20646F6C6F722073697420616D65742C20636F6E7365637465747572206164697069736963696E6720656C6974",
    );
    let s1024 = "x".repeat(1024);
    let mut want = unhex("B90400");
    want.extend_from_slice(s1024.as_bytes());
    assert_eq!(encode(s1024.as_str()), want);
    // slices
    let mut out = Vec::new();
    encode_slice::<usize>(&mut out, &[]);
    assert_eq!(out, unhex("C0"));
    out.clear();
    encode_slice::<usize>(&mut out, &[1, 2, 3]);
    assert_eq!(out, unhex("C3010203"));
    // [ [], [[]], [ [], [[]] ] ]
    use Value::*;
    let e = || List(vec![]);
    let v = List(vec![e(), List(vec![e()]), List(vec![e(), List(vec![e()])])]);
    enc_ok(&v, "C7C0C1C0C3C0C1C0");
    let strs: Vec<String> = ["aaa", "bbb", "ccc", "ddd", "eee", "fff", "ggg", "hhh", "iii", "jjj", "kkk", "lll", "mmm", "nnn", "ooo"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    out.clear();
    encode_slice(&mut out, &strs);
    assert_eq!(hex::encode_upper(&out), "F83C836161618362626283636363836464648365656583666666836767678368686883696969836A6A6A836B6B6B836C6C6C836D6D6D836E6E6E836F6F6F");
    out.clear();
    encode_list(&mut out, |o| {
        1usize.rlp_append(o);
        0xFFFFFFusize.rlp_append(o);
        encode_list(o, |o| encode_slice::<usize>(o, &[4, 5, 5]));
        "abc".rlp_append(o);
    });
    assert_eq!(hex::encode_upper(&out), "CE0183FFFFFFC4C304050583616263");
    let row = || {
        let mut r = Vec::new();
        encode_slice(&mut r, &["asdf", "qwer", "zxcv"]);
        r
    };
    out.clear();
    encode_list(&mut out, |o| {
        for _ in 0..32 {
            o.extend_from_slice(&row());
        }
    });
    let mut want = unhex("F90200");
    for _ in 0..32 {
        want.extend_from_slice(&unhex("CF84617364668471776572847A786376"));
    }
    assert_eq!(out, want);
    // RawValue
    enc_ok(&RawValue(unhex("01")), "01");
    enc_ok(&RawValue(unhex("82FFFF")), "82FFFF");
    out.clear();
    encode_slice(&mut out, &[RawValue(unhex("01")), RawValue(unhex("02"))]);
    assert_eq!(out, unhex("C20102"));
    // nil pointers: Go defaultNilKind
    let nil = |k| {
        let mut o = Vec::new();
        append_nil(&mut o, k);
        hex::encode_upper(o)
    };
    assert_eq!(nil(<u64 as Encodable>::rlp_nil_kind()), "80");
    assert_eq!(nil(<String as Encodable>::rlp_nil_kind()), "80");
    assert_eq!(nil(<Vec<u8> as Encodable>::rlp_nil_kind()), "80");
    assert_eq!(nil(<[u8; 10] as Encodable>::rlp_nil_kind()), "80");
    assert_eq!(nil(<BigUint as Encodable>::rlp_nil_kind()), "80");
    assert_eq!(nil(<Value as Encodable>::rlp_nil_kind()), "C0");
}

#[test]
fn iterator() {
    let body = "f902cbf8d6f869800182c35094000000000000000000000000000000000000aaaa808a000000000000000000001ba01025c66fad28b4ce3370222624d952c35529e602af7cbe04f667371f61b0e3b3a00ab8813514d1217059748fd903288ace1b4001a4bc5fbde2790debdc8167de2ff869010182c35094000000000000000000000000000000000000aaaa808a000000000000000000001ca05ac4cf1d19be06f3742c21df6c49a7e929ceb3dbaf6a09f3cfb56ff6828bd9a7a06875970133a35e63ac06d360aa166d228cc013e9b96e0a2cae7f55b22e1ee2e8f901f0f901eda0c75448377c0e426b8017b23c5f77379ecf69abc1d5c224284ad3ba1c46c59adaa00000000000000000000000000000000000000000000000000000000000000000940000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000000b9010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000808080808080a00000000000000000000000000000000000000000000000000000000000000000880000000000000000";
    let body = unhex(body);
    let mut it = ListIterator::new(&body).unwrap();
    assert!(it.next(), "expected two elems, got zero");
    let txs = it.value();
    assert!(it.next(), "expected two elems, got one");
    let mut txit = ListIterator::new(txs).unwrap();
    let mut i = 0;
    while txit.next() {
        assert!(txit.err().is_none());
        i += 1;
    }
    assert_eq!(i, 2);
    // Not a list.
    assert_eq!(ListIterator::new(&unhex("80")).unwrap_err(), Error::ExpectedList);
    // A malformed element sets err and does not advance (Go behaviour).
    let bad = unhex("C2 8100");
    let mut it = ListIterator::new(&bad).unwrap();
    assert!(it.next());
    assert_eq!(it.err(), Some(&Error::CanonSize));
    assert_eq!(it.value(), &[] as &[u8]);
    assert!(it.next());
    assert_eq!(it.err(), Some(&Error::CanonSize));
}
