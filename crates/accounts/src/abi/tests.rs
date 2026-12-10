//! Ports of `abi_test.go`, `method_test.go`, `event_test.go`, `topics_test.go`, `type_test.go`.

use super::*;
use num_bigint::BigInt;
use quorum_common::{keccak256, Address, Hash};

fn jsondata() -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/abi_jsondata.json")).unwrap()
}

fn t(s: &str) -> Type {
    Type::new(s, "", &[]).unwrap()
}

fn arg(name: &str, ty: &str) -> Argument {
    Argument { name: name.into(), type_: t(ty), indexed: false }
}

/// Go `TestReader`: the JSON is parsed into exactly the methods `NewMethod` builds.
#[test]
fn reader() {
    let tuple_f = Type::new("tuple", "struct Overloader.F", &[
        ArgumentMarshaling { name: "_f".into(), type_: "uint256".into(), ..Default::default() },
        ArgumentMarshaling { name: "__f".into(), type_: "uint256".into(), ..Default::default() },
        ArgumentMarshaling { name: "f".into(), type_: "uint256".into(), ..Default::default() },
    ])
    .unwrap();
    let m = |name: &str, mutability: &str, payable: bool, inputs: Vec<Argument>, outputs: Vec<Argument>| (name.to_string(), Method::new(name, name, FunctionType::Function, mutability, false, payable, inputs, outputs));
    let methods: Vec<(String, Method)> = vec![
        m("", "", false, vec![], vec![]),
        m("balance", "view", false, vec![], vec![]),
        m("send", "", false, vec![arg("amount", "uint256")], vec![]),
        m("test", "", false, vec![arg("number", "uint32")], vec![]),
        m("string", "", false, vec![arg("inputs", "string")], vec![]),
        m("bool", "", false, vec![arg("inputs", "bool")], vec![]),
        m("address", "", false, vec![arg("inputs", "address")], vec![]),
        m("uint64[2]", "", false, vec![arg("inputs", "uint64[2]")], vec![]),
        m("uint64[]", "", false, vec![arg("inputs", "uint64[]")], vec![]),
        m("int8", "", false, vec![arg("inputs", "int8")], vec![]),
        m("bytes32", "", false, vec![arg("inputs", "bytes32")], vec![]),
        m("foo", "", false, vec![arg("inputs", "uint32")], vec![]),
        m("bar", "", false, vec![arg("inputs", "uint32"), arg("string", "uint16")], vec![]),
        m("slice", "", false, vec![arg("inputs", "uint32[2]")], vec![]),
        m("slice256", "", false, vec![arg("inputs", "uint256[2]")], vec![]),
        m("sliceAddress", "", false, vec![arg("inputs", "address[]")], vec![]),
        m("sliceMultiAddress", "", false, vec![arg("a", "address[]"), arg("b", "address[]")], vec![]),
        m("nestedArray", "", false, vec![arg("a", "uint256[2][2]"), arg("b", "address[]")], vec![]),
        m("nestedArray2", "", false, vec![arg("a", "uint8[][2]")], vec![]),
        m("nestedSlice", "", false, vec![arg("a", "uint8[][]")], vec![]),
        m("receive", "payable", true, vec![arg("memo", "bytes")], vec![]),
        m("fixedArrStr", "view", false, vec![arg("str", "string"), arg("fixedArr", "uint256[2]")], vec![]),
        m("fixedArrBytes", "view", false, vec![arg("bytes", "bytes"), arg("fixedArr", "uint256[2]")], vec![]),
        m("mixedArrStr", "view", false, vec![arg("str", "string"), arg("fixedArr", "uint256[2]"), arg("dynArr", "uint256[]")], vec![]),
        m("doubleFixedArrStr", "view", false, vec![arg("str", "string"), arg("fixedArr1", "uint256[2]"), arg("fixedArr2", "uint256[3]")], vec![]),
        m("multipleMixedArrStr", "view", false, vec![arg("str", "string"), arg("fixedArr1", "uint256[2]"), arg("dynArr", "uint256[]"), arg("fixedArr2", "uint256[3]")], vec![]),
        m("overloadedNames", "view", false, vec![Argument { name: "f".into(), type_: tuple_f, indexed: false }], vec![]),
    ];
    let exp = Abi::from_json(jsondata().as_bytes()).unwrap();
    assert_eq!(exp.methods.len(), methods.len());
    for (name, want) in &methods {
        let got = exp.methods.get(name).unwrap_or_else(|| panic!("Missing expected method {name}"));
        assert_eq!(got, want, "method {name}");
    }
}

#[test]
fn invalid_abi() {
    assert!(Abi::from_json(br#"[{ "type" : "function", "name" : "", "constant" : fals }]"#).is_err());
    assert!(Abi::from_json(br#"[{ "type" : "function", "name" : "send", "constant" : false, "inputs" : [ { "name" : "amount", "typ" : "uint256" } ] }]"#).is_err());
}

/// Go `TestConstructor`.
#[test]
fn constructor() {
    let json = br#"[{	"inputs": [{"internalType": "uint256","name": "a","type": "uint256"	},{	"internalType": "uint256","name": "b","type": "uint256"}],"stateMutability": "nonpayable","type": "constructor"}]"#;
    let method = Method::new("", "", FunctionType::Constructor, "nonpayable", false, false, vec![arg("a", "uint256"), arg("b", "uint256")], vec![]);
    let abi = Abi::from_json(json).unwrap();
    assert_eq!(abi.constructor, method);
    let packed = abi.pack("", &[Value::Uint(BigInt::from(1)), Value::Uint(BigInt::from(2))]).unwrap();
    let unpacked = abi.constructor.inputs.unpack(&packed).unwrap();
    assert_eq!(unpacked[0], Value::Uint(BigInt::from(1)));
    assert_eq!(unpacked[1], Value::Uint(BigInt::from(2)));
}

/// Go `TestTestNumbers`.
#[test]
fn test_numbers() {
    let abi = Abi::from_json(jsondata().as_bytes()).unwrap();
    abi.pack("balance", &[]).unwrap();
    assert!(abi.pack("balance", &[Value::int(1)]).is_err());
    assert!(abi.pack("doesntexist", &[]).is_err());
    assert!(abi.pack("doesntexist", &[Value::int(1)]).is_err());
    abi.pack("send", &[Value::uint(1000)]).unwrap();
    // requires a number, not a string
    assert!(abi.pack("send", &[Value::from("1000")]).is_err());
    abi.pack("test", &[Value::uint(1000)]).unwrap();
}

/// Go `TestMethodSignature`.
#[test]
fn method_signature() {
    let m = Method::new("foo", "foo", FunctionType::Function, "", false, false, vec![arg("bar", "string"), arg("baz", "string")], vec![]);
    assert_eq!(m.sig, "foo(string,string)");
    assert_eq!(m.id, keccak256(b"foo(string,string)").0[..4]);
    let m = Method::new("foo", "foo", FunctionType::Function, "", false, false, vec![arg("bar", "uint256")], vec![]);
    assert_eq!(m.sig, "foo(uint256)");
    let xy = || vec![ArgumentMarshaling { name: "x".into(), type_: "int256".into(), ..Default::default() }, ArgumentMarshaling { name: "y".into(), type_: "int256".into(), ..Default::default() }];
    let s = Type::new("tuple", "", &[
        ArgumentMarshaling { name: "a".into(), type_: "int256".into(), ..Default::default() },
        ArgumentMarshaling { name: "b".into(), type_: "int256[]".into(), ..Default::default() },
        ArgumentMarshaling { name: "c".into(), type_: "tuple[]".into(), components: xy(), ..Default::default() },
        ArgumentMarshaling { name: "d".into(), type_: "tuple[2]".into(), components: xy(), ..Default::default() },
    ])
    .unwrap();
    let m = Method::new("foo", "foo", FunctionType::Function, "", false, false, vec![Argument { name: "s".into(), type_: s, indexed: false }, arg("bar", "string")], vec![]);
    assert_eq!(m.sig, "foo((int256,int256[],(int256,int256)[],(int256,int256)[2]),string)");
}

/// Go `TestOverloadedMethodSignature`.
#[test]
fn overloaded_method_signature() {
    let json = br#"[{"constant":true,"inputs":[{"name":"i","type":"uint256"},{"name":"j","type":"uint256"}],"name":"foo","outputs":[],"payable":false,"stateMutability":"pure","type":"function"},{"constant":true,"inputs":[{"name":"i","type":"uint256"}],"name":"foo","outputs":[],"payable":false,"stateMutability":"pure","type":"function"},{"anonymous":false,"inputs":[{"indexed":false,"name":"i","type":"uint256"}],"name":"bar","type":"event"},{"anonymous":false,"inputs":[{"indexed":false,"name":"i","type":"uint256"},{"indexed":false,"name":"j","type":"uint256"}],"name":"bar","type":"event"}]"#;
    let abi = Abi::from_json(json).unwrap();
    assert_eq!(abi.methods["foo"].sig, "foo(uint256,uint256)");
    assert_eq!(abi.methods["foo0"].sig, "foo(uint256)");
    assert_eq!(abi.events["bar"].sig, "bar(uint256)");
    assert_eq!(abi.events["bar0"].sig, "bar(uint256,uint256)");
}

/// Go `TestABI_MethodById`.
#[test]
fn method_by_id() {
    let abi = Abi::from_json(jsondata().as_bytes()).unwrap();
    for m in abi.methods.values() {
        let m2 = abi.method_by_id(&m.id).unwrap();
        assert_eq!(m.to_string(), m2.to_string());
    }
    assert!(abi.method_by_id(&keccak256(b"").0).is_err());
    assert_eq!(abi.method_by_id(&[0]).unwrap_err().to_string(), "data too short (1 bytes) for abi method lookup");
    assert!(abi.method_by_id(&[]).is_err());
}

/// Go `TestABI_EventById`.
#[test]
fn event_by_id() {
    let abi = Abi::from_json(br#"[{"type":"event","name":"received","anonymous":false,"inputs":[{"indexed":false,"name":"sender","type":"address"},{"indexed":false,"name":"amount","type":"uint256"},{"indexed":false,"name":"memo","type":"bytes"}]}]"#).unwrap();
    let id = keccak256(b"received(address,uint256,bytes)");
    assert_eq!(abi.event_by_id(&id).unwrap().id, id);
    let unknown = keccak256(b"unknownEvent");
    assert!(abi.event_by_id(&unknown).is_err());
    assert_eq!(abi.event_by_id(&unknown).unwrap_err().to_string(), format!("no event with id: 0x{}", hex::encode(hex_h(&unknown))));
}

fn hex_h(h: &Hash) -> String {
    format!("0x{}", hex::encode(h.0))
}

/// Go `TestDoubleDuplicateMethodNames`.
#[test]
fn double_duplicate_method_names() {
    let abi = Abi::from_json(br#"[{"constant":false,"inputs":[{"name":"to","type":"address"},{"name":"value","type":"uint256"}],"name":"transfer","outputs":[{"name":"ok","type":"bool"}],"payable":false,"stateMutability":"nonpayable","type":"function"},{"constant":false,"inputs":[{"name":"to","type":"address"},{"name":"value","type":"uint256"},{"name":"data","type":"bytes"}],"name":"transfer0","outputs":[{"name":"ok","type":"bool"}],"payable":false,"stateMutability":"nonpayable","type":"function"},{"constant":false,"inputs":[{"name":"to","type":"address"},{"name":"value","type":"uint256"},{"name":"data","type":"bytes"},{"name":"customFallback","type":"string"}],"name":"transfer","outputs":[{"name":"ok","type":"bool"}],"payable":false,"stateMutability":"nonpayable","type":"function"}]"#).unwrap();
    assert!(abi.methods.contains_key("transfer") && abi.methods.contains_key("transfer0") && abi.methods.contains_key("transfer1"));
    assert!(!abi.methods.contains_key("transfer2"));
}

/// Go `TestDoubleDuplicateEventNames`.
#[test]
fn double_duplicate_event_names() {
    let abi = Abi::from_json(br#"[{"anonymous": false,"inputs": [{"indexed": false,"internalType": "uint256","name": "a","type": "uint256"}],"name": "send","type": "event"},{"anonymous": false,"inputs": [],"name": "send0","type": "event"},{	"anonymous": false,	"inputs": [],"name": "send","type": "event"}]"#).unwrap();
    assert!(abi.events.contains_key("send") && abi.events.contains_key("send0") && abi.events.contains_key("send1"));
    assert!(!abi.events.contains_key("send2"));
}

/// Go `TestUnnamedEventParam`.
#[test]
fn unnamed_event_param() {
    let abi = Abi::from_json(br#"[{ "anonymous": false, "inputs": [{	"indexed": false,"internalType": "uint256",	"name": "","type": "uint256"},{"indexed": false,"internalType": "uint256","name": "","type": "uint256"}],"name": "send","type": "event"}]"#).unwrap();
    let e = &abi.events["send"];
    assert_eq!(e.inputs[0].name, "arg0");
    assert_eq!(e.inputs[1].name, "arg1");
}

/// Go `TestUnpackRevert`.
#[test]
fn unpack_revert_cases() {
    assert_eq!(unpack_revert(&[]).unwrap_err().to_string(), "invalid data for unpacking");
    assert_eq!(unpack_revert(&hex::decode("08c379a1").unwrap()).unwrap_err().to_string(), "invalid data for unpacking");
    let data = hex::decode("08c379a00000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000000d72657665727420726561736f6e00000000000000000000000000000000000000").unwrap();
    assert_eq!(unpack_revert(&data).unwrap(), "revert reason");
}

/// Go `TestEventId`.
#[test]
fn event_id() {
    let abi = Abi::from_json(br#"[
        { "type" : "event", "name" : "Balance", "inputs": [{ "name" : "in", "type": "uint256" }] },
        { "type" : "event", "name" : "Check", "inputs": [{ "name" : "t", "type": "address" }, { "name": "b", "type": "uint256" }] }
    ]"#).unwrap();
    assert_eq!(abi.events["Balance"].id, keccak256(b"Balance(uint256)"));
    assert_eq!(abi.events["Check"].id, keccak256(b"Check(address,uint256)"));
}

/// Go `TestEventString`.
#[test]
fn event_string() {
    let abi = Abi::from_json(br#"[
        { "type" : "event", "name" : "Balance", "inputs": [{ "name" : "in", "type": "uint256" }] },
        { "type" : "event", "name" : "Check", "inputs": [{ "name" : "t", "type": "address" }, { "name": "b", "type": "uint256" }] },
        { "type" : "event", "name" : "Transfer", "inputs": [{ "name": "from", "type": "address", "indexed": true }, { "name": "to", "type": "address", "indexed": true }, { "name": "value", "type": "uint256" }] }
    ]"#).unwrap();
    assert_eq!(abi.events["Balance"].to_string(), "event Balance(uint256 in)");
    assert_eq!(abi.events["Check"].to_string(), "event Check(address t, uint256 b)");
    assert_eq!(abi.events["Transfer"].to_string(), "event Transfer(address indexed from, address indexed to, uint256 value)");
}

/// Go `TestMakeTopics`.
#[test]
fn make_topics_table() {
    let h = |b: &[u8]| {
        let mut x = [0u8; 32];
        x[..b.len()].copy_from_slice(b);
        Hash(x)
    };
    let hr = |b: &[u8]| {
        let mut x = [0u8; 32];
        x[32 - b.len()..].copy_from_slice(b);
        Hash(x)
    };
    assert_eq!(make_topics(&[vec![TopicRule::FixedBytes(vec![1, 2, 3, 4, 5])]]).unwrap(), vec![vec![h(&[1, 2, 3, 4, 5])]]);
    assert_eq!(make_topics(&[vec![TopicRule::Hash(h(&[1, 2, 3, 4, 5]))]]).unwrap(), vec![vec![h(&[1, 2, 3, 4, 5])]]);
    assert_eq!(make_topics(&[vec![TopicRule::Address(Address::from_slice(&[1, 2, 3, 4, 5]))]]).unwrap().len(), 1);
    let mut a = [0u8; 20];
    a[..5].copy_from_slice(&[1, 2, 3, 4, 5]);
    let mut want = [0u8; 32];
    want[12..17].copy_from_slice(&[1, 2, 3, 4, 5]);
    assert_eq!(make_topics(&[vec![TopicRule::Address(Address(a))]]).unwrap(), vec![vec![Hash(want)]]);
    assert_eq!(make_topics(&[vec![TopicRule::BigInt(BigInt::from(2) << 254)]]).unwrap(), vec![vec![h(&[128])]]);
    assert_eq!(make_topics(&[vec![TopicRule::Bool(true)], vec![TopicRule::Bool(false)]]).unwrap(), vec![vec![hr(&[1])], vec![h(&[0])]]);
    let neg = |last: u8| {
        let mut x = [255u8; 32];
        x[31] = last;
        Hash(x)
    };
    let q = vec![
        vec![TopicRule::I8(-2)],
        vec![TopicRule::I16(-3)],
        vec![TopicRule::I32(-4)],
        vec![TopicRule::I64(-5)],
        vec![TopicRule::I8(1)],
        vec![TopicRule::I16(256)],
        vec![TopicRule::I32(65536)],
        vec![TopicRule::I64(4294967296)],
        vec![TopicRule::U8(1)],
        vec![TopicRule::U16(256)],
        vec![TopicRule::U32(65536)],
        vec![TopicRule::U64(4294967296)],
    ];
    let w = vec![
        vec![neg(254)],
        vec![neg(253)],
        vec![neg(252)],
        vec![neg(251)],
        vec![hr(&[1])],
        vec![hr(&[1, 0])],
        vec![hr(&[1, 0, 0])],
        vec![hr(&[1, 0, 0, 0, 0])],
        vec![hr(&[1])],
        vec![hr(&[1, 0])],
        vec![hr(&[1, 0, 0])],
        vec![hr(&[1, 0, 0, 0, 0])],
    ];
    assert_eq!(make_topics(&q).unwrap(), w);
    assert_eq!(make_topics(&[vec![TopicRule::String("hello world".into())]]).unwrap(), vec![vec![keccak256(b"hello world")]]);
    assert_eq!(make_topics(&[vec![TopicRule::Bytes(vec![1, 2, 3])]]).unwrap(), vec![vec![keccak256(&[1, 2, 3])]]);
    assert_eq!(make_topics(&[vec![TopicRule::Unsupported("int".into())]]).unwrap_err().to_string(), "unsupported indexed type: int");
}

/// Go `TestTypeRegexp` (the parse results; reflect types are not modelled).
#[test]
fn type_regexp() {
    let check = |blob: &str, kind: TypeKind, size: usize, s: &str| {
        let ty = t(blob);
        assert_eq!((ty.t, ty.size, ty.string()), (kind, size, s), "{blob}");
        ty
    };
    check("bool", TypeKind::Bool, 0, "bool");
    let ty = check("bool[]", TypeKind::Slice, 0, "bool[]");
    assert_eq!(ty.elem.as_ref().unwrap().t, TypeKind::Bool);
    let ty = check("bool[2][]", TypeKind::Slice, 0, "bool[2][]");
    assert_eq!((ty.elem.as_ref().unwrap().t, ty.elem.as_ref().unwrap().size), (TypeKind::Array, 2));
    let ty = check("bool[2][][2]", TypeKind::Array, 2, "bool[2][][2]");
    assert_eq!(ty.elem.as_ref().unwrap().string(), "bool[2][]");
    for (bits, k) in [("8", 8), ("16", 16), ("32", 32), ("64", 64), ("256", 256)] {
        check(&format!("int{bits}"), TypeKind::Int, k, &format!("int{bits}"));
        check(&format!("uint{bits}"), TypeKind::Uint, k, &format!("uint{bits}"));
        check(&format!("uint{bits}[2]"), TypeKind::Array, 2, &format!("uint{bits}[2]"));
        check(&format!("int{bits}[]"), TypeKind::Slice, 0, &format!("int{bits}[]"));
    }
    check("bytes32", TypeKind::FixedBytes, 32, "bytes32");
    check("bytes[2]", TypeKind::Array, 2, "bytes[2]");
    check("bytes32[]", TypeKind::Slice, 0, "bytes32[]");
    check("string[2]", TypeKind::Array, 2, "string[2]");
    check("address", TypeKind::Address, 20, "address");
    check("address[]", TypeKind::Slice, 0, "address[]");
    let comps = [ArgumentMarshaling { name: "a".into(), type_: "int64".into(), ..Default::default() }];
    let ty = Type::new("tuple", "", &comps).unwrap();
    assert_eq!((ty.t, ty.string(), ty.tuple_raw_names.clone()), (TypeKind::Tuple, "(int64)", vec!["a".to_string()]));
    assert_eq!(ty.tuple_elems[0].size, 64);
    let comps = [ArgumentMarshaling { name: "aTypicalParamName".into(), type_: "int64".into(), ..Default::default() }];
    let ty = Type::new("tuple", "", &comps).unwrap();
    assert_eq!(ty.tuple_raw_names, vec!["aTypicalParamName".to_string()]);
    // error paths
    assert_eq!(Type::new("uint", "", &[]).unwrap_err().to_string(), "unsupported arg type: uint");
    assert_eq!(Type::new("bool[", "", &[]).unwrap_err().to_string(), "invalid arg type in abi");
    assert_eq!(Type::new("", "", &[]).unwrap_err().to_string(), "invalid type ''");
    assert_eq!(Type::new("foo", "", &[]).unwrap_err().to_string(), "unsupported arg type: foo");
}

/// Go `TestInternalType`.
#[test]
fn internal_type() {
    let comps = vec![ArgumentMarshaling { name: "a".into(), type_: "uint256".into(), internal_type: "uint256".into(), ..Default::default() }];
    let ty = Type::new("tuple", "struct a.b[]", &comps).unwrap();
    assert_eq!(ty.tuple_raw_name, "ab[]");
    let ty = Type::new("tuple[]", "struct a.b[]", &comps).unwrap();
    assert_eq!(ty.elem.as_ref().unwrap().tuple_raw_name, "ab");
}

/// Go `TestGetTypeSize`.
#[test]
fn get_type_size() {
    let a = Type::new("tuple", "", &[ArgumentMarshaling { name: "x".into(), type_: "uint256".into(), ..Default::default() }, ArgumentMarshaling { name: "y".into(), type_: "uint256[2]".into(), ..Default::default() }]).unwrap();
    assert_eq!(a.type_size(), 96);
    assert_eq!(t("uint256[2][3]").type_size(), 192);
    assert_eq!(t("uint256[]").type_size(), 32);
    assert_eq!(t("string[2]").type_size(), 32);
}

/// Go `TestUnpackEventIntoMap` / `TestUnpackMethodIntoMap` essentials.
#[test]
fn unpack_into_map() {
    let abi = Abi::from_json(br#"[{"constant":false,"inputs":[{"name":"memo","type":"bytes"}],"name":"receive","outputs":[],"payable":true,"stateMutability":"payable","type":"function"},{"anonymous":false,"inputs":[{"indexed":false,"name":"sender","type":"address"},{"indexed":false,"name":"amount","type":"uint256"},{"indexed":false,"name":"memo","type":"bytes"}],"name":"received","type":"event"},{"constant":true,"inputs":[],"name":"send","outputs":[{"name":"amount","type":"uint256"}],"payable":false,"stateMutability":"view","type":"function"}]"#).unwrap();
    let data = hex::decode("000000000000000000000000376c47978271565f56deb45495afa69e59c16ab200000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000060000000000000000000000000000000000000000000000000000000000000000158").unwrap();
    let mut m = BTreeMap::new();
    abi.unpack_into_map(&mut m, "received", &data).unwrap();
    assert_eq!(m["sender"], Value::Address(Address::from_slice(&hex::decode("376c47978271565f56deb45495afa69e59c16ab2").unwrap())));
    assert_eq!(m["amount"], Value::Uint(BigInt::from(1)));
    assert_eq!(m["memo"], Value::Bytes(vec![0x58]));
    let mut m = BTreeMap::new();
    let mut out = [0u8; 32];
    out[31] = 1;
    abi.unpack_into_map(&mut m, "send", &out).unwrap();
    assert_eq!(m["amount"], Value::Uint(BigInt::from(1)));
    assert_eq!(abi.unpack_into_map(&mut m, "unknown", &out).unwrap_err().to_string(), "abi: could not locate named method or event");
    // method output not a multiple of 32
    assert!(abi.unpack_into_map(&mut m, "send", &out[..31]).unwrap_err().to_string().starts_with("abi: improperly formatted output"));
}

/// Go `TestOOMMaliciousInput`: huge length prefixes fail instead of allocating.
#[test]
fn oom_malicious_input() {
    let cases = [
        // dynamic array with length 2^64-ish
        ("0000000000000000000000000000000000000000000000000000000000000020ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", "[{\"type\":\"uint256[]\"}]"),
        ("0000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000ffffffffffffffff", "[{\"type\":\"uint256[]\"}]"),
        ("0000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000ffffffffffff", "[{\"type\":\"string\"}]"),
    ];
    for (enc, def) in cases {
        let abi = Abi::from_json(format!(r#"[{{ "name" : "method", "type": "function", "outputs": {def}}}]"#).as_bytes()).unwrap();
        assert!(abi.unpack("method", &hex::decode(enc).unwrap()).is_err());
    }
}

/// Go `TestMultiPack`.
#[test]
fn multi_pack() {
    let abi = Abi::from_json(jsondata().as_bytes()).unwrap();
    let mut sig = keccak256(b"bar(uint32,uint16)").0[..4].to_vec();
    sig.extend(vec![0u8; 64]);
    sig[35] = 10;
    sig[67] = 11;
    let packed = abi.pack("bar", &[Value::Uint(10u32.into()), Value::Uint(11u32.into())]).unwrap();
    assert_eq!(packed, sig);
}

/// Go `TestDefaultFunctionParsing`.
#[test]
fn default_function_parsing() {
    let abi = Abi::from_json(br#"[{ "name" : "balance", "type" : "function" }]"#).unwrap();
    assert!(abi.methods.contains_key("balance"));
}

/// Go `TestBareEvents`.
#[test]
fn bare_events() {
    let definition = br#"[
	{ "type" : "event", "name" : "balance" },
	{ "type" : "event", "name" : "anon", "anonymous" : true},
	{ "type" : "event", "name" : "args", "inputs" : [{ "indexed":false, "name":"arg0", "type":"uint256" }, { "indexed":true, "name":"arg1", "type":"address" }] },
	{ "type" : "event", "name" : "tuple", "inputs" : [{ "indexed":false, "name":"t", "type":"tuple", "components":[{"name":"a", "type":"uint256"}] }, { "indexed":true, "name":"arg1", "type":"address" }] }
	]"#;
    let tuple = Type::new("tuple", "", &[ArgumentMarshaling { name: "a".into(), type_: "uint256".into(), ..Default::default() }]).unwrap();
    let idx = |name: &str, ty: Type, indexed: bool| Argument { name: name.into(), type_: ty, indexed };
    let expected: Vec<(&str, bool, Vec<Argument>)> = vec![
        ("balance", false, vec![]),
        ("anon", true, vec![]),
        ("args", false, vec![idx("arg0", t("uint256"), false), idx("arg1", t("address"), true)]),
        ("tuple", false, vec![idx("t", tuple, false), idx("arg1", t("address"), true)]),
    ];
    let abi = Abi::from_json(definition).unwrap();
    assert_eq!(abi.events.len(), expected.len());
    for (name, anonymous, args) in expected {
        let got = abi.events.get(name).unwrap_or_else(|| panic!("could not found event {name}"));
        assert_eq!(got.anonymous, anonymous, "{name}");
        assert_eq!(got.inputs.len(), args.len(), "{name}");
        for (i, a) in args.iter().enumerate() {
            assert_eq!(a.name, got.inputs[i].name);
            assert_eq!(a.indexed, got.inputs[i].indexed);
            assert_eq!(a.type_.t, got.inputs[i].type_.t);
        }
    }
}

const METHODDATA: &str = r#"
[
	{"type": "function", "name": "balance", "stateMutability": "view"},
	{"type": "function", "name": "send", "inputs": [{ "name": "amount", "type": "uint256" }]},
	{"type": "function", "name": "transfer", "inputs": [{"name": "from", "type": "address"}, {"name": "to", "type": "address"}, {"name": "value", "type": "uint256"}], "outputs": [{"name": "success", "type": "bool"}]},
	{"constant":false,"inputs":[{"components":[{"name":"x","type":"uint256"},{"name":"y","type":"uint256"}],"name":"a","type":"tuple"}],"name":"tuple","outputs":[],"payable":false,"stateMutability":"nonpayable","type":"function"},
	{"constant":false,"inputs":[{"components":[{"name":"x","type":"uint256"},{"name":"y","type":"uint256"}],"name":"a","type":"tuple[]"}],"name":"tupleSlice","outputs":[],"payable":false,"stateMutability":"nonpayable","type":"function"},
	{"constant":false,"inputs":[{"components":[{"name":"x","type":"uint256"},{"name":"y","type":"uint256"}],"name":"a","type":"tuple[5]"}],"name":"tupleArray","outputs":[],"payable":false,"stateMutability":"nonpayable","type":"function"},
	{"constant":false,"inputs":[{"components":[{"name":"x","type":"uint256"},{"name":"y","type":"uint256"}],"name":"a","type":"tuple[5][]"}],"name":"complexTuple","outputs":[],"payable":false,"stateMutability":"nonpayable","type":"function"},
	{"stateMutability":"nonpayable","type":"fallback"},
	{"stateMutability":"payable","type":"receive"}
]"#;

/// Go `TestMethodString`.
#[test]
fn method_string() {
    let table = [
        ("balance", "function balance() view returns()"),
        ("send", "function send(uint256 amount) returns()"),
        ("transfer", "function transfer(address from, address to, uint256 value) returns(bool success)"),
        ("tuple", "function tuple((uint256,uint256) a) returns()"),
        ("tupleArray", "function tupleArray((uint256,uint256)[5] a) returns()"),
        ("tupleSlice", "function tupleSlice((uint256,uint256)[] a) returns()"),
        ("complexTuple", "function complexTuple((uint256,uint256)[5][] a) returns()"),
        ("fallback", "fallback() returns()"),
        ("receive", "receive() payable returns()"),
    ];
    let abi = Abi::from_json(METHODDATA.as_bytes()).unwrap();
    for (method, want) in table {
        let got = match method {
            "fallback" => abi.fallback.to_string(),
            "receive" => abi.receive.to_string(),
            m => abi.methods[m].to_string(),
        };
        assert_eq!(got, want);
    }
}

/// Go `TestMethodPack`.
#[test]
fn method_pack() {
    let abi = Abi::from_json(jsondata().as_bytes()).unwrap();
    let word = |b: u8| {
        let mut w = vec![0u8; 32];
        w[31] = b;
        w
    };
    let mut sig = abi.methods["slice"].id.clone();
    sig.extend(word(1));
    sig.extend(word(2));
    let uints = |v: &[u32]| Value::Slice(v.iter().map(|x| Value::Uint((*x).into())).collect());
    assert_eq!(abi.pack("slice", &[uints(&[1, 2])]).unwrap(), sig);

    let mut sig = abi.methods["sliceAddress"].id.clone();
    sig.extend(word(32));
    sig.extend(word(2));
    let a = Address([1; 20]);
    let b = Address([2; 20]);
    sig.extend([vec![0u8; 12], a.0.to_vec()].concat());
    sig.extend([vec![0u8; 12], b.0.to_vec()].concat());
    assert_eq!(abi.pack("sliceAddress", &[Value::Slice(vec![Value::Address(a), Value::Address(b)])]).unwrap(), sig);

    let mut sig = abi.methods["sliceMultiAddress"].id.clone();
    sig.extend(word(64));
    sig.extend(word(160));
    sig.extend(word(2));
    sig.extend([vec![0u8; 12], a.0.to_vec()].concat());
    sig.extend([vec![0u8; 12], b.0.to_vec()].concat());
    sig.extend(word(2));
    sig.extend([vec![0u8; 12], vec![3u8; 20]].concat());
    sig.extend([vec![0u8; 12], vec![4u8; 20]].concat());
    let ab = Value::Slice(vec![Value::Address(a), Value::Address(b)]);
    let cd = Value::Slice(vec![Value::Address(Address([3; 20])), Value::Address(Address([4; 20]))]);
    assert_eq!(abi.pack("sliceMultiAddress", &[ab, cd]).unwrap(), sig);

    // nestedArray: [2][2]uint256 then address[]
    let c = Address([3; 20]);
    let d = Address([4; 20]);
    let mut sig = abi.methods["nestedArray"].id.clone();
    for v in [1u8, 1, 2, 0, 0xa0, 2] {
        sig.extend(word(v));
    }
    sig.extend([vec![0u8; 12], c.0.to_vec()].concat());
    sig.extend([vec![0u8; 12], d.0.to_vec()].concat());
    let u = |v: u32| Value::Uint(v.into());
    let arr = Value::Array(vec![Value::Array(vec![u(1), u(1)]), Value::Array(vec![u(2), u(0)])]);
    assert_eq!(abi.pack("nestedArray", &[arr, Value::Slice(vec![Value::Address(c), Value::Address(d)])]).unwrap(), sig);

    // nestedArray2: [2]uint8[]
    let mut sig = abi.methods["nestedArray2"].id.clone();
    for v in [0x20u8, 0x40, 0x80, 1, 1, 1, 1] {
        sig.extend(word(v));
    }
    let one = || Value::Slice(vec![u(1)]);
    assert_eq!(abi.pack("nestedArray2", &[Value::Array(vec![one(), one()])]).unwrap(), sig);

    // nestedSlice: uint8[][]
    let mut sig = abi.methods["nestedSlice"].id.clone();
    for v in [0x20u8, 2, 0x40, 0xa0, 2, 1, 2, 2, 1, 2] {
        sig.extend(word(v));
    }
    let row = || Value::Slice(vec![u(1), u(2)]);
    assert_eq!(abi.pack("nestedSlice", &[Value::Slice(vec![row(), row()])]).unwrap(), sig);
}

/// Go `TestPackNumber`: every integer corner packs to the 32 byte two's complement word
/// (the Rust API has no `packNum`, so it goes through `uint256`/`int256` arguments).
#[test]
fn pack_number() {
    let cases: Vec<(BigInt, &str)> = vec![
        (0.into(), "0000000000000000000000000000000000000000000000000000000000000000"),
        (1.into(), "0000000000000000000000000000000000000000000000000000000000000001"),
        ((-1).into(), "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
        (u8::MAX.into(), "00000000000000000000000000000000000000000000000000000000000000ff"),
        (u16::MAX.into(), "000000000000000000000000000000000000000000000000000000000000ffff"),
        (u32::MAX.into(), "00000000000000000000000000000000000000000000000000000000ffffffff"),
        (u64::MAX.into(), "000000000000000000000000000000000000000000000000ffffffffffffffff"),
        (i8::MAX.into(), "000000000000000000000000000000000000000000000000000000000000007f"),
        (i16::MAX.into(), "0000000000000000000000000000000000000000000000000000000000007fff"),
        (i32::MAX.into(), "000000000000000000000000000000000000000000000000000000007fffffff"),
        (i64::MAX.into(), "0000000000000000000000000000000000000000000000007fffffffffffffff"),
        (i8::MIN.into(), "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff80"),
        (i16::MIN.into(), "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff8000"),
        (i32::MIN.into(), "ffffffffffffffffffffffffffffffffffffffffffffffffffffffff80000000"),
        (i64::MIN.into(), "ffffffffffffffffffffffffffffffffffffffffffffffff8000000000000000"),
    ];
    let abi = Abi::from_json(br#"[{"type":"function","name":"u","inputs":[{"name":"a","type":"uint256"}]},{"type":"function","name":"i","inputs":[{"name":"a","type":"int256"}]}]"#).unwrap();
    for (i, (v, want)) in cases.iter().enumerate() {
        // unsigned corners go through uint256, everything signed (negative or iN::MAX) through int256
        let signed = i == 2 || i >= 7;
        let packed = if signed { abi.pack("i", &[Value::Int(v.clone())]) } else { abi.pack("u", &[Value::Uint(v.clone())]) }.unwrap();
        assert_eq!(hex::encode(&packed[4..]), *want, "test {i}");
    }
}
