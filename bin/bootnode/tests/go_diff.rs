//! Differential tests of the Rust `bootnode` against the Go `cmd/bootnode` binary: usage text,
//! flag errors, `Fatal:` messages, exit codes, key files and the start-up output.
//!
//! The Go binary is looked up at `QUORUM_GO_BOOTNODE`, else in the project toolchain directory;
//! the tests fail when it is missing unless `QUORUM_NO_GO_ORACLE=1` is set (printed skip).

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const RUST: &str = env!("CARGO_BIN_EXE_bootnode");
const DEFAULT_GO: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/bootnode";
const KEY: &str = "4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";

fn go_bin() -> Option<PathBuf> {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIP: QUORUM_NO_GO_ORACLE=1, Go bootnode oracle not used");
        return None;
    }
    let p = PathBuf::from(std::env::var("QUORUM_GO_BOOTNODE").unwrap_or_else(|_| DEFAULT_GO.into()));
    assert!(p.exists(), "Go bootnode oracle missing at {} (set QUORUM_GO_BOOTNODE or QUORUM_NO_GO_ORACLE=1)", p.display());
    Some(p)
}

#[derive(Debug, PartialEq, Eq)]
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn command(bin: &str, args: &[String]) -> Command {
    let mut c = Command::new(bin);
    c.arg0("bootnode").args(args).stdin(Stdio::null());
    c
}

fn run(bin: &str, args: &[String]) -> Out {
    let o = command(bin, args).output().unwrap();
    Out { code: o.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&o.stdout).into(), stderr: String::from_utf8_lossy(&o.stderr).into() }
}

/// Runs with stdout and stderr being the same file; returns (code, file content).
fn run_merged(bin: &str, args: &[String]) -> (i32, String) {
    let dir = tempdir("merged");
    let path = dir.join("out");
    let f = std::fs::File::create(&path).unwrap();
    let st = command(bin, args).stdout(f.try_clone().unwrap()).stderr(f).status().unwrap();
    (st.code().unwrap_or(-1), std::fs::read_to_string(path).unwrap())
}

fn tempdir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("bootnode-test-{}-{}-{tag}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// Replaces `[MM-DD|HH:MM:SS.mmm]` and the discovery port.
fn mask(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let mut l = line.to_string();
        if let Some(i) = l.find('[') {
            if let Some(j) = l[i..].find(']') {
                let t = &l[i + 1..i + j];
                if t.len() == 18 && t.as_bytes()[2] == b'-' && t.as_bytes()[5] == b'|' {
                    l.replace_range(i + 1..i + j, "TS");
                }
            }
        }
        if let Some(i) = l.find("?discport=") {
            let rest = &l[i + 10..];
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            l.replace_range(i + 10..i + 10 + digits, "PORT");
        }
        for key in ["extport=", "intport="] {
            if let Some(i) = l.find(key) {
                let rest = &l[i + key.len()..];
                let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                l.replace_range(i + key.len()..i + key.len() + digits, "PORT");
            }
        }
        out.push_str(&l);
        out.push('\n');
    }
    out
}

/// Like `run`, for a program that may keep running (a wildcard UDP bind next to another
/// wildcard socket succeeds on some systems): killed after 3 s, reported as code -9.
fn run_limited(bin: &str, args: &[String]) -> Out {
    let mut child: Child = command(bin, args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let o = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stdout.read_to_end(&mut v);
        v
    });
    let e = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stderr.read_to_end(&mut v);
        v
    });
    let start = std::time::Instant::now();
    let code = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st.code().unwrap_or(-1);
        }
        if start.elapsed() > Duration::from_secs(3) {
            let _ = child.kill();
            let _ = child.wait();
            break -9;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Out { code, stdout: String::from_utf8_lossy(&o.join().unwrap()).into(), stderr: mask(&String::from_utf8_lossy(&e.join().unwrap())) }
}

fn compare(go: &str, args: &[String]) {
    let (g, r) = (run(go, args), run(RUST, args));
    assert_eq!(r, g, "args {args:?}");
}

#[test]
fn flags_and_fatal_errors_match_go() {
    let Some(go) = go_bin() else { return };
    let go = go.to_str().unwrap();
    let dir = tempdir("flags");
    let d = dir.to_str().unwrap();
    let short = dir.join("short");
    std::fs::write(&short, "abcd").unwrap();
    let good = dir.join("good");
    std::fs::write(&good, KEY).unwrap();
    let nl = dir.join("nl");
    std::fs::write(&nl, format!("{KEY}\n")).unwrap();
    let nl2 = dir.join("nl2");
    std::fs::write(&nl2, format!("{KEY}\n\n")).unwrap();
    let nl3 = dir.join("nl3");
    std::fs::write(&nl3, format!("{KEY}\n\n\n")).unwrap();
    let crlf = dir.join("crlf");
    std::fs::write(&crlf, format!("{KEY}\r\n")).unwrap();
    let badchar = dir.join("badchar");
    std::fs::write(&badchar, "zz".to_string() + &KEY[2..]).unwrap();
    let zero = dir.join("zero");
    std::fs::write(&zero, "0".repeat(64)).unwrap();
    let empty = dir.join("empty");
    std::fs::write(&empty, "").unwrap();
    let missing = dir.join("missing");
    let p = |x: &PathBuf| x.to_str().unwrap().to_string();

    let mut cases: Vec<Vec<String>> = vec![
        s(&[]),
        s(&["-h"]),
        s(&["-help"]),
        s(&["--help"]),
        s(&["--h"]),
        s(&["-h=true"]),
        s(&["-bogus"]),
        s(&["--bogus=1"]),
        s(&["-verbosity", "x"]),
        s(&["-verbosity"]),
        s(&["-verbosity="]),
        s(&["-verbosity", "99999999999999999999"]),
        s(&["-verbosity", "0x3", "-writeaddress", "-nodekeyhex", KEY]),
        s(&["-v5=zz"]),
        s(&["-v5=", "-nodekeyhex", KEY]),
        s(&["-writeaddress=maybe"]),
        s(&["---x"]),
        s(&["-=x"]),
        s(&["-"]),
        s(&["--"]),
        s(&["-addr"]),
        s(&["-nat", "foo"]),
        s(&["-nat", "extip"]),
        s(&["-nat", "extip:zz"]),
        s(&["-nat", "extip:1.2.3.4", "-writeaddress", "-nodekeyhex", KEY]),
        s(&["-nodekey", "a", "-nodekeyhex", "b"]),
        s(&["-nodekeyhex", "zz"]),
        s(&["-nodekeyhex", "00"]),
        s(&["-nodekeyhex", &KEY[..63]]),
        s(&["-nodekeyhex", &format!("0x{KEY}")]),
        s(&["-nodekeyhex", &"00".repeat(32)]),
        s(&["-nodekeyhex", &"ff".repeat(32)]),
        s(&["-nodekeyhex", KEY, "-writeaddress"]),
        s(&["-writeaddress", "-nodekeyhex", KEY, "extra", "args"]),
        s(&["-nodekeyhex", KEY, "-writeaddress", "-v5", "-verbosity", "5", "-vmodule", "a=1"]),
        s(&["-nodekey", &p(&good), "-writeaddress"]),
        s(&["-nodekey", &p(&nl), "-writeaddress"]),
        s(&["-nodekey", &p(&nl2), "-writeaddress"]),
        s(&["-nodekey", &p(&nl3), "-writeaddress"]),
        s(&["-nodekey", &p(&crlf), "-writeaddress"]),
        s(&["-nodekey", &p(&short)]),
        s(&["-nodekey", &p(&badchar)]),
        s(&["-nodekey", &p(&zero)]),
        s(&["-nodekey", &p(&empty)]),
        s(&["-nodekey", &p(&missing)]),
        s(&["-nodekey", d]),
        s(&["-nodekeyhex", KEY, "-netrestrict", "1.2.3.4/33"]),
        s(&["-nodekeyhex", KEY, "-netrestrict", "garbage"]),
        s(&["-nodekeyhex", KEY, "-netrestrict", "10.0.0.0/8,zz"]),
        s(&["-nodekeyhex", KEY, "-addr", "foo"]),
        s(&["-nodekeyhex", KEY, "-addr", "1.2.3.4"]),
        s(&["-nodekeyhex", KEY, "-addr", "a:b:c"]),
        s(&["-nodekeyhex", KEY, "-addr", ":99999"]),
        s(&["-nodekeyhex", KEY, "-addr", ":xx"]),
        s(&["-nodekeyhex", KEY, "-addr", "nosuchhost.invalid:1"]),
        s(&["-nodekeyhex", KEY, "-addr", "[::1"]),
        s(&["-nodekeyhex", KEY, "-addr", "[::1]x:1"]),
        s(&["-nodekeyhex", KEY, "-addr", "1.2.3.4:5:6"]),
        s(&["-nodekeyhex", KEY, "-addr", "1.2.3.4:-1"]),
        s(&["-nodekeyhex", KEY, "-addr", "203.0.113.5:30301"]),
        s(&["-genkey", &format!("{d}/nonexistent-dir/key")]),
        s(&["-genkey", d]),
    ];
    // "--" followed by flags must stop flag parsing.
    cases.push(s(&["--", "-bogus"]));
    for c in &cases {
        compare(go, c);
    }
    // The same texts when stdout and stderr are one file (utils.Fatalf writes once).
    for c in [s(&[]), s(&["-nat", "foo"]), s(&["-nodekeyhex", "zz"]), s(&["-bogus"]), s(&["-h"]), s(&["-nodekeyhex", KEY, "-writeaddress"])] {
        assert_eq!(run_merged(RUST, &c), run_merged(go, &c), "merged {c:?}");
    }
}

#[test]
fn genkey_writes_a_go_key_file() {
    let Some(go) = go_bin() else { return };
    let go = go.to_str().unwrap();
    let dir = tempdir("genkey");
    for (name, bin) in [("rust", RUST), ("go", go)] {
        let f = dir.join(name);
        let o = run(bin, &s(&["-genkey", f.to_str().unwrap()]));
        assert_eq!((o.code, o.stdout.as_str(), o.stderr.as_str()), (0, "", ""), "{name}");
        let content = std::fs::read_to_string(&f).unwrap();
        assert_eq!(content.len(), 64, "{name}: key file is 64 hex characters without newline");
        assert!(content.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{name}");
        // -genkey -writeaddress prints the address of the new key, which both binaries then
        // reproduce from the file.
        let g2 = dir.join(format!("{name}2"));
        let o = run(bin, &s(&["-genkey", g2.to_str().unwrap(), "-writeaddress"]));
        assert_eq!(o.code, 0);
        assert_eq!(o.stdout.len(), 129, "{name}: 128 hex chars and a newline");
        for other in [RUST, go] {
            let w = run(other, &s(&["-nodekey", g2.to_str().unwrap(), "-writeaddress"]));
            assert_eq!(w.stdout, o.stdout, "{name} key file read by {other}");
        }
    }
    // An existing file is truncated and keeps its mode (os.WriteFile semantics).
    let f = dir.join("existing");
    std::fs::write(&f, "x".repeat(200)).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(run(RUST, &s(&["-genkey", f.to_str().unwrap()])).code, 0);
    assert_eq!(std::fs::read_to_string(&f).unwrap().len(), 64);
    assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o644);
}

/// Starts the binary, collects its three start-up lines and the log for `wait`, kills it.
fn start_and_collect(bin: &str, args: &[String], wait: Duration) -> Out {
    let mut child: Child = command(bin, args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let t = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stderr.read_to_end(&mut v);
        v
    });
    let mut out = Vec::new();
    let mut buf = [0u8; 512];
    while out.iter().filter(|&&b| b == b'\n').count() < 3 {
        let n = stdout.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    std::thread::sleep(wait);
    let _ = child.kill();
    let status = child.wait().unwrap();
    let err = t.join().unwrap();
    Out { code: if status.code().is_none() { -9 } else { status.code().unwrap() }, stdout: String::from_utf8_lossy(&out).into(), stderr: String::from_utf8_lossy(&err).into() }
}

#[test]
fn startup_output_matches_go() {
    let Some(go) = go_bin() else { return };
    let go = go.to_str().unwrap();
    let cases = [
        s(&["-nodekeyhex", KEY, "-addr", "127.0.0.1:0"]),
        s(&["-nodekeyhex", KEY, "-addr", "127.0.0.1:0", "-v5"]),
        s(&["-nodekeyhex", KEY, "-addr", ":0"]),
        s(&["-nodekeyhex", KEY, "-addr", "0.0.0.0:0", "-verbosity", "4"]),
        s(&["-nodekeyhex", KEY, "-addr", "[::1]:0", "-netrestrict", "::1/128"]),
        s(&["-nodekeyhex", KEY, "-addr", "localhost:0"]),
        s(&["-nodekeyhex", KEY, "-addr", "0.0.0.0:0", "-nat", "extip:203.0.113.7"]),
        s(&["-nodekeyhex", KEY, "-addr", "127.0.0.1:0", "-nat", "extip:203.0.113.7", "-v5"]),
        s(&["-nodekeyhex", KEY, "-addr", "127.0.0.1:0", "-verbosity", "5", "-vmodule", "foo=5"]),
        s(&["-nodekeyhex", KEY, "-addr", "127.0.0.1:0", "-verbosity", "0"]),
    ];
    for c in &cases {
        let (g, r) = (start_and_collect(go, c, Duration::from_millis(400)), start_and_collect(RUST, c, Duration::from_millis(400)));
        assert_eq!(g.stdout.lines().count(), 3, "go output for {c:?}: {g:?}");
        assert_eq!((r.code, mask(&r.stdout), mask(&r.stderr)), (g.code, mask(&g.stdout), mask(&g.stderr)), "args {c:?}");
    }
}

#[test]
fn listen_errors_match_go() {
    let Some(go) = go_bin() else { return };
    let go = go.to_str().unwrap();
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    for addr in [format!("127.0.0.1:{port}"), format!("localhost:{port}")] {
        compare(go, &s(&["-nodekeyhex", KEY, "-addr", &addr]));
    }
    // Address not assigned to this host.
    compare(go, &s(&["-nodekeyhex", KEY, "-addr", "203.0.113.5:30301"]));
    // The in-use error names a nil-IP address in Go's ":port" form; checked on a wildcard bind.
    let wild = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let wport = wild.local_addr().unwrap().port();
    let (g, r) = (run_limited(go, &s(&["-nodekeyhex", KEY, "-addr", &format!(":{wport}")])), run_limited(RUST, &s(&["-nodekeyhex", KEY, "-addr", &format!(":{wport}")])));
    assert_eq!((r.code, mask(&r.stdout), r.stderr.clone()), (g.code, mask(&g.stdout), g.stderr.clone()));
    drop(sock);
    drop(wild);
    let _ = std::io::stdout().flush();
}
