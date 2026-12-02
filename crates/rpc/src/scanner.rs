//! Port of the state machine of Go `encoding/json/scanner.go` (Go 1.20).
//!
//! The JSON-RPC layer needs exactly Go's framing of back-to-back values and Go's syntax error
//! texts (`invalid character '\'' looking for beginning of value`), so the scanner is a
//! literal port and not a wrapper around `serde_json`.

/// Go `maxNestingDepth`.
const MAX_NESTING_DEPTH: usize = 10000;

/// Scanner results (Go `scanContinue`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Continue,
    BeginLiteral,
    BeginObject,
    ObjectKey,
    ObjectValue,
    EndObject,
    BeginArray,
    ArrayValue,
    EndArray,
    SkipSpace,
    End,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parse {
    ObjectKey,
    ObjectValue,
    ArrayValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    BeginValue,
    BeginValueOrEmpty,
    BeginStringOrEmpty,
    BeginString,
    EndValue,
    EndTop,
    InString,
    InStringEsc,
    InStringEscU,
    InStringEscU1,
    InStringEscU12,
    InStringEscU123,
    Neg,
    State1,
    State0,
    Dot,
    Dot0,
    E,
    ESign,
    E0,
    T,
    Tr,
    Tru,
    F,
    Fa,
    Fal,
    Fals,
    N,
    Nu,
    Nul,
    Error,
}

/// Go `scanner`.
#[derive(Clone, Debug)]
pub struct Scanner {
    step: State,
    end_top: bool,
    parse_state: Vec<Parse>,
    err: Option<String>,
}

impl Default for Scanner {
    fn default() -> Self {
        Scanner::new()
    }
}

fn is_space(c: u8) -> bool {
    c == b' ' || c == b'\t' || c == b'\r' || c == b'\n'
}

/// Go `quoteChar`: formats the offending byte of a syntax error.
pub fn quote_char(c: u8) -> String {
    if c == b'\'' {
        return "'\\''".to_string();
    }
    if c == b'"' {
        return "'\"'".to_string();
    }
    // strconv.Quote(string(c)) with the outer quotes removed; `string(c)` converts the byte
    // value to the rune of the same value.
    let r = c as u32;
    let inner = match r {
        0x07 => "\\a".to_string(),
        0x08 => "\\b".to_string(),
        0x0c => "\\f".to_string(),
        0x0a => "\\n".to_string(),
        0x0d => "\\r".to_string(),
        0x09 => "\\t".to_string(),
        0x0b => "\\v".to_string(),
        0x5c => "\\\\".to_string(),
        0x00..=0x1f | 0x7f => format!("\\x{:02x}", r),
        0x20..=0x7e => (c as char).to_string(),
        // Latin-1 supplement: printable except U+0080..=U+00A0 and U+00AD.
        0x80..=0xa0 | 0xad => format!("\\u{:04x}", r),
        _ => char::from_u32(r).map(|ch| ch.to_string()).unwrap_or_default(),
    };
    format!("'{}'", inner)
}

impl Scanner {
    /// A scanner in the state Go's `reset` leaves it in.
    pub fn new() -> Scanner {
        Scanner { step: State::BeginValue, end_top: false, parse_state: Vec::new(), err: None }
    }

    /// Go `scanner.reset`.
    pub fn reset(&mut self) {
        self.step = State::BeginValue;
        self.parse_state.clear();
        self.err = None;
        self.end_top = false;
    }

    /// The syntax error message after an `Op::Error`.
    pub fn err(&self) -> Option<&str> {
        self.err.as_deref()
    }

    /// Go `scanner.eof`.
    pub fn eof(&mut self) -> Op {
        if self.err.is_some() {
            return Op::Error;
        }
        if self.end_top {
            return Op::End;
        }
        self.step(b' ');
        if self.end_top {
            return Op::End;
        }
        if self.err.is_none() {
            self.err = Some("unexpected end of JSON input".to_string());
        }
        Op::Error
    }

    /// Calls `stateEndValue` with the byte `c` (used by the decoder to terminate objects and
    /// arrays without waiting for a following byte).
    pub fn end_value(&mut self, c: u8) -> Op {
        self.state_end_value(c)
    }

    fn error(&mut self, c: u8, context: &str) -> Op {
        self.step = State::Error;
        self.err = Some(format!("invalid character {} {}", quote_char(c), context));
        Op::Error
    }

    fn push_parse_state(&mut self, c: u8, new: Parse, success: Op) -> Op {
        self.parse_state.push(new);
        if self.parse_state.len() <= MAX_NESTING_DEPTH {
            return success;
        }
        self.error(c, "exceeded max depth")
    }

    fn pop_parse_state(&mut self) {
        self.parse_state.pop();
        if self.parse_state.is_empty() {
            self.step = State::EndTop;
            self.end_top = true;
        } else {
            self.step = State::EndValue;
        }
    }

    /// Feeds one byte (Go `s.step(s, c)`).
    pub fn step(&mut self, c: u8) -> Op {
        match self.step {
            State::BeginValue => self.state_begin_value(c),
            State::BeginValueOrEmpty => {
                if is_space(c) {
                    return Op::SkipSpace;
                }
                if c == b']' {
                    return self.state_end_value(c);
                }
                self.state_begin_value(c)
            }
            State::BeginStringOrEmpty => {
                if is_space(c) {
                    return Op::SkipSpace;
                }
                if c == b'}' {
                    let n = self.parse_state.len();
                    self.parse_state[n - 1] = Parse::ObjectValue;
                    return self.state_end_value(c);
                }
                self.state_begin_string(c)
            }
            State::BeginString => self.state_begin_string(c),
            State::EndValue => self.state_end_value(c),
            State::EndTop => self.state_end_top(c),
            State::InString => {
                if c == b'"' {
                    self.step = State::EndValue;
                    return Op::Continue;
                }
                if c == b'\\' {
                    self.step = State::InStringEsc;
                    return Op::Continue;
                }
                if c < 0x20 {
                    return self.error(c, "in string literal");
                }
                Op::Continue
            }
            State::InStringEsc => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => {
                    self.step = State::InString;
                    Op::Continue
                }
                b'u' => {
                    self.step = State::InStringEscU;
                    Op::Continue
                }
                _ => self.error(c, "in string escape code"),
            },
            State::InStringEscU => self.hex(c, State::InStringEscU1),
            State::InStringEscU1 => self.hex(c, State::InStringEscU12),
            State::InStringEscU12 => self.hex(c, State::InStringEscU123),
            State::InStringEscU123 => self.hex(c, State::InString),
            State::Neg => {
                if c == b'0' {
                    self.step = State::State0;
                    return Op::Continue;
                }
                if (b'1'..=b'9').contains(&c) {
                    self.step = State::State1;
                    return Op::Continue;
                }
                self.error(c, "in numeric literal")
            }
            State::State1 => {
                if c.is_ascii_digit() {
                    self.step = State::State1;
                    return Op::Continue;
                }
                self.state0(c)
            }
            State::State0 => self.state0(c),
            State::Dot => {
                if c.is_ascii_digit() {
                    self.step = State::Dot0;
                    return Op::Continue;
                }
                self.error(c, "after decimal point in numeric literal")
            }
            State::Dot0 => {
                if c.is_ascii_digit() {
                    return Op::Continue;
                }
                if c == b'e' || c == b'E' {
                    self.step = State::E;
                    return Op::Continue;
                }
                self.state_end_value(c)
            }
            State::E => {
                if c == b'+' || c == b'-' {
                    self.step = State::ESign;
                    return Op::Continue;
                }
                self.state_esign(c)
            }
            State::ESign => self.state_esign(c),
            State::E0 => {
                if c.is_ascii_digit() {
                    return Op::Continue;
                }
                self.state_end_value(c)
            }
            State::T => self.lit(c, b'r', State::Tr, "in literal true (expecting 'r')"),
            State::Tr => self.lit(c, b'u', State::Tru, "in literal true (expecting 'u')"),
            State::Tru => self.lit(c, b'e', State::EndValue, "in literal true (expecting 'e')"),
            State::F => self.lit(c, b'a', State::Fa, "in literal false (expecting 'a')"),
            State::Fa => self.lit(c, b'l', State::Fal, "in literal false (expecting 'l')"),
            State::Fal => self.lit(c, b's', State::Fals, "in literal false (expecting 's')"),
            State::Fals => self.lit(c, b'e', State::EndValue, "in literal false (expecting 'e')"),
            State::N => self.lit(c, b'u', State::Nu, "in literal null (expecting 'u')"),
            State::Nu => self.lit(c, b'l', State::Nul, "in literal null (expecting 'l')"),
            State::Nul => self.lit(c, b'l', State::EndValue, "in literal null (expecting 'l')"),
            State::Error => Op::Error,
        }
    }

    fn hex(&mut self, c: u8, next: State) -> Op {
        if c.is_ascii_hexdigit() {
            self.step = next;
            return Op::Continue;
        }
        self.error(c, "in \\u hexadecimal character escape")
    }

    fn lit(&mut self, c: u8, want: u8, next: State, ctx: &str) -> Op {
        if c == want {
            self.step = next;
            return Op::Continue;
        }
        self.error(c, ctx)
    }

    fn state_esign(&mut self, c: u8) -> Op {
        if c.is_ascii_digit() {
            self.step = State::E0;
            return Op::Continue;
        }
        self.error(c, "in exponent of numeric literal")
    }

    fn state0(&mut self, c: u8) -> Op {
        if c == b'.' {
            self.step = State::Dot;
            return Op::Continue;
        }
        if c == b'e' || c == b'E' {
            self.step = State::E;
            return Op::Continue;
        }
        self.state_end_value(c)
    }

    fn state_begin_value(&mut self, c: u8) -> Op {
        if is_space(c) {
            return Op::SkipSpace;
        }
        match c {
            b'{' => {
                self.step = State::BeginStringOrEmpty;
                return self.push_parse_state(c, Parse::ObjectKey, Op::BeginObject);
            }
            b'[' => {
                self.step = State::BeginValueOrEmpty;
                return self.push_parse_state(c, Parse::ArrayValue, Op::BeginArray);
            }
            b'"' => {
                self.step = State::InString;
                return Op::BeginLiteral;
            }
            b'-' => {
                self.step = State::Neg;
                return Op::BeginLiteral;
            }
            b'0' => {
                self.step = State::State0;
                return Op::BeginLiteral;
            }
            b't' => {
                self.step = State::T;
                return Op::BeginLiteral;
            }
            b'f' => {
                self.step = State::F;
                return Op::BeginLiteral;
            }
            b'n' => {
                self.step = State::N;
                return Op::BeginLiteral;
            }
            _ => {}
        }
        if (b'1'..=b'9').contains(&c) {
            self.step = State::State1;
            return Op::BeginLiteral;
        }
        self.error(c, "looking for beginning of value")
    }

    fn state_begin_string(&mut self, c: u8) -> Op {
        if is_space(c) {
            return Op::SkipSpace;
        }
        if c == b'"' {
            self.step = State::InString;
            return Op::BeginLiteral;
        }
        self.error(c, "looking for beginning of object key string")
    }

    fn state_end_value(&mut self, c: u8) -> Op {
        let n = self.parse_state.len();
        if n == 0 {
            // Completed top-level before the current byte.
            self.step = State::EndTop;
            self.end_top = true;
            return self.state_end_top(c);
        }
        if is_space(c) {
            self.step = State::EndValue;
            return Op::SkipSpace;
        }
        let ps = self.parse_state[n - 1];
        match ps {
            Parse::ObjectKey => {
                if c == b':' {
                    self.parse_state[n - 1] = Parse::ObjectValue;
                    self.step = State::BeginValue;
                    return Op::ObjectKey;
                }
                self.error(c, "after object key")
            }
            Parse::ObjectValue => {
                if c == b',' {
                    self.parse_state[n - 1] = Parse::ObjectKey;
                    self.step = State::BeginString;
                    return Op::ObjectValue;
                }
                if c == b'}' {
                    self.pop_parse_state();
                    return Op::EndObject;
                }
                self.error(c, "after object key:value pair")
            }
            Parse::ArrayValue => {
                if c == b',' {
                    self.step = State::BeginValue;
                    return Op::ArrayValue;
                }
                if c == b']' {
                    self.pop_parse_state();
                    return Op::EndArray;
                }
                self.error(c, "after array element")
            }
        }
    }

    fn state_end_top(&mut self, c: u8) -> Op {
        if !is_space(c) {
            // Complain about non-space byte on next call.
            self.error(c, "after top-level value");
        }
        Op::End
    }
}

/// Result of scanning a buffer for one value.
#[derive(Debug, PartialEq, Eq)]
pub enum Scan {
    /// A complete value ends at (exclusive) offset; it starts after leading whitespace.
    Done(usize),
    /// More input is needed.
    More,
    /// Syntax error with Go's message.
    Err(String),
}

/// Incremental version of Go's `Decoder.readValue` loop: scans `buf` starting at `from`,
/// continuing a scan that has consumed `buf[..from]` already.
pub fn scan_value(sc: &mut Scanner, buf: &[u8], from: usize) -> Scan {
    let mut p = from;
    while p < buf.len() {
        let c = buf[p];
        match sc.step(c) {
            Op::End => return Scan::Done(p),
            Op::EndObject | Op::EndArray => {
                // The end of a top-level value is delayed by one byte. Invent a space.
                if sc.end_value(b' ') == Op::End {
                    return Scan::Done(p + 1);
                }
            }
            Op::Error => return Scan::Err(sc.err().unwrap_or("").to_string()),
            _ => {}
        }
        p += 1;
    }
    Scan::More
}

/// The decoder's treatment of EOF (see Go `readValue`): returns `Ok(true)` when the pending
/// value is complete (e.g. a top-level number), `Ok(false)` when only whitespace was seen
/// (clean EOF), and `Err(())` for a truncated value (`unexpected EOF`).
pub fn finish_at_eof(sc: &mut Scanner, buf_has_non_space: bool) -> Result<bool, ()> {
    if sc.step(b' ') == Op::End {
        return Ok(true);
    }
    if buf_has_non_space {
        return Err(());
    }
    Ok(false)
}

/// Validates a complete buffer holding exactly one JSON value (Go `json.Valid`-like, used
/// by `json.Unmarshal` semantics): returns the syntax error message on failure.
pub fn check_valid(data: &[u8]) -> Result<(), String> {
    let mut sc = Scanner::new();
    for &c in data {
        if sc.step(c) == Op::Error {
            return Err(sc.err().unwrap_or("").to_string());
        }
    }
    if sc.eof() == Op::Error {
        return Err(sc.err().unwrap_or("").to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_char_matches_go() {
        assert_eq!(quote_char(b'\''), "'\\''");
        assert_eq!(quote_char(b'"'), "'\"'");
        assert_eq!(quote_char(b'x'), "'x'");
        assert_eq!(quote_char(b'\n'), "'\\n'");
        assert_eq!(quote_char(0x01), "'\\x01'");
        assert_eq!(quote_char(0x7f), "'\\x7f'");
        assert_eq!(quote_char(0x80), "'\\u0080'");
        assert_eq!(quote_char(0xe9), "'é'");
        assert_eq!(quote_char(b'\\'), "'\\\\'");
    }

    #[test]
    fn syntax_errors_match_go() {
        assert_eq!(check_valid(b"'f").unwrap_err(), "invalid character '\\'' looking for beginning of value");
        assert_eq!(check_valid(b"{\"a\" 1}").unwrap_err(), "invalid character '1' after object key");
        assert_eq!(check_valid(b"{\"a\":1 2}").unwrap_err(), "invalid character '2' after object key:value pair");
        assert_eq!(check_valid(b"[1 2]").unwrap_err(), "invalid character '2' after array element");
        assert_eq!(check_valid(b"{1:2}").unwrap_err(), "invalid character '1' looking for beginning of object key string");
        assert_eq!(check_valid(b"\"a\nb\"").unwrap_err(), "invalid character '\\n' in string literal");
        assert_eq!(check_valid(b"\"\\x\"").unwrap_err(), "invalid character 'x' in string escape code");
        assert_eq!(check_valid(b"\"\\u12g4\"").unwrap_err(), "invalid character 'g' in \\u hexadecimal character escape");
        assert_eq!(check_valid(b"-x").unwrap_err(), "invalid character 'x' in numeric literal");
        assert_eq!(check_valid(b"1.x").unwrap_err(), "invalid character 'x' after decimal point in numeric literal");
        assert_eq!(check_valid(b"1ex").unwrap_err(), "invalid character 'x' in exponent of numeric literal");
        assert_eq!(check_valid(b"tru!").unwrap_err(), "invalid character '!' in literal true (expecting 'e')");
        // Go quirk: eof() feeds a space to the scanner, which fails inside the literal
        assert_eq!(check_valid(b"nul").unwrap_err(), "invalid character ' ' in literal null (expecting 'l')");
        assert_eq!(check_valid(b"[1,2").unwrap_err(), "unexpected end of JSON input");
        assert_eq!(check_valid(b"1 x").unwrap_err(), "invalid character 'x' after top-level value");
        assert!(check_valid(b" {\"a\":[1,2.5e3,\"x\\u00e9\",true,null]} ").is_ok());
    }

    #[test]
    fn framing_of_back_to_back_values() {
        let buf = b"{\"a\":1}[1,2] 3\n";
        let mut sc = Scanner::new();
        assert_eq!(scan_value(&mut sc, buf, 0), Scan::Done(7));
        let mut sc = Scanner::new();
        assert_eq!(scan_value(&mut sc, buf, 7), Scan::Done(12));
        // a top-level number needs the following byte
        let mut sc = Scanner::new();
        assert_eq!(scan_value(&mut sc, buf, 12), Scan::Done(14));
        let mut sc = Scanner::new();
        assert_eq!(scan_value(&mut sc, b"123", 0), Scan::More);
        assert_eq!(finish_at_eof(&mut sc, true), Ok(true));
    }

    #[test]
    fn depth_limit() {
        let deep = "[".repeat(10001);
        assert_eq!(check_valid(deep.as_bytes()).unwrap_err(), "invalid character '[' exceeded max depth");
    }
}
