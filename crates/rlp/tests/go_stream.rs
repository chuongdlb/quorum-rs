//! Ports of the Stream tests in rlp/decode_test.go (TestStreamKind, TestNewListStream,
//! TestStreamErrors, TestStreamList, TestStreamRaw, ExampleStream).

use quorum_rlp::*;
use std::io::Read;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s.replace(' ', "")).unwrap()
}

/// Go `plainReader`: not recognised for the automatic input limit.
struct PlainReader(Vec<u8>, usize);
impl Read for PlainReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.0.len() - self.1);
        buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
        self.1 += n;
        Ok(n)
    }
}

#[test]
fn stream_kind() {
    let tests: &[(&str, Kind, u64)] = &[
        ("00", Kind::Byte, 0),
        ("01", Kind::Byte, 0),
        ("7F", Kind::Byte, 0),
        ("80", Kind::String, 0),
        ("B7", Kind::String, 55),
        ("B90400", Kind::String, 1024),
        ("BFFFFFFFFFFFFFFFFF", Kind::String, u64::MAX),
        ("C0", Kind::List, 0),
        ("C8", Kind::List, 8),
        ("F7", Kind::List, 55),
        ("F90400", Kind::List, 1024),
        ("FFFFFFFFFFFFFFFFFF", Kind::List, u64::MAX),
    ];
    for (i, (input, kind, len)) in tests.iter().enumerate() {
        let mut s = Stream::new(PlainReader(unhex(input), 0), 0);
        assert_eq!(s.kind().unwrap(), (*kind, *len), "test {i}");
    }
}

#[test]
fn new_list_stream() {
    let b = unhex("0101010101");
    let mut ls = Stream::new_list_stream(&b[..], 3);
    assert_eq!(ls.kind().unwrap(), (Kind::List, 3));
    assert_eq!(ls.list().unwrap(), 3);
    for _ in 0..3 {
        assert_eq!(ls.uint().unwrap(), 1);
    }
    ls.list_end().unwrap();
}

#[derive(Clone, Copy)]
enum Mode {
    Bytes,
    Plain,
    Limit(u64),
}

fn call<R: Read>(s: &mut Stream<R>, name: &str) -> Option<Error> {
    match name {
        "Bytes" => s.bytes().err(),
        "Uint" => s.uint().err(),
        "List" => s.list().err(),
        "ListEnd" => s.list_end().err(),
        "Kind" => s.kind().err(),
        "Raw" => s.raw().err(),
        "Bool" => s.bool().err(),
        _ => panic!("unknown call {name}"),
    }
}

fn run_calls<R: Read>(i: usize, mut s: Stream<R>, calls: &[&str], want: &str) {
    for (j, c) in calls.iter().enumerate() {
        let e = call(&mut s, c).map(|e| e.to_string()).unwrap_or_else(|| "<nil>".into());
        if j == calls.len() - 1 {
            assert_eq!(e, want, "test {i}: last call ({c})");
        } else {
            assert_eq!(e, "<nil>", "test {i}: call {j} ({c}) unexpected error");
        }
    }
}

#[test]
fn stream_errors() {
    use Mode::*;
    let eol = "rlp: end of list";
    let tests: &[(&str, &[&str], Mode, &str)] = &[
        ("C0", &["Bytes"], Bytes, "rlp: expected String or Byte"),
        ("C0", &["Uint"], Bytes, "rlp: expected String or Byte"),
        ("89000000000000000001", &["Uint"], Bytes, "rlp: uint overflow"),
        ("00", &["List"], Bytes, "rlp: expected List"),
        ("80", &["List"], Bytes, "rlp: expected List"),
        ("C0", &["List", "Uint"], Bytes, eol),
        ("C8C9010101010101010101", &["List", "Kind"], Bytes, "rlp: element is larger than containing list"),
        ("C3C2010201", &["List", "List", "Uint", "Uint", "ListEnd", "Uint"], Bytes, eol),
        ("00", &["ListEnd"], Bytes, "rlp: call of ListEnd outside of any list"),
        ("C401020304", &["List", "Uint", "ListEnd"], Bytes, "rlp: call of ListEnd not positioned at EOL"),
        // Non-canonical integers (e.g. leading zero bytes).
        ("00", &["Uint"], Bytes, "rlp: non-canonical integer format"),
        ("820002", &["Uint"], Bytes, "rlp: non-canonical integer format"),
        ("8133", &["Uint"], Bytes, "rlp: non-canonical size information"),
        ("817F", &["Uint"], Bytes, "rlp: non-canonical size information"),
        ("8180", &["Uint"], Bytes, "<nil>"),
        // Non-valid boolean
        ("02", &["Bool"], Bytes, "rlp: invalid boolean value: 2"),
        // Size tags must use the smallest possible encoding.
        ("8100", &["Uint"], Bytes, "rlp: non-canonical size information"),
        ("8100", &["Bytes"], Bytes, "rlp: non-canonical size information"),
        ("8101", &["Bytes"], Bytes, "rlp: non-canonical size information"),
        ("817F", &["Bytes"], Bytes, "rlp: non-canonical size information"),
        ("8180", &["Bytes"], Bytes, "<nil>"),
        ("B800", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("B90000", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("B90055", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("BA0002FFFF", &["Bytes"], Plain, "rlp: non-canonical size information"),
        ("F800", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("F90000", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("F90055", &["Kind"], Plain, "rlp: non-canonical size information"),
        ("FA0002FFFF", &["List"], Plain, "rlp: non-canonical size information"),
        // Expected EOF
        ("", &["Kind"], Bytes, "EOF"),
        ("", &["Uint"], Bytes, "EOF"),
        ("", &["List"], Bytes, "EOF"),
        ("8180", &["Uint", "Uint"], Bytes, "EOF"),
        ("C0", &["List", "ListEnd", "List"], Bytes, "EOF"),
        ("", &["List"], Plain, "EOF"),
        ("8180", &["Uint", "Uint"], Plain, "EOF"),
        ("C0", &["List", "ListEnd", "List"], Plain, "EOF"),
        // Input limit errors.
        ("81", &["Bytes"], Bytes, "rlp: value size exceeds available input length"),
        ("81", &["Uint"], Bytes, "rlp: value size exceeds available input length"),
        ("81", &["Raw"], Bytes, "rlp: value size exceeds available input length"),
        ("BFFFFFFFFFFFFFFFFFFF", &["Bytes"], Bytes, "rlp: value size exceeds available input length"),
        ("C801", &["List"], Bytes, "rlp: value size exceeds available input length"),
        // Test for list element size check overflow.
        (
            "CD04040404FFFFFFFFFFFFFFFFFF0303",
            &["List", "Uint", "Uint", "Uint", "Uint", "List"],
            Bytes,
            "rlp: element is larger than containing list",
        ),
        // Test for input limit overflow.
        ("C40102030401", &["Raw", "Uint"], Limit(5), "EOF"),
        ("C4010203048180", &["Raw", "Uint"], Limit(6), "rlp: value size exceeds available input length"),
        // Check that the same calls are fine without a limit.
        ("C40102030401", &["Raw", "Uint"], Plain, "<nil>"),
        ("C4010203048180", &["Raw", "Uint"], Plain, "<nil>"),
        // Unexpected EOF. This only happens when there is no input limit.
        ("81", &["Bytes"], Plain, "unexpected EOF"),
        ("81", &["Uint"], Plain, "unexpected EOF"),
        ("BFFFFFFFFFFFFFFF", &["Bytes"], Plain, "unexpected EOF"),
        ("C801", &["List", "Uint", "Uint"], Plain, "unexpected EOF"),
        // Input position is advanced correctly when calling Bytes for empty strings.
        ("C3808080", &["List", "Bytes", "Kind", "Kind", "Kind", "Bytes", "Kind", "Kind", "Bytes", "Bytes"], Bytes, eol),
    ];
    for (i, (input, calls, mode, want)) in tests.iter().enumerate() {
        let b = unhex(input);
        match mode {
            Mode::Bytes => run_calls(i, Stream::from_bytes(&b[..], 0), calls, want),
            Mode::Plain => run_calls(i, Stream::new(PlainReader(b.clone(), 0), 0), calls, want),
            Mode::Limit(l) => run_calls(i, Stream::new(&b[..], *l), calls, want),
        }
    }
}

#[test]
fn stream_list() {
    let b = unhex("C80102030405060708");
    let mut s = Stream::from_bytes(&b, 0);
    assert_eq!(s.list().unwrap(), 8);
    for i in 1..=8u64 {
        assert_eq!(s.uint().unwrap(), i);
    }
    assert_eq!(s.uint(), Err(EOL));
    s.list_end().unwrap();
}

#[test]
fn stream_raw() {
    let tests = [
        ("C58401010101", "8401010101"),
        (
            "F842B84001010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101",
            "B84001010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101010101",
        ),
    ];
    for (input, output) in tests {
        let b = unhex(input);
        let mut s = Stream::from_bytes(&b, 0);
        s.list().unwrap();
        assert_eq!(s.raw().unwrap(), unhex(output));
    }
}

#[test]
fn example_stream() {
    let b = unhex("C90A1486666F6F626172");
    let mut s = Stream::from_bytes(&b, 0);
    assert_eq!(s.kind().unwrap(), (Kind::List, 9));
    s.list().unwrap();
    assert_eq!(s.uint().unwrap(), 10);
    assert_eq!(s.uint().unwrap(), 20);
    assert_eq!(s.bytes().unwrap(), b"foobar");
    s.list_end().unwrap();
}

/// Go `TestDecodeStreamReset`: a reused stream decodes several inputs.
#[test]
fn stream_reset() {
    let a = unhex("820400");
    let c = unhex("C3010203");
    let mut s = Stream::from_bytes(&a, 0);
    assert_eq!(s.decode::<u64>().unwrap(), 1024);
    s.reset_bytes(&c, 0);
    s.list().unwrap();
    assert_eq!(s.decode::<u8>().unwrap(), 1);
    assert_eq!(s.decode::<u8>().unwrap(), 2);
    assert_eq!(s.decode::<u8>().unwrap(), 3);
    assert_eq!(s.decode::<u8>(), Err(EOL));
    s.list_end().unwrap();
    assert_eq!(s.decode::<u8>(), Err(Error::Eof));
}
