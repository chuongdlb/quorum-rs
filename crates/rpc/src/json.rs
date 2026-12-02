//! Port of `rpc/json.go`: the JSON-RPC message type, the Go-compatible JSON helpers it
//! depends on, and the positional-argument parser.

use crate::error::{Error, JsonError, DEFAULT_ERROR_CODE};
use serde_json::Value;
use std::any::Any;

pub const VSN: &str = "2.0";
pub const SERVICE_METHOD_SEPARATOR: &str = "_";
pub const SUBSCRIBE_METHOD_SUFFIX: &str = "_subscribe";
pub const UNSUBSCRIBE_METHOD_SUFFIX: &str = "_unsubscribe";
pub const NOTIFICATION_METHOD_SUFFIX: &str = "_subscription";

// ---------------------------------------------------------------------------------------
// Walking validated JSON text
// ---------------------------------------------------------------------------------------

pub(crate) fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

/// Offset just past the value starting at `i` (which must be the first byte of a value in
/// syntactically valid JSON).
pub(crate) fn value_end(b: &[u8], i: usize) -> usize {
    if i >= b.len() {
        return b.len();
    }
    match b[i] {
        b'"' => string_end(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut p = i;
            while p < b.len() {
                match b[p] {
                    b'"' => {
                        p = string_end(b, p);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return p + 1;
                        }
                    }
                    _ => {}
                }
                p += 1;
            }
            b.len()
        }
        _ => {
            let mut p = i;
            while p < b.len() && !matches!(b[p], b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
                p += 1;
            }
            p
        }
    }
}

fn string_end(b: &[u8], i: usize) -> usize {
    let mut p = i + 1;
    while p < b.len() {
        match b[p] {
            b'\\' => p += 2,
            b'"' => return p + 1,
            _ => p += 1,
        }
    }
    b.len()
}

/// Splits the members of a JSON object: (raw key text including quotes, raw value text).
pub(crate) fn object_members(b: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = skip_ws(b, 0);
    if i >= b.len() || b[i] != b'{' {
        return out;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        if i >= b.len() || b[i] == b'}' {
            break;
        }
        let ke = value_end(b, i);
        let key = &b[i..ke];
        i = skip_ws(b, ke);
        if i < b.len() && b[i] == b':' {
            i += 1;
        }
        i = skip_ws(b, i);
        let ve = value_end(b, i);
        out.push((key, &b[i..ve]));
        i = skip_ws(b, ve);
        if i < b.len() && b[i] == b',' {
            i += 1;
        }
    }
    out
}

/// Splits the elements of a JSON array.
pub(crate) fn array_elements(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = skip_ws(b, 0);
    if i >= b.len() || b[i] != b'[' {
        return out;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        if i >= b.len() || b[i] == b']' {
            break;
        }
        let ve = value_end(b, i);
        out.push(&b[i..ve]);
        i = skip_ws(b, ve);
        if i < b.len() && b[i] == b',' {
            i += 1;
        }
    }
    out
}

/// Decodes a JSON string literal (with quotes) like Go's `unquote`: invalid UTF-8 and lone
/// surrogates become U+FFFD.
pub(crate) fn unquote(raw: &[u8]) -> String {
    if raw.len() < 2 {
        return String::new();
    }
    let s = &raw[1..raw.len() - 1];
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    let push_rune = |out: &mut Vec<u8>, r: u32| {
        let ch = char::from_u32(r).unwrap_or('\u{fffd}');
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    };
    while i < s.len() {
        let c = s[i];
        if c != b'\\' {
            out.push(c);
            i += 1;
            continue;
        }
        i += 1;
        if i >= s.len() {
            break;
        }
        match s[i] {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'/' => out.push(b'/'),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                // `i` is at the 'u'; four hex digits follow.
                let hex4 = |p: usize| -> Option<u32> {
                    if p + 4 <= s.len() {
                        std::str::from_utf8(&s[p..p + 4]).ok().and_then(|h| u32::from_str_radix(h, 16).ok())
                    } else {
                        None
                    }
                };
                let r = hex4(i + 1).unwrap_or(0xfffd);
                i += 4; // now at the last hex digit
                if (0xd800..0xdc00).contains(&r) {
                    // high surrogate: combine with a following \uXXXX low surrogate
                    let mut combined = None;
                    if i + 2 < s.len() && s[i + 1] == b'\\' && s[i + 2] == b'u' {
                        if let Some(r2) = hex4(i + 3) {
                            if (0xdc00..0xe000).contains(&r2) {
                                combined = Some(0x10000 + ((r - 0xd800) << 10) + (r2 - 0xdc00));
                            }
                        }
                    }
                    match combined {
                        Some(full) => {
                            push_rune(&mut out, full);
                            i += 6;
                        }
                        None => push_rune(&mut out, 0xfffd),
                    }
                } else if (0xdc00..0xe000).contains(&r) {
                    push_rune(&mut out, 0xfffd);
                } else {
                    push_rune(&mut out, r);
                }
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------------------
// Go-compatible output
// ---------------------------------------------------------------------------------------

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Appends `s` as a JSON string literal exactly like Go 1.20 `encoding/json` with
/// `escapeHTML` set (the default of `json.Marshal` and `json.Encoder`).
pub fn write_go_string(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 || c == '<' || c == '>' || c == '&' => {
                let b = c as u8;
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]]);
            }
            '\u{2028}' => out.extend_from_slice(b"\\u2028"),
            '\u{2029}' => out.extend_from_slice(b"\\u2029"),
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// Go `compact(dst, src, escape=true)` for an already valid JSON value: strips whitespace
/// outside strings and escapes `<`, `>`, `&`, U+2028 and U+2029 inside them.
pub fn go_compact(out: &mut Vec<u8>, src: &[u8]) {
    let mut in_str = false;
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if in_str {
            match c {
                b'\\' => {
                    out.push(c);
                    if i + 1 < src.len() {
                        out.push(src[i + 1]);
                    }
                    i += 2;
                    continue;
                }
                b'"' => {
                    in_str = false;
                    out.push(c);
                }
                b'<' | b'>' | b'&' => {
                    out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(c >> 4) as usize], HEX[(c & 0xf) as usize]]);
                }
                0xe2 if i + 2 < src.len() && src[i + 1] == 0x80 && (src[i + 2] & !1) == 0xa8 => {
                    out.extend_from_slice(b"\\u202");
                    out.push(HEX[(src[i + 2] & 0xf) as usize]);
                    i += 3;
                    continue;
                }
                _ => out.push(c),
            }
        } else {
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => {}
                b'"' => {
                    in_str = true;
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        i += 1;
    }
}

/// Converts the output of `serde_json` into what Go's `json.Marshal` produces for the same
/// document: HTML escaping, U+2028/9 escaping and the Go 1.20 spelling of `\b` and `\f`.
/// (Map key order and struct field order are the caller's types' concern.)
pub fn normalize_serde_output(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut in_str = false;
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if !in_str {
            if c == b'"' {
                in_str = true;
            }
            out.push(c);
            i += 1;
            continue;
        }
        match c {
            b'\\' => {
                match src.get(i + 1) {
                    Some(b'b') => out.extend_from_slice(b"\\u0008"),
                    Some(b'f') => out.extend_from_slice(b"\\u000c"),
                    Some(&n) => {
                        out.push(b'\\');
                        out.push(n);
                    }
                    None => out.push(b'\\'),
                }
                i += 2;
                continue;
            }
            b'"' => {
                in_str = false;
                out.push(c);
            }
            b'<' | b'>' | b'&' => {
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(c >> 4) as usize], HEX[(c & 0xf) as usize]]);
            }
            0xe2 if i + 2 < src.len() && src[i + 1] == 0x80 && (src[i + 2] & !1) == 0xa8 => {
                out.extend_from_slice(b"\\u202");
                out.push(HEX[(src[i + 2] & 0xf) as usize]);
                i += 3;
                continue;
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// `json.Marshal` for any serde value, with Go's escaping. Errors are the serde error text.
pub fn go_marshal<T: serde::Serialize + ?Sized>(v: &T) -> Result<Vec<u8>, String> {
    serde_json::to_vec(v).map(|b| normalize_serde_output(&b)).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------
// The message type
// ---------------------------------------------------------------------------------------

/// Go `jsonrpcMessage`: a JSON-RPC request, notification, successful response or error
/// response. `id`, `params` and `result` keep the raw JSON text (`None` = absent; the
/// literal `null` is `Some(b"null")`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    pub version: String,
    pub id: Option<Vec<u8>>,
    pub method: String,
    pub params: Option<Vec<u8>>,
    pub error: Option<JsonError>,
    pub result: Option<Vec<u8>>,
}

impl Message {
    pub fn is_notification(&self) -> bool {
        self.id.is_none() && !self.method.is_empty()
    }

    pub fn is_call(&self) -> bool {
        self.has_valid_id() && !self.method.is_empty()
    }

    pub fn is_response(&self) -> bool {
        self.has_valid_id() && self.method.is_empty() && self.params.is_none() && (self.result.is_some() || self.error.is_some())
    }

    pub fn has_valid_id(&self) -> bool {
        match &self.id {
            Some(id) => !id.is_empty() && id[0] != b'{' && id[0] != b'[',
            None => false,
        }
    }

    pub fn is_subscribe(&self) -> bool {
        self.method.ends_with(SUBSCRIBE_METHOD_SUFFIX)
    }

    pub fn is_unsubscribe(&self) -> bool {
        self.method.ends_with(UNSUBSCRIBE_METHOD_SUFFIX)
    }

    /// Go `namespace`: the part of the method before the first `_`.
    pub fn namespace(&self) -> &str {
        self.method.split(SERVICE_METHOD_SEPARATOR).next().unwrap_or("")
    }

    /// Go `errorResponse`.
    pub fn error_response(&self, err: &Error) -> Message {
        let mut resp = error_message(err);
        resp.id = self.id.clone();
        resp
    }

    /// Go `response`, given the already marshaled result.
    pub fn response(&self, result: Vec<u8>) -> Message {
        Message { version: VSN.to_string(), id: self.id.clone(), result: Some(result), ..Default::default() }
    }

    /// Go `json.Marshal(msg)` (without the encoder's trailing newline).
    pub fn to_json(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.result.as_ref().map_or(0, |r| r.len()));
        self.write_json(&mut out);
        out
    }

    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.push(b'{');
        let mut first = true;
        let mut sep = |out: &mut Vec<u8>| {
            if !first {
                out.push(b',');
            }
            first = false;
        };
        if !self.version.is_empty() {
            sep(out);
            out.extend_from_slice(b"\"jsonrpc\":");
            write_go_string(out, &self.version);
        }
        if let Some(id) = self.id.as_ref().filter(|v| !v.is_empty()) {
            sep(out);
            out.extend_from_slice(b"\"id\":");
            go_compact(out, id);
        }
        if !self.method.is_empty() {
            sep(out);
            out.extend_from_slice(b"\"method\":");
            write_go_string(out, &self.method);
        }
        if let Some(p) = self.params.as_ref().filter(|v| !v.is_empty()) {
            sep(out);
            out.extend_from_slice(b"\"params\":");
            go_compact(out, p);
        }
        if let Some(e) = &self.error {
            sep(out);
            out.extend_from_slice(b"\"error\":");
            write_json_error(out, e);
        }
        if let Some(r) = self.result.as_ref().filter(|v| !v.is_empty()) {
            sep(out);
            out.extend_from_slice(b"\"result\":");
            go_compact(out, r);
        }
        out.push(b'}');
    }
}

fn write_json_error(out: &mut Vec<u8>, e: &JsonError) {
    out.extend_from_slice(b"{\"code\":");
    out.extend_from_slice(e.code.to_string().as_bytes());
    out.extend_from_slice(b",\"message\":");
    write_go_string(out, &e.message);
    if let Some(d) = e.data.as_ref().filter(|d| !d.is_null()) {
        out.extend_from_slice(b",\"data\":");
        if let Ok(b) = go_marshal(d) {
            out.extend_from_slice(&b);
        } else {
            out.extend_from_slice(b"null");
        }
    }
    out.push(b'}');
}

/// A batch of messages as a JSON array.
pub fn write_batch(msgs: &[Message]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'[');
    for (i, m) in msgs.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        m.write_json(&mut out);
    }
    out.push(b']');
    out
}

/// Go `errorMessage`: an error response with a `null` ID.
pub fn error_message(err: &Error) -> Message {
    Message {
        version: VSN.to_string(),
        id: Some(b"null".to_vec()),
        error: Some(JsonError {
            code: err.error_code().unwrap_or(DEFAULT_ERROR_CODE),
            message: err.to_string(),
            data: err.error_data().cloned(),
        }),
        ..Default::default()
    }
}

/// Go `securityErrorMessage`: an error message carrying the ID of the request (and no data).
pub fn security_error_message(for_msg: &Message, err: &Error) -> Message {
    Message {
        version: VSN.to_string(),
        id: for_msg.id.clone(),
        error: Some(JsonError { code: err.error_code().unwrap_or(DEFAULT_ERROR_CODE), message: err.to_string(), data: None }),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------

/// Go's case-insensitive match of an object key against a struct field name.
fn key_matches(key: &str, name: &str) -> bool {
    if key == name {
        return true;
    }
    let folded: String = key
        .chars()
        .map(|c| match c {
            '\u{17f}' => 's',
            '\u{212a}' => 'k',
            c => c.to_ascii_lowercase(),
        })
        .collect();
    folded == name
}

fn decode_error_object(raw: &[u8]) -> Option<JsonError> {
    if raw.first() != Some(&b'{') {
        return None;
    }
    let mut e = JsonError { code: 0, message: String::new(), data: None };
    for (k, v) in object_members(raw) {
        let key = unquote(k);
        if key_matches(&key, "code") {
            if let Ok(s) = std::str::from_utf8(v) {
                if let Ok(n) = s.parse::<i64>() {
                    if let Ok(n) = i32::try_from(n) {
                        e.code = n;
                    } else if std::mem::size_of::<isize>() == 8 {
                        e.code = n as i32;
                    }
                }
            }
        } else if key_matches(&key, "message") {
            if v.first() == Some(&b'"') {
                e.message = unquote(v);
            }
        } else if key_matches(&key, "data") {
            e.data = serde_json::from_slice::<Value>(v).ok().filter(|d| !d.is_null());
        }
    }
    Some(e)
}

/// Decodes one message object into a `Message` following Go `json.Unmarshal` into
/// `jsonrpcMessage`: case-insensitive keys, last duplicate wins, a field with a wrong type
/// is skipped without affecting the others.
fn decode_message(raw: &[u8]) -> Message {
    let mut msg = Message::default();
    if skip_ws(raw, 0) >= raw.len() || raw[skip_ws(raw, 0)] != b'{' {
        return msg;
    }
    for (k, v) in object_members(raw) {
        let key = unquote(k);
        if key_matches(&key, "jsonrpc") {
            if v.first() == Some(&b'"') {
                msg.version = unquote(v);
            }
        } else if key_matches(&key, "id") {
            msg.id = Some(v.to_vec());
        } else if key_matches(&key, "method") {
            if v.first() == Some(&b'"') {
                msg.method = unquote(v);
            }
        } else if key_matches(&key, "params") {
            msg.params = Some(v.to_vec());
        } else if key_matches(&key, "error") {
            if v == b"null" {
                msg.error = None;
            } else if let Some(e) = decode_error_object(v) {
                msg.error = Some(e);
            }
        } else if key_matches(&key, "result") {
            msg.result = Some(v.to_vec());
        }
    }
    msg
}

/// Go `isBatch`.
pub fn is_batch(raw: &[u8]) -> bool {
    for &c in raw {
        if c == 0x20 || c == 0x09 || c == 0x0a || c == 0x0d {
            continue;
        }
        return c == b'[';
    }
    false
}

/// Go `parseMessage`: `raw` must already be a syntactically valid JSON value.
pub fn parse_message(raw: &[u8]) -> (Vec<Message>, bool) {
    if !is_batch(raw) {
        return (vec![decode_message(raw)], false);
    }
    let msgs = array_elements(raw).into_iter().map(decode_message).collect();
    (msgs, true)
}

/// Decodes a single response object the way the HTTP client does
/// (`json.NewDecoder(body).Decode(&jsonrpcMessage)`): the first JSON value of `body`.
pub fn decode_single_message(body: &[u8]) -> Result<Message, Error> {
    let raw = first_value(body)?;
    let i = skip_ws(raw, 0);
    match raw.get(i) {
        Some(b'{') => Ok(decode_message(raw)),
        Some(b'n') | None => Ok(Message::default()),
        Some(c) => Err(Error::Other(format!(
            "json: cannot unmarshal {} into Go value of type rpc.jsonrpcMessage",
            kind_name(*c)
        ))),
    }
}

/// Decodes a response array (`[]jsonrpcMessage`).
pub fn decode_message_array(body: &[u8]) -> Result<Vec<Message>, Error> {
    let raw = first_value(body)?;
    let i = skip_ws(raw, 0);
    match raw.get(i) {
        Some(b'[') => Ok(array_elements(raw).into_iter().map(decode_message).collect()),
        Some(b'n') => Ok(Vec::new()),
        Some(c) => Err(Error::Other(format!(
            "json: cannot unmarshal {} into Go value of type []rpc.jsonrpcMessage",
            kind_name(*c)
        ))),
        None => Err(Error::Eof),
    }
}

pub(crate) fn kind_name(first: u8) -> &'static str {
    match first {
        b'"' => "string",
        b't' | b'f' => "bool",
        b'[' => "array",
        b'{' => "object",
        _ => "number",
    }
}

/// The first complete JSON value of `body` (what `json.Decoder.Decode` would consume), or
/// the decoder's error.
pub fn first_value(body: &[u8]) -> Result<&[u8], Error> {
    use crate::scanner::{finish_at_eof, scan_value, Scan, Scanner};
    let mut sc = Scanner::new();
    match scan_value(&mut sc, body, 0) {
        Scan::Done(end) => Ok(&body[..end]),
        Scan::Err(m) => Err(Error::Syntax(m)),
        Scan::More => {
            let non_space = body.iter().any(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'));
            match finish_at_eof(&mut sc, non_space) {
                Ok(true) => Ok(body),
                Ok(false) => Err(Error::Eof),
                Err(()) => Err(Error::UnexpectedEof),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Positional arguments
// ---------------------------------------------------------------------------------------

/// One declared parameter of a callback.
pub struct ArgSpec {
    /// Decodes one JSON value into the parameter's type; the error is Go's decode error text.
    pub decode: fn(&[u8]) -> Result<Box<dyn Any + Send>, String>,
    /// For pointer-like (`Option<T>`) parameters, which may be omitted at the end: the value
    /// substituted for an omitted argument (Go `reflect.Zero`). `None` for required ones.
    pub missing: Option<fn() -> Box<dyn Any + Send>>,
}

impl ArgSpec {
    pub fn is_optional(&self) -> bool {
        self.missing.is_some()
    }
}

/// Go `parsePositionalArguments`. The error text is that of the Go error (the caller wraps
/// it into an invalid-params error).
pub fn parse_positional_arguments(raw: Option<&[u8]>, specs: &[ArgSpec]) -> Result<Vec<Box<dyn Any + Send>>, String> {
    let mut args: Vec<Box<dyn Any + Send>> = Vec::with_capacity(specs.len());
    let raw = raw.unwrap_or(&[]);
    let i = skip_ws(raw, 0);
    match raw.get(i) {
        // "params" is optional and may be empty. Also allow "params":null even though it's
        // not in the spec because our own client used to send it.
        None => {}
        Some(b'n') => {}
        Some(b'[') => {
            for (n, elem) in array_elements(raw).into_iter().enumerate() {
                if n >= specs.len() {
                    return Err(format!("too many arguments, want at most {}", specs.len()));
                }
                match (specs[n].decode)(elem) {
                    Ok(v) => args.push(v),
                    Err(e) => return Err(format!("invalid argument {}: {}", n, e)),
                }
            }
        }
        Some(_) => return Err("non-array args".to_string()),
    }
    // Set any missing args to nil.
    for (n, spec) in specs.iter().enumerate().skip(args.len()) {
        match spec.missing {
            Some(missing) => args.push(missing()),
            None => return Err(format!("missing value for required argument {}", n)),
        }
    }
    Ok(args)
}

/// Go `parseSubscriptionName`.
pub fn parse_subscription_name(raw: Option<&[u8]>) -> Result<String, String> {
    let raw = raw.unwrap_or(&[]);
    let i = skip_ws(raw, 0);
    if raw.get(i) != Some(&b'[') {
        return Err("non-array args".to_string());
    }
    let j = skip_ws(raw, i + 1);
    match raw.get(j) {
        Some(b'"') => Ok(unquote(&raw[j..value_end(raw, j)])),
        _ => Err("expected subscription name as first argument".to_string()),
    }
}

/// Formats a float like Go's `encoding/json` (`floatEncoder`): shortest round-trip digits,
/// decimal notation unless the magnitude is below 1e-6 or at least 1e21, and `e-9` instead of
/// `e-09`. `None` for NaN and infinities (Go: "json: unsupported value").
pub fn go_float(f: f64, bits32: bool) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    let abs = f.abs();
    let sci = if bits32 {
        let a = abs as f32;
        a != 0.0 && (a < 1e-6 || a >= 1e21)
    } else {
        abs != 0.0 && (abs < 1e-6 || abs >= 1e21)
    };
    // Shortest digits that round-trip, as "d.ddde<exp>".
    let repr = if bits32 { format!("{:e}", abs as f32) } else { format!("{:e}", abs) };
    let (mant, exp) = repr.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let mut out = String::new();
    if f.is_sign_negative() {
        out.push('-');
    }
    if sci {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp < 0 {
            out.push('-');
            out.push_str(&(-exp).to_string());
        } else {
            out.push('+');
            out.push_str(&format!("{:02}", exp));
        }
    } else if exp >= 0 {
        let e = exp as usize;
        if digits.len() <= e + 1 {
            out.push_str(&digits);
            out.extend(std::iter::repeat('0').take(e + 1 - digits.len()));
        } else {
            out.push_str(&digits[..e + 1]);
            out.push('.');
            out.push_str(&digits[e + 1..]);
        }
    } else {
        out.push_str("0.");
        out.extend(std::iter::repeat('0').take((-exp - 1) as usize));
        out.push_str(&digits);
    }
    Some(out)
}

/// Go `json.RawMessage` as a service result: Marshal compacts it (and validates it).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct GoRawMessage(pub Vec<u8>);

impl serde::Serialize for GoRawMessage {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        if self.0.is_empty() {
            return ser.serialize_unit();
        }
        serde_json::from_slice::<serde::de::IgnoredAny>(&self.0)
            .map_err(|e| serde::ser::Error::custom(format!("json: error calling MarshalJSON for type json.RawMessage: {e}")))?;
        let mut out = Vec::new();
        go_compact(&mut out, &self.0);
        let text = String::from_utf8(out).map_err(serde::ser::Error::custom)?;
        serde_json::value::RawValue::from_string(text).map_err(serde::ser::Error::custom)?.serialize(ser)
    }
}

/// A float that serializes exactly like Go's `float64` does in `encoding/json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoFloat64(pub f64);

impl serde::Serialize for GoFloat64 {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let text = go_float(self.0, false)
            .ok_or_else(|| serde::ser::Error::custom(format!("json: unsupported value: {}", self.0)))?;
        serde_json::value::RawValue::from_string(text).map_err(serde::ser::Error::custom)?.serialize(ser)
    }
}

/// A float that serializes exactly like Go's `float32` does in `encoding/json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoFloat32(pub f32);

impl serde::Serialize for GoFloat32 {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let text = go_float(self.0 as f64, true)
            .ok_or_else(|| serde::ser::Error::custom(format!("json: unsupported value: {}", self.0)))?;
        serde_json::value::RawValue::from_string(text).map_err(serde::ser::Error::custom)?.serialize(ser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_float_formatting() {
        let f = |v: f64| go_float(v, false).unwrap();
        assert_eq!(f(1.0), "1");
        assert_eq!(f(1.5), "1.5");
        assert_eq!(f(0.0), "0");
        assert_eq!(f(-0.0), "-0");
        assert_eq!(f(100.0), "100");
        assert_eq!(f(123456789.125), "123456789.125");
        assert_eq!(f(1e20), "100000000000000000000");
        assert_eq!(f(1e21), "1e+21");
        assert_eq!(f(1.2345e25), "1.2345e+25");
        assert_eq!(f(0.000001), "0.000001");
        assert_eq!(f(0.0000001), "1e-7");
        assert_eq!(f(1.5e-9), "1.5e-9");
        assert_eq!(f(1.5e-10), "1.5e-10");
        assert_eq!(f(-2.5e-7), "-2.5e-7");
        assert_eq!(f(0.1), "0.1");
        assert_eq!(f(1.0 / 3.0), "0.3333333333333333");
        assert_eq!(f(f64::MAX), "1.7976931348623157e+308");
        assert_eq!(f(5e-324), "5e-324");
        assert_eq!(go_float(0.1f32 as f64, true).unwrap(), "0.1");
        assert_eq!(go_float(1e21f32 as f64, true).unwrap(), "1e+21");
        assert!(go_float(f64::NAN, false).is_none());
        assert!(go_float(f64::INFINITY, false).is_none());
        assert_eq!(serde_json::to_string(&GoFloat64(1.0)).unwrap(), "1");
    }

    #[test]
    fn parse_message_fields() {
        let (m, batch) = parse_message(br#"{"jsonrpc":"2.0","id": 1 ,"method":"a_b","params":[1, 2]}"#);
        assert!(!batch);
        let m = &m[0];
        assert_eq!(m.version, "2.0");
        assert_eq!(m.id.as_deref(), Some(&b"1"[..]));
        assert_eq!(m.method, "a_b");
        assert_eq!(m.params.as_deref(), Some(&b"[1, 2]"[..]));
        assert!(m.is_call());
        // case-insensitive keys, duplicate keys, wrong typed fields
        let (m, _) = parse_message(br#"{"ID":1,"METHOD":5,"Params":null,"id":2}"#);
        assert_eq!(m[0].id.as_deref(), Some(&b"2"[..]));
        assert_eq!(m[0].method, "");
        assert_eq!(m[0].params.as_deref(), Some(&b"null"[..]));
        // null id is a call with id null
        let (m, _) = parse_message(br#"{"id":null,"method":"x"}"#);
        assert!(m[0].is_call());
        assert!(!m[0].is_notification());
        // result null is a response
        let (m, _) = parse_message(br#"{"id":1,"result":null}"#);
        assert!(m[0].is_response());
        // non-objects are zero messages
        let (m, batch) = parse_message(b"[1, null, {\"id\":1}]");
        assert!(batch);
        assert_eq!(m.len(), 3);
        assert_eq!(m[0], Message::default());
        assert_eq!(m[2].id.as_deref(), Some(&b"1"[..]));
    }

    #[test]
    fn message_output_shape() {
        let m = Message { version: VSN.into(), id: Some(b"1".to_vec()), result: Some(b"{\"a\":1}".to_vec()), ..Default::default() };
        assert_eq!(String::from_utf8(m.to_json()).unwrap(), r#"{"jsonrpc":"2.0","id":1,"result":{"a":1}}"#);
        let e = error_message(&Error::method_not_found("x_y"));
        assert_eq!(
            String::from_utf8(e.to_json()).unwrap(),
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32601,"message":"the method x_y does not exist/is not available"}}"#
        );
        let e = error_message(&Error::with_data(444, "testError", Value::String("testError data".into())));
        assert_eq!(
            String::from_utf8(e.to_json()).unwrap(),
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":444,"message":"testError","data":"testError data"}}"#
        );
        // html escaping of generated strings and raw ids
        let e = error_message(&Error::Other("a<b>&c\u{8}\u{2028}".into()));
        assert_eq!(
            String::from_utf8(e.to_json()).unwrap(),
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"a\u003cb\u003e\u0026c\u0008\u2028"}}"#
        );
        let m = Message { id: Some(b"\"a<b \\\" c\"".to_vec()), ..Default::default() };
        // raw messages are compacted with HTML escaping, like json.RawMessage in Go
        assert_eq!(String::from_utf8(m.to_json()).unwrap(), r#"{"id":"a\u003cb \" c"}"#);
    }

    #[test]
    fn normalize_serde() {
        let v = serde_json::json!({"a": "x<y>&z\u{8}\u{c}\u{2029}\u{1f}é"});
        let out = go_marshal(&v).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "{\"a\":\"x\\u003cy\\u003e\\u0026z\\u0008\\u000c\\u2029\\u001fé\"}");
    }

    fn int_spec() -> ArgSpec {
        ArgSpec {
            decode: |raw| {
                std::str::from_utf8(raw)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|v| Box::new(v) as Box<dyn Any + Send>)
                    .ok_or_else(|| "bad int".to_string())
            },
            missing: None,
        }
    }

    fn opt_spec() -> ArgSpec {
        ArgSpec { decode: |_| Ok(Box::new(Some(1i64))), missing: Some(|| Box::new(None::<i64>)) }
    }

    #[test]
    fn positional_arguments() {
        let specs = [int_spec(), opt_spec()];
        assert_eq!(parse_positional_arguments(Some(b"[1]"), &specs).unwrap().len(), 2);
        assert_eq!(parse_positional_arguments(Some(b"[]"), &specs).unwrap_err(), "missing value for required argument 0");
        assert_eq!(parse_positional_arguments(None, &specs).unwrap_err(), "missing value for required argument 0");
        assert_eq!(parse_positional_arguments(Some(b"null"), &specs).unwrap_err(), "missing value for required argument 0");
        assert_eq!(parse_positional_arguments(Some(b"{\"a\":1}"), &specs).unwrap_err(), "non-array args");
        assert_eq!(parse_positional_arguments(Some(b"[1,2,3]"), &specs).unwrap_err(), "too many arguments, want at most 2");
        assert_eq!(parse_positional_arguments(Some(b"[\"x\"]"), &specs).unwrap_err(), "invalid argument 0: bad int");
    }

    #[test]
    fn subscription_name() {
        assert_eq!(parse_subscription_name(Some(b"[\"newHeads\", 1]")).unwrap(), "newHeads");
        assert_eq!(parse_subscription_name(Some(b"[1]")).unwrap_err(), "expected subscription name as first argument");
        assert_eq!(parse_subscription_name(Some(b"[]")).unwrap_err(), "expected subscription name as first argument");
        assert_eq!(parse_subscription_name(Some(b"{}")).unwrap_err(), "non-array args");
        assert_eq!(parse_subscription_name(None).unwrap_err(), "non-array args");
    }

    #[test]
    fn unquote_escapes() {
        assert_eq!(unquote(r#""a\né😀\ud800x""#.as_bytes()), "a\né😀\u{fffd}x");
    }
}
