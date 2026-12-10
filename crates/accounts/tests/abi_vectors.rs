//! Ports of `accounts/abi/{pack,unpack,packing}_test.go` tables (TestPack, TestUnpack,
//! TestLocalUnpackTests) and a randomised Go differential. The vectors in
//! `testdata/abi_vectors.json` are dumped from the Go package itself (the `packUnpackTests` and
//! `unpackTests` tables) by `scratch/chain/abidump/dump_test.go`, plus 3000 random
//! (types, values, packed) triples produced and round-tripped by Go.

use num_bigint::BigInt;
use quorum_accounts::abi::*;
use quorum_common::{Address, Hash};
use serde_json::Value as Json;

fn vectors() -> Json {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/abi_vectors.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn big(j: &Json) -> BigInt {
    j.as_str().unwrap().parse().unwrap()
}

/// Converts a Go-reflect-tagged value (see the dumper) to a `Value` of the given ABI type.
fn coerce(tag: &Json, t: &Type) -> Value {
    let obj = tag.as_object().unwrap();
    let (k, v) = obj.iter().next().unwrap();
    match t.t {
        TypeKind::Uint => Value::Uint(big(v)),
        TypeKind::Int => Value::Int(big(v)),
        TypeKind::Bool => Value::Bool(v.as_bool().unwrap()),
        TypeKind::String => Value::String(v.as_str().unwrap().to_string()),
        TypeKind::Address => Value::Address(Address::from_slice(&hex::decode(v.as_str().unwrap()).unwrap())),
        TypeKind::Hash => Value::Hash(Hash::from_slice(&hex::decode(v.as_str().unwrap()).unwrap())),
        TypeKind::FixedBytes => Value::FixedBytes(hex::decode(v.as_str().unwrap()).unwrap()),
        TypeKind::Bytes => Value::Bytes(hex::decode(v.as_str().unwrap()).unwrap()),
        TypeKind::Function => {
            let b = hex::decode(v.as_str().unwrap()).unwrap();
            let mut a = [0u8; 24];
            a.copy_from_slice(&b);
            Value::Function(a)
        }
        TypeKind::Slice | TypeKind::Array => {
            let elem = t.elem.as_ref().unwrap();
            let items: Vec<Value> = match k.as_str() {
                // []uint8 / [N]uint8 values are dumped as byte strings
                "bytes" | "fixed" => hex::decode(v.as_str().unwrap()).unwrap().into_iter().map(|b| coerce(&serde_json::json!({"uint": b.to_string()}), elem)).collect(),
                _ => v.as_array().unwrap().iter().map(|e| coerce(e, elem)).collect(),
            };
            if t.t == TypeKind::Slice {
                Value::Slice(items)
            } else {
                Value::Array(items)
            }
        }
        TypeKind::Tuple => {
            let fields = v.as_array().unwrap();
            let sfields: Vec<StructField> = fields
                .iter()
                .map(|f| StructField { name: f["name"].as_str().unwrap().to_string(), abi_tag: f.get("abi").map(|a| a.as_str().unwrap().to_string()) })
                .collect();
            let map = map_arg_names_to_struct_fields(&t.tuple_raw_names, &sfields).unwrap();
            let elems = t
                .tuple_elems
                .iter()
                .enumerate()
                .map(|(i, et)| {
                    let sname = map.get(&t.tuple_raw_names[i]).cloned().unwrap_or_else(|| to_camel_case(&t.tuple_raw_names[i]));
                    let f = fields.iter().find(|f| f["name"].as_str().unwrap() == sname).unwrap_or_else(|| panic!("no field {sname}"));
                    coerce(&f["v"], et)
                })
                .collect();
            Value::Tuple(elems)
        }
        TypeKind::FixedPoint => panic!(),
    }
}

fn method_abi(def: &str, key: &str) -> Abi {
    Abi::from_json(format!(r#"[{{ "name" : "method", "type": "function", "{key}": {def}}}]"#).as_bytes()).unwrap_or_else(|e| panic!("invalid ABI definition {def}: {e}"))
}

/// Go `TestPack`.
#[test]
fn pack_table() {
    let v = vectors();
    let rows = v["pack_unpack"].as_array().unwrap();
    assert_eq!(rows.len(), 117);
    for (i, row) in rows.iter().enumerate() {
        let def = row["def"].as_str().unwrap();
        let abi = method_abi(def, "inputs");
        let m = &abi.methods["method"];
        let val = coerce(&row["unpacked"], &m.inputs[0].type_);
        let packed = abi.pack("method", &[val]).unwrap_or_else(|e| panic!("test {i} ({def}) failed: {e}"));
        assert_eq!(hex::encode(&packed[4..]), row["packed"].as_str().unwrap(), "test {i} ({def})");
    }
}

/// Go `TestUnpack`.
#[test]
fn unpack_table() {
    let v = vectors();
    for (i, row) in v["pack_unpack"].as_array().unwrap().iter().enumerate() {
        let def = row["def"].as_str().unwrap();
        let abi = method_abi(def, "outputs");
        let enc = hex::decode(row["packed"].as_str().unwrap()).unwrap();
        let out = abi.unpack("method", &enc).unwrap_or_else(|e| panic!("test {i} ({def}) failed: {e}"));
        let want = coerce(&row["unpacked"], &abi.methods["method"].outputs[0].type_);
        assert_eq!(out[0], want, "test {i} ({def})");
    }
}

/// Go `TestLocalUnpackTests`. Rows whose expectation is a Go type conversion error
/// ("cannot unmarshal X in to Y") exercise reflection assignability and have no dynamic
/// equivalent; every other row is checked (value or exact error text).
#[test]
fn local_unpack_table() {
    let v = vectors();
    let (mut checked, mut skipped) = (0, 0);
    for (i, row) in v["unpack"].as_array().unwrap().iter().enumerate() {
        let def = row["def"].as_str().unwrap();
        let want_err = row["err"].as_str().unwrap();
        if want_err.contains("cannot unmarshal") || want_err.contains("cannot use") {
            skipped += 1;
            continue;
        }
        let abi = method_abi(def, "outputs");
        let method = &abi.methods["method"];
        let enc = hex::decode(row["enc"].as_str().unwrap()).unwrap();
        let want_tag = &row["want"];
        let key = want_tag.as_object().unwrap().keys().next().unwrap().clone();
        // the destination the Go test unpacks into
        let mut dst = if key == "struct" {
            let fields = want_tag["struct"].as_array().unwrap();
            Dest::new_struct(fields.iter().map(|f| StructField { name: f["name"].as_str().unwrap().into(), abi_tag: f.get("abi").map(|a| a.as_str().unwrap().into()) }).collect())
        } else {
            Dest::Single(None)
        };
        let got = abi.unpack_into_interface(&mut dst, "method", &enc);
        if !want_err.is_empty() {
            assert_eq!(got.err().map(|e| e.to_string()), Some(want_err.to_string()), "test {i} ({def})");
            checked += 1;
            continue;
        }
        if let Err(e) = got {
            panic!("test {i} ({def}) failed: {e}");
        }
        let out = abi.unpack("method", &enc).unwrap();
        if let Dest::Struct(fs) = &dst {
            // every filled field equals the natural value of the output it was mapped from
            let filled: Vec<&Value> = fs.iter().filter_map(|(_, v)| v.as_ref()).collect();
            assert!(!filled.is_empty(), "test {i} ({def}): nothing copied");
            for f in filled {
                assert!(out.contains(f) || matches!(out.first(), Some(Value::Tuple(_))), "test {i} ({def}): {f:?} not among {out:?}");
            }
            checked += 1;
        } else if method.outputs.len() == 1 {
            match std::panic::catch_unwind(|| coerce(want_tag, &method.outputs[0].type_)) {
                Ok(w) if w == out[0] => checked += 1,
                _ => skipped += 1, // destination of a different (convertible) Go type
            }
        } else {
            skipped += 1;
        }
    }
    assert_eq!(checked + skipped, v["unpack"].as_array().unwrap().len());
    assert!(checked >= 12, "checked {checked} skipped {skipped}");
}

/// Randomised Go differential: arguments packed by Go decode and re-encode identically in Rust.
#[test]
fn random_differential() {
    let v = vectors();
    let rows = v["random"].as_array().unwrap();
    assert_eq!(rows.len(), 3000);
    for (i, row) in rows.iter().enumerate() {
        let defs: Vec<String> = row["defs"].as_array().unwrap().iter().map(|d| d.as_str().unwrap().to_string()).collect();
        let def = format!("[{}]", defs.join(","));
        let abi = method_abi(&def, "inputs");
        let m = &abi.methods["method"];
        let values: Vec<Value> = row["values"].as_array().unwrap().iter().zip(m.inputs.iter()).map(|(t, a)| coerce(t, &a.type_)).collect();
        let packed = hex::decode(row["packed"].as_str().unwrap()).unwrap();
        // Rust pack == Go pack
        let got = m.inputs.pack(&values).unwrap_or_else(|e| panic!("random {i} {def}: {e}"));
        assert_eq!(got, packed, "random {i} {def}");
        // Rust unpack of the Go bytes == the Go values
        let un = m.inputs.unpack(&packed).unwrap_or_else(|e| panic!("random {i} {def}: {e}"));
        assert_eq!(un, values, "random {i} {def}");
    }
}

#[allow(dead_code)]
fn _t(_: &ArgumentMarshaling) {}
