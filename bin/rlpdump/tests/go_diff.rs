//! Differential tests of the Rust `rlpdump` against Go `cmd/rlpdump`.
//!
//! `matches_checked_in_go_vectors` compares against outputs recorded from the Go binary
//! (`tests/data/go_vectors.tsv`, one line per case of [`cases`]). `matches_go_oracle` runs
//! the Go binary live on the same cases plus a larger random set; it needs the oracle at
//! `QUORUM_GO_RLPDUMP` (default: the project toolchain directory) and fails if it is missing.
//! Regenerate the vector file with `RLPDUMP_WRITE_VECTORS=1 cargo test -p quorum-rlpdump`.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEFAULT_GO: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/rlpdump";
const RUST: &str = env!("CARGO_BIN_EXE_rlpdump");

/// Placeholder in arguments that is replaced by the per-run scratch directory.
const DIR: &str = "@DIR@";

#[derive(Clone, Debug)]
struct Case {
    args: Vec<String>,
    stdin: Vec<u8>,
    /// Content of `@DIR@/in.rlp`, if the case reads a file.
    file: Option<Vec<u8>>,
}

#[derive(PartialEq, Eq, Debug, Clone)]
struct Outcome {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn header(out: &mut Vec<u8>, len: usize, list: bool) {
    let (short, long) = if list { (0xc0u8, 0xf7u8) } else { (0x80, 0xb7) };
    if len < 56 {
        out.push(short + len as u8);
    } else {
        let be = (len as u64).to_be_bytes();
        let skip = be.iter().take_while(|&&b| b == 0).count();
        out.push(long + (8 - skip) as u8);
        out.extend_from_slice(&be[skip..]);
    }
}

fn gen_value(r: &mut Rng, depth: u32, out: &mut Vec<u8>) {
    let pick = r.below(10);
    if pick < 3 && depth < 4 {
        let n = r.below(7);
        let mut body = Vec::new();
        for _ in 0..n {
            gen_value(r, depth + 1, &mut body);
        }
        header(out, body.len(), true);
        out.extend_from_slice(&body);
        return;
    }
    let len = match r.below(12) {
        0 => 0,
        1 => 1,
        2 => 55,
        3 => 56,
        4 => 256 + r.below(80) as usize,
        _ => r.below(70) as usize,
    };
    let ascii = r.below(2) == 0;
    let s: Vec<u8> = (0..len)
        .map(|_| if ascii { 32 + r.below(95) as u8 } else { r.below(256) as u8 })
        .collect();
    if s.len() == 1 && s[0] < 0x80 {
        out.push(s[0]);
    } else {
        header(out, s.len(), false);
        out.extend_from_slice(&s);
    }
}

fn gen_stream(r: &mut Rng) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..1 + r.below(3) {
        gen_value(r, 0, &mut out);
    }
    out
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn hex_case(flags: &[&str], data: &[u8]) -> Case {
    let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
    args.push("-hex".into());
    args.push(hexs(data));
    Case { args, stdin: Vec::new(), file: None }
}

fn cli(args: &[&str], stdin: &[u8]) -> Case {
    Case { args: args.iter().map(|s| s.to_string()).collect(), stdin: stdin.to_vec(), file: None }
}

/// Deterministic case list. `random` scales the number of generated inputs.
fn cases(random: u64) -> Vec<Case> {
    let mut v = Vec::new();
    let sample = unhex("f84a8568656c6c6fc0c3010203b8413030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303030303080");

    // Command line handling (Go `flag` package) and input selection.
    v.push(cli(&[], b""));
    v.push(cli(&[], &sample));
    v.push(cli(&["-h"], b""));
    v.push(cli(&["-help"], b""));
    v.push(cli(&["--help"], b""));
    v.push(cli(&["-h=1"], b""));
    v.push(cli(&["-x"], b""));
    v.push(cli(&["--unknown=3", "-hex", "c0"], b""));
    v.push(cli(&["--"], &sample));
    v.push(cli(&["-"], &sample));
    v.push(cli(&["---x"], b""));
    v.push(cli(&["-=x"], b""));
    v.push(cli(&["--=x"], b""));
    v.push(cli(&["-hex"], b""));
    v.push(cli(&["-hex="], &sample));
    v.push(cli(&["-hex", ""], &sample));
    v.push(cli(&["-hex", "0x"], &sample));
    v.push(cli(&["-hex=0xc0"], b""));
    v.push(cli(&["--hex=c0"], b""));
    v.push(cli(&["--hex", "0XC0"], b""));
    v.push(cli(&["-hex", "zz"], b""));
    v.push(cli(&["-hex", "0xabc"], b""));
    v.push(cli(&["-hex", "0xabg"], b""));
    v.push(cli(&["-hex", "0xg1"], b""));
    v.push(cli(&["-hex", "0x1g"], b""));
    v.push(cli(&["-hex", "é"], b""));
    v.push(cli(&["-hex", "ab\u{1}c"], b""));
    v.push(cli(&["-hex", "ab\u{a0}"], b""));
    v.push(cli(&["-hex", "0x0x00"], b""));
    v.push(cli(&["-hex", " c0"], b""));
    v.push(cli(&["-hex", "-noascii"], b""));
    v.push(cli(&["-hex", "c0", "-hex", "c180"], b""));
    v.push(cli(&["-hex", "c0", "extra", "more"], b""));
    v.push(cli(&["-noascii=maybe"], b""));
    v.push(cli(&["-noascii="], b""));
    v.push(cli(&["-noascii=\"q\\\n"], b""));
    v.push(cli(&["-single=2"], b""));
    for b in ["1", "t", "T", "TRUE", "true", "True", "0", "f", "F", "FALSE", "false", "False", "tRUE", "yes"] {
        v.push(cli(&[&format!("-noascii={b}"), "-hex", "c58568656c6c6f"], b""));
        v.push(cli(&[&format!("--single={b}"), "-hex", "8180c0"], b""));
    }
    v.push(cli(&["-noascii", "true", "-hex", "c0"], b""));
    v.push(cli(&["a", "b"], b""));
    v.push(cli(&["a", "-noascii"], b""));
    v.push(cli(&["--", "-noascii"], b""));
    v.push(cli(&["--", "a", "b"], b""));
    v.push(cli(&[&format!("{DIR}/missing.rlp")], b""));
    v.push(cli(&[DIR], b""));
    v.push(cli(&[""], b""));
    v.push(cli(&["-single", "-noascii", "--", "-"], &sample));
    for flags in [&[][..], &["-noascii"], &["-single"], &["-noascii", "-single"]] {
        let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
        args.push(format!("{DIR}/in.rlp"));
        let mut twice = sample.clone();
        twice.extend_from_slice(&sample);
        v.push(Case { args, stdin: Vec::new(), file: Some(twice) });
    }
    v.push(Case { args: vec![format!("{DIR}/in.rlp")], stdin: Vec::new(), file: Some(Vec::new()) });

    // Hand-written encodings: canonical forms, non-canonical sizes, overflow, nesting.
    for h in [
        "", "00", "7f", "80", "8100", "817f", "8180", "81ff", "8200", "83646f67", "b7", "b800", "b801", "b838", "b90000",
        "b90100", "ba010000", "bf", "bfffffffffffffffff", "bf0000000000000001", "c0", "c100", "c180", "c1c0", "c2c0",
        "c1c1", "c3c0", "c382", "c88363617483646f67", "f7", "f800", "f838", "f90000", "f90001", "ff",
        "ffffffffffffffffff", "ff00000000000000", "c0c0c0", "c080", "80c0", "c0ff", "c22220", "c15c", "c122",
        "c9c8c7c6c5c4c3c2c1c0", "c483646f", "c58364", "c5836465", "f8020001", "f83800", "8f000102030405060708090a0b0c0d0e",
        "9020212223242526272829307e7f414243", "e1a000000000000000000000000000000000000000000000000000000000000000",
        "c7c0c1c0c3c0c1c0", "c2817f", "c28100", "c3b800", "c3f800c0", "c2f8",
    ] {
        let d = unhex(h);
        v.push(hex_case(&[], &d));
        v.push(hex_case(&["-noascii"], &d));
        if !d.is_empty() && d.len() < 6 && d[0] != 0xbf && d[0] != 0xff && d[0] != 0xba && d[0] != 0xb9 && d[0] != 0xb8 {
            v.push(cli(&[], &d));
        }
    }

    // Random valid streams and damaged versions of them.
    let mut r = Rng(0x9E3779B97F4A7C15);
    for i in 0..random {
        let s = gen_stream(&mut r);
        let flags: &[&str] = match i % 4 {
            0 => &[],
            1 => &["-noascii"],
            2 => &["-single"],
            _ => &["-noascii", "-single"],
        };
        v.push(hex_case(flags, &s));
        // truncated
        let cut = r.below(s.len() as u64 + 1) as usize;
        v.push(hex_case(flags, &s[..cut]));
        // one byte changed
        let mut m = s.clone();
        if !m.is_empty() {
            let at = r.below(m.len() as u64) as usize;
            m[at] = r.below(256) as u8;
        }
        v.push(hex_case(flags, &m));
        // random bytes
        let n = r.below(40) as usize;
        let junk: Vec<u8> = (0..n).map(|_| r.below(256) as u8).collect();
        v.push(hex_case(flags, &junk));
        // The unlimited (stdin/file) path only gets valid input and truncations of it:
        // damaged size fields there make Go allocate the declared size.
        if i % 3 == 0 {
            let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
            v.push(Case { args: args.clone(), stdin: s.clone(), file: None });
            v.push(Case { args: args.clone(), stdin: s[..cut].to_vec(), file: None });
            args.push(format!("{DIR}/in.rlp"));
            v.push(Case { args, stdin: Vec::new(), file: Some(s[..cut].to_vec()) });
        }
    }
    v
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rlpdump-diff-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs `bin` on the case. `argv[0]` and the scratch directory are the same for both
/// implementations, so usage and path texts compare byte for byte.
fn run(bin: &str, c: &Case, dir: &Path) -> Outcome {
    let file = dir.join("in.rlp");
    match &c.file {
        Some(data) => std::fs::write(&file, data).unwrap(),
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
    let args: Vec<String> = c.args.iter().map(|a| a.replace(DIR, dir.to_str().unwrap())).collect();
    let mut child = Command::new(bin)
        .arg0("rlpdump")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let data = c.stdin.clone();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().unwrap();
    w.join().unwrap();
    let d = dir.to_str().unwrap().as_bytes();
    Outcome { code: out.status.code().unwrap_or(-1), stdout: replace(&out.stdout, d), stderr: replace(&out.stderr, d) }
}

/// Replaces the scratch directory in program output by the placeholder.
fn replace(hay: &[u8], needle: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(DIR.as_bytes());
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

fn go_bin() -> String {
    let p = std::env::var("QUORUM_GO_RLPDUMP").unwrap_or_else(|_| DEFAULT_GO.to_string());
    assert!(Path::new(&p).exists(), "Go oracle rlpdump not found at {p} (set QUORUM_GO_RLPDUMP)");
    p
}

fn vector_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/go_vectors.tsv")
}

const VECTOR_RANDOM: u64 = 60;

#[test]
fn matches_go_oracle() {
    let go = go_bin();
    let dir = scratch("live");
    let all = cases(400);
    let mut kinds = std::collections::BTreeMap::new();
    for (i, c) in all.iter().enumerate() {
        let want = run(&go, c, &dir);
        let got = run(RUST, c, &dir);
        assert_eq!(got, want, "case {i}: {c:?}\n go stderr: {}\nrust stderr: {}", String::from_utf8_lossy(&want.stderr), String::from_utf8_lossy(&got.stderr));
        *kinds.entry(want.code).or_insert(0usize) += 1;
    }
    // The case set must exercise success, data errors and usage errors.
    assert!(kinds.get(&0).copied().unwrap_or(0) > 300, "{kinds:?}");
    assert!(kinds.get(&1).copied().unwrap_or(0) > 300, "{kinds:?}");
    assert!(kinds.get(&2).copied().unwrap_or(0) > 10, "{kinds:?}");

    if std::env::var("RLPDUMP_WRITE_VECTORS").is_ok() {
        let mut out = String::new();
        for c in cases(VECTOR_RANDOM) {
            let o = run(&go, &c, &dir);
            out.push_str(&format!("{}\t{}\t{}\n", o.code, hexs(&o.stdout), hexs(&o.stderr)));
        }
        std::fs::create_dir_all(vector_file().parent().unwrap()).unwrap();
        std::fs::write(vector_file(), out).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matches_checked_in_go_vectors() {
    let text = std::fs::read_to_string(vector_file()).expect("tests/data/go_vectors.tsv (written by the Go oracle run)");
    let lines: Vec<&str> = text.lines().collect();
    let all = cases(VECTOR_RANDOM);
    assert_eq!(lines.len(), all.len(), "vector file does not match the case list; regenerate it");
    let dir = scratch("vec");
    for (i, (c, line)) in all.iter().zip(lines).enumerate() {
        let mut f = line.split('\t');
        let want = Outcome {
            code: f.next().unwrap().parse().unwrap(),
            stdout: unhex(f.next().unwrap()),
            stderr: unhex(f.next().unwrap()),
        };
        let got = run(RUST, c, &dir);
        assert_eq!(got, want, "case {i}: {c:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A closed stdout pipe ends the Go program with SIGPIPE; so must the port.
#[test]
fn dies_from_sigpipe_like_go() {
    use std::os::unix::process::ExitStatusExt;
    // 0xc6 is a 6-byte list containing the 5-byte string "hello": valid RLP, so the
    // printer keeps writing until the closed pipe raises SIGPIPE.
    let mut big = Vec::new();
    for _ in 0..200_000 {
        big.extend_from_slice(&[0xc6, 0x85, b'h', b'e', b'l', b'l', b'o']);
    }
    let dir = scratch("pipe");
    let file = dir.join("big.rlp");
    std::fs::write(&file, &big).unwrap();
    let mut bins = vec![RUST.to_string()];
    bins.push(go_bin());
    for bin in bins {
        let mut child = Command::new(&bin).arg(&file).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        drop(child.stdout.take()); // close the read end
        let out = child.wait_with_output().unwrap();
        let st = out.status;
        assert_eq!(st.signal(), Some(13), "{bin}: {st:?} stderr={:?}", String::from_utf8_lossy(&out.stderr));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
