//! Thin adapter from this crate's `(key, String)` log calls to `quorum_log`, the port of
//! go-ethereum's `log` package. Records go to the root logger, so the embedding application's
//! root handler decides what is printed and how. Values are pre-rendered strings, so numbers do
//! not get Go's thousands separators here.

use quorum_log::{Call, Lvl, Value};

fn log(lvl: Lvl, msg: &str, ctx: &[(&str, String)], loc: &'static std::panic::Location<'static>) {
    let mut v = Vec::with_capacity(ctx.len() * 2);
    for (k, val) in ctx {
        v.push(Value::Str((*k).to_string()));
        v.push(Value::Str(val.clone()));
    }
    quorum_log::root().write(msg, lvl, v, Call { file: loc.file(), line: loc.line(), func: "??" });
}

#[track_caller]
pub fn trace(msg: &str, ctx: &[(&str, String)]) {
    log(Lvl::Trace, msg, ctx, std::panic::Location::caller())
}
#[track_caller]
pub fn debug(msg: &str, ctx: &[(&str, String)]) {
    log(Lvl::Debug, msg, ctx, std::panic::Location::caller())
}
#[track_caller]
pub fn info(msg: &str, ctx: &[(&str, String)]) {
    log(Lvl::Info, msg, ctx, std::panic::Location::caller())
}
#[track_caller]
pub fn warn(msg: &str, ctx: &[(&str, String)]) {
    log(Lvl::Warn, msg, ctx, std::panic::Location::caller())
}
#[track_caller]
pub fn error(msg: &str, ctx: &[(&str, String)]) {
    log(Lvl::Error, msg, ctx, std::panic::Location::caller())
}
