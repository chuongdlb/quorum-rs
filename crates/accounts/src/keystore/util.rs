//! Small helpers shared by the keystore modules: UUIDs, Go-style time formatting, JSON
//! decoding with Go's error texts and lexical path cleaning.

use crate::Error;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// A random (version 4) UUID, like `uuid.NewRandom`.
pub fn new_uuid() -> [u8; 16] {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system randomness unavailable");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    b
}

/// Go `uuid.UUID.String`.
pub fn uuid_string(b: &[u8; 16]) -> String {
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Go `uuid.Parse` (standard, `{braced}`, `urn:uuid:` and 32-digit forms).
pub fn uuid_parse(s: &str) -> Result<[u8; 16], Error> {
    let invalid = |n: usize| Error::Other(format!("invalid UUID length: {}", n));
    let body: &str = match s.len() {
        36 => s,
        45 => {
            if !s.to_ascii_lowercase().starts_with("urn:uuid:") {
                return Err(Error::Other(format!("invalid urn prefix: {:?}", &s[..9])));
            }
            &s[9..]
        }
        38 => &s[1..s.len() - 1],
        32 => "",
        n => return Err(invalid(n)),
    };
    let mut out = [0u8; 16];
    if s.len() == 32 {
        let b = s.as_bytes();
        for (i, o) in out.iter_mut().enumerate() {
            *o = xtob(b[2 * i], b[2 * i + 1]).ok_or_else(|| Error::other("invalid UUID format"))?;
        }
        return Ok(out);
    }
    let b = body.as_bytes();
    if b.len() != 36 || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return Err(Error::Other(format!("invalid UUID format")));
    }
    let idx = [0usize, 2, 4, 6, 9, 11, 14, 16, 19, 21, 24, 26, 28, 30, 32, 34];
    for (i, &x) in idx.iter().enumerate() {
        out[i] = xtob(b[x], b[x + 1]).ok_or_else(|| Error::other("invalid UUID format"))?;
    }
    Ok(out)
}

fn xtob(a: u8, b: u8) -> Option<u8> {
    let h = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    Some(h(a)? << 4 | h(b)?)
}

/// Go `toISO8601` for a UTC time: `2016-03-22T12-57-55.920751759Z`.
pub fn to_iso8601(secs: i64, nanos: u32) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}T{:02}-{:02}-{:02}.{:09}Z", y, m, d, rem / 3600, rem % 3600 / 60, rem % 60, nanos)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Go `keyFileName`: `UTC--<timestamp>--<hex address>`.
pub fn key_file_name(addr: &quorum_common::Address) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("UTC--{}--{}", to_iso8601(now.as_secs() as i64, now.subsec_nanos()), hex::encode(addr.0))
}

/// Go `filepath.Clean` (lexical).
pub fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    if !p.has_root() {
                        out.push("..");
                    }
                } else if out.as_os_str().is_empty() && !p.has_root() {
                    // popped the only element: nothing left
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Go `filepath.Abs`.
pub fn abs_path(p: &str) -> String {
    let path = Path::new(p);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    clean_path(&full).to_string_lossy().into_owned()
}

/// Go `filepath.Join`.
pub fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        return clean_path(Path::new(name)).to_string_lossy().into_owned();
    }
    clean_path(&Path::new(dir).join(name)).to_string_lossy().into_owned()
}

/// Name of a JSON value's kind in Go's `UnmarshalTypeError` ("string", "number", ...).
pub fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Go json field lookup: exact name first, then case-insensitive.
pub fn get_field<'a>(obj: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    if let Some(v) = obj.get(name) {
        return Some(v);
    }
    obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// Parses `data` like `json.Unmarshal` into a generic value, with Go's syntax error text.
pub fn go_json_parse(data: &[u8]) -> Result<Value, Error> {
    quorum_rpc::scanner::check_valid(data).map_err(Error::Other)?;
    serde_json::from_slice(data).map_err(|e| Error::Other(e.to_string()))
}

/// `json: cannot unmarshal <kind> into Go struct field <path> of type <ty>`.
pub fn unmarshal_type_error(v: &Value, path: &str, ty: &str) -> Error {
    Error::Other(format!("json: cannot unmarshal {} into Go struct field {} of type {}", json_kind(v), path, ty))
}

/// Go `hex.DecodeString` error texts.
pub fn go_hex_decode(s: &str) -> Result<Vec<u8>, Error> {
    let b = s.as_bytes();
    let hv = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let a = hv(b[i]).ok_or_else(|| invalid_byte(b[i]))?;
        let c = hv(b[i + 1]).ok_or_else(|| invalid_byte(b[i + 1]))?;
        out.push(a << 4 | c);
        i += 2;
    }
    if b.len() % 2 == 1 {
        if hv(b[b.len() - 1]).is_none() {
            return Err(invalid_byte(b[b.len() - 1]));
        }
        return Err(Error::other("encoding/hex: odd length hex string"));
    }
    Ok(out)
}

fn invalid_byte(c: u8) -> Error {
    // Go `%#U`: `U+0067 'g'`; the character is only shown when printable.
    let printable = (0x20..0x7f).contains(&c) || (0xa1..=0xff).contains(&c) && c != 0xad;
    if printable {
        Error::Other(format!("encoding/hex: invalid byte: U+{:04X} '{}'", c, c as char))
    } else {
        Error::Other(format!("encoding/hex: invalid byte: U+{:04X}", c))
    }
}

/// Go `strconv.Atoi` with its error text.
pub fn go_atoi(s: &str) -> Result<i64, String> {
    let syntax = || format!("strconv.Atoi: parsing {:?}: invalid syntax", s);
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(syntax());
    }
    s.parse::<i64>().map_err(|_| format!("strconv.Atoi: parsing {:?}: value out of range", s))
}
