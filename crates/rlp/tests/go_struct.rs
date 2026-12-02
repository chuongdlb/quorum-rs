//! The struct vectors of Go `rlp/decode_test.go` (`decodeTests`) and the examples
//! `ExampleDecode_structTagNil`, `ExampleDecode_structTagTail`, ported with the derive macros.
//! Go reports invalid struct tags and non-serializable field types at run time; the derive
//! macro rejects them at compile time, so those vectors have no run-time counterpart.

use quorum_rlp::*;
use std::fmt::Debug;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

fn ok<T: Decodable + PartialEq + Debug>(input: &str, want: T) {
    let got = decode::<T>(&unhex(input));
    assert_eq!(got.as_ref().ok(), Some(&want), "input {input}: {got:?}");
}

fn err<T: Decodable + Debug>(input: &str, want: &str) {
    match decode::<T>(&unhex(input)) {
        Err(e) => assert_eq!(e.to_string(), want, "input {input}"),
        Ok(v) => panic!("input {input}: expected error {want:?}, got {v:?}"),
    }
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.simplestruct")]
struct SimpleStruct {
    #[rlp(go_name = "A")]
    a: usize,
    #[rlp(go_name = "B")]
    b: String,
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.recstruct")]
struct RecStruct {
    #[rlp(go_name = "I")]
    i: usize,
    #[rlp(nil, go_name = "Child")]
    child: Option<Box<RecStruct>>,
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.tailRaw")]
struct TailRaw {
    #[rlp(go_name = "A")]
    a: usize,
    #[rlp(tail, go_name = "Tail")]
    tail: Vec<RawValue>,
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.tailUint")]
struct TailUint {
    #[rlp(go_name = "A")]
    a: usize,
    #[rlp(tail, go_name = "Tail")]
    tail: Vec<usize>,
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.hasIgnoredField")]
struct HasIgnoredField {
    #[rlp(go_name = "A")]
    a: usize,
    #[rlp(skip)]
    b: usize,
    #[rlp(go_name = "C")]
    c: usize,
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.nilListUint")]
struct NilListUint {
    #[rlp(nil_list, go_name = "X")]
    x: Option<usize>,
}

/// Go `*[]uint`.
#[derive(Debug, PartialEq)]
struct UintSlice(Vec<usize>);
impl Decodable for UintSlice {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_vec(buf).map(UintSlice)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "[]uint".into()
    }
}
impl Encodable for UintSlice {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

#[derive(Debug, Default, PartialEq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "rlp.nilStringSlice")]
struct NilStringSlice {
    #[rlp(nil_string, go_name = "X")]
    x: Option<UintSlice>,
}

/// Go `[]*simplestruct`.
#[derive(Debug, PartialEq)]
struct PtrSlice(Vec<Box<SimpleStruct>>);
impl Decodable for PtrSlice {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_vec(buf).map(PtrSlice)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "[]*rlp.simplestruct".into()
    }
}

#[test]
fn go_struct_vectors() {
    ok("C50583343434", SimpleStruct { a: 5, b: "444".into() });
    ok(
        "C601C402C203C0",
        RecStruct {
            i: 1,
            child: Some(Box::new(RecStruct { i: 2, child: Some(Box::new(RecStruct { i: 3, child: None })) })),
        },
    );

    // struct errors
    err::<SimpleStruct>("C0", "rlp: too few elements for rlp.simplestruct");
    err::<SimpleStruct>("C105", "rlp: too few elements for rlp.simplestruct");
    err::<PtrSlice>("C7C50583343434C0", "rlp: too few elements for rlp.simplestruct, decoding into ([]*rlp.simplestruct)[1]");
    err::<SimpleStruct>("83222222", "rlp: expected input list for rlp.simplestruct");
    err::<SimpleStruct>("C3010101", "rlp: input list has too many elements for rlp.simplestruct");
    err::<RecStruct>(
        "C501C3C00000",
        "rlp: expected input string or byte for uint, decoding into (rlp.recstruct).Child.I",
    );
    err::<TailUint>("C50102C20102", "rlp: expected input string or byte for uint, decoding into (rlp.tailUint).Tail[1]");

    // struct tag "tail"
    ok("C3010203", TailRaw { a: 1, tail: vec![RawValue(unhex("02")), RawValue(unhex("03"))] });
    ok("C20102", TailRaw { a: 1, tail: vec![RawValue(unhex("02"))] });
    ok("C101", TailRaw { a: 1, tail: vec![] });
    ok("C3010203", TailUint { a: 1, tail: vec![2, 3] });

    // struct tag "-"
    ok("C20102", HasIgnoredField { a: 1, b: 0, c: 2 });

    // struct tag "nilList"
    err::<NilListUint>(
        "C180",
        "rlp: wrong kind of empty value (got String, want List) for *uint, decoding into (rlp.nilListUint).X",
    );
    ok("C1C0", NilListUint { x: None });
    ok("C103", NilListUint { x: Some(3) });

    // struct tag "nilString"
    err::<NilStringSlice>(
        "C1C0",
        "rlp: wrong kind of empty value (got List, want String) for *[]uint, decoding into (rlp.nilStringSlice).X",
    );
    ok("C180", NilStringSlice { x: None });
    ok("C2C103", NilStringSlice { x: Some(UintSlice(vec![3])) });
}

#[test]
fn go_struct_encode_vectors() {
    // encode_test.go "structs"
    assert_eq!(encode(&SimpleStruct::default()), unhex("C28080"));
    assert_eq!(encode(&SimpleStruct { a: 3, b: "foo".into() }), unhex("C50383666F6F"));
    assert_eq!(encode(&RecStruct { i: 5, child: None }), unhex("C205C0"));
    let nested = RecStruct {
        i: 5,
        child: Some(Box::new(RecStruct { i: 4, child: Some(Box::new(RecStruct { i: 3, child: None })) })),
    };
    assert_eq!(encode(&nested), unhex("C605C404C203C0"));
    assert_eq!(encode(&TailRaw { a: 1, tail: vec![RawValue(unhex("02")), RawValue(unhex("03"))] }), unhex("C3010203"));
    assert_eq!(encode(&TailRaw { a: 1, tail: vec![RawValue(unhex("02"))] }), unhex("C20102"));
    assert_eq!(encode(&TailRaw { a: 1, tail: vec![] }), unhex("C101"));
    assert_eq!(encode(&HasIgnoredField { a: 1, b: 2, c: 3 }), unhex("C20103"));
}

#[derive(Default, RlpEncodable)]
struct NilBytes {
    x: Option<Vec<u8>>,
}
#[derive(Default, RlpEncodable)]
struct NilArr2 {
    x: Option<[u8; 2]>,
}
#[derive(Default, RlpEncodable)]
struct NilU64 {
    x: Option<u64>,
}
#[derive(Default, RlpEncodable)]
struct NilU64List {
    #[rlp(nil_list)]
    x: Option<u64>,
}
#[derive(Default, RlpEncodable)]
struct NilVecU64 {
    x: Option<UintVec64>,
}
#[derive(Default, RlpEncodable)]
struct NilVecU64Str {
    #[rlp(nil_string)]
    x: Option<UintVec64>,
}

/// Go `[]uint64`.
struct UintVec64(Vec<u64>);
impl Encodable for UintVec64 {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

#[test]
fn go_nil_values_and_struct_fields() {
    // encode_test.go "nil" and "nil struct fields"
    assert_eq!(encode(&None::<u64>), unhex("80"));
    assert_eq!(encode(&None::<String>), unhex("80"));
    assert_eq!(encode(&None::<Vec<u8>>), unhex("80"));
    assert_eq!(encode(&None::<[u8; 10]>), unhex("80"));
    assert_eq!(encode(&None::<num_bigint::BigUint>), unhex("80"));
    assert_eq!(encode(&NilBytes::default()), unhex("C180"));
    assert_eq!(encode(&NilArr2::default()), unhex("C180"));
    assert_eq!(encode(&NilU64::default()), unhex("C180"));
    assert_eq!(encode(&NilU64List::default()), unhex("C1C0"));
    assert_eq!(encode(&NilVecU64::default()), unhex("C1C0"));
    assert_eq!(encode(&NilVecU64Str::default()), unhex("C180"));
}

// ExampleDecode_structTagNil
#[test]
fn example_struct_tag_nil() {
    #[derive(Debug, Default, RlpDecodable)]
    struct NormalRules {
        string: Option<String>,
    }
    #[derive(Debug, Default, RlpDecodable)]
    struct WithEmptyOk {
        #[rlp(nil)]
        string: Option<String>,
    }
    let input = [0xC1u8, 0x80];
    // normal rules: the empty string is decoded as a pointer to an empty Go string
    assert_eq!(decode::<NormalRules>(&input).unwrap().string.as_deref(), Some(""));
    // with the nil tag the empty string is a nil pointer
    assert_eq!(decode::<WithEmptyOk>(&input).unwrap().string, None);
}

// ExampleDecode_structTagTail
#[test]
fn example_struct_tag_tail() {
    #[derive(Debug, Default, PartialEq, RlpDecodable)]
    #[rlp(go_name = "rlp.structWithTail")]
    struct StructWithTail {
        a: usize,
        b: usize,
        #[rlp(tail)]
        c: Vec<usize>,
    }
    assert_eq!(
        decode::<StructWithTail>(&[0xC4, 0x01, 0x02, 0x03, 0x04]).unwrap(),
        StructWithTail { a: 1, b: 2, c: vec![3, 4] }
    );
    assert_eq!(
        decode::<StructWithTail>(&[0xC6, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06]).unwrap(),
        StructWithTail { a: 1, b: 2, c: vec![3, 4, 5, 6] }
    );
    // at least two list elements must be present to fill fields A and B
    assert_eq!(
        decode::<StructWithTail>(&[0xC1, 0x01]).unwrap_err().to_string(),
        "rlp: too few elements for rlp.structWithTail"
    );
}

/// Go `testDecoder`: a custom decoder that reads one uint.
#[derive(Debug, Default, PartialEq)]
struct TestDecoder {
    called: bool,
}
impl Decodable for TestDecoder {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
        decode_uint(buf, 64)?;
        Ok(TestDecoder { called: true })
    }
}

// TestDecodeDecoder
#[test]
fn go_decode_decoder() {
    #[derive(Debug, Default, RlpDecodable)]
    struct S {
        t1: TestDecoder,
        t2: Option<TestDecoder>,
        t3: Option<Option<TestDecoder>>,
    }
    let s: S = decode(&unhex("C3010203")).unwrap();
    assert!(s.t1.called, "DecodeRLP was not called for (non-pointer) testDecoder");
    assert!(s.t2.expect("*testDecoder has not been allocated").called);
    assert!(s.t3.flatten().expect("**testDecoder has not been allocated").called);
}

// TestDecodeDecoderNilPointer
#[test]
fn go_decode_decoder_nil_pointer() {
    #[derive(Debug, Default, RlpDecodable)]
    struct S {
        #[rlp(nil)]
        t1: Option<TestDecoder>,
        t2: Option<TestDecoder>,
    }
    let s: S = decode(&unhex("C2C002")).unwrap();
    assert!(s.t1.is_none(), "decoder T1 allocated for empty input");
    assert!(s.t2.expect("decoder T2 not allocated").called);
}

// TestDecoderInByteSlice: the byte slice/array logic does not kick in for element types
// implementing Decoder.
#[test]
fn go_decoder_in_byte_slice() {
    #[derive(Debug, PartialEq)]
    struct ByteDecoder(u8);
    impl Decodable for ByteDecoder {
        fn rlp_decode(buf: &mut &[u8]) -> Result<Self> {
            decode_uint(buf, 64)?;
            Ok(ByteDecoder(255))
        }
    }
    let slice: Vec<ByteDecoder> = decode_vec(&mut unhex("C101").as_slice()).unwrap();
    assert_eq!(slice, [ByteDecoder(255)]);
    let array: [ByteDecoder; 1] = decode_array(&mut unhex("C101").as_slice()).unwrap();
    assert_eq!(array, [ByteDecoder(255)]);
}

// ExampleEncoder: a custom encoder that omits a field; a nil pointer encodes as an empty list.
#[test]
fn example_encoder() {
    struct MyCoolType {
        _name: String,
        a: u64,
        b: u64,
    }
    impl Encodable for MyCoolType {
        fn rlp_append(&self, out: &mut Vec<u8>) {
            encode_slice(out, &[self.a, self.b])
        }
    }
    assert_eq!(encode(&None::<MyCoolType>), unhex("C0"));
    assert_eq!(encode(&Some(MyCoolType { _name: "foobar".into(), a: 5, b: 6 })), unhex("C20506"));
}

// ExampleDecode
#[test]
fn example_decode() {
    #[derive(Debug, Default, PartialEq, RlpDecodable)]
    struct Example {
        a: usize,
        b: usize,
        string: String,
    }
    assert_eq!(
        decode::<Example>(&unhex("C90A1486666F6F626172")).unwrap(),
        Example { a: 0xa, b: 0x14, string: "foobar".into() }
    );
}
