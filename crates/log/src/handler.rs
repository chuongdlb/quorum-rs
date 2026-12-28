//! Port of `log/handler.go`: the Handler interface and the handlers built on it.

use crate::format::Format;
use crate::value::Value;
use crate::{Call, Lvl, Record, ERROR_KEY};
use std::io::Write;
use std::sync::{mpsc, Arc, Mutex, RwLock};

/// The error a handler reports (Go `error`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandlerError(pub String);

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HandlerError {}

impl From<std::io::Error> for HandlerError {
    fn from(e: std::io::Error) -> Self {
        HandlerError(e.to_string())
    }
}

/// Go `Handler`: handles a log record. Handlers may modify the record (the caller handlers
/// append to its context), like Go's `*Record`.
pub trait Handler: Send + Sync {
    fn log(&self, r: &mut Record) -> Result<(), HandlerError>;
    /// Whether a record of `lvl` can be emitted at all. Handlers that drop records by level
    /// override this so callers may skip building the message (the `log` facade bridge does).
    fn enabled(&self, _lvl: Lvl) -> bool {
        true
    }
}

/// Go `FuncHandler`.
pub struct FuncHandler<F>(pub F);

impl<F: Fn(&mut Record) -> Result<(), HandlerError> + Send + Sync> Handler for FuncHandler<F> {
    fn log(&self, r: &mut Record) -> Result<(), HandlerError> {
        (self.0)(r)
    }
}

pub fn func_handler<F: Fn(&mut Record) -> Result<(), HandlerError> + Send + Sync + 'static>(f: F) -> Arc<dyn Handler> {
    Arc::new(FuncHandler(f))
}

/// Go `StreamHandler`: writes log records to a writer with the given format, wrapped with
/// `LazyHandler` and `SyncHandler`.
pub fn stream_handler<W: Write + Send + 'static>(wr: W, fmtr: Arc<dyn Format>) -> Arc<dyn Handler> {
    let wr = Mutex::new(wr);
    let h = func_handler(move |r| {
        let b = fmtr.format(r);
        wr.lock().unwrap().write_all(&b).map_err(HandlerError::from)
    });
    lazy_handler(sync_handler(h))
}

/// Go `SyncHandler`: only a single `log` operation can proceed at a time.
pub fn sync_handler(h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    let mu = Mutex::new(());
    func_handler(move |r| {
        let _g = mu.lock().unwrap_or_else(|e| e.into_inner());
        h.log(r)
    })
}

/// Go `FileHandler`: appends to the file (created with mode 0644).
pub fn file_handler(path: &str, fmtr: Arc<dyn Format>) -> Result<Arc<dyn Handler>, HandlerError> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().create(true).append(true).mode(0o644).open(path)?;
    Ok(stream_handler(f, fmtr))
}

/// Go `NetHandler`: opens a socket to the given address and writes records over it.
pub fn net_handler(network: &str, addr: &str, fmtr: Arc<dyn Format>) -> Result<Arc<dyn Handler>, HandlerError> {
    match network {
        "tcp" | "tcp4" | "tcp6" => Ok(stream_handler(std::net::TcpStream::connect(addr)?, fmtr)),
        "udp" | "udp4" | "udp6" => {
            let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
            s.connect(addr)?;
            struct Udp(std::net::UdpSocket);
            impl Write for Udp {
                fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                    self.0.send(b)
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            Ok(stream_handler(Udp(s), fmtr))
        }
        "unix" => Ok(stream_handler(std::os::unix::net::UnixStream::connect(addr)?, fmtr)),
        _ => Err(HandlerError(format!("dial {network}: unknown network {network}"))),
    }
}

/// Go `CallerFileHandler`: adds the line number and file of the calling function to the
/// context with key "caller".
pub fn caller_file_handler(h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        r.ctx.push(Value::Str("caller".into()));
        r.ctx.push(Value::Str(r.call.string()));
        h.log(r)
    })
}

/// Go `CallerFuncHandler`: adds the calling function name to the context with key "fn".
pub fn caller_func_handler(h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        r.ctx.push(Value::Str("fn".into()));
        r.ctx.push(Value::Str(r.call.func.to_string()));
        h.log(r)
    })
}

/// Go `CallerStackHandler`: adds a stack trace to the context with key "stack", formatted as
/// a space separated list of call sites inside `[]`, most recent first. `format` is one of
/// the go-stack verbs `%v`, `%+v`, `%s`, `%+s`, `%n`, `%+n`, `%d`.
pub fn caller_stack_handler(format: &'static str, h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        let calls = crate::backtrace_calls(r.call);
        if !calls.is_empty() {
            let items: Vec<String> = calls
                .iter()
                .map(|c| match format {
                    "%+v" => c.plus_v(),
                    "%s" => c.file.rsplit('/').next().unwrap_or(c.file).to_string(),
                    "%+s" => c.plus_s(),
                    "%n" | "%+n" => c.func.to_string(),
                    "%d" => c.line.to_string(),
                    _ => c.string(),
                })
                .collect();
            r.ctx.push(Value::Str("stack".into()));
            r.ctx.push(Value::Str(format!("[{}]", items.join(" "))));
        }
        h.log(r)
    })
}

/// Go `FilterHandler`: only writes records to the wrapped handler if `f` evaluates true.
pub fn filter_handler<F: Fn(&Record) -> bool + Send + Sync + 'static>(f: F, h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    func_handler(move |r| if f(r) { h.log(r) } else { Ok(()) })
}

/// Go `MatchFilterHandler`: only writes records whose context `key` equals `value`.
pub fn match_filter_handler(key: &str, value: Value, h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    let key = key.to_string();
    filter_handler(
        move |r| {
            if key == r.key_names.lvl {
                return value == Value::Lvl(r.lvl);
            }
            if key == r.key_names.time {
                return value == Value::Time(r.time);
            }
            if key == r.key_names.msg {
                return value == Value::Str(r.msg.clone());
            }
            let mut i = 0;
            while i + 1 < r.ctx.len() {
                if r.ctx[i].as_str() == Some(key.as_str()) {
                    return r.ctx[i + 1] == value;
                }
                i += 2;
            }
            false
        },
        h,
    )
}

/// Go `LvlFilterHandler`: only writes records which are less than the given verbosity level.
pub fn lvl_filter_handler(max_lvl: Lvl, h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    filter_handler(move |r| r.lvl <= max_lvl, h)
}

/// Go `MultiHandler`: dispatches any write to each of its handlers.
pub fn multi_handler(hs: Vec<Arc<dyn Handler>>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        for h in &hs {
            // what to do about failures?
            let _ = h.log(r);
        }
        Ok(())
    })
}

/// Go `FailoverHandler`: writes to the first handler, failing over to the next on error.
/// Writes that do not go to the first handler add context `failover_err_{idx}`.
pub fn failover_handler(hs: Vec<Arc<dyn Handler>>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        let mut err = Ok(());
        for (i, h) in hs.iter().enumerate() {
            err = h.log(r);
            match &err {
                Ok(()) => return Ok(()),
                Err(e) => {
                    r.ctx.push(Value::Str(format!("failover_err_{i}")));
                    r.ctx.push(Value::Error(e.0.clone()));
                }
            }
        }
        err
    })
}

/// Go `ChannelHandler`: writes all records to the channel; blocks if it is full.
pub fn channel_handler(recs: mpsc::SyncSender<Record>) -> Arc<dyn Handler> {
    let recs = Mutex::new(recs);
    func_handler(move |r| {
        let _ = recs.lock().unwrap().send(r.clone());
        Ok(())
    })
}

/// Go `BufferedHandler`: writes all records to a buffered channel of the given size which
/// flushes into the wrapped handler from a background thread (Go's goroutine).
pub fn buffered_handler(buf_size: usize, h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    let (tx, rx) = mpsc::sync_channel::<Record>(buf_size);
    std::thread::spawn(move || {
        for mut m in rx {
            let _ = h.log(&mut m);
        }
    });
    channel_handler(tx)
}

/// Go `LazyHandler`: evaluates any lazy functions in the record's context before passing it
/// on.
pub fn lazy_handler(h: Arc<dyn Handler>) -> Arc<dyn Handler> {
    func_handler(move |r| {
        let mut i = 1;
        while i < r.ctx.len() {
            if let Value::Lazy(f) = &r.ctx[i] {
                let v = f();
                r.ctx[i] = v;
            }
            i += 2;
        }
        h.log(r)
    })
}

/// Go `DiscardHandler`: reports success for all writes but does nothing.
pub fn discard_handler() -> Arc<dyn Handler> {
    func_handler(|_| Ok(()))
}

/// The handler of a logger that can be swapped atomically (Go `swapHandler`).
pub(crate) struct SwapHandler {
    handler: RwLock<Arc<dyn Handler>>,
}

impl SwapHandler {
    pub(crate) fn new(h: Arc<dyn Handler>) -> SwapHandler {
        SwapHandler { handler: RwLock::new(h) }
    }
    pub(crate) fn get(&self) -> Arc<dyn Handler> {
        self.handler.read().unwrap().clone()
    }
    pub(crate) fn swap(&self, h: Arc<dyn Handler>) {
        *self.handler.write().unwrap() = h;
    }
}

impl Handler for SwapHandler {
    fn log(&self, r: &mut Record) -> Result<(), HandlerError> {
        self.get().log(r)
    }
}

#[allow(dead_code)]
fn _unused(_: Call, _: &str) {
    let _ = ERROR_KEY;
}
