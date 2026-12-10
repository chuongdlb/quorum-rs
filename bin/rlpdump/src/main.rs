//! Port of Go `cmd/rlpdump`: a pretty-printer for RLP data.
//!
//! Output, error texts and exit codes follow the Go program, including the behaviour of
//! Go's `flag` package (single or double dash, `-name=value`, help, usage text).

use quorum_common::math::go_quote;
use quorum_rlp::{Error, Kind, Stream};
use std::ffi::OsString;
use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::process::exit;
use std::rc::Rc;

#[derive(Default)]
struct Flags {
    hex: String,
    noascii: bool,
    single: bool,
    /// Positional arguments, kept as the operating system passed them.
    args: Vec<OsString>,
}

fn usage(prog: &str) {
    // flag.Usage as set in the Go program, followed by flag.PrintDefaults().
    eprintln!("Usage: {prog} [-noascii] [-hex <data>] [filename]");
    eprint!(
        "  -hex string\n    \tdump given hex data\n  -noascii\n    \tdon't print ASCII strings readably\n  -single\n    \tprint only the first element, discard the rest\n"
    );
    eprintln!("\nDumps RLP data from the given file in readable form.\nIf the filename is omitted, data is read from stdin.");
}

/// Go `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Go `flag.Parse()` with `ExitOnError` for the three flags of this program.
fn parse_flags(prog: &str, os_args: Vec<OsString>) -> Flags {
    let mut f = Flags::default();
    // Flag names and values are compared as text; a positional argument that is not valid
    // UTF-8 keeps its original bytes (see `f.args`).
    let mut args: Vec<String> = os_args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let total = args.len();
    let fail = |msg: String| -> ! {
        eprintln!("{msg}");
        usage(prog);
        exit(2)
    };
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
            fail(format!("bad flag syntax: {s}"));
        }
        args.pop();
        let mut value: Option<String> = None;
        // equals cannot be first
        if let Some(i) = name.bytes().skip(1).position(|c| c == b'=') {
            let i = i + 1;
            value = Some(name[i + 1..].to_string());
            name.truncate(i);
        }
        match name.as_str() {
            "noascii" | "single" => {
                let v = match &value {
                    Some(v) => match parse_bool(v) {
                        Some(v) => v,
                        None => fail(format!("invalid boolean value {} for -{name}: parse error", go_quote(v))),
                    },
                    None => true,
                };
                if name == "noascii" {
                    f.noascii = v;
                } else {
                    f.single = v;
                }
            }
            "hex" => {
                if value.is_none() {
                    value = args.pop();
                }
                match value {
                    Some(v) => f.hex = v,
                    None => fail(format!("flag needs an argument: -{name}")),
                }
            }
            "help" | "h" => {
                usage(prog);
                exit(0)
            }
            _ => fail(format!("flag provided but not defined: -{name}")),
        }
    }
    f.args = os_args[total - args.len()..].to_vec();
    f
}

/// Go `encoding/hex.DecodeString` including its error texts.
fn go_hex_decode(src: &[u8]) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    fn invalid(c: u8) -> String {
        // fmt "%#U" of rune(c): the quoted character is added only for printable runes.
        let printable = matches!(c, 0x20..=0x7e | 0xa1..=0xac | 0xae..=0xff);
        if printable {
            format!("encoding/hex: invalid byte: U+{:04X} '{}'", c, c as char)
        } else {
            format!("encoding/hex: invalid byte: U+{:04X}", c)
        }
    }
    let mut out = Vec::with_capacity(src.len() / 2);
    for pair in src.chunks_exact(2) {
        let a = val(pair[0]).ok_or_else(|| invalid(pair[0]))?;
        let b = val(pair[1]).ok_or_else(|| invalid(pair[1]))?;
        out.push(a << 4 | b);
    }
    if src.len() % 2 == 1 {
        let last = src[src.len() - 1];
        if val(last).is_none() {
            return Err(invalid(last));
        }
        return Err("encoding/hex: odd length hex string".to_string());
    }
    Ok(out)
}

/// Text of Go `syscall.Errno.Error()`: the C library message with a lower-case first letter
/// (unless the word is an acronym), without Rust's " (os error N)" suffix.
fn go_errno_text(e: &io::Error) -> String {
    let s = e.to_string();
    let s = match s.rfind(" (os error ") {
        Some(i) => &s[..i],
        None => &s[..],
    };
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(a), Some(b)) if a.is_ascii_uppercase() && b.is_ascii_lowercase() => {
            format!("{}{}", a.to_ascii_lowercase(), &s[1..])
        }
        _ => s.to_string(),
    }
}

/// Reader that remembers the last I/O error so it can be reported as Go's `*fs.PathError`
/// (`read <name>: <errno text>`).
struct Tracked<R> {
    inner: R,
    last_err: Rc<Cell<Option<String>>>,
}

impl<R: Read> Read for Tracked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.last_err.set(Some(go_errno_text(&e)));
                    return Err(e);
                }
                ok => return ok,
            }
        }
    }
}

fn is_ascii(b: &[u8]) -> bool {
    b.iter().all(|&c| (32..=126).contains(&c))
}

fn ws(out: &mut Vec<u8>, n: usize) {
    for _ in 0..n {
        out.extend_from_slice(b"  ");
    }
}

/// Go `dump`. Output is collected in `out`; the caller flushes it before reporting errors so
/// that partial output appears as in Go, which writes to stdout unbuffered.
fn dump<R: Read>(s: &mut Stream<R>, depth: usize, noascii: bool, out: &mut Vec<u8>) -> Result<(), Error> {
    let (kind, size) = s.kind()?;
    match kind {
        Kind::Byte | Kind::String => {
            let str = s.bytes()?;
            ws(out, depth);
            if str.is_empty() || (!noascii && is_ascii(&str)) {
                // fmt "%q": only '"' and '\\' need escaping in the printable ASCII range.
                out.push(b'"');
                for &c in &str {
                    if c == b'"' || c == b'\\' {
                        out.push(b'\\');
                    }
                    out.push(c);
                }
                out.push(b'"');
            } else {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                for &c in &str {
                    out.push(HEX[(c >> 4) as usize]);
                    out.push(HEX[(c & 15) as usize]);
                }
            }
        }
        Kind::List => {
            let _ = s.list();
            let res = dump_list(s, depth, size, noascii, out);
            let _ = s.list_end(); // Go: defer s.ListEnd(), result ignored
            res?;
        }
    }
    Ok(())
}

fn dump_list<R: Read>(s: &mut Stream<R>, depth: usize, size: u64, noascii: bool, out: &mut Vec<u8>) -> Result<(), Error> {
    if size == 0 {
        ws(out, depth);
        out.extend_from_slice(b"[]");
        return Ok(());
    }
    ws(out, depth);
    out.extend_from_slice(b"[\n");
    let mut i = 0u64;
    loop {
        if i > 0 {
            out.extend_from_slice(b",\n");
        }
        match dump(s, depth + 1, noascii, out) {
            Err(Error::TooFewElements) => break, // rlp.EOL
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        i += 1;
    }
    ws(out, depth);
    out.push(b']');
    Ok(())
}

fn flush(out: &mut Vec<u8>) {
    let mut so = io::stdout().lock();
    let _ = so.write_all(out);
    let _ = so.flush();
    out.clear();
}

fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    exit(1)
}

fn run<R: Read>(mut s: Stream<R>, f: &Flags, name: &str, last_err: &Cell<Option<String>>) {
    let mut out = Vec::with_capacity(1 << 16);
    loop {
        match dump(&mut s, 0, f.noascii, &mut out) {
            Err(Error::Eof) => break,
            Err(e) => {
                flush(&mut out);
                match (&e, last_err.take()) {
                    (Error::Io(..), Some(text)) => die(&format!("read {name}: {text}")),
                    _ => die(&e.to_string()),
                }
            }
            Ok(()) => {}
        }
        out.push(b'\n');
        if out.len() >= 1 << 16 {
            flush(&mut out);
        }
        if f.single {
            break;
        }
    }
    flush(&mut out);
}

fn main() {
    // Go programs die from SIGPIPE when stdout or stderr is a closed pipe; Rust ignores the
    // signal by default.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let mut argv = std::env::args_os();
    let prog = argv.next().unwrap_or_default().to_string_lossy().into_owned();
    let f = parse_flags(&prog, argv.collect());
    let last_err = Rc::new(Cell::new(None));

    if !f.hex.is_empty() {
        let h = f.hex.strip_prefix("0x").unwrap_or(&f.hex);
        let data = match go_hex_decode(h.as_bytes()) {
            Ok(d) => d,
            Err(e) => die(&e),
        };
        // Go: a *bytes.Reader gets an automatic input limit equal to its length.
        run(Stream::from_bytes(&data, 0), &f, "", &last_err);
    } else if f.args.is_empty() {
        let r = Tracked { inner: io::stdin(), last_err: last_err.clone() };
        run(Stream::new(BufReader::with_capacity(4096, r), 0), &f, "/dev/stdin", &last_err);
    } else if f.args.len() == 1 {
        let name = f.args[0].to_string_lossy().into_owned();
        let fd = match File::open(&f.args[0]) {
            Ok(fd) => fd,
            Err(e) => die(&format!("open {name}: {}", go_errno_text(&e))),
        };
        let r = Tracked { inner: fd, last_err: last_err.clone() };
        run(Stream::new(BufReader::with_capacity(4096, r), 0), &f, &name, &last_err);
    } else {
        eprintln!("Error: too many arguments");
        usage(&prog);
        exit(2)
    }
}
