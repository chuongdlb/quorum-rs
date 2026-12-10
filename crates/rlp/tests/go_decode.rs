//! Ports of rlp/decode_test.go vectors that do not need Go reflection (the struct vectors,
//! which use the derive macros, are in tests/go_struct.rs). Every vector is also run through a
//! non-byte reader (Go `TestDecodeWithNonByteReader`).

use num_bigint::BigUint;
use quorum_common::U256;
use quorum_rlp::*;
use std::borrow::Cow;
use std::fmt::Debug;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s.replace(' ', "")).unwrap()
}

/// Go `plainReader` (TestDecodeWithNonByteReader): a reader that is not a byte slice.
struct PlainReader(Vec<u8>, usize);
impl std::io::Read for PlainReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.0.len() - self.1);
        buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
        self.1 += n;
        Ok(n)
    }
}

fn ok<T: Decodable + PartialEq + Debug>(input: &str, want: T) {
    let mut p = Stream::new(PlainReader(unhex(input), 0), 0);
    let got = p.decode::<T>();
    assert_eq!(got.as_ref().ok(), Some(&want), "plain reader: input {input}: {got:?}");
    let got = decode::<T>(&unhex(input));
    assert_eq!(got.as_ref().ok(), Some(&want), "input {input} into {}: {got:?}", T::rlp_type_name());
    // Same result through a Stream (Go TestDecodeWithByteReader / TestDecodeStreamReset).
    let b = unhex(input);
    let mut s = Stream::from_bytes(&b, 0);
    assert_eq!(s.decode::<T>().ok(), Some(want), "stream: input {input}");
}

fn err<T: Decodable + Debug>(input: &str, want: &str) {
    let b = unhex(input);
    // plain (non-byte) reader: Go TestDecodeWithNonByteReader runs the same vectors
    if let Err(e) = Stream::new(PlainReader(b.clone(), 0), 0).decode::<T>() {
        assert_eq!(e.to_string(), want, "plain reader: input {input}");
    } else {
        panic!("plain reader: input {input}: expected error {want:?}");
    }
    let got = decode::<T>(&b);
    match &got {
        Err(e) => assert_eq!(e.to_string(), want, "input {input} into {}", T::rlp_type_name()),
        Ok(v) => panic!("input {input} into {}: expected error {want:?}, got {v:?}", T::rlp_type_name()),
    }
    let mut s = Stream::from_bytes(&b, 0);
    match s.decode::<T>() {
        Err(e) => assert_eq!(e.to_string(), want, "stream: input {input}"),
        Ok(v) => panic!("stream: input {input}: expected error {want:?}, got {v:?}"),
    }
}

/// Go `[]T` slice target (`new([]uint)`).
#[derive(Debug, PartialEq)]
struct Slice<T>(Vec<T>);
impl<T: Decodable> Decodable for Slice<T> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_vec(buf).map(Slice)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("[]{}", T::rlp_type_name()))
    }
}

/// Go `[N]T` array target.
#[derive(Debug, PartialEq)]
struct Arr<T, const N: usize>([T; N]);
impl<T: Decodable, const N: usize> Decodable for Arr<T, N> {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_array(buf).map(Arr)
    }
    fn rlp_type_name() -> Cow<'static, str> {
        Cow::Owned(format!("[{N}]{}", T::rlp_type_name()))
    }
}

#[test]
fn booleans() {
    ok("01", true);
    ok("80", false);
    err::<bool>("02", "rlp: invalid boolean value: 2");
}

#[test]
fn integers() {
    ok("05", 5u32);
    ok("80", 0u32);
    ok("820505", 0x0505u32);
    ok("83050505", 0x050505u32);
    ok("8405050505", 0x05050505u32);
    err::<u32>("850505050505", "rlp: input string too long for uint32");
    err::<u32>("C0", "rlp: expected input string or byte for uint32");
    err::<u32>("00", "rlp: non-canonical integer (leading zero bytes) for uint32");
    err::<u32>("8105", "rlp: non-canonical size information for uint32");
    err::<u32>("820004", "rlp: non-canonical integer (leading zero bytes) for uint32");
    err::<u32>("B8020004", "rlp: non-canonical size information for uint32");
}

#[test]
fn slices() {
    ok("C0", Slice::<usize>(vec![]));
    ok("C80102030405060708", Slice::<usize>(vec![1, 2, 3, 4, 5, 6, 7, 8]));
    err::<Slice<usize>>("F8020004", "rlp: non-canonical size information for []uint");
}

#[test]
fn arrays() {
    ok("C50102030405", Arr::<usize, 5>([1, 2, 3, 4, 5]));
    err::<Arr<usize, 5>>("C0", "rlp: input list has too few elements for [5]uint");
    err::<Arr<usize, 5>>("C102", "rlp: input list has too few elements for [5]uint");
    err::<Arr<usize, 5>>("C6010203040506", "rlp: input list has too many elements for [5]uint");
    err::<Arr<usize, 5>>("F8020004", "rlp: non-canonical size information for [5]uint");
    // zero sized arrays
    ok("C0", Arr::<usize, 0>([]));
    err::<Arr<usize, 0>>("C101", "rlp: input list has too many elements for [0]uint");
}

#[test]
fn byte_slices() {
    ok("01", vec![1u8]);
    ok("80", Vec::<u8>::new());
    ok("8D6162636465666768696A6B6C6D", b"abcdefghijklm".to_vec());
    err::<Vec<u8>>("C0", "rlp: expected input string or byte for []uint8");
    err::<Vec<u8>>("8105", "rlp: non-canonical size information for []uint8");
}

#[test]
fn byte_arrays() {
    ok("02", [2u8]);
    ok("8180", [128u8]);
    ok("850102030405", [1u8, 2, 3, 4, 5]);
    err::<[u8; 5]>("02", "rlp: input string too short for [5]uint8");
    err::<[u8; 5]>("80", "rlp: input string too short for [5]uint8");
    err::<[u8; 5]>("820000", "rlp: input string too short for [5]uint8");
    err::<[u8; 5]>("C0", "rlp: expected input string or byte for [5]uint8");
    err::<[u8; 5]>("C3010203", "rlp: expected input string or byte for [5]uint8");
    err::<[u8; 5]>("86010203040506", "rlp: input string too long for [5]uint8");
    err::<[u8; 1]>("8105", "rlp: non-canonical size information for [1]uint8");
    err::<[u8; 1]>("817F", "rlp: non-canonical size information for [1]uint8");
    // zero sized byte arrays
    ok("80", [0u8; 0]);
    err::<[u8; 0]>("01", "rlp: input string too long for [0]uint8");
    err::<[u8; 0]>("8101", "rlp: input string too long for [0]uint8");
}

#[test]
fn strings() {
    ok("00", "\0".to_string());
    ok("8D6162636465666768696A6B6C6D", "abcdefghijklm".to_string());
    err::<String>("C0", "rlp: expected input string or byte for string");
}

#[test]
fn big_ints() {
    let very_big = (BigUint::from(0xFFFFFFFFFFFFFFu64) << 16) + BigUint::from(0xFFFFu32);
    ok("01", BigUint::from(1u32));
    ok("89FFFFFFFFFFFFFFFFFF", very_big);
    ok("10", BigUint::from(16u32));
    err::<BigUint>("C0", "rlp: expected input string or byte for *big.Int");
    err::<BigUint>("820001", "rlp: non-canonical integer (leading zero bytes) for *big.Int");
    err::<BigUint>("8105", "rlp: non-canonical size information for *big.Int");
    // U256 follows the *big.Int rules within 256 bits.
    ok("01", U256::from(1u64));
    ok("10", U256::from(16u64));
    err::<U256>("C0", "rlp: expected input string or byte for *big.Int");
    err::<U256>("820001", "rlp: non-canonical integer (leading zero bytes) for *big.Int");
    err::<U256>("8105", "rlp: non-canonical size information for *big.Int");
    let mut big33 = vec![0xa1u8, 0x01];
    big33.extend_from_slice(&[0u8; 32]);
    assert_eq!(
        decode::<U256>(&big33).unwrap_err().to_string(),
        "rlp: input string too long for *big.Int"
    );
    assert_eq!(decode::<BigUint>(&big33).unwrap(), BigUint::from(1u32) << 256);
}

#[test]
fn raw_values() {
    ok("01", RawValue(unhex("01")));
    ok("82FFFF", RawValue(unhex("82FFFF")));
    ok("C20102", Slice(vec![RawValue(unhex("01")), RawValue(unhex("02"))]));
}

#[test]
fn pointers() {
    // Go `*T` decodes T; errors name the element type.
    ok("00", Box::new(vec![0u8]));
    ok("80", Box::new(0usize));
    err::<Box<usize>>("C0", "rlp: expected input string or byte for uint");
    ok("07", Box::new(7usize));
    err::<Box<usize>>("817F", "rlp: non-canonical size information for uint");
    ok("8180", Box::new(0x80usize));
    ok("C109", Box::new(Slice(vec![9usize])));
    ok("C58403030303", Box::new(Slice(vec![vec![3u8, 3, 3, 3]])));
    // check that input position is advanced also for empty values.
    ok("C3808005", Slice(vec![Box::new(0usize), Box::new(0), Box::new(5)]));
}

#[test]
fn interfaces() {
    use Value::*;
    ok("00", Bytes(vec![0]));
    ok("01", Bytes(vec![1]));
    ok("80", Bytes(vec![]));
    ok("850505050505", Bytes(vec![5, 5, 5, 5, 5]));
    ok("C0", List(vec![]));
    ok("C50183040404", List(vec![Bytes(vec![1]), Bytes(vec![4, 4, 4])]));
    // fuzzer crashes
    err::<Value>("c330f9c030f93030ce3030303030303030bd303030303030", "rlp: element is larger than containing list");
}

#[test]
fn decode_errors() {
    // Go: Decode(r, new(uint)) on empty input is io.EOF.
    assert_eq!(decode::<usize>(&[]), Err(Error::Eof));
    let mut s = Stream::from_bytes(&[], 0);
    assert_eq!(s.decode::<usize>(), Err(Error::Eof));
    assert_eq!(Error::Eof.to_string(), "EOF");
}

/// Go `TestDecodeWithEncReader`: values of 8191 and 8192 bytes through a reader.
#[test]
fn decode_with_enc_reader() {
    for n in [8188usize, 8189] {
        let s = "0".repeat(n);
        let (_, r) = encode_to_reader(&s);
        let mut st = Stream::new(r, 0);
        assert_eq!(st.decode::<String>().unwrap(), s);
    }
}

/// Go `TestDecoderFunc`-style custom decoder reading a list.
#[test]
fn nil_pointer_helpers() {
    // Go makeNilPtrDecoder: kind must match, non-empty decodes the element.
    let mut b = &unhex("80")[..];
    assert_eq!(decode_nil::<usize>(&mut b, Kind::String).unwrap(), None);
    let mut b = &unhex("C0")[..];
    assert_eq!(decode_nil::<usize>(&mut b, Kind::List).unwrap(), None);
    let mut b = &unhex("80")[..];
    assert_eq!(
        decode_nil::<usize>(&mut b, Kind::List).unwrap_err().to_string(),
        "rlp: wrong kind of empty value (got String, want List) for *uint"
    );
    let mut b = &unhex("03")[..];
    assert_eq!(decode_nil::<usize>(&mut b, Kind::List).unwrap(), Some(3));
    let mut b = &unhex("")[..];
    assert_eq!(decode_nil::<usize>(&mut b, Kind::List), Err(EOL));
    let mut b = &unhex("B800")[..];
    assert_eq!(
        decode_nil::<usize>(&mut b, Kind::String).unwrap_err().to_string(),
        "rlp: non-canonical size information for *uint"
    );
    let mut out = Vec::new();
    append_option::<u64>(&mut out, &None, Kind::String);
    append_option::<u64>(&mut out, &None, Kind::List);
    append_option(&mut out, &Some(5u64), Kind::List);
    assert_eq!(out, unhex("80C005"));
}

/// Divergences from the raw (raw.go) parser that the stream decoder has, found by reading
/// decode.go; each is Go DecodeBytes behaviour.
#[test]
fn stream_order_cases() {
    // Stream.Raw has no single-byte canonical check.
    ok("8105", RawValue(unhex("8105")));
    err::<Slice<usize>>("8105", "rlp: expected input list for []uint");
    err::<[u8; 5]>("8105", "rlp: input string too short for [5]uint8");
    err::<bool>("820001", "rlp: input string too long for bool");
    err::<bool>("820100", "rlp: input string too long for bool");
    // Truncated size bytes at top level hit the input limit.
    assert_eq!(decode::<Vec<u8>>(&unhex("B901")), Err(Error::ValueTooLarge));
    assert_eq!(decode::<Vec<u8>>(&unhex("B8")), Err(Error::ValueTooLarge));
    // An element overrunning its list.
    assert_eq!(decode::<Slice<usize>>(&unhex("C182")), Err(Error::ElemTooLarge));
    assert_eq!(decode::<Slice<usize>>(&unhex("C3B90100")), Err(Error::ElemTooLarge));
    assert_eq!(decode::<Slice<Vec<u8>>>(&unhex("C181")), Err(Error::ElemTooLarge));
}
