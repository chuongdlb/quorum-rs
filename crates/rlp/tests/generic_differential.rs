//! Differential test of the generic decoding/raw APIs against the real Go `rlp` package:
//! tests/data/generic_go.json holds ~950 inputs (random valid trees, bit-flip / truncation /
//! non-canonical-size mutations and hand-written edge cases) with, for each input, Go's result
//! (success + re-encoding, or the exact error text) for `interface{}`, integers, bool, byte
//! slices/arrays, `big.Int`, slices/arrays of those, `RawValue`, `CountValues`, `Split*` and
//! `ListIterator`.

use num_bigint::BigUint;
use quorum_rlp::*;
use serde_json::Value as Json;
use std::borrow::Cow;

struct Slice<T>(Vec<T>);
impl<T: Decodable> Decodable for Slice<T> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_vec(buf).map(Slice)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("[]{}", T::rlp_type_name()))
    }
}
impl<T: Encodable> Encodable for Slice<T> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

struct Arr<T, const N: usize>([T; N]);
impl<T: Decodable, const N: usize> Decodable for Arr<T, N> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_array(buf).map(Arr)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("[{N}]{}", T::rlp_type_name()))
    }
}
impl<T: Encodable, const N: usize> Encodable for Arr<T, N> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

fn roundtrip<T: Decodable + Encodable>(input: &[u8]) -> String {
    match decode::<T>(input) {
        Ok(v) => format!("OK:{}", hex::encode(encode(&v))),
        Err(e) => format!("ERR:{e}"),
    }
}

fn kind_byte(k: Kind) -> u8 {
    match k {
        Kind::Byte => 0,
        Kind::String => 1,
        Kind::List => 2,
    }
}

#[test]
fn generic_decoding_matches_go() {
    let cases: Vec<Json> = serde_json::from_str(include_str!("data/generic_go.json")).unwrap();
    assert!(cases.len() > 900);
    let mut checked = 0usize;
    for c in &cases {
        let input = hex::decode(c["in"].as_str().unwrap()).unwrap();
        let res = &c["res"];
        let mut check = |name: &str, got: String| {
            assert_eq!(got, res[name].as_str().unwrap(), "{name} on input {}", c["in"]);
            checked += 1;
        };
        check("value", roundtrip::<quorum_rlp::Value>(&input));
        check("u64", roundtrip::<u64>(&input));
        check("u32", roundtrip::<u32>(&input));
        check("u8", roundtrip::<u8>(&input));
        check("bool", roundtrip::<bool>(&input));
        check("bytes", roundtrip::<Vec<u8>>(&input));
        check("arr4", roundtrip::<[u8; 4]>(&input));
        check("big", roundtrip::<BigUint>(&input));
        check("u64list", roundtrip::<Slice<u64>>(&input));
        check("byteslist", roundtrip::<Slice<Vec<u8>>>(&input));
        check("u16arr3", roundtrip::<Arr<u16, 3>>(&input));
        check("raw", roundtrip::<RawValue>(&input));
        let okb = |r: Result<Vec<u8>>| match r {
            Ok(b) => format!("OK:{}", hex::encode(b)),
            Err(e) => format!("ERR:{e}"),
        };
        let txt = |c: &[u8], r: &[u8]| -> Vec<u8> { format!("{}|{}", hex::encode(c), hex::encode(r)).into_bytes() };
        check("count", okb(count_values(&input).map(|n| vec![(n >> 8) as u8, n as u8])));
        check(
            "split",
            okb(split(&input).map(|(k, c, r)| {
                let mut o = vec![kind_byte(k)];
                o.extend(txt(c, r));
                o
            })),
        );
        check("splitstring", okb(split_string(&input).map(|(c, r)| txt(c, r))));
        check("splitlist", okb(split_list(&input).map(|(c, r)| txt(c, r))));
        check("splituint", okb(split_uint64(&input).map(|(v, r)| format!("{v}|{}", hex::encode(r)).into_bytes())));
        let iter = match ListIterator::new(&input) {
            Err(e) => format!("ERR:{e}"),
            Ok(mut it) => {
                let mut out = String::new();
                let mut n = 0;
                while it.next() {
                    if let Some(e) = it.err() {
                        out.push_str(&format!("E:{e};"));
                        break;
                    }
                    out.push_str(&format!("{};", hex::encode(it.value())));
                    if n > 100 {
                        break;
                    }
                    n += 1;
                }
                // Go returns the accumulated text as the "OK" payload (hex of the bytes)
                format!("OK:{}", hex::encode(out))
            }
        };
        check("iter", iter);
    }
    assert!(checked > 16000, "{checked}");
}
