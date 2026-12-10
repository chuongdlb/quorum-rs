//! Ports of Go `crypto/ecies/ecies_test.go` plus differential vectors from Go (tests/data/ecies.json).

use quorum_crypto::ecies::*;
use quorum_crypto::{hex_to_ecdsa, to_ecdsa};
use serde::Deserialize;

fn h(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

fn hex_key(s: &str) -> PrivateKey {
    PrivateKey::import_ecdsa(&hex_to_ecdsa(s).unwrap())
}

#[test]
fn kdf() {
    let tests = [
        (6, "858b192fa2ed"),
        (32, "858b192fa2ed4395e2bf88dd8d5770d67dc284ee539f12da8bceaa45d06ebae0"),
        (48, "858b192fa2ed4395e2bf88dd8d5770d67dc284ee539f12da8bceaa45d06ebae0700f1ab918a5f0413b8140f9940d6955"),
        (64, "858b192fa2ed4395e2bf88dd8d5770d67dc284ee539f12da8bceaa45d06ebae0700f1ab918a5f0413b8140f9940d6955f3467fd6672cce1024c5b1effccc0f61"),
    ];
    for (len, want) in tests {
        assert_eq!(concat_kdf(HashAlgo::Sha256, b"input", &[], len), h(want));
    }
}

#[test]
fn shared_key() {
    let prv1 = PrivateKey::generate(None);
    let prv2 = PrivateKey::generate(None);
    let sk_len = MAX_SHARED_KEY_LENGTH / 2;
    let sk1 = prv1.generate_shared(&prv2.public, sk_len, sk_len).unwrap();
    let sk2 = prv2.generate_shared(&prv1.public, sk_len, sk_len).unwrap();
    assert_eq!(sk1, sk2);
}

#[test]
fn shared_key_padding() {
    let prv0 = hex_key("1adf5c18167d96a1f9a0b1ef63be8aa27eaf6032c233b2b38f7850cf5b859fd9");
    let prv1 = hex_key("0097a076fc7fcd9208240668e31c9abee952cbb6e375d1b8febc7499d6e16f1a");
    assert_eq!(prv0.public.key.x().to_vec(), h("1a8ed022ff7aec59dc1b440446bdda5ff6bcb3509a8b109077282b361efffbd8"));
    assert_eq!(prv0.public.key.y().to_vec(), h("e040bd480b1deccc3bc40bd5b1fdcb7bfd352500b477cb9471366dbd4493f923"));
    assert_eq!(prv1.public.key.x().to_vec(), h("6ab3ac374251f638d0abb3ef596d1dc67955b507c104e5f2009724812dc027b8"));
    assert_eq!(prv1.public.key.y().to_vec(), h("8ad915f2b503a8be6facab6588731fefeb584fd2dfa9a77a5e0bba1ec439e4fa"));
    let sk1 = prv0.generate_shared(&prv1.public, 16, 16).unwrap();
    let sk2 = prv1.generate_shared(&prv0.public, 16, 16).unwrap();
    assert_eq!(sk1, sk2);
}

#[test]
fn too_big_shared_key() {
    let prv1 = PrivateKey::generate(None);
    let prv2 = PrivateKey::generate(None);
    assert_eq!(prv1.generate_shared(&prv2.public, 32, 32), Err(Error::SharedKeyTooBig));
    assert_eq!(prv2.generate_shared(&prv1.public, 32, 32), Err(Error::SharedKeyTooBig));
}

#[test]
fn encrypt_decrypt() {
    let prv1 = PrivateKey::generate(None);
    let prv2 = PrivateKey::generate(None);
    let message = b"Hello, world.";
    let ct = encrypt(&prv2.public, message, &[], &[]).unwrap();
    assert_eq!(prv2.decrypt(&ct, &[], &[]).unwrap(), message);
    assert!(prv1.decrypt(&ct, &[], &[]).is_err());
}

#[test]
fn decrypt_shared2() {
    let prv = PrivateKey::generate(None);
    let message = b"Hello, world.";
    let shared2 = b"shared data 2";
    let ct = encrypt(&prv.public, message, &[], shared2).unwrap();
    assert_eq!(prv.decrypt(&ct, &[], shared2).unwrap(), message);
    assert!(prv.decrypt(&ct, &[], &[]).is_err());
    assert!(prv.decrypt(&ct, &[], b"incorrect shared data").is_err());
}

#[test]
fn basic_key_validation() {
    let prv = PrivateKey::generate(None);
    let mut ct = encrypt(&prv.public, b"Hello, world.", &[], &[]).unwrap();
    for b in [0u8, 1, 5, 6, 7, 8, 9] {
        ct[0] = b;
        assert_eq!(prv.decrypt(&ct, &[], &[]), Err(Error::InvalidPublicKey));
    }
}

#[test]
fn boxed() {
    let prv1 = hex_key("4b50fa71f5c3eeb8fdc452224b2395af2fcc3d125e06c32c82e048c0559db03f");
    let prv2 = hex_key("d0b043b4c5d657670778242d82d68a29d25d7d711127d17b8e299f156dad361a");
    let message = b"Hello, world.";
    let ct = encrypt(&prv2.public, message, &[], &[]).unwrap();
    assert_eq!(prv2.decrypt(&ct, &[], &[]).unwrap(), message);
    assert!(prv1.decrypt(&ct, &[], &[]).is_err());
}

#[test]
fn shared_key_static() {
    let prv1 = hex_key("7ebbc6a8358bc76dd73ebc557056702c8cfc34e5cfcd90eb83af0347575fd2ad");
    let prv2 = hex_key("6a3d6396903245bba5837752b9e0348874e72db0c4e11e9c485a81b4ea4353b9");
    let sk_len = MAX_SHARED_KEY_LENGTH / 2;
    let sk1 = prv1.generate_shared(&prv2.public, sk_len, sk_len).unwrap();
    let sk2 = prv2.generate_shared(&prv1.public, sk_len, sk_len).unwrap();
    assert_eq!(sk1, sk2);
    assert_eq!(sk1, h("167ccc13ac5e8a26b131c3446030c60fbfac6aa8e31149d0869f93626a4cdf62"));
}

#[test]
fn empty_message_returns_empty_like_go() {
    let prv = PrivateKey::generate(None);
    assert_eq!(encrypt(&prv.public, &[], &[], &[]).unwrap(), Vec::<u8>::new());
    assert_eq!(prv.decrypt(&[], &[], &[]), Err(Error::InvalidMessage));
}

// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Dec {
    #[serde(rename = "priv")]
    priv_: String,
    ct: String,
    s1: String,
    s2: String,
    ok: bool,
    pt: String,
    err: String,
}
#[derive(Deserialize)]
struct Shared {
    #[serde(rename = "A")]
    a: String,
    #[serde(rename = "B")]
    b: String,
    sk_len: usize,
    mac_len: usize,
    ok: bool,
    sk: String,
    err: String,
}
#[derive(Deserialize)]
struct Data {
    enc: Vec<EncRaw>,
    dec: Vec<Dec>,
    shared: Vec<Shared>,
}
#[derive(Deserialize)]
struct EncRaw {
    #[serde(rename = "priv")]
    priv_: String,
    msg: String,
    s1: String,
    s2: String,
    eph: String,
    iv: String,
    ct: String,
    err: String,
}

fn data() -> Data {
    serde_json::from_str(include_str!("data/ecies.json")).unwrap()
}

#[test]
fn differential_encrypt_is_byte_identical() {
    let d = data();
    let mut n = 0;
    for e in &d.enc {
        let prv = PrivateKey::import_ecdsa(&to_ecdsa(&h(&e.priv_)).unwrap());
        let eph = to_ecdsa(&h(&e.eph)).unwrap();
        let iv: [u8; 16] = h(&e.iv).try_into().unwrap();
        if !e.err.is_empty() {
            // Go: AES256 params cannot be used with a 256-bit curve
            let mut p = prv.public.clone();
            p.params = Some(&ECIES_AES256_SHA256);
            assert_eq!(encrypt_with(&eph, iv, &p, &h(&e.msg), &[], &[]).unwrap_err().to_string(), e.err);
            continue;
        }
        let ct = encrypt_with(&eph, iv, &prv.public, &h(&e.msg), &h(&e.s1), &h(&e.s2)).unwrap();
        assert_eq!(hex::encode(&ct), e.ct, "msg {}", e.msg);
        n += 1;
    }
    assert!(n > 50);
}

#[test]
fn differential_decrypt() {
    let d = data();
    let (mut ok, mut bad) = (0, 0);
    for c in &d.dec {
        let prv = PrivateKey::import_ecdsa(&to_ecdsa(&h(&c.priv_)).unwrap());
        match prv.decrypt(&h(&c.ct), &h(&c.s1), &h(&c.s2)) {
            Ok(pt) => {
                assert!(c.ok, "go failed ({}), rust decrypted; ct {}", c.err, c.ct);
                assert_eq!(hex::encode(pt), c.pt);
                ok += 1;
            }
            Err(e) => {
                assert!(!c.ok, "go decrypted, rust failed ({e}); ct {}", c.ct);
                assert_eq!(e.to_string(), c.err, "ct {}", c.ct);
                bad += 1;
            }
        }
    }
    assert!(ok > 30 && bad > 500, "{ok} {bad}");
}

#[test]
fn differential_generate_shared() {
    let d = data();
    for s in &d.shared {
        let a = PrivateKey::import_ecdsa(&to_ecdsa(&h(&s.a)).unwrap());
        let b = PrivateKey::import_ecdsa(&to_ecdsa(&h(&s.b)).unwrap());
        let r = a.generate_shared(&b.public, s.sk_len, s.mac_len);
        match (s.ok, s.err.as_str()) {
            (true, _) => assert_eq!(hex::encode(r.unwrap()), s.sk),
            // Go panics here (negative slice index); Rust returns SharedKeyTooBig instead.
            (false, "panic") => assert_eq!(r, Err(Error::SharedKeyTooBig)),
            (false, e) => assert_eq!(r.unwrap_err().to_string(), e),
        }
    }
}
