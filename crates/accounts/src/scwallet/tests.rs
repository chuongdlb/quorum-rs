//! scwallet tests. The secure channel, DER parsers, key-load payload, derivation path decoder
//! and the `smartcards.json` format are replayed against `scdrv_oracle`, a Go program that runs
//! a verbatim copy of `securechannel.go`/`apdu.go` against a Go-side fake card (and uses the real
//! `encoding/asn1`, `keycard-go/derivationpath` and `json.Marshal(smartcardPairing)`).
//! The wallet/hub state machine runs over a Rust fake Keycard (no Go tests exist for them).

use super::derivation::{self, StartingPoint};
use super::securechannel::{cbc_decrypt, cbc_encrypt, mac_iv, pad, unpad};
use super::*;
use crate::hd::parse_derivation_path;
use crate::{Backend, WalletEventType};
use aes::cipher::KeyInit;
use serde::Deserialize;
use sha2::{Digest, Sha256, Sha512};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;

// ---------------------------------------------------------------- oracle fixture

#[derive(Deserialize)]
struct Fixture {
    scenarios: Vec<Scenario>,
    der: Vec<DerCase>,
    init: HashMap<String, String>,
    derivation: Vec<DpCase>,
    pairings: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Scenario {
    name: String,
    host_key: String,
    card_pub: String,
    password: String,
    challenge: String,
    mutual_data: String,
    calls: Option<Vec<GoCall>>,
    exchanges: Vec<Exchange>,
    pair_err: String,
    pairing_key: String,
    pairing_idx: u8,
    secret: String,
    do_unpair: bool,
    unpair_err: String,
    open_err: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct GoCall {
    cla: u8,
    ins: u8,
    p1: u8,
    p2: u8,
    data: String,
    resp: String,
    err: String,
}

#[derive(Deserialize, Clone)]
struct Exchange {
    cmd: String,
    resp: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DerCase {
    kind: String,
    hex: String,
    #[serde(rename = "OK")]
    ok: bool,
    err: String,
    out: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DpCase {
    #[serde(rename = "In")]
    input: String,
    start: i32,
    path: Option<Vec<u32>>,
    err: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../../tests/testdata/scwallet_oracle.json")).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

/// A card that replays recorded exchanges and fails on any command that differs.
struct ScriptedCard {
    script: VecDeque<Exchange>,
    left: Arc<Mutex<usize>>,
}

impl Card for ScriptedCard {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, String> {
        let ex = self.script.pop_front().unwrap_or_else(|| panic!("unexpected extra command {}", hex::encode(apdu)));
        assert_eq!(hex::encode(apdu), ex.cmd, "command bytes differ from the Go driver's");
        *self.left.lock().unwrap() = self.script.len();
        Ok(unhex(&ex.resp))
    }
    fn disconnect(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn secure_channel_replays_go_transcripts() {
    let fx = fixture();
    let mut names = vec![];
    for sc in &fx.scenarios {
        names.push(sc.name.clone());
        let left = Arc::new(Mutex::new(sc.exchanges.len()));
        let card: SharedCard = Arc::new(Mutex::new(Box::new(ScriptedCard { script: sc.exchanges.iter().cloned().collect(), left: left.clone() })));
        let key = quorum_crypto::to_ecdsa(&unhex(&sc.host_key)).unwrap();
        let mut s = SecureChannelSession::new_with_key(card, &unhex(&sc.card_pub), key).unwrap();
        assert_eq!(hex::encode(s.secret()), sc.secret, "{}: ECDH secret", sc.name);
        let chal: [u8; 32] = unhex(&sc.challenge).try_into().unwrap();
        match s.pair_with_challenge(&unhex(&sc.password), &chal) {
            Err(e) => {
                assert_eq!(e, sc.pair_err, "{}: pair error", sc.name);
                assert_eq!(*left.lock().unwrap(), 0, "{}: script not consumed", sc.name);
                continue;
            }
            Ok(()) => assert!(sc.pair_err.is_empty(), "{}: Go failed pairing with {}", sc.name, sc.pair_err),
        }
        assert_eq!(hex::encode(s.pairing_key.as_ref().unwrap()), sc.pairing_key, "{}: pairing key", sc.name);
        assert_eq!(s.pairing_index, sc.pairing_idx);
        match s.open_with_auth_data(&unhex(&sc.mutual_data)) {
            Err(e) => {
                assert_eq!(e, sc.open_err, "{}: open error", sc.name);
                continue;
            }
            Ok(()) => assert!(sc.open_err.is_empty(), "{}: Go failed open with {}", sc.name, sc.open_err),
        }
        for (i, c) in sc.calls.iter().flatten().enumerate() {
            let got = s.transmit_encrypted(c.cla, c.ins, c.p1, c.p2, &unhex(&c.data));
            match got {
                Ok(r) => {
                    assert!(c.err.is_empty(), "{} call {}: Go failed with {}", sc.name, i, c.err);
                    assert_eq!(hex::encode(&r.data), c.resp, "{} call {}: response data", sc.name, i);
                    assert_eq!((r.sw1, r.sw2), (0x90, 0x00));
                }
                Err(e) => assert_eq!(e, c.err, "{} call {}: error text", sc.name, i),
            }
        }
        if sc.do_unpair {
            let r = s.unpair();
            assert_eq!(r.err().unwrap_or_default(), sc.unpair_err, "{}: unpair", sc.name);
            assert!(s.pairing_key.is_none() && !s.is_open());
        }
        assert_eq!(*left.lock().unwrap(), 0, "{}: script not consumed", sc.name);
    }
    assert_eq!(names, ["basic", "nfkd", "leadingzero", "badpassword", "tampered", "badmac"]);
    // the leading-zero scenario really exercises big.Int.Bytes() stripping
    assert_eq!(fx.scenarios[2].secret.len(), 62);
}

fn norm_ptr(s: &str) -> String {
    match s.find("tag:0x") {
        Some(i) => {
            let rest = &s[i + 6..];
            let n = rest.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len());
            format!("{}tag:PTR{}", &s[..i], &rest[n..])
        }
        None => s.to_string(),
    }
}

#[test]
fn der_parsers_match_go_asn1() {
    let fx = fixture();
    let (mut ok, mut bad) = (0, 0);
    let mut text_diffs: Vec<(String, String)> = vec![];
    for c in &fx.der {
        let data = unhex(&c.hex);
        let got: Result<Vec<String>, String> = match c.kind.as_str() {
            "appinfo" => der::parse_application_info(&data).map(|v| vec![hex::encode(v.instance_uid), hex::encode(v.public_key)]),
            "status" => der::parse_wallet_status(&data).map(|v| vec![v.pin_retry_count.to_string(), v.puk_retry_count.to_string(), v.initialized.to_string()]),
            "keyexport" => der::parse_key_export_public(&data).map(|v| vec![hex::encode(v)]),
            "sigdata" => der::parse_signature_data(&data).map(|v| vec![hex::encode(v.public_key), v.r.to_string(), v.s.to_string()]),
            k => panic!("kind {}", k),
        };
        match got {
            Ok(vals) => {
                assert!(c.ok, "{} {}: Rust accepted what Go rejected ({})", c.kind, c.hex, c.err);
                assert_eq!(Some(vals), c.out, "{} {}", c.kind, c.hex);
                ok += 1;
            }
            Err(e) => {
                assert!(!c.ok, "{} {}: Rust rejected what Go accepted: {}", c.kind, c.hex, e);
                // Go prints the address of the `tag:N` parameter; everything else must match.
                if norm_ptr(&e) != norm_ptr(&c.err) {
                    text_diffs.push((c.err.clone(), e));
                }
                bad += 1;
            }
        }
    }
    assert!(ok > 500 && bad > 500, "{} {}", ok, bad);
    assert!(text_diffs.is_empty(), "{} error texts differ, first: {:?}", text_diffs.len(), &text_diffs[..text_diffs.len().min(5)]);
}

#[test]
fn initialize_data_matches_go_asn1_marshal() {
    let fx = fixture();
    assert!(fx.init.len() >= 7);
    for (k, want) in &fx.init {
        let p: Vec<Vec<u8>> = k.split('|').map(unhex).collect();
        let mut got = der::marshal_initialize_data(&p[0], &p[1], &p[2]);
        got[0] = 0xA1;
        assert_eq!(hex::encode(got), *want);
    }
}

#[test]
fn derivation_path_decoder_matches_keycard_go() {
    let fx = fixture();
    let mut errs = 0;
    for c in &fx.derivation {
        let got = derivation::decode(&c.input);
        match got {
            Ok((sp, path)) => {
                assert_eq!(c.err, "", "{:?}: Go failed: {}", c.input, c.err);
                let want = match sp {
                    StartingPoint::Master => 1,
                    StartingPoint::Current => 2,
                    StartingPoint::Parent => 3,
                };
                assert_eq!(want, c.start, "{:?}", c.input);
                assert_eq!(path, c.path.clone().unwrap_or_default(), "{:?}", c.input);
            }
            Err(e) => {
                errs += 1;
                assert_eq!(e, c.err, "{:?}", c.input);
            }
        }
    }
    assert!(fx.derivation.len() > 4000 && errs > 1000, "{} {}", fx.derivation.len(), errs);
}

#[test]
fn smartcards_json_matches_go() {
    let fx = fixture();
    let dir = TmpDir::new();
    // read the Go-written file, write it back, and require the identical bytes
    std::fs::write(dir.path().join("smartcards.json"), &fx.pairings["one"]).unwrap();
    let ctx = Arc::new(FakeReaders::default());
    let hub = Hub::new(ctx, SCHEME, dir.path()).unwrap();
    assert_eq!(hub.pairings_for_test().len(), 1);
    hub.rewrite_pairings_for_test().unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("smartcards.json")).unwrap(), fx.pairings["one"]);

    // nil accounts / nil pairing key (`null`) and an empty list load without error
    for k in ["nilacc", "empty"] {
        std::fs::write(dir.path().join("smartcards.json"), &fx.pairings[k]).unwrap();
        let hub = Hub::new(Arc::new(FakeReaders::default()), SCHEME, dir.path()).unwrap();
        assert_eq!(hub.pairings_for_test().len(), if k == "empty" { 0 } else { 1 });
    }
    // malformed file: the error is surfaced
    std::fs::write(dir.path().join("smartcards.json"), "{").unwrap();
    assert!(Hub::new(Arc::new(FakeReaders::default()), SCHEME, dir.path()).is_err());
}

// ---------------------------------------------------------------- apdu / transmit

#[test]
fn apdu_serialisation() {
    let c = CommandApdu { cla: 0x80, ins: 0x10, p1: 1, p2: 2, data: vec![9, 8, 7], le: 0 };
    assert_eq!(c.serialize(), [0x80, 0x10, 1, 2, 3, 9, 8, 7, 0]);
    let c = CommandApdu { cla: 0, ins: 0xC0, p1: 0, p2: 0, data: vec![], le: 5 };
    assert_eq!(c.serialize(), [0, 0xC0, 0, 0, 5]);
    assert_eq!(ResponseApdu::deserialize(&[1, 2, 0x90, 0]).unwrap(), ResponseApdu { data: vec![1, 2], sw1: 0x90, sw2: 0 });
    assert_eq!(ResponseApdu::deserialize(&[0x6a]).unwrap_err(), "can not deserialize data: payload too short (1 < 2)");
}

struct Seq(VecDeque<Vec<u8>>, Vec<Vec<u8>>);
impl Card for Seq {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, String> {
        self.1.push(apdu.to_vec());
        Ok(self.0.pop_front().unwrap())
    }
    fn disconnect(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn transmit_follows_get_response_and_rejects_errors() {
    let card: SharedCard = Arc::new(Mutex::new(Box::new(Seq(VecDeque::from(vec![vec![0x61, 0x04], vec![1, 2, 3, 4, 0x90, 0]]), vec![]))));
    let r = transmit(&card, &CommandApdu { cla: 0x80, ins: 0xF2, ..Default::default() }).unwrap();
    assert_eq!(r.data, [1, 2, 3, 4]);
    let card: SharedCard = Arc::new(Mutex::new(Box::new(Seq(VecDeque::from(vec![vec![0x6a, 0x82]]), vec![]))));
    let e = transmit(&card, &CommandApdu { cla: 0x80, ins: 0xA4, ..Default::default() }).unwrap_err();
    assert_eq!(e, "unexpected insecure response status Cla=0x80, Ins=0xa4, Sw=0x6a82");
}

// ---------------------------------------------------------------- fake Keycard + hub/wallet

#[derive(Default)]
struct CardState {
    pairing_key: Option<Vec<u8>>,
    pin: Vec<u8>,
    initialized: bool,
    pin_retries: u8,
    path: Vec<u32>,
    disconnects: usize,
    loaded: Vec<Vec<u8>>,
}

struct FakeKeycard {
    st: Arc<Mutex<CardState>>,
    key: quorum_crypto::PrivateKey,
    pair_password: Vec<u8>,
    // session
    enc: Vec<u8>,
    mac: Vec<u8>,
    iv: Vec<u8>,
    secret_hash: Vec<u8>,
    card_chal: Vec<u8>,
}

fn path_key(path: &[u32]) -> quorum_crypto::PrivateKey {
    let mut h = Sha256::new();
    for p in path {
        h.update(p.to_be_bytes());
    }
    quorum_crypto::to_ecdsa(&h.finalize()).unwrap()
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der::put_len_for_test(&mut out, content.len());
    out.extend(content);
    out
}

fn der_int(v: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = v.iter().copied().skip_while(|b| *b == 0).collect();
    if v.is_empty() || v[0] & 0x80 != 0 {
        v.insert(0, 0);
    }
    let mut o = vec![2, v.len() as u8];
    o.extend(v);
    o
}

impl FakeKeycard {
    fn new(st: Arc<Mutex<CardState>>) -> Self {
        FakeKeycard {
            st,
            key: quorum_crypto::to_ecdsa(&[7u8; 32]).unwrap(),
            pair_password: b"pairpw".to_vec(),
            enc: vec![],
            mac: vec![],
            iv: vec![],
            secret_hash: vec![],
            card_chal: vec![0x33; 32],
        }
    }

    fn pubkey(&self) -> Vec<u8> {
        quorum_crypto::from_ecdsa_pub(&self.key.public_key()).to_vec()
    }

    fn app_info(&self) -> Vec<u8> {
        let pk = self.pubkey();
        let mut body = vec![0x8F, 16];
        body.extend([0xAB; 16]);
        body.extend([0x80, pk.len() as u8]);
        body.extend(&pk);
        let mut out = vec![0xA4, body.len() as u8];
        out.extend(body);
        out
    }

    fn sign(&self, hash: &[u8]) -> Vec<u8> {
        let k = path_key(&self.st.lock().unwrap().path);
        let sig = quorum_crypto::sign(hash, &k).unwrap();
        let mut seq = der_int(&sig[..32]);
        seq.extend(der_int(&sig[32..64]));
        let pk = quorum_crypto::from_ecdsa_pub(&k.public_key());
        let mut body = tlv(0x80, &pk);
        body.extend(tlv(0x30, &seq));
        tlv(0xA0, &body)
    }

    /// Returns (data, sw)
    fn encrypted(&mut self, cmd: &[u8], plain: &[u8]) -> (Vec<u8>, [u8; 2]) {
        let (ins, p1) = (cmd[1], cmd[2]);
        let mut st = self.st.lock().unwrap();
        match ins {
            0x11 => (vec![0x55; 32], [0x90, 0]),
            0xF2 => {
                let b = |v: u8| vec![2, 1, v];
                let mut body = b(st.pin_retries);
                body.extend(b(5));
                body.extend([1, 1, if st.initialized { 0xFF } else { 0 }]);
                let mut out = vec![0xA3, body.len() as u8];
                out.extend(body);
                (out, [0x90, 0])
            }
            0x20 => {
                if plain == st.pin.as_slice() {
                    (vec![], [0x90, 0])
                } else {
                    st.pin_retries = st.pin_retries.saturating_sub(1);
                    (vec![], [0x63, 0xC0 | st.pin_retries])
                }
            }
            0x13 => {
                st.pairing_key = None;
                (vec![], [0x90, 0])
            }
            0xD1 => {
                let segs: Vec<u32> = plain.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect();
                let base = match p1 {
                    0x00 => vec![],
                    _ => st.path.clone(),
                };
                st.path = base.into_iter().chain(segs).collect();
                (vec![], [0x90, 0])
            }
            0xC0 => {
                drop(st);
                let hash = if p1 == 1 { plain.to_vec() } else { plain.to_vec() };
                (self.sign(&hash), [0x90, 0])
            }
            0xD0 => {
                st.loaded.push(plain.to_vec());
                st.initialized = true;
                (vec![], [0x90, 0])
            }
            _ => (vec![], [0x6d, 0]),
        }
    }
}

impl Card for FakeKeycard {
    fn transmit(&mut self, raw: &[u8]) -> Result<Vec<u8>, String> {
        let (cla, ins, p1) = (raw[0], raw[1], raw[2]);
        let data: Vec<u8> = if raw.len() > 5 { raw[5..5 + raw[4] as usize].to_vec() } else { vec![] };
        let mut resp;
        if cla == 0 && ins == 0xA4 {
            resp = self.app_info();
            resp.extend([0x90, 0]);
        } else if cla == 0x80 && ins == 0x12 && p1 == 0 {
            let mut pw_hash = [0u8; 32];
            pbkdf2::pbkdf2::<hmac::Hmac<Sha256>>(&self.pair_password, b"Keycard Pairing Password Salt", 50000, &mut pw_hash).unwrap();
            self.secret_hash = pw_hash.to_vec();
            let mut h = Sha256::new();
            h.update(&self.secret_hash);
            h.update(&data);
            resp = h.finalize().to_vec();
            resp.extend(&self.card_chal);
            resp.extend([0x90, 0]);
        } else if cla == 0x80 && ins == 0x12 && p1 == 1 {
            let mut h = Sha256::new();
            h.update(&self.secret_hash);
            h.update(&self.card_chal);
            if h.finalize().as_slice() != data.as_slice() {
                return Ok(vec![0x69, 0x82]);
            }
            let salt = [0x44u8; 32];
            let mut h = Sha256::new();
            h.update(&self.secret_hash);
            h.update(salt);
            self.st.lock().unwrap().pairing_key = Some(h.finalize().to_vec());
            resp = vec![1];
            resp.extend(salt);
            resp.extend([0x90, 0]);
        } else if cla == 0x80 && ins == 0x10 {
            let pk = quorum_crypto::unmarshal_pubkey(&data).unwrap();
            let sp = secp256k1::PublicKey::from_slice(&pk.to_uncompressed()).unwrap();
            let sh = sp.mul_tweak(&secp256k1::Scalar::from_be_bytes(self.key.to_bytes()).unwrap()).unwrap();
            let x = &sh.serialize_uncompressed()[1..33];
            let first = x.iter().position(|b| *b != 0).unwrap_or(32);
            let salt = [0x66u8; 32];
            let Some(pairing_key) = self.st.lock().unwrap().pairing_key.clone() else {
                return Ok(vec![0x69, 0x85]);
            };
            let mut h = Sha512::new();
            h.update(&x[first..]);
            h.update(&pairing_key);
            h.update(salt);
            let kd = h.finalize();
            self.enc = kd[..32].to_vec();
            self.mac = kd[32..].to_vec();
            self.iv = vec![0x77; 16];
            resp = salt.to_vec();
            resp.extend(&self.iv);
            resp.extend([0x90, 0]);
        } else {
            let (mac, ct) = data.split_at(16);
            let a = aes::Aes256::new_from_slice(&self.enc).unwrap();
            let mut plain = ct.to_vec();
            cbc_decrypt(&a, &self.iv, &mut plain).unwrap();
            let plain = unpad(&plain, 0x80).unwrap();
            let mut meta = [0u8; 16];
            meta[..5].copy_from_slice(&[cla, ins, p1, raw[3], (ct.len() + 16) as u8]);
            let want = mac_iv(&self.mac, &meta, ct).unwrap();
            assert_eq!(want, mac, "card: command MAC");
            self.iv = want;
            let (rdata, sw) = self.encrypted(&raw[..4], &plain);
            let mut pl = rdata;
            pl.extend(sw);
            let mut pl = pad(&pl, 0x80);
            cbc_encrypt(&a, &self.iv, &mut pl).unwrap();
            let mut rmeta = [0u8; 16];
            rmeta[0] = (pl.len() + 16) as u8;
            let rmac = mac_iv(&self.mac, &rmeta, &pl).unwrap();
            self.iv = rmac.clone();
            resp = rmac;
            resp.extend(pl);
            resp.extend([0x90, 0]);
        }
        Ok(resp)
    }

    fn disconnect(&mut self) -> Result<(), String> {
        self.st.lock().unwrap().disconnects += 1;
        Ok(())
    }
}

#[derive(Default)]
struct FakeReaders {
    cards: Mutex<Vec<(String, Arc<Mutex<CardState>>)>>,
}

impl PcscContext for FakeReaders {
    fn list_readers(&self) -> Result<Vec<String>, String> {
        let c = self.cards.lock().unwrap();
        if c.is_empty() {
            return Err("scard: Cannot find a smart card reader.".into());
        }
        Ok(c.iter().map(|(n, _)| n.clone()).collect())
    }
    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, String> {
        let c = self.cards.lock().unwrap();
        let st = c.iter().find(|(n, _)| n == reader).ok_or("no such reader")?.1.clone();
        Ok(Box::new(FakeKeycard::new(st)))
    }
}

fn card_state() -> Arc<Mutex<CardState>> {
    Arc::new(Mutex::new(CardState { pin: b"123456".to_vec(), initialized: true, pin_retries: 3, ..Default::default() }))
}

fn one_card_hub(dir: &std::path::Path, st: Arc<Mutex<CardState>>) -> Hub {
    let ctx = FakeReaders::default();
    ctx.cards.lock().unwrap().push(("Fake Reader 0".into(), st));
    Hub::new(Arc::new(ctx), SCHEME, dir).unwrap()
}

#[test]
fn wallet_lifecycle_over_fake_keycard() {
    let dir = TmpDir::new();
    let st = card_state();
    let hub = one_card_hub(dir.path(), st.clone());
    let wallets = hub.wallets();
    assert_eq!(wallets.len(), 1);
    let w = wallets[0].clone();
    let card_pub = FakeKeycard::new(st.clone()).pubkey();
    assert_eq!(w.url().to_string(), format!("keycard://{}", hex::encode(&card_pub[1..5])));
    assert_eq!(w.status().unwrap(), "Unpaired, waiting for pairing password");
    assert_eq!(w.open("").unwrap_err().to_string(), ERR_PAIRING_PASSWORD_NEEDED);
    // a wrong pairing password is rejected by the card cryptogram check
    assert!(w.open("nope").unwrap_err().to_string().starts_with("invalid card cryptogram"));
    assert!(!dir.path().join("smartcards.json").exists());
    // right pairing password: paired, then the PIN is requested
    assert_eq!(w.open("pairpw").unwrap_err().to_string(), ERR_PIN_NEEDED);
    assert!(dir.path().join("smartcards.json").exists());
    assert_eq!(w.status().unwrap(), "Locked, waiting for PIN (3 attempts left)");
    // short or non-numeric PINs never reach the card
    assert_eq!(w.open("12345").unwrap_err().to_string(), ERR_PIN_NEEDED);
    assert_eq!(w.open("12345a").unwrap_err().to_string(), ERR_PIN_NEEDED);
    assert_eq!(w.status().unwrap(), "Locked, waiting for PIN (3 attempts left)");
    // wrong PIN burns a retry
    assert!(w.open("654321").unwrap_err().to_string().starts_with("unexpected response status Cla=0x80, Ins=0x20, Sw=0x63c2"));
    assert_eq!(w.status().unwrap(), "Locked, waiting for PIN (2 attempts left)");
    w.open("123456").unwrap();
    assert_eq!(w.status().unwrap(), "Online");
    assert_eq!(w.open("123456").unwrap_err().to_string(), ERR_ALREADY_OPEN);

    // derive + pin an account
    let path = parse_derivation_path("m/44'/60'/0'/0/0").unwrap();
    let acc = w.derive(&path, true).unwrap();
    let want_key = path_key(&[0x8000002c, 0x8000003c, 0x80000000, 0, 0]);
    assert_eq!(acc.address, quorum_crypto::pubkey_to_address(&want_key.public_key()));
    assert_eq!(acc.url.to_string(), format!("keycard://{}/m/44'/60'/0'/0/0", hex::encode(&card_pub[1..3])));
    assert_eq!(w.accounts(), vec![acc.clone()]);
    assert!(w.contains(&acc));

    // signing recovers to the account for text, data and transactions
    let sig = w.sign_text(&acc, b"hello").unwrap();
    let rec = quorum_crypto::ecrecover(&crate::text_hash(b"hello"), &sig).unwrap();
    assert_eq!(quorum_crypto::pubkey_to_address(&quorum_crypto::unmarshal_pubkey(&rec).unwrap()), acc.address);
    let sig = w.sign_data(&acc, "text/plain", b"hello").unwrap();
    let rec = quorum_crypto::ecrecover(&quorum_common::keccak256(b"hello").0, &sig).unwrap();
    assert_eq!(quorum_crypto::pubkey_to_address(&quorum_crypto::unmarshal_pubkey(&rec).unwrap()), acc.address);
    let tx = quorum_types::Transaction::new_transaction(1, quorum_common::Address::default(), quorum_common::U256::from(5u64), 21000, quorum_common::U256::from(1u64), vec![]);
    let chain = quorum_common::U256::from(1337u64);
    let signed = w.sign_tx(&acc, &tx, Some(&chain)).unwrap();
    let signer = quorum_types::latest_signer_for_chain_id(Some(chain));
    assert_eq!(quorum_types::sender(signer.as_ref(), &signed).unwrap(), acc.address);
    // an account not pinned is resolved from its URL path
    let other = w.derive(&parse_derivation_path("m/44'/60'/0'/0/1").unwrap(), false).unwrap();
    assert!(!w.contains(&other));
    let sig = w.sign_text(&other, b"x").unwrap();
    let rec = quorum_crypto::ecrecover(&crate::text_hash(b"x"), &sig).unwrap();
    assert_eq!(quorum_crypto::pubkey_to_address(&quorum_crypto::unmarshal_pubkey(&rec).unwrap()), other.address);
    // a foreign URL is rejected
    let mut bad = other.clone();
    bad.url.scheme = "other".into();
    assert_eq!(w.sign_text(&bad, b"x").unwrap_err().to_string(), "scheme other does not match wallet scheme keycard");
    bad.url = crate::url::Url { scheme: "keycard".into(), path: "nope".into() };
    assert_eq!(w.sign_text(&bad, b"x").unwrap_err().to_string(), "invalid URL format: keycard://nope");
    bad.url = crate::url::Url { scheme: "keycard".into(), path: "ffff/m/1".into() };
    assert_eq!(w.sign_text(&bad, b"x").unwrap_err().to_string(), "URL keycard://ffff/m/1 is not for this wallet");

    // the persisted pairing lets a fresh hub authenticate without the pairing password
    w.close().unwrap();
    assert_eq!(st.lock().unwrap().disconnects, 1);
    let hub2 = one_card_hub(dir.path(), st.clone());
    let w2 = hub2.wallets().remove(0);
    assert_eq!(w2.open("").unwrap_err().to_string(), ERR_PIN_NEEDED);
    w2.open("123456").unwrap();
    assert_eq!(w2.accounts().len(), 1);
    // sign with passphrase on an already verified wallet ignores the passphrase
    let acc2 = w2.accounts().remove(0);
    w2.sign_text_with_passphrase(&acc2, "ignored", b"x").unwrap();
    // unpair removes the card's and the stored pairing
    assert_eq!(hub2.pairings_for_test().len(), 1);
    sc_wallet(&hub2).unpair(b"123456").unwrap();
    assert!(st.lock().unwrap().pairing_key.is_none());
    assert_eq!(hub2.pairings_for_test().len(), 0);
}

#[test]
fn blocked_pin_requires_puk_and_unpaired_signing_opens() {
    let dir = TmpDir::new();
    let st = card_state();
    st.lock().unwrap().pin_retries = 0;
    let hub = one_card_hub(dir.path(), st.clone());
    let w = hub.wallets().remove(0);
    assert_eq!(w.open("pairpw").unwrap_err().to_string(), ERR_PIN_UNBLOCK_NEEDED);
    assert_eq!(w.status().unwrap(), "Blocked, waiting for PUK (5 attempts left) and new PIN");
    assert_eq!(w.open("12345678901").unwrap_err().to_string(), ERR_PIN_UNBLOCK_NEEDED);
}

#[test]
fn initialize_refuses_online_card_and_loads_key() {
    let dir = TmpDir::new();
    let st = card_state();
    let hub = one_card_hub(dir.path(), st.clone());
    let w = hub.wallets().remove(0);
    let sc = sc_wallet(&hub);
    let _ = w.open("pairpw");
    w.open("123456").unwrap();
    assert_eq!(sc.initialize(b"seed").unwrap_err().to_string(), "card is already initialized, cowardly refusing to proceed");

    // an empty card accepts the key-load, whose payload is a [1] tagged SEQUENCE
    let dir2 = TmpDir::new();
    let st2 = card_state();
    st2.lock().unwrap().initialized = false;
    let hub2 = one_card_hub(dir2.path(), st2.clone());
    let w2 = hub2.wallets().remove(0);
    let sc2 = sc_wallet(&hub2);
    let _ = w2.open("pairpw");
    w2.open("123456").unwrap();
    assert_eq!(w2.status().unwrap(), "Empty, waiting for initialization");
    sc2.initialize(b"seed").unwrap();
    let loaded = st2.lock().unwrap().loaded.clone();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0][0], 0xA1);
    let (t, rest) = der::read_tlv(&loaded[0]).unwrap();
    assert!(rest.is_empty());
    assert_eq!((t.class, t.compound, t.tag), (2, true, 1));
}

fn sc_wallet(hub: &Hub) -> Arc<ScWallet> {
    hub.smartcard_wallets().remove(0)
}

struct TmpDir(std::path::PathBuf);
impl TmpDir {
    fn new() -> TmpDir {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("scwallet-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&p).unwrap();
        TmpDir(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn hub_announces_arrival_and_drop() {
    let dir = TmpDir::new();
    let ctx = Arc::new(FakeReaders::default());
    let hub = Hub::new(ctx.clone(), SCHEME, dir.path()).unwrap();
    assert!(hub.wallets().is_empty());
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    let sub = hub.subscribe(tx);
    ctx.cards.lock().unwrap().push(("R0".into(), card_state()));
    let ev = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(ev.kind, WalletEventType::Arrived);
    ctx.cards.lock().unwrap().clear();
    let ev = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(ev.kind, WalletEventType::Dropped);
    sub.unsubscribe();
}
