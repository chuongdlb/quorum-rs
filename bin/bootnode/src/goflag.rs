//! A small reimplementation of Go's `flag` package (`flag.CommandLine`, `ExitOnError`):
//! parsing rules, error texts, `-h` handling, the default usage text and exit codes.

use quorum_common::math::go_quote;
use std::process::exit;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Bool,
    Int,
    String,
}

#[derive(Clone, Debug)]
pub enum Val {
    Bool(bool),
    Int(i64),
    Str(String),
}

pub struct Flag {
    pub name: &'static str,
    pub kind: Kind,
    pub usage: &'static str,
    pub default: Val,
    pub value: Val,
}

/// Go `flag.FlagSet` with the `ExitOnError` policy.
pub struct FlagSet {
    prog: String,
    flags: Vec<Flag>,
    /// Arguments left after the flags (Go `flag.Args()`).
    pub args: Vec<String>,
}

#[derive(PartialEq, Eq, Debug)]
pub enum NumErr {
    Syntax,
    Range,
}

/// Go `strconv.ParseBool`.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn lower(c: u8) -> u8 {
    c | 0x20
}

/// Go `strconv.underscoreOK`.
fn underscore_ok(s: &[u8]) -> bool {
    let mut saw = b'^';
    let mut i = 0;
    let mut s = s;
    if !s.is_empty() && (s[0] == b'-' || s[0] == b'+') {
        s = &s[1..];
    }
    let mut hex = false;
    if s.len() >= 2 && s[0] == b'0' && matches!(lower(s[1]), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = lower(s[1]) == b'x';
    }
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() || (hex && (b'a'..=b'f').contains(&lower(c))) {
            saw = b'0';
            i += 1;
            continue;
        }
        if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
            i += 1;
            continue;
        }
        if saw == b'_' {
            return false;
        }
        saw = b'!';
        i += 1;
    }
    saw != b'_'
}

/// Go `strconv.ParseInt(s, 0, 64)`.
pub fn parse_int(s0: &str) -> Result<i64, NumErr> {
    let bytes = s0.as_bytes();
    if bytes.is_empty() {
        return Err(NumErr::Syntax);
    }
    let (neg, mut s) = match bytes[0] {
        b'+' => (false, &bytes[1..]),
        b'-' => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    // ParseUint
    if s.is_empty() {
        return Err(NumErr::Syntax);
    }
    let mut base: u64 = 10;
    let base0 = true;
    if s[0] == b'0' {
        if s.len() >= 3 && lower(s[1]) == b'b' {
            base = 2;
            s = &s[2..];
        } else if s.len() >= 3 && lower(s[1]) == b'o' {
            base = 8;
            s = &s[2..];
        } else if s.len() >= 3 && lower(s[1]) == b'x' {
            base = 16;
            s = &s[2..];
        } else {
            base = 8;
            s = &s[1..];
        }
    }
    let cutoff = u64::MAX / base + 1;
    let mut n: u64 = 0;
    let mut underscores = false;
    for &c in s {
        let d = match c {
            b'_' if base0 => {
                underscores = true;
                continue;
            }
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' | b'A'..=b'Z' => lower(c) - b'a' + 10,
            _ => return Err(NumErr::Syntax),
        };
        if d as u64 >= base {
            return Err(NumErr::Syntax);
        }
        if n >= cutoff {
            return Err(NumErr::Range);
        }
        n = n.wrapping_mul(base);
        let n1 = n.wrapping_add(d as u64);
        if n1 < n {
            return Err(NumErr::Range);
        }
        n = n1;
    }
    if underscores && !underscore_ok(s0.as_bytes()) {
        return Err(NumErr::Syntax);
    }
    let cut = 1u64 << 63;
    if !neg && n >= cut {
        return Err(NumErr::Range);
    }
    if neg && n > cut {
        return Err(NumErr::Range);
    }
    Ok(if neg { (n as i64).wrapping_neg() } else { n as i64 })
}

impl FlagSet {
    pub fn new(prog: &str) -> FlagSet {
        FlagSet { prog: prog.to_string(), flags: Vec::new(), args: Vec::new() }
    }

    fn add(&mut self, name: &'static str, kind: Kind, usage: &'static str, default: Val) {
        self.flags.push(Flag { name, kind, usage, value: default.clone(), default });
    }

    pub fn string(&mut self, name: &'static str, default: &str, usage: &'static str) {
        self.add(name, Kind::String, usage, Val::Str(default.to_string()));
    }

    pub fn bool(&mut self, name: &'static str, default: bool, usage: &'static str) {
        self.add(name, Kind::Bool, usage, Val::Bool(default));
    }

    pub fn int(&mut self, name: &'static str, default: i64, usage: &'static str) {
        self.add(name, Kind::Int, usage, Val::Int(default));
    }

    fn get(&self, name: &str) -> &Val {
        &self.flags.iter().find(|f| f.name == name).expect("undefined flag").value
    }

    pub fn get_string(&self, name: &str) -> String {
        match self.get(name) {
            Val::Str(s) => s.clone(),
            _ => panic!("flag {name} is not a string"),
        }
    }

    pub fn get_bool(&self, name: &str) -> bool {
        match self.get(name) {
            Val::Bool(b) => *b,
            _ => panic!("flag {name} is not a bool"),
        }
    }

    pub fn get_int(&self, name: &str) -> i64 {
        match self.get(name) {
            Val::Int(i) => *i,
            _ => panic!("flag {name} is not an int"),
        }
    }

    /// Go `flag.PrintDefaults` preceded by the default usage line.
    pub fn usage(&self) {
        let mut out = format!("Usage of {}:\n", self.prog);
        let mut sorted: Vec<&Flag> = self.flags.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(b.name));
        for f in sorted {
            out.push_str("  -");
            out.push_str(f.name);
            let ty = match f.kind {
                Kind::Bool => "",
                Kind::Int => "int",
                Kind::String => "string",
            };
            if !ty.is_empty() {
                out.push(' ');
                out.push_str(ty);
            }
            // Boolean flags of one letter print the usage on the same line.
            if f.name.len() <= 1 {
                out.push('\t');
            } else {
                out.push_str("\n    \t");
            }
            out.push_str(&f.usage.replace('\n', "\n    \t"));
            let zero = match &f.default {
                Val::Bool(b) => !*b,
                Val::Int(i) => *i == 0,
                Val::Str(s) => s.is_empty(),
            };
            if !zero {
                match &f.default {
                    Val::Str(s) => out.push_str(&format!(" (default {})", go_quote(s))),
                    Val::Int(i) => out.push_str(&format!(" (default {i})")),
                    Val::Bool(b) => out.push_str(&format!(" (default {b})")),
                }
            }
            out.push('\n');
        }
        eprint!("{out}");
    }

    fn fail(&self, msg: String) -> ! {
        eprintln!("{msg}");
        self.usage();
        exit(2)
    }

    /// Go `flag.Parse()` (`ExitOnError`): exits with status 2 on errors and 0 after `-h`.
    pub fn parse(&mut self, mut args: Vec<String>) {
        args.reverse(); // pop() takes the next argument
        loop {
            let s = match args.last() {
                Some(s) => s.clone(),
                None => break,
            };
            let b = s.as_bytes();
            if b.len() < 2 || b[0] != b'-' {
                break;
            }
            let mut minuses = 1;
            if b[1] == b'-' {
                minuses = 2;
                if b.len() == 2 {
                    args.pop(); // "--" terminates the flags
                    break;
                }
            }
            let mut name = s[minuses..].to_string();
            if name.is_empty() || name.starts_with('-') || name.starts_with('=') {
                self.fail(format!("bad flag syntax: {s}"));
            }
            args.pop();
            let mut value: Option<String> = None;
            // equals cannot be first
            if let Some(i) = name.bytes().skip(1).position(|c| c == b'=') {
                let i = i + 1;
                value = Some(name[i + 1..].to_string());
                name.truncate(i);
            }
            let Some(idx) = self.flags.iter().position(|f| f.name == name) else {
                if name == "help" || name == "h" {
                    self.usage();
                    exit(0)
                }
                self.fail(format!("flag provided but not defined: -{name}"))
            };
            match self.flags[idx].kind {
                Kind::Bool => {
                    let v = match &value {
                        Some(v) => match parse_bool(v) {
                            Some(v) => v,
                            None => self.fail(format!("invalid boolean value {} for -{name}: parse error", go_quote(v))),
                        },
                        None => true,
                    };
                    self.flags[idx].value = Val::Bool(v);
                }
                kind => {
                    if value.is_none() {
                        value = args.pop();
                    }
                    let Some(v) = value else { self.fail(format!("flag needs an argument: -{name}")) };
                    self.flags[idx].value = match kind {
                        Kind::String => Val::Str(v),
                        _ => match parse_int(&v) {
                            Ok(i) => Val::Int(i),
                            Err(e) => {
                                let why = if e == NumErr::Range { "value out of range" } else { "parse error" };
                                self.fail(format!("invalid value {} for flag -{name}: {why}", go_quote(&v)))
                            }
                        },
                    };
                }
            }
        }
        args.reverse();
        self.args = args;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_matches_go() {
        let ok = [("0", 0), ("12", 12), ("-5", -5), ("+7", 7), ("0x1f", 31), ("0b101", 5), ("0o17", 15), ("017", 15), ("1_000", 1000), ("-0x10", -16), ("9223372036854775807", i64::MAX), ("-9223372036854775808", i64::MIN)];
        for (s, v) in ok {
            assert_eq!(parse_int(s), Ok(v), "{s}");
        }
        let syn = ["", "-", "+", "x", "0x", "08", "1__0", "_1", "1_", "0x_", "1.5", " 1", "0b2", "12a"];
        for s in syn {
            assert_eq!(parse_int(s), Err(NumErr::Syntax), "{s:?}");
        }
        for s in ["9223372036854775808", "-9223372036854775809", "99999999999999999999", "99999999999999999999x"] {
            assert_eq!(parse_int(s), Err(NumErr::Range), "{s}");
        }
    }
}
