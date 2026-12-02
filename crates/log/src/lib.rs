//! Port of GoQuorum's `log` package (the log15 fork). Output of the terminal, logfmt and JSON
//! formats is byte-identical to Go apart from the timestamps and the call-site locations.

mod format;
mod printable;
mod time;
mod value;

pub use format::*;
pub use time::Time;
pub use value::{LazyFn, ToLogValue, Value};

use std::fmt;

pub(crate) const TIME_KEY: &str = "t";
pub(crate) const LVL_KEY: &str = "lvl";
pub(crate) const MSG_KEY: &str = "msg";
pub(crate) const CTX_KEY: &str = "ctx";
pub(crate) const ERROR_KEY: &str = "LOG15_ERROR";

/// Go `Lvl`: ordered from most to least severe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Lvl {
    Crit = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl Lvl {
    /// Go `AlignedString`: a 5-character string containing the name of a Lvl.
    pub fn aligned_string(self) -> &'static str {
        match self {
            Lvl::Trace => "TRACE",
            Lvl::Debug => "DEBUG",
            Lvl::Info => "INFO ",
            Lvl::Warn => "WARN ",
            Lvl::Error => "ERROR",
            Lvl::Crit => "CRIT ",
        }
    }

    /// Go `LvlFromString`: parses the level names used on the command line.
    pub fn from_string(s: &str) -> Result<Lvl, String> {
        match s {
            "trace" | "trce" => Ok(Lvl::Trace),
            "debug" | "dbug" => Ok(Lvl::Debug),
            "info" => Ok(Lvl::Info),
            "warn" => Ok(Lvl::Warn),
            "error" | "eror" => Ok(Lvl::Error),
            "crit" => Ok(Lvl::Crit),
            _ => Err(format!("unknown level: {s}")),
        }
    }

    pub fn from_u32(n: u32) -> Option<Lvl> {
        Some(match n {
            0 => Lvl::Crit,
            1 => Lvl::Error,
            2 => Lvl::Warn,
            3 => Lvl::Info,
            4 => Lvl::Debug,
            5 => Lvl::Trace,
            _ => return None,
        })
    }
}

impl fmt::Display for Lvl {
    /// Go `Lvl.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Lvl::Trace => "trce",
            Lvl::Debug => "dbug",
            Lvl::Info => "info",
            Lvl::Warn => "warn",
            Lvl::Error => "eror",
            Lvl::Crit => "crit",
        })
    }
}

/// The call site of a log statement (Go `stack.Call`). Rust call sites are described by the
/// `file!()`/`line!()` of the macro invocation: the file `crates/p2p/src/server.rs` is shown
/// as `p2p/server.rs`, the Rust counterpart of Go's `p2p/server.go`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Call {
    pub file: &'static str,
    pub line: u32,
    pub func: &'static str,
}

impl Call {
    pub const UNKNOWN: Call = Call { file: "??", line: 0, func: "??" };

    /// The file as a pseudo import path, `quorum/<crate dir>/<file>.rs` (Go `%+s`).
    pub fn plus_s(&self) -> String {
        let f = self.file;
        let f = f.strip_prefix("crates/").unwrap_or(f);
        let mut parts: Vec<&str> = f.split('/').collect();
        if let Some(i) = parts.iter().position(|p| *p == "src") {
            parts.remove(i);
        }
        format!("quorum/{}", parts.join("/"))
    }

    /// Go `%+v`: pseudo import path and line.
    pub fn plus_v(&self) -> String {
        format!("{}:{}", self.plus_s(), self.line)
    }

    /// Go `%v` / `String()`: base file name and line.
    pub fn string(&self) -> String {
        format!("{}:{}", self.file.rsplit('/').next().unwrap_or(self.file), self.line)
    }
}

/// Go `RecordKeyNames`.
#[derive(Clone, Copy, Debug)]
pub struct RecordKeyNames {
    pub time: &'static str,
    pub msg: &'static str,
    pub lvl: &'static str,
    pub ctx: &'static str,
}

pub(crate) const DEFAULT_KEY_NAMES: RecordKeyNames = RecordKeyNames { time: TIME_KEY, msg: MSG_KEY, lvl: LVL_KEY, ctx: CTX_KEY };

/// Go `Record`: what a Logger asks its handler to write.
#[derive(Clone)]
pub struct Record {
    pub time: Time,
    pub lvl: Lvl,
    pub msg: String,
    pub ctx: Vec<Value>,
    pub call: Call,
    pub key_names: RecordKeyNames,
}
