//! Port of Go `cmd/bootnode`: runs a bootstrap node for the Ethereum Discovery Protocol.
//!
//! Flags, usage text, `Fatal:` messages, exit codes and the key file bytes follow the Go
//! program (see `goflag` for the `flag` package behaviour).

mod goflag;

use quorum_crypto as crypto;
use quorum_log as log;
use quorum_p2p::discover::{self, TokioUdp, UdpConn};
use quorum_p2p::enode::{self, LocalNode, DB};
use quorum_p2p::nat;
use quorum_p2p::netutil::Netlist;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

/// Go `utils.Fatalf`: writes `Fatal: msg` to stdout and stderr (only once when both are the
/// same file) and exits with status 1.
fn fatalf(msg: String) -> ! {
    let line = format!("Fatal: {msg}\n");
    let same = unsafe {
        let mut o: libc::stat = std::mem::zeroed();
        let mut e: libc::stat = std::mem::zeroed();
        libc::fstat(1, &mut o) == 0 && libc::fstat(2, &mut e) == 0 && o.st_dev == e.st_dev && o.st_ino == e.st_ino
    };
    if !same {
        let mut out = std::io::stdout();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    let mut err = std::io::stderr();
    let _ = err.write_all(line.as_bytes());
    let _ = err.flush();
    std::process::exit(1)
}

/// Text of Go `syscall.Errno.Error()`: the C library message with a lower-case first letter
/// (unless the word is an acronym), without Rust's " (os error N)" suffix.
fn go_errno_text(e: &std::io::Error) -> String {
    let s = e.to_string();
    let s = match s.rfind(" (os error ") {
        Some(i) => &s[..i],
        None => &s[..],
    };
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(a), Some(b)) if a.is_ascii_uppercase() && b.is_ascii_lowercase() => format!("{}{}", a.to_ascii_lowercase(), &s[1..]),
        _ => s.to_string(),
    }
}

/// Go `crypto.LoadECDSA` with Go's `*fs.PathError` texts for the I/O failures.
fn load_ecdsa(file: &str) -> Result<crypto::PrivateKey, String> {
    if let Err(e) = std::fs::File::open(file) {
        return Err(format!("open {file}: {}", go_errno_text(&e)));
    }
    crypto::load_ecdsa(file).map_err(|e| match e {
        crypto::Error::Io(e) => match e.raw_os_error() {
            // Go's `readASCII` treats any read error as the end of the file (the byte it got
            // with the error is 0, below '!'), so the key file is "too short"
            Some(_) => "key file too short, want 64 hex characters".to_string(),
            None => e.to_string(),
        },
        e => e.to_string(),
    })
}

/// Go `crypto.SaveECDSA`.
fn save_ecdsa(file: &str, key: &crypto::PrivateKey) -> Result<(), String> {
    crypto::save_ecdsa(file, key).map_err(|e| match e {
        crypto::Error::Io(e) => format!("open {file}: {}", go_errno_text(&e)),
        e => e.to_string(),
    })
}

/// Result of Go `net.ResolveUDPAddr("udp", ...)`: a `nil` IP is the wildcard address.
struct UdpAddr {
    ip: Option<IpAddr>,
    port: u16,
}

impl std::fmt::Display for UdpAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.ip {
            None => write!(f, ":{}", self.port),
            Some(IpAddr::V4(a)) => write!(f, "{a}:{}", self.port),
            Some(IpAddr::V6(a)) => write!(f, "[{a}]:{}", self.port),
        }
    }
}

/// Go `net.SplitHostPort`.
fn split_host_port(hostport: &str) -> Result<(String, String), String> {
    let missing = || format!("address {hostport}: missing port in address");
    let too_many = || format!("address {hostport}: too many colons in address");
    let i = hostport.rfind(':').ok_or_else(missing)?;
    let (host, rest): (String, &str);
    if hostport.starts_with('[') {
        // Expect the first ']' just before the last ':'.
        let end = hostport.find(']').ok_or_else(|| format!("address {hostport}: missing ']' in address"))?;
        if end + 1 == hostport.len() {
            return Err(missing());
        }
        if end + 1 != i {
            if hostport.as_bytes()[end + 1] == b':' {
                return Err(too_many());
            }
            return Err(missing());
        }
        host = hostport[1..end].to_string();
        rest = &hostport[i + 1..];
        if host.contains('[') || host.contains(']') {
            return Err(format!("address {hostport}: unexpected '[' in address"));
        }
    } else {
        host = hostport[..i].to_string();
        if host.contains(':') {
            return Err(too_many());
        }
        rest = &hostport[i + 1..];
        if hostport[i + 1..].contains(['[', ']']) {
            return Err(format!("address {hostport}: unexpected '{}' in address", if hostport[i + 1..].contains('[') { '[' } else { ']' }));
        }
        if host.contains(['[', ']']) {
            return Err(format!("address {hostport}: unexpected '{}' in address", if host.contains('[') { '[' } else { ']' }));
        }
    }
    Ok((host, rest.to_string()))
}

/// Text of Go's resolver error for a getaddrinfo code: the platform's `gai_strerror`.
fn gai_error(rc: libc::c_int) -> String {
    unsafe {
        let p = libc::gai_strerror(rc);
        if p.is_null() { "unknown error".to_string() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
    }
}

/// Go `net.LookupPort`: numeric ports or service names of the system database.
fn lookup_port(port: &str) -> Result<u16, String> {
    // Go's parsePort (net/port.go): an optional sign and decimal digits; the empty string is port 0.
    if port.is_empty() {
        return Ok(0);
    }
    let (neg, digits) = match port.as_bytes()[0] {
        b'+' => (false, &port[1..]),
        b'-' => (true, &port[1..]),
        _ => (false, port),
    };
    if digits.bytes().all(|b| b.is_ascii_digit()) {
        let mut n: u64 = 0;
        for b in digits.bytes() {
            n = n * 10 + (b - b'0') as u64;
            if n >= 1 << 30 {
                break;
            }
        }
        // "-0" is port 0; anything negative or above 65535 is an invalid port
        if (neg && n > 0) || n > 65535 {
            return Err(String::new());
        }
        return Ok(n as u16);
    }
    // Go resolves a service name through getaddrinfo (the system resolver), and its error
    // text is the platform's gai_strerror (e.g. "Servname not supported for ai_socktype" on
    // Linux, "nodename nor servname provided, or not known" on macOS), not the Rust
    // ToSocketAddrs "unknown port" text.
    let name = std::ffi::CString::new(port).map_err(|_| "unknown port".to_string())?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_DGRAM;
    hints.ai_protocol = libc::IPPROTO_UDP;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(std::ptr::null(), name.as_ptr(), &hints, &mut res) };
    if rc != 0 {
        return Err(gai_error(rc));
    }
    let mut port_out = None;
    unsafe {
        let mut cur = res;
        while !cur.is_null() {
            let ai = &*cur;
            if !ai.ai_addr.is_null() {
                match ai.ai_family {
                    libc::AF_INET => port_out = Some(u16::from_be((*(ai.ai_addr as *const libc::sockaddr_in)).sin_port)),
                    libc::AF_INET6 => port_out = Some(u16::from_be((*(ai.ai_addr as *const libc::sockaddr_in6)).sin6_port)),
                    _ => {}
                }
                if port_out.is_some() {
                    break;
                }
            }
            cur = ai.ai_next;
        }
        libc::freeaddrinfo(res);
    }
    port_out.ok_or_else(|| "unknown port".to_string())
}

/// Go `net.ResolveUDPAddr("udp", addr)`.
fn resolve_udp_addr(addr: &str) -> Result<UdpAddr, String> {
    let (host, port) = split_host_port(addr)?;
    let port_n = match lookup_port(&port) {
        Ok(p) => p,
        Err(e) if e.is_empty() => return Err(format!("address {port}: invalid port")),
        Err(e) => return Err(format!("lookup udp/{port}: {e}")),
    };
    if host.is_empty() {
        return Ok(UdpAddr { ip: None, port: port_n });
    }
    // IP literal, possibly with a zone (ignored here).
    let literal = host.split('%').next().unwrap_or(&host);
    if let Ok(ip) = literal.parse::<IpAddr>() {
        return Ok(UdpAddr { ip: Some(ip), port: port_n });
    }
    // Resolve through the system resolver exactly as Go does, so a failure carries the
    // platform's resolver text (e.g. "Temporary failure in name resolution" vs "no such host").
    let chost = std::ffi::CString::new(host.as_str()).map_err(|_| format!("lookup {host}: no such host"))?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_DGRAM;
    hints.ai_protocol = libc::IPPROTO_UDP;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(chost.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 {
        return Err(format!("lookup {host}: {}", gai_error(rc)));
    }
    let mut v4: Option<IpAddr> = None;
    let mut any: Option<IpAddr> = None;
    unsafe {
        let mut cur = res;
        while !cur.is_null() {
            let ai = &*cur;
            if !ai.ai_addr.is_null() {
                match ai.ai_family {
                    libc::AF_INET => {
                        let sin = &*(ai.ai_addr as *const libc::sockaddr_in);
                        let b = sin.sin_addr.s_addr.to_ne_bytes();
                        let ip = IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]));
                        if v4.is_none() {
                            v4 = Some(ip);
                        }
                        if any.is_none() {
                            any = Some(ip);
                        }
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(ai.ai_addr as *const libc::sockaddr_in6);
                        let ip = IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr));
                        if any.is_none() {
                            any = Some(ip);
                        }
                    }
                    _ => {}
                }
            }
            cur = ai.ai_next;
        }
        libc::freeaddrinfo(res);
    }
    match v4.or(any) {
        Some(ip) => Ok(UdpAddr { ip: Some(ip), port: port_n }),
        None => Err(format!("lookup {host}: no suitable address found")),
    }
}

/// Go `net.IP.IsLoopback`.
fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback(),
        IpAddr::V6(a) => a.is_loopback() || a.to_ipv4_mapped().map(|v| v.is_loopback()).unwrap_or(false),
    }
}

/// Go `printNotice`.
fn print_notice(key: &crypto::PublicKey, ip: IpAddr, port: u16) {
    let ip = if ip.is_unspecified() { IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)) } else { ip };
    let n = enode::new_v4(key, Some(ip), 0, port);
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", n.url_v4());
    let _ = writeln!(out, "Note: you're using cmd/bootnode, a developer tool.");
    let _ = writeln!(out, "We recommend using a regular node as bootstrap node for production deployments.");
    let _ = out.flush();
}

fn main() {
    let mut argv: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let prog = if argv.is_empty() { "bootnode".to_string() } else { argv.remove(0) };
    let mut fs = goflag::FlagSet::new(&prog);
    fs.string("addr", ":30301", "listen address");
    fs.string("genkey", "", "generate a node key");
    fs.bool("writeaddress", false, "write out the node's public key and quit");
    fs.string("nodekey", "", "private key filename");
    fs.string("nodekeyhex", "", "private key as hex (for testing)");
    fs.string("nat", "none", "port mapping mechanism (any|none|upnp|pmp|extip:<IP>)");
    fs.string("netrestrict", "", "restrict network communication to the given IP networks (CIDR masks)");
    fs.bool("v5", false, "run a v5 topic discovery bootnode");
    fs.int("verbosity", log::Lvl::Info as i64, "log verbosity (0-5)");
    fs.string("vmodule", "", "log verbosity pattern");
    fs.parse(argv);

    let glogger = log::GlogHandler::new(log::stream_handler(std::io::stderr(), log::terminal_format(false)));
    glogger.verbosity_raw(fs.get_int("verbosity"));
    let _ = glogger.vmodule(&fs.get_string("vmodule"));
    log::root().set_handler(glogger);

    let natm = match nat::parse(&fs.get_string("nat")) {
        Ok(n) => n,
        Err(e) => fatalf(format!("-nat: {e}")),
    };
    let gen_key = fs.get_string("genkey");
    let node_key_file = fs.get_string("nodekey");
    let node_key_hex = fs.get_string("nodekeyhex");
    let write_addr = fs.get_bool("writeaddress");
    let node_key: crypto::PrivateKey;
    if !gen_key.is_empty() {
        node_key = crypto::generate_key();
        if let Err(e) = save_ecdsa(&gen_key, &node_key) {
            fatalf(e);
        }
        if !write_addr {
            return;
        }
    } else if node_key_file.is_empty() && node_key_hex.is_empty() {
        fatalf("Use -nodekey or -nodekeyhex to specify a private key".into());
    } else if !node_key_file.is_empty() && !node_key_hex.is_empty() {
        fatalf("Options -nodekey and -nodekeyhex are mutually exclusive".into());
    } else if !node_key_file.is_empty() {
        node_key = match load_ecdsa(&node_key_file) {
            Ok(k) => k,
            Err(e) => fatalf(format!("-nodekey: {e}")),
        };
    } else {
        node_key = match crypto::hex_to_ecdsa(&node_key_hex) {
            Ok(k) => k,
            Err(e) => fatalf(format!("-nodekeyhex: {e}")),
        };
    }

    if write_addr {
        let b = crypto::from_ecdsa_pub(&node_key.public_key());
        println!("{}", hex::encode(&b[1..]));
        std::process::exit(0);
    }

    let restrict_list = {
        let s = fs.get_string("netrestrict");
        if s.is_empty() {
            None
        } else {
            match Netlist::parse(&s) {
                Ok(l) => Some(l),
                Err(e) => fatalf(format!("-netrestrict: {e}")),
            }
        }
    };

    let addr = match resolve_udp_addr(&fs.get_string("addr")) {
        Ok(a) => a,
        Err(e) => fatalf(format!("-ResolveUDPAddr: {e}")),
    };

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let bind_to = match addr.ip {
        None => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), addr.port),
        Some(ip) => SocketAddr::new(ip, addr.port),
    };
    let conn = match rt.block_on(TokioUdp::bind(bind_to)) {
        Ok(c) => Arc::new(c),
        Err(e) => fatalf(format!("-ListenUDP: listen udp {addr}: bind: {}", go_errno_text(&e))),
    };

    let local = conn.local_addr();
    let (mut real_ip, real_port) = (local.ip(), local.port());
    // Keeps the port mapping thread alive for the life of the process.
    let mut _map_guard = None;
    if let Some(natm) = natm {
        if !is_loopback(real_ip) {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            _map_guard = Some(tx);
            let m = natm.clone();
            // Go runs `nat.Map` in a goroutine. For `extip:` the mapping is immediate, and Go's
            // mapping log normally precedes the local-node log below; wait for it so a slow
            // thread start under load cannot reverse the order.
            let wait_mapped = natm.is_ext_ip();
            let (mapped_tx, mapped_rx) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                nat::map_with_ready(&*m, rx, "udp", real_port, real_port, "ethereum discovery", Some(mapped_tx))
            });
            if wait_mapped {
                let _ = mapped_rx.recv();
            }
        }
        if let Ok(ext) = natm.external_ip() {
            real_ip = ext;
        }
    }

    print_notice(&node_key.public_key(), real_ip, real_port);

    let _guard = rt.enter();
    let db = Arc::new(DB::open("").expect("in-memory node database"));
    let ln = Arc::new(LocalNode::new(db, node_key.clone()));
    let cfg = discover::Config { private_key: Some(node_key.clone()), net_restrict: restrict_list, ..Default::default() };
    // The transports must stay alive: dropping them stops discovery.
    enum Disc {
        V4(#[allow(dead_code)] discover::UdpV4),
        V5(#[allow(dead_code)] discover::UdpV5),
    }
    let _disc = if fs.get_bool("v5") {
        match discover::listen_v5(conn.clone(), ln, cfg) {
            Ok(t) => Disc::V5(t),
            Err(e) => fatalf(e),
        }
    } else {
        match discover::listen_v4(conn.clone(), ln, cfg) {
            Ok(t) => Disc::V4(t),
            Err(e) => fatalf(e),
        }
    };
    // select {}
    rt.block_on(std::future::pending::<()>());
}
