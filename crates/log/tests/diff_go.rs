//! Differential test against GoQuorum's `log` package (oracle `logmatrix`): the same records are
//! formatted through every format by Go and by Rust and the bytes are compared, in several
//! time zones. PORTING.md rule 11 applies.

use quorum_log::*;
use serde_json::{json, Value as J};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const LOGMATRIX: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/logmatrix";

fn oracle() -> String {
    std::env::var("QUORUM_LOGMATRIX").unwrap_or_else(|_| LOGMATRIX.to_string())
}

fn skip(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1 (Go oracle not run)");
        true
    } else {
        false
    }
}

struct Buf(Arc<Mutex<Vec<u8>>>);
impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn it(t: &str, v: &str) -> J {
    json!({"t": t, "v": v, "s": ""})
}

fn val(it: &J) -> Value {
    let t = it["t"].as_str().unwrap();
    let v = it["v"].as_str().unwrap();
    let s = it["s"].as_str().unwrap();
    match t {
        "nil" => Value::Nil,
        "bool" => Value::Bool(v == "true"),
        "int8" | "int16" => Value::Small(v.parse().unwrap()),
        "uint8" | "uint16" => Value::Small(v.parse().unwrap()),
        "int32" | "int64" | "int" => Value::Int(v.parse().unwrap()),
        "uint32" | "uint64" | "uint" => Value::Uint(v.parse().unwrap()),
        "float32" => Value::F32(v.parse().unwrap()),
        "float64" => Value::F64(match v {
            "NaN" => f64::NAN,
            "+Inf" => f64::INFINITY,
            "-Inf" => f64::NEG_INFINITY,
            _ => v.parse().unwrap(),
        }),
        "string" => Value::Str(v.to_string()),
        "time" => Value::Time(Time::from_unix(v.parse().unwrap(), s.parse().unwrap())),
        "bigint" => Value::BigInt(v.to_string()),
        "error" => Value::Error(v.to_string()),
        "stringer" => Value::Stringer(v.to_string()),
        "terminal" => Value::Terminal { full: v.to_string(), short: s.to_string() },
        "plain" => Value::Plain(v.to_string()),
        "lvl" => Value::Lvl(Lvl::from_string(v).unwrap()),
        "lazy" => {
            let inner = json!({"t": s, "v": v, "s": ""});
            Value::lazy(move || val(&inner))
        }
        _ => panic!("bad type {t}"),
    }
}

fn values() -> Vec<J> {
    let mut v = vec![
        it("nil", ""),
        it("bool", "true"),
        it("bool", "false"),
        it("int8", "-128"),
        it("int8", "127"),
        it("int16", "-32768"),
        it("uint8", "255"),
        it("uint16", "65535"),
        it("int32", "-2147483648"),
        it("int32", "99999"),
        it("int32", "100000"),
        it("int64", "-9223372036854775808"),
        it("int64", "9223372036854775807"),
        it("int64", "-100000"),
        it("int64", "-99999"),
        it("int", "0"),
        it("int", "1234567"),
        it("uint32", "4294967295"),
        it("uint64", "18446744073709551615"),
        it("uint", "100000"),
        it("uint", "99999"),
        it("float32", "1.5"),
        it("float32", "3.14159274"),
        it("float32", "1e-7"),
        it("float32", "16777216"),
        it("float32", "-0.0005"),
        it("float32", "1e22"),
        it("float64", "0"),
        it("float64", "3.14159"),
        it("float64", "2.0005"),
        it("float64", "0.0005"),
        it("float64", "0.0015"),
        it("float64", "1e21"),
        it("float64", "1e20"),
        it("float64", "1e-7"),
        it("float64", "1.5e-9"),
        it("float64", "123456789.0123456789"),
        it("float64", "NaN"),
        it("float64", "+Inf"),
        it("float64", "-Inf"),
        it("float64", "1e300"),
        it("float64", "-0.0004"),
        it("string", ""),
        it("string", "simple"),
        it("string", "with space"),
        it("string", "quo\"te"),
        it("string", "a=b"),
        it("string", "tab\there"),
        it("string", "newline\nx"),
        it("string", "héllo"),
        it("string", "日本語"),
        it("string", "zero\u{200b}width"),
        it("string", "\u{7f}del"),
        it("string", "<html> & </html>"),
        it("string", "ls\u{2028}ps\u{2029}"),
        it("string", "emoji 😀 \u{1F600}"),
        it("string", "back\\slash"),
        it("string", "\u{0}nul\u{1}\u{7}\u{8}\u{b}\u{c}\r"),
        it("string", "tilde~ and}brace"),
        it("string", "'single'"),
        it("string", "x\u{ffff}y\u{10ffff}z\u{e000}"),
        it("string", "the quick brown fox jumps over the lazy dog 0123456789"),
        json!({"t":"time","v":"1700000000","s":"5"}),
        json!({"t":"time","v":"0","s":"0"}),
        json!({"t":"time","v":"1700000000","s":"123456789"}),
        json!({"t":"time","v":"1710115200","s":"0"}),
        json!({"t":"time","v":"1699164000","s":"500000000"}),
        it("bigint", "0"),
        it("bigint", "99999"),
        it("bigint", "100000"),
        it("bigint", "123456"),
        it("bigint", "-99999999999999999999"),
        it("bigint", "18446744073709551616"),
        it("bigint", "-9223372036854775809"),
        it("bigint", "-9223372036854775808"),
        it("bigint", "123456789012345678901234567890"),
        it("error", "boom: bad=1"),
        it("error", "plain error"),
        it("stringer", "str ing"),
        it("stringer", "str"),
        json!({"t":"terminal","v":"0xabcdef0123456789abcdef0123456789","s":"0xabcd…6789"}),
        json!({"t":"terminal","v":"full","s":"short"}),
        it("plain", "{A:1 B:x}"),
        it("plain", "[1 2 3]"),
        it("plain", "<nil>"),
        it("lvl", "warn"),
        json!({"t":"lazy","v":"77777","s":"int"}),
        json!({"t":"lazy","v":"lazy str","s":"string"}),
    ];
    v.shrink_to_fit();
    v
}

fn spec() -> Vec<J> {
    let vals = values();
    let msgs = [
        "",
        "short",
        "exactly thirty nine chars long message!",
        "exactly forty characters long message!!!",
        "this message is longer than forty characters for sure",
        "héllo wörld ünïcode",
        "日本語のメッセージ",
        "quote\" and\nnewline and =equals",
    ];
    let lvls = ["crit", "error", "warn", "info", "debug", "trace"];
    let keys = ["value", "name", "x", "a longer key", "n"];
    let mut recs = Vec::new();
    for (i, v) in vals.iter().enumerate() {
        let mut ctx = vec![it("string", keys[i % keys.len()]), v.clone()];
        if i % 3 != 0 {
            ctx.push(it("string", "n"));
            ctx.push(it("int", &(i * 997).to_string()));
        }
        if i % 4 == 1 {
            ctx.push(it("string", "s"));
            ctx.push(it("string", &"y".repeat(i % 9)));
        }
        recs.push(json!({"sec": 1700000000i64 + (i as i64) * 86400 * 37, "nsec": (i as i64) * 1000003 % 1_000_000_000, "lvl": lvls[i % 6], "msg": msgs[i % msgs.len()], "ctx": ctx}));
    }
    // non-string keys
    for (i, v) in vals.iter().enumerate().take(24) {
        recs.push(json!({"sec": 1700000000i64, "nsec": 0, "lvl": lvls[i % 6], "msg": "badkey", "ctx": [v.clone(), it("string", "val"), it("string", "ok"), it("int", "1")]}));
    }
    // no context at all
    for (i, m) in msgs.iter().enumerate() {
        recs.push(json!({"sec": 1700000000i64, "nsec": 1, "lvl": lvls[i % 6], "msg": m, "ctx": []}));
    }
    // big context to exercise the padding cap (values longer than 40 characters)
    let mut ctx = Vec::new();
    for n in 0..8 {
        ctx.push(it("string", &format!("k{n}")));
        ctx.push(it("string", &"z".repeat(n * 8)));
    }
    recs.push(json!({"sec": 1700000000i64, "nsec": 2, "lvl": "info", "msg": "wide", "ctx": ctx}));
    recs
}

fn rust_format(spec: &[J]) -> Vec<serde_json::Map<String, J>> {
    let fmts: Vec<(&str, Arc<dyn Format>)> = vec![
        ("term_color", terminal_format(true)),
        ("term", terminal_format(false)),
        ("logfmt", logfmt_format()),
        ("json", json_format()),
        ("json_pretty", json_format_ex(true, true)),
        ("json_ordered", json_format_ordered_ex(false, true)),
        ("json_ordered_pretty", json_format_ordered_ex(true, false)),
    ];
    spec.iter()
        .map(|r| {
            let lvl = Lvl::from_string(r["lvl"].as_str().unwrap()).unwrap();
            let mut out = serde_json::Map::new();
            for (name, f) in &fmts {
                let ctx: Vec<Value> = r["ctx"].as_array().unwrap().iter().map(val).collect();
                let buf = Arc::new(Mutex::new(Vec::new()));
                let h = stream_handler(Buf(buf.clone()), f.clone());
                let mut rec = Record {
                    time: Time::from_unix(r["sec"].as_i64().unwrap(), r["nsec"].as_i64().unwrap() as u32),
                    lvl,
                    msg: r["msg"].as_str().unwrap().to_string(),
                    ctx,
                    call: Call::UNKNOWN,
                    key_names: RecordKeyNames { time: "t", msg: "msg", lvl: "lvl", ctx: "ctx" },
                };
                h.log(&mut rec).unwrap();
                out.insert(name.to_string(), J::String(String::from_utf8(buf.lock().unwrap().clone()).unwrap()));
            }
            out
        })
        .collect()
}

fn go_format(spec: &[J], tz: &str) -> Vec<J> {
    let mut child = Command::new(oracle())
        .env("TZ", tz)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot run the Go oracle {}: {e}", oracle()));
    child.stdin.take().unwrap().write_all(serde_json::to_string(spec).unwrap().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice::<J>(&out.stdout).unwrap().as_array().unwrap().clone()
}

#[test]
fn every_format_matches_go_in_several_time_zones() {
    if skip("every_format_matches_go_in_several_time_zones") {
        return;
    }
    let spec = spec();
    for tz in ["UTC", "America/New_York", "Asia/Kolkata", "Pacific/Chatham"] {
        std::env::set_var("TZ", tz);
        extern "C" {
            fn tzset();
        }
        // SAFETY: tzset has no preconditions; this test is the only one in the process.
        unsafe { tzset() };
        __reset_field_padding();
        let rust = rust_format(&spec);
        let go = go_format(&spec, tz);
        assert_eq!(rust.len(), go.len());
        let mut mismatches = 0;
        for (i, (r, g)) in rust.iter().zip(go.iter()).enumerate() {
            for (name, rv) in r {
                if g[name] != *rv {
                    mismatches += 1;
                    if mismatches <= 10 {
                        eprintln!("MISMATCH tz={tz} record {i} ({}) format {name}:\n rust: {rv:?}\n go:   {:?}\n spec: {}", spec[i]["msg"], g[name], spec[i]["ctx"]);
                    }
                }
            }
        }
        assert_eq!(mismatches, 0, "{mismatches} Rust/Go output differences in {tz}");
    }
}
