//! Port of `tests/rlp_test_util.go`: the RLP tests of ethereum/tests.

use quorum_common::math::num_bigint::BigInt;
use quorum_rlp::{append_bytes, encode_list, Stream, Value as RlpValue};
use serde_json::Value;

/// What `translateJSON` makes of the JSON `in` value.
enum J {
    Uint(u64),
    Big(BigInt),
    Bytes(Vec<u8>),
    List(Vec<J>),
}

/// Go `FromHex` of rlp_test_util.go: optional 0x, odd length is left-padded with a zero.
fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    let mut s = s;
    if s.len() > 1 && (s.starts_with("0x") || s.starts_with("0X")) {
        s = &s[2..];
    }
    let owned;
    if s.len() % 2 == 1 {
        owned = format!("0{s}");
        s = &owned;
    }
    quorum_core::asm::go_hex_decode(s)
}

/// `(*RLPTest).Run` for one decoded JSON test (`{"in": ..., "out": "0x.."}`).
pub fn run(test: &Value) -> Result<(), String> {
    let o = test.as_object().ok_or("json: cannot unmarshal non-object into tests.RLPTest")?;
    let get = |name: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v);
    let out = match get("out") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("json: cannot unmarshal into Go struct field RLPTest.Out of type string".into()),
        None => String::new(),
    };
    let input = get("in").cloned().unwrap_or(Value::Null);
    let outb = from_hex(&out).map_err(|_| "invalid hex in Out".to_string())?;

    // Handle simple decoding tests with no actual In value.
    if let Value::String(s) = &input {
        if s == "VALID" || s == "INVALID" {
            return check_decode_interface(&outb, s == "VALID");
        }
    }

    // Check whether encoding the value produces the same bytes.
    let inj = translate_json(&input)?;
    let b = encode(&inj).map_err(|e| format!("encode failed: {e}"))?;
    if b != outb {
        return Err(format!("encode produced {}, want {}", hex::encode(&b), hex::encode(&outb)));
    }
    // Test stream decoding.
    let mut s = Stream::new(&outb[..], 0);
    check_decode_from_json(&mut s, &inj)
}

fn check_decode_interface(b: &[u8], is_valid: bool) -> Result<(), String> {
    let r = quorum_rlp::decode::<RlpValue>(b);
    match (is_valid, r) {
        (true, Err(e)) => Err(format!("decoding failed: {e}")),
        (false, Ok(_)) => Err("decoding of invalid value succeeded".to_string()),
        _ => Ok(()),
    }
}

/// `translateJSON` makes test json values encodable with RLP.
fn translate_json(v: &Value) -> Result<J, String> {
    match v {
        Value::Number(n) => Ok(J::Uint(n.as_f64().unwrap_or(0.0) as u64)),
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix('#') {
                // # starts a faux big int.
                let b = rest.parse::<BigInt>().map_err(|_| format!("bad test: bad big int: {}", quorum_common::math::go_quote(s)))?;
                return Ok(J::Big(b));
            }
            Ok(J::Bytes(s.as_bytes().to_vec()))
        }
        Value::Array(a) => a.iter().map(translate_json).collect::<Result<Vec<_>, _>>().map(J::List),
        other => Err(format!("can't handle {other}")),
    }
}

fn append(out: &mut Vec<u8>, v: &J) -> Result<(), String> {
    match v {
        J::Uint(u) => quorum_rlp::Encodable::rlp_append(u, out),
        J::Big(b) => quorum_rlp::append_big_int(out, b).map_err(|e| e.to_string())?,
        J::Bytes(b) => append_bytes(out, b),
        J::List(l) => {
            let mut err = None;
            encode_list(out, |o| {
                for e in l {
                    if let Err(e) = append(o, e) {
                        err = Some(e);
                        return;
                    }
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn encode(v: &J) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    append(&mut out, v)?;
    Ok(out)
}

fn add_stack(op: &str, val: &str, err: String) -> String {
    format!("{err}\n\t{op}: {val}")
}

fn show(v: &J) -> String {
    match v {
        J::Uint(u) => u.to_string(),
        J::Big(b) => b.to_string(),
        J::Bytes(b) => hex::encode(b),
        J::List(l) => format!("[{}]", l.iter().map(show).collect::<Vec<_>>().join(" ")),
    }
}

/// `checkDecodeFromJSON`: decodes from `s` guided by `exp`; the decoded value must match.
fn check_decode_from_json(s: &mut Stream<&[u8]>, exp: &J) -> Result<(), String> {
    match exp {
        J::Uint(u) => {
            let i = s.uint().map_err(|e| add_stack("Uint", &show(exp), e.to_string()))?;
            if i != *u {
                return Err(add_stack("Uint", &show(exp), format!("result mismatch: got {i}")));
            }
        }
        J::Big(b) => {
            let got: BigInt = s.decode().map_err(|e| add_stack("Big", &show(exp), e.to_string()))?;
            if got != *b {
                return Err(add_stack("Big", &show(exp), format!("result mismatch: got {got}")));
            }
        }
        J::Bytes(b) => {
            let got = s.bytes().map_err(|e| add_stack("Bytes", &show(exp), e.to_string()))?;
            if got != *b {
                return Err(add_stack("Bytes", &show(exp), format!("result mismatch: got {}", hex::encode(&got))));
            }
        }
        J::List(l) => {
            s.list().map_err(|e| add_stack("List", &show(exp), e.to_string()))?;
            for (i, v) in l.iter().enumerate() {
                check_decode_from_json(s, v).map_err(|e| add_stack(&format!("[{i}]"), &show(exp), e))?;
            }
            s.list_end().map_err(|e| add_stack("ListEnd", &show(exp), e.to_string()))?;
        }
    }
    Ok(())
}
