//! Rule 10: keyfiles written by the Go implementation (`geth account new`, `ethkey generate`)
//! must decrypt in Rust, and keyfiles written by Rust must decrypt in Go (`ethkey inspect`,
//! `geth account list`). The Go binaries come from `QUORUM_GO_BIN` (default: the toolchain
//! directory); the tests fail when they are missing.

use quorum_accounts::keystore::{decrypt_key, encrypt_key, KeyStore, LIGHT_SCRYPT_N, LIGHT_SCRYPT_P, STANDARD_SCRYPT_N, STANDARD_SCRYPT_P};
use std::path::PathBuf;
use std::process::Command;

/// PORTING.md rule 11: the only allowed opt-out of the Go oracle tests.
fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): needs the Go oracle");
        return true;
    }
    false
}

fn gobin(name: &str) -> PathBuf {
    let dir = std::env::var("QUORUM_GO_BIN").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/gobin".into());
    let p = PathBuf::from(dir).join(name);
    assert!(p.exists(), "Go oracle binary {} is missing", p.display());
    p
}

fn tmp(tag: &str) -> PathBuf {
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).unwrap();
    let d = std::env::temp_dir().join(format!("qrs-interop-{tag}-{}-{}", std::process::id(), u64::from_le_bytes(r)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[derive(Debug)]
struct Inspect {
    address: String,
    private: String,
}

fn ethkey_inspect(file: &std::path::Path, pwfile: &std::path::Path) -> Result<Inspect, String> {
    let out = Command::new(gobin("ethkey")).args(["inspect", "--private", "--json", "--passwordfile"]).arg(pwfile).arg(file).output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    Ok(Inspect { address: v["Address"].as_str().unwrap().to_lowercase(), private: v["PrivateKey"].as_str().unwrap().to_string() })
}

/// Replaces every JSON string value by `x` * len, keeping keys, key order, numbers and punctuation.
fn skeleton(json: &str) -> String {
    let b = json.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut after_colon = false;
    while i < b.len() {
        let c = b[i] as char;
        if c == '"' {
            let start = i + 1;
            let mut j = start;
            while b[j] != b'"' {
                j += 1;
            }
            let s = &json[start..j];
            if after_colon {
                out.push('"');
                out.push_str(&"x".repeat(s.len()));
                out.push('"');
            } else {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            after_colon = false;
            i = j + 1;
            continue;
        }
        after_colon = c == ':';
        out.push(c);
        i += 1;
    }
    out
}

fn check_go_to_rust(keyfile: &std::path::Path, pwfile: &std::path::Path, password: &str) {
    let want = ethkey_inspect(keyfile, pwfile).expect("Go failed to decrypt its own keyfile");
    let json = std::fs::read(keyfile).unwrap();
    let key = decrypt_key(&json, password).expect("Rust failed to decrypt a Go keyfile");
    assert_eq!(format!("{:x}", key.address).to_lowercase().trim_start_matches("0x"), want.address.trim_start_matches("0x"));
    assert_eq!(hex::encode(key.private_bytes()), want.private);
    assert!(decrypt_key(&json, &format!("{password}x")).is_err());
}

#[test]
fn go_geth_account_new_decrypts_in_rust() {
    if no_go_oracle() {
        return;
    }
    let dir = tmp("geth");
    let pw = dir.join("pw");
    std::fs::write(&pw, "hunter2").unwrap();
    // `geth account new` writes UTC--<ts>--<addr> files with the standard (or --lightkdf) parameters.
    for light in [true, false] {
        let dd = dir.join(if light { "light" } else { "std" });
        let mut cmd = Command::new(gobin("geth"));
        cmd.args(["account", "new", "--datadir"]).arg(&dd).arg("--password").arg(&pw);
        if light {
            cmd.arg("--lightkdf");
        }
        let st = cmd.output().unwrap();
        assert!(st.status.success(), "geth account new failed: {}", String::from_utf8_lossy(&st.stderr));
        let files: Vec<_> = std::fs::read_dir(dd.join("keystore")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("UTC--") && name.ends_with("Z--") == false && name.contains("Z--"), "unexpected Go file name {name}");
        check_go_to_rust(&files[0], &pw, "hunter2");

        // The Rust keystore sees the Go-written file as an account with the same URL shape.
        let ks = KeyStore::new(dd.join("keystore").to_str().unwrap(), LIGHT_SCRYPT_N, LIGHT_SCRYPT_P);
        let accs = ks.accounts();
        assert_eq!(accs.len(), 1);
        assert!(accs[0].url.path.ends_with(&name));
        ks.unlock(&accs[0], "hunter2").unwrap();
        // The Rust-generated file name format is identical to Go's: same length and shape.
        let ra = ks.new_account("pw").unwrap();
        let rname = std::path::Path::new(&ra.url.path).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(rname.len(), name.len());
        assert_eq!(rname.matches('-').count(), name.matches('-').count());
        assert_eq!(&rname[..5], "UTC--");
        assert_eq!(&rname[rname.len() - 40..].len(), &40);
        // The nanosecond timestamp has 9 digits like Go's "2006-01-02T15-04-05.999999999Z".
        let ts = rname.split("--").nth(1).unwrap();
        assert_eq!(ts.len(), "2016-03-22T12-57-55.920751759Z".len(), "{ts}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn go_ethkey_generate_decrypts_in_rust() {
    if no_go_oracle() {
        return;
    }
    let dir = tmp("ethkey");
    let pw = dir.join("pw");
    std::fs::write(&pw, "correct horse").unwrap();
    for (light, name) in [(true, "light.json"), (false, "std.json")] {
        let f = dir.join(name);
        let mut cmd = Command::new(gobin("ethkey"));
        cmd.args(["generate", "--json", "--passwordfile"]).arg(&pw);
        if light {
            cmd.arg("--lightkdf");
        }
        cmd.arg(&f);
        assert!(cmd.output().unwrap().status.success());
        check_go_to_rust(&f, &pw, "correct horse");
    }
    // A user supplied private key encrypted by Go (--privatekey) with a non-ASCII password.
    let pk = dir.join("pk");
    std::fs::write(&pk, "0066ec98756ccb7f14c588911fbf3ec05c90aefefcf68f3ff0aa79b91bbb45b6").unwrap();
    let pw2 = dir.join("pw2");
    std::fs::write(&pw2, "pässwörd ☃").unwrap();
    let f = dir.join("pk.json");
    assert!(Command::new(gobin("ethkey")).args(["generate", "--json", "--lightkdf", "--passwordfile"]).arg(&pw2).arg("--privatekey").arg(&pk).arg(&f).output().unwrap().status.success());
    check_go_to_rust(&f, &pw2, "pässwörd ☃");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rust_keyfiles_decrypt_in_go() {
    if no_go_oracle() {
        return;
    }
    let dir = tmp("rust");
    let ksdir = dir.join("keystore");
    for (n, p, pass) in [(LIGHT_SCRYPT_N, LIGHT_SCRYPT_P, "light pw"), (STANDARD_SCRYPT_N, STANDARD_SCRYPT_P, "standard pw ☃")] {
        let ks = KeyStore::new(ksdir.to_str().unwrap(), n, p);
        let acc = ks.new_account(pass).unwrap();
        let pw = dir.join("pw");
        std::fs::write(&pw, pass).unwrap();
        let got = ethkey_inspect(std::path::Path::new(&acc.url.path), &pw).expect("Go failed to decrypt a Rust keyfile");
        assert_eq!(got.address, format!("0x{}", hex::encode(acc.address.0)));
        // the private key matches what Rust's own decrypt returns
        let key = decrypt_key(&std::fs::read(&acc.url.path).unwrap(), pass).unwrap();
        assert_eq!(got.private, hex::encode(key.private_bytes()));
        // wrong password is rejected by Go too
        std::fs::write(&pw, format!("{pass}!")).unwrap();
        let err = ethkey_inspect(std::path::Path::new(&acc.url.path), &pw).unwrap_err();
        assert!(err.contains("could not decrypt key with given password"), "{err}");

        // exported keys (re-encrypted) decrypt in Go as well
        let exp = ks.export(&acc, pass, "export pw").unwrap();
        let ef = dir.join("export.json");
        std::fs::write(&ef, &exp).unwrap();
        std::fs::write(&pw, "export pw").unwrap();
        assert_eq!(ethkey_inspect(&ef, &pw).unwrap().private, got.private);
    }
    // `geth account list` sees every Rust-written file.
    let out = Command::new(gobin("geth")).args(["account", "list", "--keystore"]).arg(&ksdir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let listing = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let ks = KeyStore::new(ksdir.to_str().unwrap(), LIGHT_SCRYPT_N, LIGHT_SCRYPT_P);
    for a in ks.accounts() {
        assert!(listing.contains(&hex::encode(a.address.0)), "geth account list misses {}: {listing}", a.url);
        assert!(listing.contains(&format!("keystore://{}", a.url.path).to_lowercase()), "{listing}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rust_keyfile_json_is_byte_shaped_like_go() {
    if no_go_oracle() {
        return;
    }
    let dir = tmp("shape");
    let pw = dir.join("pw");
    std::fs::write(&pw, "x").unwrap();
    let go = dir.join("go.json");
    assert!(Command::new(gobin("ethkey")).args(["generate", "--json", "--lightkdf", "--passwordfile"]).arg(&pw).arg(&go).output().unwrap().status.success());
    let go_json = std::fs::read_to_string(&go).unwrap();
    let ks = KeyStore::new(dir.join("ks").to_str().unwrap(), LIGHT_SCRYPT_N, LIGHT_SCRYPT_P);
    let acc = ks.new_account("x").unwrap();
    let rust_json = std::fs::read_to_string(&acc.url.path).unwrap();
    // same key order (incl. alphabetical kdfparams), same value lengths, no trailing newline
    assert_eq!(skeleton(&rust_json), skeleton(&go_json));
    // encrypt_key (what Export uses) has the same shape too
    let key = decrypt_key(rust_json.as_bytes(), "x").unwrap();
    let again = encrypt_key(&key, "x", LIGHT_SCRYPT_N, LIGHT_SCRYPT_P).unwrap();
    assert_eq!(skeleton(std::str::from_utf8(&again).unwrap()), skeleton(&go_json));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Rule 10/11: the keystore of a data directory written by a real Go node (auditor archive
/// D10, `geth account import` of two keys, password "acceptance"). Always works on a copy.
/// Go -> Rust: Rust lists, unlocks and decrypts both Go-written files, agreeing with
/// `ethkey inspect`. Rust -> Go: Rust adds an account, re-encrypts and exports a Go account;
/// `geth account list` over the modified directory and `ethkey inspect` accept the results.
#[test]
fn d10_keystore_written_by_real_go_node() {
    if no_go_oracle() {
        return;
    }
    let archive = std::env::var("QUORUM_D10_ARCHIVE")
        .unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs/D10-keystore-txjournal.tar.gz".into());
    assert!(std::path::Path::new(&archive).exists(), "D10 archive {archive} is missing");
    let dir = tmp("d10");
    let st = Command::new("tar").args(["-xzf", &archive, "-C"]).arg(&dir).status().unwrap();
    assert!(st.success());
    let ksdir = dir.join("D10-keystore-txjournal/data/keystore");
    let go_files: Vec<PathBuf> = {
        let mut v: Vec<_> = std::fs::read_dir(&ksdir).unwrap().map(|e| e.unwrap().path()).collect();
        v.sort();
        v
    };
    assert_eq!(go_files.len(), 2);
    let pwfile = dir.join("pw");
    std::fs::write(&pwfile, "acceptance").unwrap();

    // Go -> Rust
    let ks = KeyStore::new(ksdir.to_str().unwrap(), STANDARD_SCRYPT_N, STANDARD_SCRYPT_P);
    let accs = ks.accounts();
    assert_eq!(accs.len(), 2);
    let mut seen = vec![];
    for f in &go_files {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        let addr_in_name = name.rsplit("--").next().unwrap().to_string();
        check_go_to_rust(f, &pwfile, "acceptance");
        let acc = accs.iter().find(|a| a.url.path.ends_with(&name)).unwrap_or_else(|| panic!("Rust keystore does not list {name}"));
        assert_eq!(hex::encode(acc.address.0), addr_in_name);
        ks.unlock(acc, "acceptance").unwrap();
        assert!(ks.unlock(acc, "wrong").is_err());
        seen.push(addr_in_name);
    }
    assert_eq!(seen, ["cbad4513dd85131c804fc2b0d494b29aa0073ac4", "856428ab8702445ee2eacb81ed6e3c8b02c13c51"]);

    // Rust -> Go, on the same directory
    let before: Vec<Vec<u8>> = go_files.iter().map(|f| std::fs::read(f).unwrap()).collect();
    let ra = ks.new_account("rust pw").unwrap();
    // re-encrypting a Go account under a new password (Rust rewrites the Go-created file)
    let target = accs.iter().find(|a| a.url.path.ends_with(&seen[0])).unwrap().clone();
    let want = ethkey_inspect(std::path::Path::new(&target.url.path), &pwfile).unwrap();
    ks.update(&target, "acceptance", "changed").unwrap();
    std::fs::write(&pwfile, "changed").unwrap();
    let got = ethkey_inspect(std::path::Path::new(&target.url.path), &pwfile).expect("Go failed on a Rust re-encrypted Go keyfile");
    assert_eq!(got.private, want.private);
    assert_eq!(got.address, want.address);
    // the untouched Go file is byte-identical
    assert_eq!(std::fs::read(&go_files[1]).unwrap(), before[1]);
    std::fs::write(&pwfile, "rust pw").unwrap();
    let rg = ethkey_inspect(std::path::Path::new(&ra.url.path), &pwfile).unwrap();
    assert_eq!(rg.address, format!("0x{}", hex::encode(ra.address.0)));
    let out = Command::new(gobin("geth")).args(["account", "list", "--keystore"]).arg(&ksdir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let listing = String::from_utf8_lossy(&out.stdout).to_lowercase();
    for a in ks.accounts() {
        assert!(listing.contains(&hex::encode(a.address.0)), "geth account list misses {}: {listing}", a.url);
    }
    assert_eq!(ks.accounts().len(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}
