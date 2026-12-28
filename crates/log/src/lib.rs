//! Port of GoQuorum's `log` package (the log15 fork). Output of the terminal, logfmt and JSON
//! formats is byte-identical to Go apart from the timestamps and the call-site locations.

mod bridge;
mod checkpoint;
mod format;
mod glog;
mod handler;
mod printable;
mod syslog;
mod time;
mod value;

pub use bridge::{init_facade_bridge, set_facade_verbosity, set_facade_verbosity_with_vmodule};
pub use checkpoint::*;
pub use format::*;
pub use glog::{GlogHandler, __vmodule_matches};
pub use handler::*;
pub use syslog::*;
pub use time::Time;
pub use value::{LazyFn, ToLogValue, Value};

use handler::SwapHandler;
use std::fmt;
use std::sync::{Arc, OnceLock};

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

/// Go `Logger`: writes key/value pairs to a Handler.
pub struct Logger {
    ctx: Vec<Value>,
    h: Arc<SwapHandler>,
}

/// Go `normalize`: the context must be a series of key/value pairs; an odd number of
/// arguments is completed with `nil` and an error entry.
fn normalize(mut ctx: Vec<Value>) -> Vec<Value> {
    if ctx.len() % 2 != 0 {
        ctx.push(Value::Nil);
        ctx.push(Value::Str(ERROR_KEY.to_string()));
        ctx.push(Value::Str("Normalized odd number of arguments by adding nil".to_string()));
    }
    ctx
}

fn new_context(prefix: &[Value], suffix: Vec<Value>) -> Vec<Value> {
    let mut ctx = prefix.to_vec();
    ctx.extend(normalize(suffix));
    ctx
}

impl Logger {
    /// Go `write`.
    pub fn write(&self, msg: &str, lvl: Lvl, ctx: Vec<Value>, call: Call) {
        let mut r = Record {
            time: Time::now(),
            lvl,
            msg: msg.to_string(),
            ctx: new_context(&self.ctx, ctx),
            call,
            key_names: DEFAULT_KEY_NAMES,
        };
        // Go ignores the handler's error as well.
        let _ = self.h.log(&mut r);
    }

    /// Go `New`: a new logger that has this logger's context plus the given context.
    pub fn new(&self, ctx: Vec<Value>) -> Logger {
        let child = Logger { ctx: new_context(&self.ctx, ctx), h: Arc::new(SwapHandler::new(self.h.clone())) };
        child
    }

    /// Go `GetHandler`.
    pub fn get_handler(&self) -> Arc<dyn Handler> {
        self.h.get()
    }

    /// Go `SetHandler`.
    pub fn set_handler(&self, h: Arc<dyn Handler>) {
        self.h.swap(h);
    }

    #[track_caller]
    pub fn trace(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Trace, ctx, caller_call());
    }
    #[track_caller]
    pub fn debug(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Debug, ctx, caller_call());
    }
    #[track_caller]
    pub fn info(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Info, ctx, caller_call());
    }
    #[track_caller]
    pub fn warn(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Warn, ctx, caller_call());
    }
    #[track_caller]
    pub fn error(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Error, ctx, caller_call());
    }
    /// Logs at the crit level and exits the process with status 1.
    #[track_caller]
    pub fn crit(&self, msg: &str, ctx: Vec<Value>) {
        self.write(msg, Lvl::Crit, ctx, caller_call());
        std::process::exit(1);
    }
}

#[track_caller]
fn caller_call() -> Call {
    let l = std::panic::Location::caller();
    Call { file: l.file(), line: l.line(), func: "??" }
}

/// Go `root`: the root logger, discarding until a handler is set.
pub fn root() -> &'static Logger {
    static ROOT: OnceLock<Logger> = OnceLock::new();
    ROOT.get_or_init(|| Logger { ctx: Vec::new(), h: Arc::new(SwapHandler::new(discard_handler())) })
}

/// Go `log.New`: a new logger with the given context, a child of the root logger.
pub fn new(ctx: Vec<Value>) -> Logger {
    root().new(ctx)
}

/// Go `StdoutHandler`.
pub fn stdout_handler() -> Arc<dyn Handler> {
    stream_handler(std::io::stdout(), logfmt_format())
}

/// Go `StderrHandler`.
pub fn stderr_handler() -> Arc<dyn Handler> {
    stream_handler(std::io::stderr(), logfmt_format())
}

#[track_caller]
pub fn trace(msg: &str, ctx: Vec<Value>) {
    root().write(msg, Lvl::Trace, ctx, caller_call());
}
#[track_caller]
pub fn debug(msg: &str, ctx: Vec<Value>) {
    root().write(msg, Lvl::Debug, ctx, caller_call());
}
#[track_caller]
pub fn info(msg: &str, ctx: Vec<Value>) {
    root().write(msg, Lvl::Info, ctx, caller_call());
}
#[track_caller]
pub fn warn(msg: &str, ctx: Vec<Value>) {
    root().write(msg, Lvl::Warn, ctx, caller_call());
}
#[track_caller]
pub fn error(msg: &str, ctx: Vec<Value>) {
    root().write(msg, Lvl::Error, ctx, caller_call());
}
/// Logs at the crit level on the root logger and exits the process with status 1.
#[track_caller]
pub fn crit(msg: &str, ctx: Vec<Value>) -> ! {
    root().write(msg, Lvl::Crit, ctx, caller_call());
    std::process::exit(1)
}

/// Go `Output`: like `write` with the call depth adjusted. The call site is taken from the
/// caller of `output` (`calldepth` cannot skip Rust frames and is ignored).
#[track_caller]
pub fn output(msg: &str, lvl: Lvl, _calldepth: i32, ctx: Vec<Value>) {
    root().write(msg, lvl, ctx, caller_call());
}

/// Go `Must.FileHandler`: panics on failure.
pub fn must_file_handler(path: &str, fmtr: Arc<dyn Format>) -> Arc<dyn Handler> {
    file_handler(path, fmtr).unwrap_or_else(|e| panic!("{e}"))
}

/// Go `Must.NetHandler`: panics on failure.
pub fn must_net_handler(network: &str, addr: &str, fmtr: Arc<dyn Format>) -> Arc<dyn Handler> {
    net_handler(network, addr, fmtr).unwrap_or_else(|e| panic!("{e}"))
}

#[doc(hidden)]
pub fn __fn_name(full: &'static str) -> &'static str {
    let s = full.strip_suffix("::__f").unwrap_or(full);
    s.strip_suffix("::{{closure}}").unwrap_or(s)
}

/// The [`Call`] of the macro invocation site.
#[macro_export]
macro_rules! call {
    () => {{
        fn __f() {}
        fn __type_name_of<T>(_: T) -> &'static str {
            ::std::any::type_name::<T>()
        }
        $crate::Call { file: file!(), line: line!(), func: $crate::__fn_name(__type_name_of(__f)) }
    }};
}

/// `log_at!(lvl, "msg", "key" => value, ...)`: logs on the root logger with the call site of
/// the macro invocation. Values are anything implementing [`ToLogValue`] (or a [`Value`]).
#[macro_export]
macro_rules! log_at {
    ($lvl:expr, $msg:expr $(, $k:expr => $v:expr)* $(,)?) => {{
        $crate::root().write(
            $msg,
            $lvl,
            vec![$($crate::ToLogValue::to_log_value(&$k), $crate::ToLogValue::to_log_value(&$v)),*],
            $crate::call!(),
        )
    }};
}

#[macro_export]
macro_rules! trace { ($($t:tt)*) => { $crate::log_at!($crate::Lvl::Trace, $($t)*) }; }
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { $crate::log_at!($crate::Lvl::Debug, $($t)*) }; }
#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::log_at!($crate::Lvl::Info, $($t)*) }; }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::log_at!($crate::Lvl::Warn, $($t)*) }; }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::log_at!($crate::Lvl::Error, $($t)*) }; }
/// Logs at the crit level and exits the process with status 1.
#[macro_export]
macro_rules! crit {
    ($($t:tt)*) => {{
        $crate::log_at!($crate::Lvl::Crit, $($t)*);
        ::std::process::exit(1)
    }};
}

fn intern(s: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static SET: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut g = SET.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap();
    if let Some(x) = g.get(s) {
        return x;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    g.insert(leaked);
    leaked
}

/// The frames of the current stack above `call` (Go `stack.Trace().TrimBelow(call).TrimRuntime()`),
/// parsed from the std backtrace. Best effort: frames without file information are dropped.
pub(crate) fn backtrace_calls(call: Call) -> Vec<Call> {
    let text = std::backtrace::Backtrace::force_capture().to_string();
    let mut frames: Vec<Call> = Vec::new();
    let mut func = "??";
    for line in text.lines() {
        let t = line.trim();
        if let Some(loc) = t.strip_prefix("at ") {
            let mut it = loc.rsplitn(3, ':');
            let (_col, ln, file) = (it.next(), it.next(), it.next());
            if let (Some(ln), Some(file)) = (ln.and_then(|l| l.parse::<u32>().ok()), file) {
                frames.push(Call { file: intern(file), line: ln, func });
            }
        } else if let Some((_, name)) = t.split_once(": ") {
            func = intern(name);
        }
    }
    if let Some(i) = frames.iter().position(|c| c.file.ends_with(call.file) && c.line == call.line) {
        frames.drain(..i);
    }
    frames.retain(|c| !c.file.contains("/rustc/") && !c.file.contains("library/std") && !c.file.contains("library/core"));
    frames
}
