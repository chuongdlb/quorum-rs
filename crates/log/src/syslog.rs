//! Port of `log/syslog.go`: handlers writing to the system logger.

use crate::format::Format;
use crate::handler::{func_handler, lazy_handler, Handler, HandlerError};
use crate::Lvl;
use std::ffi::CString;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Go `SyslogHandler`: `priority` is the syslog facility (e.g. `libc::LOG_USER`); the
/// severity is chosen per record from its level. Trace records are dropped, as in Go.
pub fn syslog_handler(priority: i32, tag: &str, fmtr: Arc<dyn Format>) -> Result<Arc<dyn Handler>, HandlerError> {
    let ident = CString::new(tag).map_err(|e| HandlerError(e.to_string()))?;
    // openlog keeps the pointer: leak the identifier for the process lifetime.
    let ident: &'static CString = Box::leak(Box::new(ident));
    // SAFETY: `ident` is a valid NUL-terminated string that lives for the whole process.
    unsafe { libc::openlog(ident.as_ptr(), libc::LOG_PID, priority & !0x7) };
    let facility = priority & !0x7;
    Ok(lazy_handler(func_handler(move |r| {
        let sev = match r.lvl {
            Lvl::Crit => libc::LOG_CRIT,
            Lvl::Error => libc::LOG_ERR,
            Lvl::Warn => libc::LOG_WARNING,
            Lvl::Info => libc::LOG_INFO,
            Lvl::Debug => libc::LOG_DEBUG,
            Lvl::Trace => return Ok(()), // There's no syslog level for trace
        };
        let s = String::from_utf8_lossy(&fmtr.format(r)).trim().to_string();
        let c = CString::new(s.replace('\0', "")).map_err(|e| HandlerError(e.to_string()))?;
        // SAFETY: both pointers are valid NUL-terminated strings; "%s" avoids format injection.
        unsafe { libc::syslog(facility | sev, b"%s\0".as_ptr() as *const libc::c_char, c.as_ptr()) };
        Ok(())
    })))
}

enum Conn {
    Tcp(std::net::TcpStream),
    Udp(std::net::UdpSocket),
}

/// Go `SyslogNetHandler`: RFC 3164 messages over `tcp` or `udp`.
pub fn syslog_net_handler(network: &str, addr: &str, priority: i32, tag: &str, fmtr: Arc<dyn Format>) -> Result<Arc<dyn Handler>, HandlerError> {
    let conn = match network {
        "tcp" | "tcp4" | "tcp6" => Conn::Tcp(std::net::TcpStream::connect(addr)?),
        "udp" | "udp4" | "udp6" => {
            let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
            s.connect(addr)?;
            Conn::Udp(s)
        }
        _ => return Err(HandlerError(format!("dial {network}: unknown network {network}"))),
    };
    let conn = Mutex::new(conn);
    let tag = tag.to_string();
    let facility = priority & !0x7;
    let mut host = [0u8; 256];
    // SAFETY: buffer and length are valid.
    unsafe { libc::gethostname(host.as_mut_ptr() as *mut libc::c_char, host.len() - 1) };
    let hostname = String::from_utf8_lossy(&host[..host.iter().position(|b| *b == 0).unwrap_or(0)]).into_owned();
    Ok(lazy_handler(func_handler(move |r| {
        let sev = match r.lvl {
            Lvl::Crit => 2,
            Lvl::Error => 3,
            Lvl::Warn => 4,
            Lvl::Info => 6,
            Lvl::Debug => 7,
            Lvl::Trace => return Ok(()),
        };
        let s = String::from_utf8_lossy(&fmtr.format(r)).trim().to_string();
        let c = r.time.local();
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let line = format!("<{}>{} {:2} {:02}:{:02}:{:02} {} {}[{}]: {}\n", facility | sev, MONTHS[(c.month - 1) as usize], c.day, c.hour, c.min, c.sec, hostname, tag, std::process::id(), s);
        match &mut *conn.lock().unwrap() {
            Conn::Tcp(t) => t.write_all(line.as_bytes()).map_err(HandlerError::from),
            Conn::Udp(u) => u.send(line.as_bytes()).map(|_| ()).map_err(HandlerError::from),
        }
    })))
}
