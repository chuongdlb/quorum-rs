//! The parts of Go's `encoding/json` the permission package depends on, with Go's observable
//! behaviour (rule 10: files operators wrote for the Go node are accepted and rejected exactly as
//! Go does; files written here are read back by Go).
//!
//! * [`parse`]: the JSON grammar of Go's scanner (`checkValid`), keeping the order of the object
//!   members and the raw text of numbers and strings. Invalid UTF-8 inside a string is replaced by
//!   U+FFFD as Go's decoder does, lone surrogates in `\u` escapes too.
//! * [`fold_eq`]: the case folding Go uses to match object keys to struct fields.
//! * [`marshal_strings`]: `json.Marshal` of a `[]string` (the permissioned-nodes.json writer),
//!   with Go 1.20's HTML-safe escaping.

/// A parsed JSON value.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// the text of the number token
    Num(String),
    /// (decoded value, the raw text between the quotes)
    Str(String, String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

/// Go's `maxNestingDepth`.
const MAX_DEPTH: usize = 10000;

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

/// `json.Unmarshal`'s syntax check followed by the parse of the value.
pub fn parse(b: &[u8]) -> Result<J, String> {
    let mut p = P { b, i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i < p.b.len() {
        return Err(format!("invalid character {:?} after top-level value", p.b[p.i] as char));
    }
    Ok(v)
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn lit(&mut self, s: &str, v: J) -> Result<J, String> {
        if self.b[self.i..].starts_with(s.as_bytes()) {
            self.i += s.len();
            Ok(v)
        } else {
            Err(format!("invalid character in literal {s}"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<J, String> {
        match self.peek() {
            None => Err("unexpected end of JSON input".into()),
            Some(b'n') => self.lit("null", J::Null),
            Some(b't') => self.lit("true", J::Bool(true)),
            Some(b'f') => self.lit("false", J::Bool(false)),
            Some(b'"') => {
                let (s, raw) = self.string()?;
                Ok(J::Str(s, raw))
            }
            Some(b'[') => {
                if depth + 1 > MAX_DEPTH {
                    return Err("exceeded max depth".into());
                }
                self.i += 1;
                let mut items = vec![];
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(J::Arr(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(J::Arr(items));
                        }
                        _ => return Err("invalid character after array element".into()),
                    }
                }
            }
            Some(b'{') => {
                if depth + 1 > MAX_DEPTH {
                    return Err("exceeded max depth".into());
                }
                self.i += 1;
                let mut members = vec![];
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(J::Obj(members));
                }
                loop {
                    self.ws();
                    if self.peek() != Some(b'"') {
                        return Err("invalid character looking for beginning of object key string".into());
                    }
                    let (k, _) = self.string()?;
                    self.ws();
                    if self.peek() != Some(b':') {
                        return Err("invalid character after object key".into());
                    }
                    self.i += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    members.push((k, v));
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(J::Obj(members));
                        }
                        _ => return Err("invalid character after object key:value pair".into()),
                    }
                }
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!("invalid character {:?} looking for beginning of value", c as char)),
        }
    }

    fn number(&mut self) -> Result<J, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(c) if c.is_ascii_digit() => {
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            _ => return Err("invalid character in numeric literal".into()),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return Err("invalid character after decimal point in numeric literal".into());
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return Err("invalid character in exponent of numeric literal".into());
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        Ok(J::Num(String::from_utf8_lossy(&self.b[start..self.i]).into_owned()))
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let s = self.b.get(at..at + 4)?;
        let mut v = 0u32;
        for c in s {
            v = v * 16 + (*c as char).to_digit(16)?;
        }
        Some(v)
    }

    /// A string token: (decoded, raw text between the quotes).
    fn string(&mut self) -> Result<(String, String), String> {
        self.i += 1; // the opening quote
        let start = self.i;
        let mut out: Vec<u8> = vec![];
        loop {
            let c = match self.peek() {
                None => return Err("unexpected end of JSON input".into()),
                Some(c) => c,
            };
            match c {
                b'"' => {
                    let raw = String::from_utf8_lossy(&self.b[start..self.i]).into_owned();
                    self.i += 1;
                    return Ok((go_lossy(&out), raw));
                }
                b'\\' => {
                    self.i += 1;
                    let e = self.peek().ok_or_else(|| "unexpected end of JSON input".to_string())?;
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let r = self.hex4(self.i).ok_or_else(|| "invalid character in \\u hexadecimal character escape".to_string())?;
                            self.i += 4;
                            let ch = if (0xD800..0xDC00).contains(&r) {
                                // a surrogate pair, if the next escape completes it
                                if self.b.get(self.i) == Some(&b'\\') && self.b.get(self.i + 1) == Some(&b'u') {
                                    match self.hex4(self.i + 2) {
                                        Some(r2) if (0xDC00..0xE000).contains(&r2) => {
                                            self.i += 6;
                                            char::from_u32(0x10000 + ((r - 0xD800) << 10) + (r2 - 0xDC00)).unwrap_or('\u{FFFD}')
                                        }
                                        _ => '\u{FFFD}',
                                    }
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                char::from_u32(r).unwrap_or('\u{FFFD}')
                            };
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err("invalid character in string escape code".into()),
                    }
                }
                c if c < 0x20 => return Err("invalid character in string literal".into()),
                _ => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }
}

/// Go's `unquote` replaces every byte that does not start a valid UTF-8 sequence with U+FFFD, one
/// replacement per byte (`String::from_utf8_lossy` replaces a whole truncated sequence by one).
fn go_lossy(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    let mut rest = b;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                out.push_str(s);
                return out;
            }
            Err(e) => {
                let (ok, bad) = rest.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(ok).unwrap());
                out.push('\u{FFFD}');
                rest = &bad[1..];
            }
        }
    }
}

/// Go's key matching (`foldFunc`): `field` is the (ASCII) name of the struct field, `key` the JSON
/// object key. ASCII letters ignore case, and two non ASCII runes fold into ASCII letters:
/// U+017F (long s) matches `s` and U+212A (Kelvin sign) matches `k`.
pub fn fold_eq(field: &str, key: &str) -> bool {
    let f = |c: char| match c {
        '\u{017F}' => 's',
        '\u{212A}' => 'k',
        c => c.to_ascii_lowercase(),
    };
    field.chars().map(|c| c.to_ascii_lowercase()).eq(key.chars().map(f))
}

/// The string of `json.Marshal` (Go 1.20, `escapeHTML` on): `"`, `\`, `\n`, `\r`, `\t` short
/// escapes, other control characters, `<`, `>`, `&`, U+2028 and U+2029 as `\u00XX`/`\u202X`.
pub fn marshal_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '<' || c == '>' || c == '&' => out.push_str(&format!("\\u{:04x}", c as u32)),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `json.Marshal([]string)`: `null` for a nil slice, `[]` for an empty one.
pub fn marshal_strings(list: &Option<Vec<String>>) -> String {
    match list {
        None => "null".to_string(),
        Some(l) => format!("[{}]", l.iter().map(|s| marshal_string(s)).collect::<Vec<_>>().join(",")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_go() {
        assert!(parse(b"{\"a\":1,\"b\":[true,null,\"x\"]}").is_ok());
        assert!(parse(b"").is_err());
        assert!(parse(b"{").is_err());
        assert!(parse(b"{\"a\":01}").is_err());
        assert!(parse(b"[1,]").is_err());
        assert!(parse(b"{} x").is_err());
        assert!(parse(b" \t\r\n{}\n").is_ok());
        assert!(parse(b"\"a\nb\"").is_err());
        assert!(parse(b"1e999").is_ok());
        // invalid UTF-8 inside a string is replaced, not rejected
        match parse(b"\"a\xffb\"").unwrap() {
            J::Str(s, _) => assert_eq!(s, "a\u{FFFD}b"),
            _ => panic!(),
        }
        // lone surrogate
        match parse(b"\"\\ud800x\"").unwrap() {
            J::Str(s, _) => assert_eq!(s, "\u{FFFD}x"),
            _ => panic!(),
        }
    }

    #[test]
    fn folds_like_go() {
        assert!(fold_eq("permissionModel", "PERMISSIONMODEL"));
        assert!(fold_eq("subOrgDepth", "suborgdepth"));
        assert!(!fold_eq("subOrgDepth", "subOrgDepths"));
        assert!(fold_eq("subOrgDepth", "ſubOrgDepth"));
        assert!(fold_eq("nwAdminOrg", "nwAdminOrg"));
        assert!(fold_eq("roleMgrAddress", "roleMgrAddreſs"));
        assert!(fold_eq("kk", "Kk"));
        assert!(!fold_eq("subOrgDepth", "subOrgDépth"));
    }

    #[test]
    fn marshals_like_go() {
        assert_eq!(marshal_string("a&b<c>\"\\\n\u{1}\u{2028}é"), "\"a\\u0026b\\u003cc\\u003e\\\"\\\\\\n\\u0001\\u2028é\"");
        assert_eq!(marshal_strings(&None), "null");
        assert_eq!(marshal_strings(&Some(vec![])), "[]");
    }
}
