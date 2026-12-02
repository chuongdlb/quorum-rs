//! A validator reproducing the syntax-error texts of Go's `encoding/json` scanner
//! (`checkValid`), so that malformed JSON inputs are rejected with Go's messages.

/// Go `quoteChar`: `'x'` for a rune, with `'\''` and `'"'` special-cased.
fn quote_char(c: char) -> String {
    if c == '\'' {
        return "'\\''".to_string();
    }
    if c == '"' {
        return "'\"'".to_string();
    }
    let s = quorum_common::math::go_quote(&c.to_string());
    format!("'{}'", &s[1..s.len() - 1])
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

fn ctx_err(c: Option<char>, context: &str) -> String {
    match c {
        None => "unexpected end of JSON input".to_string(),
        Some(c) => format!("invalid character {} {}", quote_char(c), context),
    }
}

impl<'a> P<'a> {
    fn peek_char(&self) -> Option<char> {
        std::str::from_utf8(&self.b[self.i..]).ok().and_then(|s| s.chars().next()).or_else(|| {
            // invalid utf8: Go's scanner works on bytes; report the byte as a rune
            self.b.get(self.i).map(|b| *b as char)
        })
    }
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn value(&mut self) -> Result<(), String> {
        self.ws();
        match self.b.get(self.i) {
            None => Err("unexpected end of JSON input".into()),
            Some(b'{') => {
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.ws();
                    if self.b.get(self.i) != Some(&b'"') {
                        return Err(ctx_err(self.peek_char(), "looking for beginning of object key string"));
                    }
                    self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return Err(ctx_err(self.peek_char(), "after object key"));
                    }
                    self.i += 1;
                    self.value()?;
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err(ctx_err(self.peek_char(), "after object key:value pair")),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.value()?;
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err(ctx_err(self.peek_char(), "after array element")),
                    }
                }
            }
            Some(b'"') => self.string(),
            Some(b't') => self.literal("true"),
            Some(b'f') => self.literal("false"),
            Some(b'n') => self.literal("null"),
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            _ => Err(ctx_err(self.peek_char(), "looking for beginning of value")),
        }
    }
    fn literal(&mut self, lit: &str) -> Result<(), String> {
        for (k, want) in lit.bytes().enumerate() {
            if k == 0 {
                self.i += 1;
                continue;
            }
            match self.b.get(self.i) {
                Some(&c) if c == want => self.i += 1,
                None => return Err("unexpected end of JSON input".into()),
                _ => {
                    return Err(ctx_err(self.peek_char(), &format!("in literal {} (expecting {})", lit, quote_char(want as char))));
                }
            }
        }
        Ok(())
    }
    fn string(&mut self) -> Result<(), String> {
        self.i += 1; // opening quote
        loop {
            match self.b.get(self.i) {
                None => return Err("unexpected end of JSON input".into()),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(());
                }
                Some(b'\\') => {
                    self.i += 1;
                    match self.b.get(self.i) {
                        None => return Err("unexpected end of JSON input".into()),
                        Some(b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"') => self.i += 1,
                        Some(b'u') => {
                            self.i += 1;
                            for _ in 0..4 {
                                match self.b.get(self.i) {
                                    None => return Err("unexpected end of JSON input".into()),
                                    Some(c) if c.is_ascii_hexdigit() => self.i += 1,
                                    _ => return Err(ctx_err(self.peek_char(), "in \\u hexadecimal character escape")),
                                }
                            }
                        }
                        _ => return Err(ctx_err(self.peek_char(), "in string escape code")),
                    }
                }
                Some(c) if *c < 0x20 => return Err(ctx_err(Some(*c as char), "in string literal")),
                Some(_) => self.i += 1,
            }
        }
    }
    fn number(&mut self) -> Result<(), String> {
        if self.b[self.i] == b'-' {
            self.i += 1;
            match self.b.get(self.i) {
                Some(b'0'..=b'9') => {}
                None => return Err("unexpected end of JSON input".into()),
                _ => return Err(ctx_err(self.peek_char(), "in numeric literal")),
            }
        }
        if self.b[self.i] == b'0' {
            self.i += 1;
        } else {
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            match self.b.get(self.i) {
                Some(b'0'..=b'9') => {}
                None => return Err("unexpected end of JSON input".into()),
                _ => return Err(ctx_err(self.peek_char(), "after decimal point in numeric literal")),
            }
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            match self.b.get(self.i) {
                Some(b'0'..=b'9') => {}
                None => return Err("unexpected end of JSON input".into()),
                _ => return Err(ctx_err(self.peek_char(), "in exponent of numeric literal")),
            }
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        Ok(())
    }
}

/// Go `json.Valid`-with-error: `Ok` if `data` is one valid JSON document, else the text of
/// the `*json.SyntaxError` Go's `Unmarshal` would return.
pub fn check_valid(data: &[u8]) -> Result<(), String> {
    let mut p = P { b: data, i: 0 };
    p.value()?;
    p.ws();
    if p.i < data.len() {
        return Err(ctx_err(p.peek_char(), "after top-level value"));
    }
    Ok(())
}

/// Go `json.Unmarshal`'s syntax pre-check followed by a serde_json parse.
pub fn parse_value(data: &[u8]) -> Result<serde_json::Value, String> {
    check_valid(data)?;
    serde_json::from_slice(data).map_err(|e| e.to_string())
}

/// Go `json.NewDecoder(r).Decode(&v)`: decodes the first JSON value of the stream (trailing
/// data is left unread); truncated input is `unexpected EOF`. An empty stream is `EOF`.
pub fn decode_first(data: &[u8]) -> Result<serde_json::Value, String> {
    let mut p = P { b: data, i: 0 };
    p.ws();
    if p.i >= data.len() {
        return Err("EOF".to_string());
    }
    let start = p.i;
    p.value().map_err(|e| if e == "unexpected end of JSON input" { "unexpected EOF".to_string() } else { e })?;
    serde_json::from_slice(&data[start..p.i]).map_err(|e| e.to_string())
}
