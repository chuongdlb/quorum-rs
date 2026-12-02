//! Port of `log/format.go`: TerminalFormat, LogfmtFormat, JSONFormat and the value
//! formatting they share.

use crate::printable::PRINTABLE;
use crate::value::Value;
use crate::{Lvl, Record, ERROR_KEY};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const TERM_MSG_JUST: usize = 40;
const TERM_CTX_MAX_PADDING: usize = 40;

/// Go `locationTrims`: stripped from the location for display. Rust call sites are mapped to
/// `quorum/<crate dir>/<file>.rs` (see [`crate::Call`]).
const LOCATION_TRIMS: &[&str] = &["quorum/"];

static LOCATION_ENABLED: AtomicU32 = AtomicU32::new(0);
static LOCATION_LENGTH: AtomicU32 = AtomicU32::new(0);

fn field_padding() -> &'static Mutex<HashMap<String, usize>> {
    static M: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resets the global field padding state (for differential tests that compare whole runs).
#[doc(hidden)]
pub fn __reset_field_padding() {
    field_padding().lock().unwrap().clear();
}

/// Go `PrintOrigins`: sets or unsets log location (file:line) printing for terminal format
/// output.
pub fn print_origins(print: bool) {
    LOCATION_ENABLED.store(print as u32, Ordering::SeqCst);
}

/// Go `Format`.
pub trait Format: Send + Sync {
    fn format(&self, r: &Record) -> Vec<u8>;
}

/// Go `FormatFunc`.
pub struct FormatFunc<F>(pub F);

impl<F: Fn(&Record) -> Vec<u8> + Send + Sync> Format for FormatFunc<F> {
    fn format(&self, r: &Record) -> Vec<u8> {
        (self.0)(r)
    }
}

/// Go `TerminalFormat`: records optimized for human readability on a terminal with
/// color-coded level output and terser human friendly timestamp.
pub fn terminal_format(usecolor: bool) -> Arc<dyn Format> {
    Arc::new(FormatFunc(move |r: &Record| {
        let mut color = 0;
        if usecolor {
            color = match r.lvl {
                Lvl::Crit => 35,
                Lvl::Error => 31,
                Lvl::Warn => 33,
                Lvl::Info => 32,
                Lvl::Debug => 36,
                Lvl::Trace => 34,
            };
        }
        let mut b = String::new();
        let lvl = r.lvl.aligned_string();
        let time = r.time.format_term();
        if LOCATION_ENABLED.load(Ordering::SeqCst) != 0 {
            // Log origin printing was requested, format the location path and line number
            let mut location = r.call.plus_v();
            for prefix in LOCATION_TRIMS {
                if let Some(rest) = location.strip_prefix(prefix) {
                    location = rest.to_string();
                }
            }
            // Maintain the maximum location length for fancyer alignment
            let mut align = LOCATION_LENGTH.load(Ordering::SeqCst) as usize;
            if align < location.len() {
                align = location.len();
                LOCATION_LENGTH.store(align as u32, Ordering::SeqCst);
            }
            let padding = " ".repeat(align - location.len());
            if color > 0 {
                b.push_str(&format!("\x1b[{color}m{lvl}\x1b[0m[{time}|{location}]{padding} {} ", r.msg));
            } else {
                b.push_str(&format!("{lvl}[{time}|{location}]{padding} {} ", r.msg));
            }
        } else if color > 0 {
            b.push_str(&format!("\x1b[{color}m{lvl}\x1b[0m[{time}] {} ", r.msg));
        } else {
            b.push_str(&format!("{lvl}[{time}] {} ", r.msg));
        }
        // try to justify the log output for short messages
        let length = r.msg.chars().count();
        if !r.ctx.is_empty() && length < TERM_MSG_JUST {
            b.push_str(&" ".repeat(TERM_MSG_JUST - length));
        }
        // print the keys logfmt style
        logfmt(&mut b, &r.ctx, color, true);
        b.into_bytes()
    }))
}

/// Go `LogfmtFormat`: records in logfmt format, an easy machine-parseable but human-readable
/// format for key/value pairs.
pub fn logfmt_format() -> Arc<dyn Format> {
    Arc::new(FormatFunc(|r: &Record| {
        let mut common = vec![
            Value::Str(r.key_names.time.to_string()),
            Value::Time(r.time),
            Value::Str(r.key_names.lvl.to_string()),
            Value::Lvl(r.lvl),
            Value::Str(r.key_names.msg.to_string()),
            Value::Str(r.msg.clone()),
        ];
        common.extend(r.ctx.iter().cloned());
        let mut buf = String::new();
        logfmt(&mut buf, &common, 0, false);
        buf.into_bytes()
    }))
}

fn logfmt(buf: &mut String, ctx: &[Value], color: u32, term: bool) {
    let mut i = 0;
    while i < ctx.len() {
        if i != 0 {
            buf.push(' ');
        }
        let (k, v) = match ctx[i].as_str() {
            Some(k) => (k.to_string(), format_logfmt_value(&ctx[i + 1], term)),
            // Go quirk: `k, v = errorKey, formatLogfmtValue(k, term)` formats the empty `k` left
            // by the failed type assertion, not the offending key.
            None => (ERROR_KEY.to_string(), format_logfmt_value(&Value::Str(String::new()), term)),
        };
        // XXX: we should probably check that all of your key bytes aren't invalid
        let mut padding = field_padding().lock().unwrap().get(&k).copied().unwrap_or(0);
        let length = v.chars().count();
        if padding < length && length <= TERM_CTX_MAX_PADDING {
            padding = length;
            field_padding().lock().unwrap().insert(k.clone(), padding);
        }
        if color > 0 {
            buf.push_str(&format!("\x1b[{color}m{k}\x1b[0m="));
        } else {
            buf.push_str(&k);
            buf.push('=');
        }
        buf.push_str(&v);
        if i + 2 < ctx.len() && padding > length {
            buf.push_str(&" ".repeat(padding - length));
        }
        i += 2;
    }
    buf.push('\n');
}

// ---------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------

enum Json {
    Str(String),
    /// A number already rendered; `Err` when Go's encoder would reject it (NaN, Inf).
    Num(Result<String, String>),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

fn json_string(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '<' || c == '>' || c == '&' => {
                let b = c as u32 as usize;
                out.push_str("\\u00");
                out.push(HEX[b >> 4] as char);
                out.push(HEX[b & 0xF] as char);
            }
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_write(out: &mut String, v: &Json, pretty: bool, depth: usize) -> Result<(), String> {
    let nl = |out: &mut String, d: usize| {
        if pretty {
            out.push('\n');
            out.push_str(&"    ".repeat(d));
        }
    };
    match v {
        Json::Str(s) => json_string(out, s),
        Json::Num(n) => out.push_str(n.as_ref().map_err(|e| e.clone())?),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                json_write(out, it, pretty, depth + 1)?;
            }
            nl(out, depth);
            out.push(']');
        }
        Json::Obj(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (i, (k, it)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                json_string(out, k);
                out.push(':');
                if pretty {
                    out.push(' ');
                }
                json_write(out, it, pretty, depth + 1)?;
            }
            nl(out, depth);
            out.push('}');
        }
    }
    Ok(())
}

fn json_marshal(v: &Json, pretty: bool) -> Result<String, String> {
    let mut s = String::new();
    json_write(&mut s, v, pretty, 0)?;
    Ok(s)
}

/// Go `encoding/json` float encoding.
fn json_float(v: f64, is32: bool) -> Result<String, String> {
    if v.is_nan() {
        return Err("json: unsupported value: NaN".into());
    }
    if v.is_infinite() {
        return Err(format!("json: unsupported value: {}", if v > 0.0 { "+Inf" } else { "-Inf" }));
    }
    let abs = v.abs();
    let use_e = abs != 0.0 && if is32 { (abs as f32) < 1e-6 || (abs as f32) >= 1e21 } else { abs < 1e-6 || abs >= 1e21 };
    if !use_e {
        return Ok(if is32 { format!("{}", v as f32) } else { format!("{v}") });
    }
    let s = if is32 { format!("{:e}", v as f32) } else { format!("{v:e}") };
    // Rust prints 1.5e-7 / 1e21; Go prints 1.5e-07 / 1e+21 and then trims e-0N to e-N.
    let (mant, exp) = s.split_once('e').unwrap();
    let (neg, digits) = match exp.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, exp),
    };
    if neg {
        Ok(format!("{mant}e-{digits}"))
    } else {
        Ok(format!("{mant}e+{digits:0>2}"))
    }
}

fn json_number(v: &Value) -> Option<Json> {
    Some(Json::Num(match v {
        Value::Small(i) | Value::Int(i) => Ok(i.to_string()),
        Value::Uint(u) => Ok(u.to_string()),
        Value::F32(f) => json_float(*f as f64, true),
        Value::F64(f) => json_float(*f, false),
        _ => return None,
    }))
}

/// Go `formatShared`'s string forms (time, error, Stringer).
fn shared_string(v: &Value) -> Option<String> {
    Some(match v {
        Value::Time(t) => t.format_logfmt(),
        Value::Error(s) | Value::Stringer(s) | Value::BigInt(s) => s.clone(),
        Value::Terminal { full, .. } => full.clone(),
        Value::Lvl(l) => l.to_string(),
        _ => return None,
    })
}

/// Go `fmt.Sprintf("%+v", v)` for the values that reach it.
fn plus_v(v: &Value) -> String {
    match v {
        Value::Nil => "<nil>".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Small(i) | Value::Int(i) => i.to_string(),
        Value::Uint(u) => u.to_string(),
        Value::F32(f) => go_float_v(*f as f64, true),
        Value::F64(f) => go_float_v(*f, false),
        Value::Str(s) | Value::Plain(s) => s.clone(),
        Value::List(items) => format!("[{}]", items.iter().map(plus_v).collect::<Vec<_>>().join(" ")),
        Value::Lazy(_) => "{Fn:0x0}".to_string(),
        other => shared_string(other).unwrap_or_default(),
    }
}

/// Go `%v` of a float (`strconv.FormatFloat(f, 'g', -1, bits)` with %v's exponent thresholds).
fn go_float_v(v: f64, is32: bool) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "+Inf".into() } else { "-Inf".into() };
    }
    let abs = v.abs();
    // %v uses %g with the shortest representation, switching to an exponent below 1e-4 or
    // at 1e21 and above.
    if abs != 0.0 && (abs < 1e-4 || abs >= 1e21) {
        let s = if is32 { format!("{:e}", v as f32) } else { format!("{v:e}") };
        let (mant, exp) = s.split_once('e').unwrap();
        let (neg, d) = match exp.strip_prefix('-') {
            Some(d) => (true, d),
            None => (false, exp),
        };
        format!("{mant}e{}{d:0>2}", if neg { '-' } else { '+' })
    } else if is32 {
        format!("{}", v as f32)
    } else {
        format!("{v}")
    }
}

fn json_value(v: &Value) -> Json {
    if let Some(n) = json_number(v) {
        return n;
    }
    if let Value::Str(s) = v {
        return Json::Str(s.clone());
    }
    if let Some(s) = shared_string(v) {
        return Json::Str(s);
    }
    Json::Str(plus_v(v))
}

fn key_name(v: &Value, props: &mut BTreeMap<String, Json>, suffix: &str) -> String {
    match v.as_str() {
        Some(k) => k.to_string(),
        None => {
            props.insert(ERROR_KEY.to_string(), Json::Str(format!("{}{suffix}", plus_v(v))));
            String::new()
        }
    }
}

fn json_result(props: Json, pretty: bool, line_separated: bool) -> Vec<u8> {
    match json_marshal(&props, pretty) {
        Ok(mut s) => {
            if line_separated {
                s.push('\n');
            }
            s.into_bytes()
        }
        Err(e) => {
            let mut m = BTreeMap::new();
            m.insert(ERROR_KEY.to_string(), Json::Str(e));
            json_marshal(&Json::Obj(m), pretty).unwrap_or_default().into_bytes()
        }
    }
}

/// Go `JSONFormat`: `JSONFormatEx(false, true)`.
pub fn json_format() -> Arc<dyn Format> {
    json_format_ex(false, true)
}

/// Go `JSONFormatEx`: records as JSON objects.
pub fn json_format_ex(pretty: bool, line_separated: bool) -> Arc<dyn Format> {
    Arc::new(FormatFunc(move |r: &Record| {
        let mut props = BTreeMap::new();
        props.insert(r.key_names.time.to_string(), Json::Str(r.time.format_rfc3339_nano()));
        props.insert(r.key_names.lvl.to_string(), Json::Str(r.lvl.to_string()));
        props.insert(r.key_names.msg.to_string(), Json::Str(r.msg.clone()));
        let mut i = 0;
        while i < r.ctx.len() {
            let k = key_name(&r.ctx[i], &mut props, " is not a string key");
            props.insert(k, json_value(&r.ctx[i + 1]));
            i += 2;
        }
        json_result(Json::Obj(props), pretty, line_separated)
    }))
}

/// Go `JSONFormatOrderedEx`: records as JSON objects whose context is an ordered array.
pub fn json_format_ordered_ex(pretty: bool, line_separated: bool) -> Arc<dyn Format> {
    Arc::new(FormatFunc(move |r: &Record| {
        let mut props = BTreeMap::new();
        props.insert(r.key_names.time.to_string(), Json::Str(r.time.format_rfc3339_nano()));
        props.insert(r.key_names.lvl.to_string(), Json::Str(r.lvl.to_string()));
        props.insert(r.key_names.msg.to_string(), Json::Str(r.msg.clone()));
        let mut ctx = Vec::with_capacity(r.ctx.len());
        let mut i = 0;
        while i < r.ctx.len() {
            let k = key_name(&r.ctx[i], &mut props, " is not a string key,");
            ctx.push(Json::Str(k));
            ctx.push(Json::Str(format_logfmt_value(&r.ctx[i + 1], true)));
            i += 2;
        }
        props.insert(r.key_names.ctx.to_string(), Json::Arr(ctx));
        json_result(Json::Obj(props), pretty, line_separated)
    }))
}

// ---------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------

/// Go `formatLogfmtValue`.
pub fn format_logfmt_value(value: &Value, term: bool) -> String {
    match value {
        Value::Nil => return "nil".to_string(),
        Value::Time(t) => return t.format_logfmt(),
        Value::BigInt(s) => return format_logfmt_big_int(s),
        Value::Terminal { short, .. } if term => return escape_string(short),
        _ => {}
    }
    match value {
        Value::Bool(b) => b.to_string(),
        Value::F32(f) => format_float3(*f as f64),
        Value::F64(f) => format_float3(*f),
        Value::Small(i) => i.to_string(),
        Value::Int(i) => format_logfmt_int64(*i),
        Value::Uint(u) => format_logfmt_uint64(*u),
        Value::Str(s) => escape_string(s),
        other => escape_string(&plus_v(other)),
    }
}

/// `strconv.FormatFloat(v, 'f', 3, 64)`.
fn format_float3(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf" } else { "-Inf" }.to_string()
    } else {
        format!("{v:.3}")
    }
}

/// Go `FormatLogfmtInt64`: n with thousand separators.
pub fn format_logfmt_int64(n: i64) -> String {
    if n < 0 {
        format_uint(n.unsigned_abs(), true)
    } else {
        format_uint(n as u64, false)
    }
}

/// Go `FormatLogfmtUint64`.
pub fn format_logfmt_uint64(n: u64) -> String {
    format_uint(n, false)
}

fn format_uint(n: u64, neg: bool) -> String {
    // Small numbers are fine as is
    if n < 100000 {
        return if neg { format!("-{n}") } else { n.to_string() };
    }
    group3(&n.to_string(), neg)
}

fn group3(digits: &str, neg: bool) -> String {
    let b = digits.as_bytes();
    let mut out = String::with_capacity(b.len() + b.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    for (i, c) in b.iter().enumerate() {
        if i > 0 && (b.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*c as char);
    }
    out
}

/// Go `formatLogfmtBigInt` for the decimal text of the integer.
pub fn format_logfmt_big_int(text: &str) -> String {
    if let Ok(u) = text.parse::<u64>() {
        return format_logfmt_uint64(u);
    }
    if let Ok(i) = text.parse::<i64>() {
        return format_logfmt_int64(i);
    }
    match text.strip_prefix('-') {
        Some(d) => group3(d, true),
        None => group3(text, false),
    }
}

fn is_print(r: char) -> bool {
    let c = r as u32;
    if c < 0x80 {
        return (0x20..0x7F).contains(&c);
    }
    PRINTABLE.binary_search_by(|&(lo, hi)| if c < lo { std::cmp::Ordering::Greater } else if c > hi { std::cmp::Ordering::Less } else { std::cmp::Ordering::Equal }).is_ok()
}

/// Go `strconv.Quote`.
pub fn quote(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for r in s.chars() {
        if r == '"' || r == '\\' {
            out.push('\\');
            out.push(r);
        } else if is_print(r) {
            out.push(r);
        } else {
            match r {
                '\u{7}' => out.push_str("\\a"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{b}' => out.push_str("\\v"),
                _ => {
                    let c = r as u32;
                    if c < 0x20 || c == 0x7f {
                        out.push_str("\\x");
                        out.push(HEX[(c >> 4) as usize] as char);
                        out.push(HEX[(c & 0xF) as usize] as char);
                    } else if c < 0x10000 {
                        out.push_str("\\u");
                        for shift in [12, 8, 4, 0] {
                            out.push(HEX[((c >> shift) & 0xF) as usize] as char);
                        }
                    } else {
                        out.push_str("\\U");
                        for shift in [28, 24, 20, 16, 12, 8, 4, 0] {
                            out.push(HEX[((c >> shift) & 0xF) as usize] as char);
                        }
                    }
                }
            }
        }
    }
    out.push('"');
    out
}

/// Go `escapeString`: checks if the provided string needs escaping/quoting, and calls
/// `strconv.Quote` if needed.
pub fn escape_string(s: &str) -> String {
    let needs = s.chars().any(|r| r <= '"' || r > '~' || r == '=');
    if needs {
        quote(s)
    } else {
        s.to_string()
    }
}

/// Go `time.Duration.String()` for a nanosecond count.
pub fn go_duration_string(d: i64) -> String {
    fn frac(mut v: u64, prec: u32) -> (String, u64) {
        let mut s = String::new();
        let mut print = false;
        for _ in 0..prec {
            let digit = v % 10;
            print = print || digit != 0;
            if print {
                s.insert(0, (b'0' + digit as u8) as char);
            }
            v /= 10;
        }
        if print {
            s.insert(0, '.');
        }
        (s, v)
    }
    let neg = d < 0;
    let mut u = d.unsigned_abs();
    let mut out;
    if u < 1_000_000_000 {
        if u == 0 {
            return "0s".to_string();
        }
        let (prec, unit) = if u < 1_000 {
            (0, "ns")
        } else if u < 1_000_000 {
            (3, "µs")
        } else {
            (6, "ms")
        };
        let (f, rest) = frac(u, prec);
        out = format!("{rest}{f}{unit}");
    } else {
        let (f, rest) = frac(u, 9);
        u = rest;
        out = format!("{}{f}s", u % 60);
        u /= 60;
        if u > 0 {
            out = format!("{}m{out}", u % 60);
            u /= 60;
            if u > 0 {
                out = format!("{u}h{out}");
            }
        }
    }
    if neg {
        out.insert(0, '-');
    }
    out
}
