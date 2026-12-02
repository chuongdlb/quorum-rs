//! Helpers reproducing Go `encoding/json` behaviour that the PTM wire formats depend on.

use serde_json::{Map, Value};

/// Go's `encoding/json` string encoding (with `SetEscapeHTML(true)`, the default).
pub fn go_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `[]string` marshalling: `null` for a nil (here: empty) slice.
pub fn go_string_slice(items: &[String], nil_when_empty: bool) -> String {
    if items.is_empty() && nil_when_empty {
        return "null".into();
    }
    format!("[{}]", items.iter().map(|s| go_string(s)).collect::<Vec<_>>().join(","))
}

/// `[]byte` marshalling: a base64 (standard, padded) string, `null` for nil.
pub fn go_bytes(b: &[u8]) -> String {
    format!("\"{}\"", quorum_common::base64::encode_std(b))
}

/// Go's case-insensitive struct field lookup.
pub fn get_field<'a>(obj: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    if let Some(v) = obj.get(name) {
        return Some(v);
    }
    obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// Parses the first JSON value of `data` like `json.NewDecoder(r).Decode`, returning Go's
/// error text for malformed input.
pub fn decode_first(data: &[u8]) -> Result<Value, String> {
    // leading whitespace is skipped; an empty input is io.EOF
    let start = data.iter().position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
    let start = match start {
        Some(s) => s,
        None => return Err("EOF".into()),
    };
    let mut de = serde_json::Deserializer::from_slice(&data[start..]).into_iter::<Value>();
    match de.next() {
        Some(Ok(v)) => Ok(v),
        Some(Err(e)) => {
            // classify like Go: truncated input is "unexpected EOF"
            if e.is_eof() {
                return Err("unexpected EOF".into());
            }
            match quorum_rpc::scanner::check_valid(&data[start..]) {
                Err(go_err) => Err(go_err),
                Ok(()) => Err(e.to_string()),
            }
        }
        None => Err("EOF".into()),
    }
}

/// `json.Marshal` of `common.DecryptRequest` / the tessera `decryptPayloadRequest` (identical
/// field names and order). Empty slices are Go nil slices (`null`).
pub fn decrypt_request_json(p: &quorum_common::DecryptRequest) -> String {
    let b = |v: &[u8]| if v.is_empty() { "null".to_string() } else { go_bytes(v) };
    format!(
        "{{\"senderKey\":{},\"cipherText\":{},\"cipherTextNonce\":{},\"recipientBoxes\":{},\"recipientNonce\":{},\"recipientKeys\":{}}}",
        b(&p.sender_key),
        b(&p.cipher_text),
        b(&p.cipher_text_nonce),
        go_string_slice(&p.recipient_boxes, true),
        b(&p.recipient_nonce),
        go_string_slice(&p.recipient_keys, true),
    )
}
