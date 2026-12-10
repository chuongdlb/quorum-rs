//! Thin adapter from this crate's `(key, String)` log calls to `quorum_log`, the port of
//! go-ethereum's `log` package. Records go to the root logger, so the embedding application's
//! root handler decides what is printed and how. Values are pre-rendered strings, so numbers do
//! not get Go's thousands separators here.

use quorum_log::{Call, Lvl, Value};

/// A context value of a log call. Most values are pre-rendered strings; node IDs keep their
/// Go `TerminalStringer` behaviour (the terminal format prints the first 8 bytes only) and
/// integers keep Go's thousands separators.
#[derive(Clone, Debug)]
pub struct LogVal(Value);

impl LogVal {
    /// A Go `enode.ID`: short text in terminal formats, the full hex everywhere else.
    pub fn id(id: &crate::enode::ID) -> LogVal {
        LogVal(Value::Terminal { short: id.terminal_string(), full: id.to_string() })
    }

    /// A Go `int`.
    pub fn int(n: i64) -> LogVal {
        LogVal(Value::Int(n))
    }

    /// A Go `uint64`.
    pub fn uint(n: u64) -> LogVal {
        LogVal(Value::Uint(n))
    }
}

impl From<String> for LogVal {
    fn from(s: String) -> LogVal {
        LogVal(Value::Str(s))
    }
}

impl From<&str> for LogVal {
    fn from(s: &str) -> LogVal {
        LogVal(Value::Str(s.to_string()))
    }
}

impl From<&String> for LogVal {
    fn from(s: &String) -> LogVal {
        LogVal(Value::Str(s.clone()))
    }
}

fn log(lvl: Lvl, msg: &str, ctx: &[(&str, LogVal)], loc: &'static std::panic::Location<'static>) {
    let mut v = Vec::with_capacity(ctx.len() * 2);
    for (k, val) in ctx {
        v.push(Value::Str((*k).to_string()));
        v.push(val.0.clone());
    }
    quorum_log::root().write(msg, lvl, v, Call { file: loc.file(), line: loc.line(), func: "??" });
}

#[track_caller]
pub fn trace_v(msg: &str, ctx: &[(&str, LogVal)]) {
    log(Lvl::Trace, msg, ctx, std::panic::Location::caller())
}
/// Pre-rendered string context values (the original API of this module).
#[track_caller]
pub fn trace(msg: &str, ctx: &[(&str, String)]) {
    let v: Vec<(&str, LogVal)> = ctx.iter().map(|(k, s)| (*k, LogVal::from(s.clone()))).collect();
    log(Lvl::Trace, msg, &v, std::panic::Location::caller())
}
#[track_caller]
pub fn debug_v(msg: &str, ctx: &[(&str, LogVal)]) {
    log(Lvl::Debug, msg, ctx, std::panic::Location::caller())
}
/// Pre-rendered string context values (the original API of this module).
#[track_caller]
pub fn debug(msg: &str, ctx: &[(&str, String)]) {
    let v: Vec<(&str, LogVal)> = ctx.iter().map(|(k, s)| (*k, LogVal::from(s.clone()))).collect();
    log(Lvl::Debug, msg, &v, std::panic::Location::caller())
}
#[track_caller]
pub fn info_v(msg: &str, ctx: &[(&str, LogVal)]) {
    log(Lvl::Info, msg, ctx, std::panic::Location::caller())
}
/// Pre-rendered string context values (the original API of this module).
#[track_caller]
pub fn info(msg: &str, ctx: &[(&str, String)]) {
    let v: Vec<(&str, LogVal)> = ctx.iter().map(|(k, s)| (*k, LogVal::from(s.clone()))).collect();
    log(Lvl::Info, msg, &v, std::panic::Location::caller())
}
#[track_caller]
pub fn warn_v(msg: &str, ctx: &[(&str, LogVal)]) {
    log(Lvl::Warn, msg, ctx, std::panic::Location::caller())
}
/// Pre-rendered string context values (the original API of this module).
#[track_caller]
pub fn warn(msg: &str, ctx: &[(&str, String)]) {
    let v: Vec<(&str, LogVal)> = ctx.iter().map(|(k, s)| (*k, LogVal::from(s.clone()))).collect();
    log(Lvl::Warn, msg, &v, std::panic::Location::caller())
}
#[track_caller]
pub fn error_v(msg: &str, ctx: &[(&str, LogVal)]) {
    log(Lvl::Error, msg, ctx, std::panic::Location::caller())
}
/// Pre-rendered string context values (the original API of this module).
#[track_caller]
pub fn error(msg: &str, ctx: &[(&str, String)]) {
    let v: Vec<(&str, LogVal)> = ctx.iter().map(|(k, s)| (*k, LogVal::from(s.clone()))).collect();
    log(Lvl::Error, msg, &v, std::panic::Location::caller())
}
