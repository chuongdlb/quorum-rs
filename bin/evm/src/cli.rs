//! A small re-implementation of the parts of `gopkg.in/urfave/cli.v1` (and Go's `flag`
//! package) that `cmd/evm` relies on: flag parsing, usage errors, help output and exit codes.

use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Bool,
    Str,
    Uint64,
    Int,
    Int64,
    Big,
}

#[derive(Clone, Debug)]
pub struct FlagDef {
    pub name: &'static str,
    pub kind: Kind,
}

pub const fn flag(name: &'static str, kind: Kind) -> FlagDef {
    FlagDef { name, kind }
}

/// Parsed flag values (raw text; typed accessors validate on parse, so they cannot fail).
#[derive(Default, Debug)]
pub struct Flags {
    values: HashMap<String, String>,
}

impl Flags {
    pub fn is_set(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
    pub fn bool(&self, name: &str) -> bool {
        self.values.get(name).map_or(false, |v| v == "true")
    }
    pub fn string(&self, name: &str, default: &str) -> String {
        self.values.get(name).cloned().unwrap_or_else(|| default.to_string())
    }
    pub fn uint64(&self, name: &str, default: u64) -> u64 {
        self.values.get(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn int64(&self, name: &str, default: i64) -> i64 {
        self.values.get(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn raw(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(|s| s.as_str())
    }
}

/// Go `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Go `strconv.ParseInt(s, 0, 64)` (base prefixes, underscores allowed with base 0).
pub fn parse_int_base0(s: &str) -> Option<i128> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if rest.is_empty() {
        return None;
    }
    let (digits, radix) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (r, 16)
    } else if let Some(r) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
        (r, 2)
    } else if let Some(r) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
        (r, 8)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (&rest[1..], 8)
    } else {
        (rest, 10)
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let cleaned: String = digits.chars().filter(|c| *c != '_').collect();
    let v = i128::from_str_radix(&cleaned, radix).ok()?;
    Some(if neg { -v } else { v })
}

/// Parses `args` with Go's `flag.FlagSet` semantics (stops at the first non-flag argument).
/// Returns the remaining arguments, or the error text. `help_seen` is set for `-h/--help`.
pub fn parse(args: &[String], defs: &[FlagDef], out: &mut Flags, help_seen: &mut bool) -> Result<Vec<String>, String> {
    let mut i = 0;
    while i < args.len() {
        let s = &args[i];
        if s.len() < 2 || !s.starts_with('-') {
            break;
        }
        let mut minuses = 1;
        if s.as_bytes()[1] == b'-' {
            minuses = 2;
            if s.len() == 2 {
                // "--" terminates the flags
                i += 1;
                break;
            }
        }
        let name_full = &s[minuses..];
        if name_full.is_empty() || name_full.starts_with('-') || name_full.starts_with('=') {
            return Err(format!("bad flag syntax: {s}"));
        }
        i += 1;
        let (name, value) = match name_full.find('=') {
            Some(p) => (&name_full[..p], Some(name_full[p + 1..].to_string())),
            None => (name_full, None),
        };
        let def = match defs.iter().find(|d| d.name == name) {
            Some(d) => d,
            None => {
                if name == "help" || name == "h" {
                    *help_seen = true;
                    continue;
                }
                return Err(format!("flag provided but not defined: -{name}"));
            }
        };
        if def.kind == Kind::Bool {
            match value {
                Some(v) => match parse_bool(&v) {
                    Some(b) => {
                        out.values.insert(name.to_string(), b.to_string());
                    }
                    None => return Err(format!("invalid boolean value {} for -{name}: parse error", go_quote(&v))),
                },
                None => {
                    out.values.insert(name.to_string(), "true".to_string());
                }
            }
            continue;
        }
        let v = match value {
            Some(v) => v,
            None => {
                if i < args.len() {
                    i += 1;
                    args[i - 1].clone()
                } else {
                    return Err(format!("flag needs an argument: -{name}"));
                }
            }
        };
        let bad = |why: &str| format!("invalid value {} for flag -{name}: {why}", go_quote(&v));
        match def.kind {
            Kind::Str => {}
            Kind::Uint64 => {
                if parse_uint_base0(&v).is_none() {
                    return Err(bad("parse error"));
                }
            }
            Kind::Int | Kind::Int64 => {
                if parse_int_base0(&v).map_or(true, |n| n < i64::MIN as i128 || n > i64::MAX as i128) {
                    return Err(bad("parse error"));
                }
            }
            Kind::Big => {
                if quorum_common::math::parse_big256(&v).is_none() {
                    return Err(bad("invalid integer syntax"));
                }
            }
            Kind::Bool => unreachable!(),
        }
        out.values.insert(name.to_string(), v);
    }
    Ok(args[i..].to_vec())
}

fn parse_uint_base0(s: &str) -> Option<u64> {
    if s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    parse_int_base0(s).and_then(|n| u64::try_from(n).ok())
}

/// The accessors above parse with `str::parse`; Go parses with base 0, so normalise here.
pub fn normalize_numbers(defs: &[FlagDef], f: &mut Flags) {
    for d in defs {
        if let Some(v) = f.values.get(d.name).cloned() {
            match d.kind {
                Kind::Uint64 => {
                    if let Some(n) = parse_uint_base0(&v) {
                        f.values.insert(d.name.to_string(), n.to_string());
                    }
                }
                Kind::Int | Kind::Int64 => {
                    if let Some(n) = parse_int_base0(&v) {
                        f.values.insert(d.name.to_string(), n.to_string());
                    }
                }
                _ => {}
            }
        }
    }
}

/// Go `%q` of a string (the common cases).
pub fn go_quote(s: &str) -> String {
    quorum_common::math::go_quote(s)
}

/// urfave `reorderArgs`: flags found after positional arguments are moved before them, so that
/// `cmd file --flag` works. Returns the arguments to feed to the flag parser (after the
/// command name).
pub fn reorder_args(args: &[String]) -> Vec<String> {
    let mut first_flag: Option<usize> = None;
    let mut terminator: Option<usize> = None;
    for (i, a) in args.iter().enumerate() {
        if a == "--" {
            terminator = Some(i);
            break;
        } else if a == "-" {
            continue;
        } else if a.starts_with('-') && first_flag.is_none() {
            first_flag = Some(i);
        }
    }
    match first_flag {
        Some(f) => {
            let mut regular: Vec<String> = args[..f].to_vec();
            let flag_args: Vec<String>;
            if let Some(t) = terminator {
                flag_args = args[f..t].to_vec();
                regular.extend_from_slice(&args[t..]);
            } else {
                flag_args = args[f..].to_vec();
            }
            let mut v = flag_args;
            v.extend(regular);
            v
        }
        None => args.to_vec(),
    }
}
