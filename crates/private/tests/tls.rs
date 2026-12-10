//! TLS transport of `common/http.CreateClient` (`newTLSConfig`, `loadRootCaCerts`) against a
//! real Go `crypto/tls` HTTPS server (`ptmoracle tlsserver`), with and without client
//! certificate verification.

use quorum_common::http as cfgmod;
use quorum_private::http::create_client;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};

/// PORTING.md rule 11: the only allowed opt-out of the Go oracle tests.
fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): needs the Go oracle");
        return true;
    }
    false
}

fn oracle() -> PathBuf {
    let p = PathBuf::from(std::env::var("QUORUM_PTM_ORACLE").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/chain/ptmoracle/ptmoracle".into()));
    assert!(p.exists(), "Go oracle {} is missing", p.display());
    p
}

struct GoTls {
    child: Child,
    _stdin: ChildStdin,
    port: u16,
    dir: PathBuf,
}

impl Drop for GoTls {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn start(mode: &str) -> GoTls {
    let dir = std::env::temp_dir().join(format!("qptm-tls-{}-{}-{}", std::process::id(), mode, COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    let mut child = Command::new(oracle()).args(["tlsserver", dir.to_str().unwrap(), mode]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let stdin = child.stdin.take().unwrap();
    GoTls { child, _stdin: stdin, port: line.trim().parse().expect("oracle prints its port"), dir }
}

impl GoTls {
    fn file(&self, n: &str) -> String {
        self.dir.join(n).to_string_lossy().into_owned()
    }

    fn cfg(&self) -> cfgmod::Config {
        let mut c = cfgmod::default_config();
        c.connection_type = cfgmod::HTTP_CONNECTION.into();
        c.http_url = format!("https://127.0.0.1:{}", self.port);
        c.tls_mode = cfgmod::TLS_STRICT.into();
        c
    }
}

fn upcheck(cfg: &cfgmod::Config) -> Result<(u16, String, String), String> {
    let client = create_client(cfg)?;
    let r = client.get("/upcheck")?;
    let cn = r.header_values("X-Client-Cn").first().cloned().unwrap_or_default();
    Ok((r.status, String::from_utf8(r.body).unwrap(), cn))
}

#[test]
fn strict_with_root_ca_file() {
    if no_go_oracle() {
        return;
    }
    let s = start("plain");
    let mut cfg = s.cfg();
    cfg.tls_root_ca = s.file("ca.pem");
    assert_eq!(upcheck(&cfg).unwrap(), (200, "I'm up!".to_string(), String::new()));
}

#[test]
fn strict_with_root_ca_directory_and_list() {
    if no_go_oracle() {
        return;
    }
    let s = start("plain");
    let only_ca = s.dir.join("cadir");
    std::fs::create_dir_all(&only_ca).unwrap();
    std::fs::copy(s.file("ca.pem"), only_ca.join("ca.pem")).unwrap();
    let mut cfg = s.cfg();
    cfg.tls_root_ca = only_ca.to_string_lossy().into_owned();
    assert_eq!(upcheck(&cfg).unwrap().0, 200);
    // a comma separated list of a bogus-but-valid CA and the directory
    cfg.tls_root_ca = format!("{},{}", s.file("intruder.pem"), only_ca.display());
    assert_eq!(upcheck(&cfg).unwrap().0, 200);
    // a directory that also holds a private key is rejected like Go does (the first non-certificate file, in name order)
    let mixed = s.dir.join("mixed");
    std::fs::create_dir_all(&mixed).unwrap();
    std::fs::copy(s.file("ca.pem"), mixed.join("a-ca.pem")).unwrap();
    std::fs::copy(s.file("client.key"), mixed.join("b-client.key")).unwrap();
    cfg.tls_root_ca = mixed.to_string_lossy().into_owned();
    let err = create_client(&cfg).err().unwrap();
    assert_eq!(err, format!("unable to create http.client to private tx manager due to: failed to add TlsRootCA certificate to pool, check that '{}/b-client.key' contains a valid RootCA certificate", mixed.display()));
    // a directory entry that is itself a directory: os.ReadFile fails on read
    cfg.tls_root_ca = s.dir.to_string_lossy().into_owned();
    let err = create_client(&cfg).err().unwrap();
    assert!(err.contains("due to: read ") && err.ends_with(": is a directory"), "{}", err);
}

#[test]
fn unknown_ca_is_rejected_and_insecure_skip_verify_accepts() {
    if no_go_oracle() {
        return;
    }
    let s = start("plain");
    let cfg = s.cfg();
    let err = upcheck(&cfg).unwrap_err();
    assert!(err.ends_with("tls: failed to verify certificate: x509: certificate signed by unknown authority"), "{}", err);
    let mut cfg = s.cfg();
    cfg.tls_insecure_skip_verify = true;
    assert_eq!(upcheck(&cfg).unwrap().0, 200);
}

#[test]
fn root_ca_errors_have_go_texts() {
    if no_go_oracle() {
        return;
    }
    let s = start("plain");
    let mut cfg = s.cfg();
    cfg.tls_root_ca = "/nonexistent/ca.pem".into();
    assert_eq!(create_client(&cfg).err().unwrap(), "unable to create http.client to private tx manager due to: unable to check whether RootCA entry '/nonexistent/ca.pem' is a file or directory, due to: lstat /nonexistent/ca.pem: no such file or directory");
    let bad = s.dir.join("garbage.pem");
    std::fs::write(&bad, "not a certificate").unwrap();
    cfg.tls_root_ca = bad.to_string_lossy().into_owned();
    assert_eq!(create_client(&cfg).err().unwrap(), format!("unable to create http.client to private tx manager due to: failed to add TlsRootCA certificate to pool, check that '{}' contains a valid RootCA certificate", bad.display()));
    let unreadable = s.dir.join("noperm.pem");
    std::fs::write(&unreadable, "x").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    cfg.tls_root_ca = unreadable.to_string_lossy().into_owned();
    let err = create_client(&cfg).err().unwrap();
    if unsafe { libc_geteuid() } != 0 {
        assert_eq!(err, format!("unable to create http.client to private tx manager due to: unable to read contents of RootCA certificate file '{0}', due to: open {0}: permission denied", unreadable.display()));
    }
}

extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}

#[test]
fn mutual_tls() {
    if no_go_oracle() {
        return;
    }
    let s = start("mtls");
    let mut cfg = s.cfg();
    cfg.tls_root_ca = s.file("ca.pem");
    // no client certificate: the server aborts the handshake
    let err = upcheck(&cfg).unwrap_err();
    assert!(err.ends_with("remote error: tls: certificate required") || err.ends_with("remote error: tls: bad certificate"), "{}", err);
    // the client certificate of the CA
    cfg.tls_client_cert = s.file("client.pem");
    cfg.tls_client_key = s.file("client.key");
    assert_eq!(upcheck(&cfg).unwrap(), (200, "I'm up!".to_string(), "client".to_string()));
    // a certificate from another CA is rejected
    cfg.tls_client_cert = s.file("intruder.pem");
    cfg.tls_client_key = s.file("intruder.key");
    assert!(upcheck(&cfg).is_err());
    // an unreadable key pair is reported by the lazy loader (Go: GetClientCertificate error)
    cfg.tls_client_cert = s.file("nonexistent.pem");
    let err = upcheck(&cfg).unwrap_err();
    assert!(err.ends_with(&format!("failed to load client key pair from '{0}', '{1}': open {0}: no such file or directory", s.file("nonexistent.pem"), s.file("intruder.key"))), "{}", err);
}

#[test]
fn timeout_applies_to_the_whole_request() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    let mut cfg = cfgmod::default_config();
    cfg.connection_type = cfgmod::HTTP_CONNECTION.into();
    cfg.http_url = format!("http://127.0.0.1:{port}");
    cfg.timeout = 1;
    let client = create_client(&cfg).unwrap();
    let err = client.get("/upcheck").unwrap_err();
    assert!(err.contains("Client.Timeout exceeded"), "{}", err);
    h.join().unwrap();
}
