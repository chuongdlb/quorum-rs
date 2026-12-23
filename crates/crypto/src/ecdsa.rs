//! Go `crypto/crypto.go` and `crypto/signature_cgo.go` (+ `crypto/secp256k1` wrapper errors).

use quorum_common::{keccak256_concat, Address, Hash, U256};
use secp256k1::ecdsa::{RecoverableSignature, RecoveryId, Signature};
use secp256k1::{Message, PublicKey as SecpPublic, SecretKey};
use std::fmt;
use std::io::Read;
use tiny_keccak::{Hasher, Keccak};

/// Length of a signature with recovery id (`r || s || v`).
pub const SIGNATURE_LENGTH: usize = 64 + 1;
/// Byte offset of the recovery id within a signature.
pub const RECOVERY_ID_OFFSET: usize = 64;
/// Exact length of a signature digest.
pub const DIGEST_LENGTH: usize = 32;

/// Order of the secp256k1 group.
const N: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xba,
    0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];
/// N / 2 (floor).
const HALF_N: [u8; 32] = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x5d,
    0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0,
];

/// Errors; `Display` text is identical to the Go error strings.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid message length, need 32 bytes")]
    InvalidMsgLen,
    #[error("invalid signature length")]
    InvalidSignatureLen,
    #[error("invalid signature recovery id")]
    InvalidRecoveryId,
    #[error("invalid private key")]
    InvalidKey,
    #[error("invalid public key")]
    InvalidPubkey,
    #[error("signing failed")]
    SignFailed,
    #[error("recovery failed")]
    RecoverFailed,
    /// Go `errInvalidPubkey` of `crypto.UnmarshalPubkey`.
    #[error("invalid secp256k1 public key")]
    InvalidSecpPubkey,
    #[error("hash is required to be exactly {DIGEST_LENGTH} bytes ({0})")]
    InvalidDigestLen(usize),
    /// `toECDSA` / `HexToECDSA` / key file errors (message text as in Go).
    #[error("{0}")]
    Key(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------------------------
// keccak

/// Streaming Keccak-256 (Go `crypto.KeccakState`).
#[derive(Clone)]
pub struct KeccakState(Keccak);

impl Default for KeccakState {
    fn default() -> Self {
        Self::new()
    }
}

impl KeccakState {
    pub fn new() -> Self {
        KeccakState(Keccak::v256())
    }
    pub fn write(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    pub fn reset(&mut self) {
        self.0 = Keccak::v256();
    }
    /// Finalize into 32 bytes (consumes the running state; call `reset` before reuse).
    pub fn read_hash(&mut self) -> Hash {
        let k = std::mem::replace(&mut self.0, Keccak::v256());
        let mut out = [0u8; 32];
        k.finalize(&mut out);
        Hash(out)
    }
    /// Go `crypto.HashData`: reset, write `data`, read the hash.
    pub fn hash_data(&mut self, data: &[u8]) -> Hash {
        self.reset();
        self.write(data);
        self.read_hash()
    }
}

/// Go `crypto.Keccak512`.
pub fn keccak512(data: &[&[u8]]) -> [u8; 64] {
    let mut k = Keccak::v512();
    for d in data {
        k.update(d);
    }
    let mut out = [0u8; 64];
    k.finalize(&mut out);
    out
}

// ---------------------------------------------------------------------------------------------
// keys

/// secp256k1 private key (Go `*ecdsa.PrivateKey` on `S256()`), always valid (`0 < d < N`).
#[derive(Clone, PartialEq, Eq)]
pub struct PrivateKey(SecretKey);

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}

/// secp256k1 public key (Go `*ecdsa.PublicKey` on `S256()`), always a valid curve point.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(SecpPublic);

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", hex::encode(self.0.serialize_uncompressed()))
    }
}

impl PrivateKey {
    /// Go `FromECDSA`: the 32-byte big-endian `D`.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.to_secret_bytes()
    }
    pub fn public_key(&self) -> PublicKey {
        PublicKey(SecpPublic::from_secret_key(&self.0))
    }
    /// Go `ScalarMult(pub, D)` x coordinate used by ECIES `GenerateShared`.
    /// Returns `None` for the point at infinity (cannot happen for a valid key and point).
    pub(crate) fn ecdh_x(&self, pubkey: &PublicKey) -> Option<[u8; 32]> {
        let scalar = secp256k1::Scalar::from_be_bytes(self.to_bytes()).ok()?;
        let p = pubkey.0.mul_tweak(&scalar).ok()?;
        let u = p.serialize_uncompressed();
        let mut x = [0u8; 32];
        x.copy_from_slice(&u[1..33]);
        Some(x)
    }
}

impl PublicKey {
    /// Go `FromECDSAPub`: 65-byte uncompressed encoding.
    pub fn to_uncompressed(&self) -> [u8; 65] {
        self.0.serialize_uncompressed()
    }
    /// 33-byte compressed encoding.
    pub fn to_compressed(&self) -> [u8; 33] {
        self.0.serialize()
    }
    /// The `X` coordinate, big-endian.
    pub fn x(&self) -> [u8; 32] {
        let mut o = [0u8; 32];
        o.copy_from_slice(&self.0.serialize_uncompressed()[1..33]);
        o
    }
    /// The `Y` coordinate, big-endian.
    pub fn y(&self) -> [u8; 32] {
        let mut o = [0u8; 32];
        o.copy_from_slice(&self.0.serialize_uncompressed()[33..65]);
        o
    }
}

/// Go `GenerateKey`.
pub fn generate_key() -> PrivateKey {
    loop {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("system randomness unavailable");
        if let Ok(k) = SecretKey::from_secret_bytes(b) {
            return PrivateKey(k);
        }
    }
}

/// Go `ToECDSA`: private key from the 32-byte `D` value.
pub fn to_ecdsa(d: &[u8]) -> Result<PrivateKey, Error> {
    to_ecdsa_inner(d, true)
}

/// Go `ToECDSAUnsafe`: accepts short (zero-prefix-trimmed) encodings; `None` on any error.
pub fn to_ecdsa_unsafe(d: &[u8]) -> Option<PrivateKey> {
    to_ecdsa_inner(d, false).ok()
}

fn to_ecdsa_inner(d: &[u8], strict: bool) -> Result<PrivateKey, Error> {
    if strict && 8 * d.len() != 256 {
        return Err(Error::Key("invalid length, need 256 bits".into()));
    }
    // big.Int.SetBytes ignores leading zeros.
    let first = d.iter().position(|&b| b != 0).unwrap_or(d.len());
    let d = &d[first..];
    if d.len() > 32 {
        return Err(Error::Key("invalid private key, >=N".into()));
    }
    let mut buf = [0u8; 32];
    buf[32 - d.len()..].copy_from_slice(d);
    if buf >= N {
        return Err(Error::Key("invalid private key, >=N".into()));
    }
    if buf == [0u8; 32] {
        return Err(Error::Key("invalid private key, zero or negative".into()));
    }
    SecretKey::from_secret_bytes(buf)
        .map(PrivateKey)
        .map_err(|_| Error::Key("invalid private key".into()))
}

/// Go `UnmarshalPubkey`: only the 65-byte uncompressed form (prefix `0x04`) on the curve.
pub fn unmarshal_pubkey(pub_bytes: &[u8]) -> Result<PublicKey, Error> {
    if pub_bytes.len() != 65 || pub_bytes[0] != 4 {
        return Err(Error::InvalidSecpPubkey);
    }
    SecpPublic::from_slice(pub_bytes)
        .map(PublicKey)
        .map_err(|_| Error::InvalidSecpPubkey)
}

/// Go `FromECDSAPub`.
pub fn from_ecdsa_pub(p: &PublicKey) -> [u8; 65] {
    p.to_uncompressed()
}

/// Go `FromECDSA`.
pub fn from_ecdsa(k: &PrivateKey) -> [u8; 32] {
    k.to_bytes()
}

/// Go `PubkeyToAddress`.
pub fn pubkey_to_address(p: &PublicKey) -> Address {
    let u = p.to_uncompressed();
    let h = keccak256_concat(&[&u[1..]]);
    Address::from_slice(&h.0[12..])
}

/// Go `CompressPubkey`.
pub fn compress_pubkey(p: &PublicKey) -> [u8; 33] {
    p.to_compressed()
}

/// Go `DecompressPubkey`: 33-byte compressed form only.
pub fn decompress_pubkey(pubkey: &[u8]) -> Result<PublicKey, Error> {
    if pubkey.len() != 33 {
        return Err(Error::InvalidPubkey);
    }
    SecpPublic::from_slice(pubkey)
        .map(PublicKey)
        .map_err(|_| Error::InvalidPubkey)
}

// ---------------------------------------------------------------------------------------------
// signatures

/// Go `Sign`: `r || s || v` with `v` in {0, 1}; `digest` must be exactly 32 bytes.
pub fn sign(digest: &[u8], key: &PrivateKey) -> Result<[u8; 65], Error> {
    if digest.len() != DIGEST_LENGTH {
        return Err(Error::InvalidDigestLen(digest.len()));
    }
    let mut d = [0u8; 32];
    d.copy_from_slice(digest);
    Ok(sign_hash(&Hash(d), key))
}

/// Infallible variant of [`sign`] for a typed 32-byte hash.
///
/// Uses libsecp256k1 directly with a process-wide signing context: the high-level wrapper
/// re-randomizes its thread-local signing context after every signature (a full gen-table blind
/// scalar multiplication), which is pure overhead for a deterministic RFC6979 signature.
pub fn sign_hash(digest: &Hash, key: &PrivateKey) -> [u8; 65] {
    use std::sync::OnceLock;
    static SIGN_CTX: OnceLock<secp256k1::Secp256k1<secp256k1::All>> = OnceLock::new();
    let ctx = SIGN_CTX.get_or_init(secp256k1::Secp256k1::new).ctx().as_ptr();
    let sk = key.to_bytes();
    unsafe {
        let mut rsig = secp256k1::ffi::recovery::RecoverableSignature::new();
        let res = secp256k1::ffi::recovery::secp256k1_ecdsa_sign_recoverable(
            ctx,
            &mut rsig,
            digest.0.as_ptr(),
            sk.as_ptr(),
            secp256k1::ffi::secp256k1_nonce_function_rfc6979,
            std::ptr::null(),
        );
        assert_eq!(res, 1, "secp256k1 signing failed");
        let mut out = [0u8; 65];
        let mut recid: i32 = 0;
        let sres = secp256k1::ffi::recovery::secp256k1_ecdsa_recoverable_signature_serialize_compact(
            ctx,
            out.as_mut_ptr(),
            &mut recid,
            &rsig,
        );
        assert_eq!(sres, 1, "secp256k1 signature serialization failed");
        out[64] = recid as u8;
        out
    }
}

/// Go `Ecrecover`: 65-byte uncompressed public key of the signer.
pub fn ecrecover(hash: &[u8], sig: &[u8]) -> Result<[u8; 65], Error> {
    if hash.len() != 32 {
        return Err(Error::InvalidMsgLen);
    }
    if sig.len() != 65 {
        return Err(Error::InvalidSignatureLen);
    }
    if sig[64] >= 4 {
        return Err(Error::InvalidRecoveryId);
    }
    let rec = RecoveryId::try_from(sig[64] as i32).map_err(|_| Error::InvalidRecoveryId)?;
    let rs = RecoverableSignature::from_compact(&sig[..64], rec).map_err(|_| Error::RecoverFailed)?;
    let mut d = [0u8; 32];
    d.copy_from_slice(hash);
    let pk = rs.recover_ecdsa(Message::from_digest(d)).map_err(|_| Error::RecoverFailed)?;
    Ok(pk.serialize_uncompressed())
}

/// Go `SigToPub`.
pub fn sig_to_pub(hash: &[u8], sig: &[u8]) -> Result<PublicKey, Error> {
    let s = ecrecover(hash, sig)?;
    unmarshal_pubkey(&s)
}

/// Go `VerifySignature`: `pubkey` is compressed (33), uncompressed (65) or hybrid (65);
/// `signature` is 64-byte `r || s`; high-s signatures are rejected.
pub fn verify_signature(pubkey: &[u8], digest: &[u8], signature: &[u8]) -> bool {
    if digest.len() != 32 || signature.len() != 64 || pubkey.is_empty() {
        return false;
    }
    let Ok(sig) = Signature::from_compact(signature) else { return false };
    let Ok(pk) = SecpPublic::from_slice(pubkey) else { return false };
    let mut d = [0u8; 32];
    d.copy_from_slice(digest);
    secp256k1::ecdsa::verify(&sig, Message::from_digest(d), &pk).is_ok()
}

/// Go `ValidateSignatureValues` (`v` is expected to be 0 or 1; 10 and 11 are accepted as in Go).
pub fn validate_signature_values(v: u8, r: &U256, s: &U256, homestead: bool) -> bool {
    let one = U256::from(1u64);
    if *r < one || *s < one {
        return false;
    }
    let n = U256::from_be_bytes(N);
    let half = U256::from_be_bytes(HALF_N);
    if homestead && *s > half {
        return false;
    }
    *r < n && *s < n && (v == 0 || v == 1 || v == 10 || v == 11)
}

// ---------------------------------------------------------------------------------------------
// addresses

/// Go `CreateAddress`: `keccak256(rlp([sender, nonce]))[12:]`.
pub fn create_address(b: Address, nonce: u64) -> Address {
    // payload: 0x94 || addr (21 bytes) || rlp(nonce) (1..=9 bytes); always < 56 bytes.
    let mut buf = [0u8; 1 + 21 + 9];
    buf[1] = 0x94;
    buf[2..22].copy_from_slice(&b.0);
    let mut n = 22;
    if nonce == 0 {
        buf[n] = 0x80;
        n += 1;
    } else if nonce < 0x80 {
        buf[n] = nonce as u8;
        n += 1;
    } else {
        let be = nonce.to_be_bytes();
        let skip = be.iter().take_while(|&&x| x == 0).count();
        let sig = &be[skip..];
        buf[n] = 0x80 + sig.len() as u8;
        buf[n + 1..n + 1 + sig.len()].copy_from_slice(sig);
        n += 1 + sig.len();
    }
    buf[0] = 0xc0 + (n - 1) as u8;
    let h = keccak256_concat(&[&buf[..n]]);
    Address::from_slice(&h.0[12..])
}

/// Go `CreateAddress2`.
pub fn create_address2(b: Address, salt: [u8; 32], inithash: &[u8]) -> Address {
    let h = keccak256_concat(&[&[0xff], &b.0, &salt, inithash]);
    Address::from_slice(&h.0[12..])
}

// ---------------------------------------------------------------------------------------------
// key files

/// Go `HexToECDSA`.
pub fn hex_to_ecdsa(hexkey: &str) -> Result<PrivateKey, Error> {
    let b = go_hex_decode(hexkey.as_bytes()).map_err(|e| match e {
        HexErr::InvalidByte(c) => Error::Key(format!("invalid hex character {} in private key", go_quote_byte(c))),
        HexErr::Length => Error::Key("invalid hex data for private key".into()),
    })?;
    to_ecdsa(&b)
}

enum HexErr {
    InvalidByte(u8),
    Length,
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Go `hex.DecodeString` error semantics (decodes pairs, reports the first bad byte; an odd
/// trailing byte is checked for validity before reporting the length error).
fn go_hex_decode(src: &[u8]) -> Result<Vec<u8>, HexErr> {
    let mut out = Vec::with_capacity(src.len() / 2);
    let mut i = 0;
    while i + 1 < src.len() {
        let a = hex_val(src[i]).ok_or(HexErr::InvalidByte(src[i]))?;
        let b = hex_val(src[i + 1]).ok_or(HexErr::InvalidByte(src[i + 1]))?;
        out.push(a << 4 | b);
        i += 2;
    }
    if src.len() % 2 == 1 {
        if hex_val(src[src.len() - 1]).is_none() {
            return Err(HexErr::InvalidByte(src[src.len() - 1]));
        }
        return Err(HexErr::Length);
    }
    Ok(out)
}

/// Go `fmt.Sprintf("%q", byteValue)`: a single-quoted Go character literal.
fn go_quote_byte(c: u8) -> String {
    match c {
        b'\'' => "'\\''".into(),
        b'\\' => "'\\\\'".into(),
        0x07 => "'\\a'".into(),
        0x08 => "'\\b'".into(),
        0x0c => "'\\f'".into(),
        b'\n' => "'\\n'".into(),
        b'\r' => "'\\r'".into(),
        b'\t' => "'\\t'".into(),
        0x0b => "'\\v'".into(),
        0x20..=0x7e => format!("'{}'", c as char),
        0..=0x1f | 0x7f => format!("'\\x{:02x}'", c),
        0x80..=0x9f | 0xa0 | 0xad => format!("'\\u{:04x}'", c),
        _ => format!("'{}'", c as char),
    }
}

/// Go `LoadECDSA`: 64 hex characters, optionally followed by up to two newlines.
pub fn load_ecdsa(file: impl AsRef<std::path::Path>) -> Result<PrivateKey, Error> {
    let fd = std::fs::File::open(file)?;
    let mut r = std::io::BufReader::new(fd);
    let mut buf = [0u8; 64];
    let n = read_ascii(&mut buf, &mut r)?;
    if n != buf.len() {
        return Err(Error::Key("key file too short, want 64 hex characters".into()));
    }
    check_key_file_end(&mut r)?;
    // The bytes are all >= '!' and < 0x80 or arbitrary; Go converts with string(buf).
    match std::str::from_utf8(&buf) {
        Ok(s) => hex_to_ecdsa(s),
        Err(_) => {
            // Non-UTF8 bytes can never be valid hex: report the first offending byte like Go.
            let bad = buf.iter().copied().find(|&c| hex_val(c).is_none()).unwrap_or(0);
            Err(Error::Key(format!("invalid hex character {} in private key", go_quote_byte(bad))))
        }
    }
}

fn read_byte(r: &mut impl Read) -> std::io::Result<Option<u8>> {
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(b[0])),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Go `readASCII`: stops when the buffer is full, at EOF, or at a control character (< '!').
fn read_ascii(buf: &mut [u8], r: &mut impl Read) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match read_byte(r)? {
            None => return Ok(n),
            Some(c) if c < b'!' => return Ok(n),
            Some(c) => buf[n] = c,
        }
        n += 1;
    }
    Ok(n)
}

/// Go `checkKeyFileEnd`.
fn check_key_file_end(r: &mut impl Read) -> Result<(), Error> {
    let mut i = 0;
    loop {
        match read_byte(r)? {
            None => return Ok(()),
            Some(b) if b != b'\n' && b != b'\r' => {
                return Err(Error::Key(format!("invalid character {} at end of key file", go_quote_byte(b))))
            }
            Some(_) if i >= 2 => return Err(Error::Key("key file too long, want 64 hex characters".into())),
            Some(_) => {}
        }
        i += 1;
    }
}

/// Go `SaveECDSA`: hex-encoded key, mode 0600 (no trailing newline).
pub fn save_ecdsa(file: impl AsRef<std::path::Path>, key: &PrivateKey) -> Result<(), Error> {
    use std::io::Write;
    let k = hex::encode(key.to_bytes());
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(file)?;
    f.write_all(k.as_bytes())?;
    Ok(())
}
