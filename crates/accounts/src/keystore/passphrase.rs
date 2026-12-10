//! Port of `accounts/keystore/passphrase.go` and `plain.go`: web3 secret storage v3 (scrypt and
//! pbkdf2), v1 decryption and the cleartext key store.

use super::key::*;
use super::util::*;
use crate::{Account, Error};
use aes::cipher::{BlockDecrypt, KeyInit, KeyIvInit, StreamCipher};
use quorum_common::{keccak256_concat, Address};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const KEY_HEADER_KDF: &str = "scrypt";
/// Go `StandardScryptN`: 256MB of memory and about 1 second of CPU on a modern processor.
pub const STANDARD_SCRYPT_N: i32 = 1 << 18;
pub const STANDARD_SCRYPT_P: i32 = 1;
/// Go `LightScryptN`: 4MB of memory and about 100ms of CPU.
pub const LIGHT_SCRYPT_N: i32 = 1 << 12;
pub const LIGHT_SCRYPT_P: i32 = 6;
const SCRYPT_R: i32 = 8;
const SCRYPT_DK_LEN: i32 = 32;

/// Go `CryptoJSON`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CryptoJson {
    pub cipher: String,
    pub ciphertext: String,
    pub cipherparams: CipherParamsJson,
    pub kdf: String,
    /// Sorted by key on output, like a Go map.
    pub kdfparams: Map<String, Value>,
    pub mac: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CipherParamsJson {
    pub iv: String,
}

#[derive(Serialize)]
struct EncryptedKeyJsonV3<'a> {
    address: String,
    crypto: &'a CryptoJson,
    id: String,
    version: i64,
}

/// Go `keyStorePassphrase`.
pub struct KeyStorePassphrase {
    pub keys_dir_path: String,
    pub scrypt_n: i32,
    pub scrypt_p: i32,
    /// Used for testing: skips the verification of the stored file.
    pub skip_key_file_verification: bool,
}

impl KeyStoreBackend for KeyStorePassphrase {
    fn get_key(&self, addr: &Address, filename: &str, auth: &str) -> Result<Key, Error> {
        // Load the key from the keystore and decrypt its contents
        let keyjson = std::fs::read(filename).map_err(|e| io_err("open", filename, &e))?;
        let key = decrypt_key(&keyjson, auth)?;
        // Make sure we're really operating on the requested key (no swap attacks)
        if key.address != *addr {
            return Err(Error::Other(format!(
                "key content mismatch: have account {}, want {}",
                hex::encode(key.address.0),
                hex::encode(addr.0)
            )));
        }
        Ok(key)
    }

    fn store_key(&self, filename: &str, key: &Key, auth: &str) -> Result<(), Error> {
        let keyjson = encrypt_key(key, auth, self.scrypt_n, self.scrypt_p)?;
        // Write into temporary file
        let tmp_name = write_temporary_key_file(filename, &keyjson)?;
        if !self.skip_key_file_verification {
            // Verify that we can decrypt the file with the given password.
            if let Err(e) = self.get_key(&key.address, &tmp_name, auth) {
                let msg = format!(
                    "An error was encountered when saving and verifying the keystore file. \n\
                     This indicates that the keystore is corrupted. \n\
                     The corrupted file is stored at \n{}\n\
                     Please file a ticket at:\n\n\
                     https://github.com/ethereum/go-ethereum/issues.\
                     The error was : {}",
                    tmp_name, e
                );
                return Err(Error::Other(msg));
            }
        }
        std::fs::rename(&tmp_name, filename).map_err(|e| Error::Other(format!("rename {} {}: {}", tmp_name, filename, crate::error::go_io_error(&e))))
    }

    fn join_path(&self, filename: &str) -> String {
        join_keys_dir(&self.keys_dir_path, filename)
    }

    fn scrypt_params(&self) -> Option<(i32, i32)> {
        Some((self.scrypt_n, self.scrypt_p))
    }
}

pub(crate) fn join_keys_dir(dir: &str, filename: &str) -> String {
    if std::path::Path::new(filename).is_absolute() {
        filename.to_string()
    } else {
        join_path(dir, filename)
    }
}

/// Go-style `op path: reason` text of an I/O error.
pub fn io_err(op: &str, path: &str, e: &std::io::Error) -> Error {
    Error::Other(format!("{} {}: {}", op, path, crate::error::go_io_error(e)))
}

/// Go `StoreKey`: generates a key, encrypts with 'auth' and stores in the given directory.
pub fn store_key(dir: &str, auth: &str, scrypt_n: i32, scrypt_p: i32) -> Result<Account, Error> {
    let ks = KeyStorePassphrase { keys_dir_path: dir.to_string(), scrypt_n, scrypt_p, skip_key_file_verification: false };
    let (_, a) = store_new_key(&ks, auth)?;
    Ok(a)
}

fn scrypt_key(pass: &[u8], salt: &[u8], n: i64, r: i64, p: i64, dk_len: i64) -> Result<Vec<u8>, Error> {
    if n <= 1 || n & (n - 1) != 0 {
        return Err(Error::other("scrypt: N must be > 1 and a power of 2"));
    }
    let max_int = i64::MAX;
    if r <= 0 || p <= 0 || (r as u64) * (p as u64) >= 1 << 30 || r > max_int / 128 / p || r > max_int / 256 || n > max_int / 128 / r {
        return Err(Error::other("scrypt: parameters are too large"));
    }
    // Go would try to allocate 128*N*r bytes and crash the process when that is absurd.
    if (n as u128) * (r as u128) * 128 > (1u128 << 36) {
        return Err(Error::other("scrypt: parameters are too large"));
    }
    if dk_len <= 0 || dk_len > (1 << 30) {
        return Err(Error::other("scrypt: invalid output length"));
    }
    Ok(scrypt_derive(pass, salt, n as usize, r as usize, p as usize, dk_len as usize))
}

/// scrypt as in `golang.org/x/crypto/scrypt`. The `scrypt` crate rejects N >= 2^(16r)
/// (RFC 7914 requirement) while Go accepts it, and real keyfiles exist with r=1, N=2^18
/// (the web3 wiki test vector), so the algorithm is implemented here. Memory is 128*N*r bytes
/// for V and is freed on return.
fn scrypt_derive(pass: &[u8], salt: &[u8], n: usize, r: usize, p: usize, dk_len: usize) -> Vec<u8> {
    use sha2::Sha256;
    let mut b = vec![0u8; p * 128 * r];
    pbkdf2::pbkdf2_hmac::<Sha256>(pass, salt, 1, &mut b);
    let mut xy = vec![0u32; 64 * r];
    let mut v = vec![0u32; 32 * n * r];
    for chunk in b.chunks_mut(128 * r) {
        ro_mix(chunk, n, r, &mut v, &mut xy);
    }
    let mut out = vec![0u8; dk_len];
    pbkdf2::pbkdf2_hmac::<Sha256>(pass, &b, 1, &mut out);
    for x in v.iter_mut() {
        *x = 0;
    }
    for x in b.iter_mut() {
        *x = 0;
    }
    out
}

#[cfg(test)]
pub(super) fn scrypt_for_test(pass: &[u8], salt: &[u8], n: usize, r: usize, p: usize, dk: usize) -> Vec<u8> {
    scrypt_derive(pass, salt, n, r, p, dk)
}

fn salsa20_8(b: &mut [u32; 16]) {
    let mut x = *b;
    for _ in 0..4 {
        macro_rules! qr {
            ($a:expr, $b:expr, $c:expr, $d:expr) => {
                x[$b] ^= x[$a].wrapping_add(x[$d]).rotate_left(7);
                x[$c] ^= x[$b].wrapping_add(x[$a]).rotate_left(9);
                x[$d] ^= x[$c].wrapping_add(x[$b]).rotate_left(13);
                x[$a] ^= x[$d].wrapping_add(x[$c]).rotate_left(18);
            };
        }
        // column round
        qr!(0, 4, 8, 12);
        qr!(5, 9, 13, 1);
        qr!(10, 14, 2, 6);
        qr!(15, 3, 7, 11);
        // row round
        qr!(0, 1, 2, 3);
        qr!(5, 6, 7, 4);
        qr!(10, 11, 8, 9);
        qr!(15, 12, 13, 14);
    }
    for i in 0..16 {
        b[i] = b[i].wrapping_add(x[i]);
    }
}

/// `blockMix`: `b` holds 2r 64-byte blocks (as 32r words), `y` is scratch of equal size.
fn block_mix(b: &mut [u32], y: &mut [u32], r: usize) {
    let mut x = [0u32; 16];
    x.copy_from_slice(&b[(2 * r - 1) * 16..2 * r * 16]);
    for i in 0..2 * r {
        for j in 0..16 {
            x[j] ^= b[i * 16 + j];
        }
        salsa20_8(&mut x);
        // even blocks go to the first half, odd blocks to the second half
        let dst = if i % 2 == 0 { (i / 2) * 16 } else { (r + i / 2) * 16 };
        y[dst..dst + 16].copy_from_slice(&x);
    }
    b.copy_from_slice(&y[..32 * r]);
}

fn ro_mix(chunk: &mut [u8], n: usize, r: usize, v: &mut [u32], xy: &mut [u32]) {
    let words = 32 * r;
    let (x, y) = xy.split_at_mut(words);
    for (i, w) in x.iter_mut().enumerate() {
        *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
    }
    for i in 0..n {
        v[i * words..(i + 1) * words].copy_from_slice(x);
        block_mix(x, y, r);
    }
    for _ in 0..n {
        // Integerify: the first word of the last 64-byte block, mod N (N is a power of two)
        let j = (x[(2 * r - 1) * 16] as usize) & (n - 1);
        for k in 0..words {
            x[k] ^= v[j * words + k];
        }
        block_mix(x, y, r);
    }
    for (i, w) in x.iter().enumerate() {
        chunk[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("reading from crypto/rand failed");
    b
}

/// Go `EncryptDataV3`: encrypts the data with the scrypt+aes-128-ctr scheme.
pub fn encrypt_data_v3(data: &[u8], auth: &[u8], scrypt_n: i32, scrypt_p: i32) -> Result<CryptoJson, Error> {
    let salt = random_bytes::<32>();
    let derived_key = scrypt_key(auth, &salt, scrypt_n as i64, SCRYPT_R as i64, scrypt_p as i64, SCRYPT_DK_LEN as i64)?;
    let encrypt_key = &derived_key[..16];

    let iv = random_bytes::<16>();
    let cipher_text = aes_ctr_xor(encrypt_key, data, &iv)?;
    let mac = keccak256_concat(&[&derived_key[16..32], &cipher_text]);

    let mut kdf = Map::new();
    kdf.insert("n".into(), Value::from(scrypt_n));
    kdf.insert("r".into(), Value::from(SCRYPT_R));
    kdf.insert("p".into(), Value::from(scrypt_p));
    kdf.insert("dklen".into(), Value::from(SCRYPT_DK_LEN));
    kdf.insert("salt".into(), Value::from(hex::encode(salt)));
    Ok(CryptoJson {
        cipher: "aes-128-ctr".into(),
        ciphertext: hex::encode(&cipher_text),
        cipherparams: CipherParamsJson { iv: hex::encode(iv) },
        kdf: KEY_HEADER_KDF.into(),
        kdfparams: kdf,
        mac: hex::encode(mac.0),
    })
}

/// Go `EncryptKey`: encrypts a key using the specified scrypt parameters into a json blob.
pub fn encrypt_key(key: &Key, auth: &str, scrypt_n: i32, scrypt_p: i32) -> Result<Vec<u8>, Error> {
    let key_bytes = key.private_bytes();
    let crypto_struct = encrypt_data_v3(&key_bytes, auth.as_bytes(), scrypt_n, scrypt_p)?;
    let v3 = EncryptedKeyJsonV3 { address: hex::encode(key.address.0), crypto: &crypto_struct, id: uuid_string(&key.id), version: VERSION };
    serde_json::to_vec(&v3).map_err(|e| Error::Other(e.to_string()))
}

/// Go `DecryptKey`: decrypts a key from a json blob, returning the private key itself.
pub fn decrypt_key(keyjson: &[u8], auth: &str) -> Result<Key, Error> {
    let (key_bytes, key_id) = decrypt_key_raw(keyjson, auth)?;
    let key = quorum_crypto::to_ecdsa_unsafe(&key_bytes);
    let key = key.ok_or_else(|| Error::other("invalid private key"))?;
    let id = key_id;
    Ok(Key::new(id, quorum_crypto::pubkey_to_address(&key.public_key()), &key))
}

/// The first half of Go `DecryptKey`: the decrypted private key bytes (not padded to 32
/// bytes, like Go's `decryptKeyV3`) and the key id.
pub fn decrypt_key_raw(keyjson: &[u8], auth: &str) -> Result<(Vec<u8>, [u8; 16]), Error> {
    let m = go_json_parse(keyjson)?;
    let obj = match &m {
        Value::Object(o) => o,
        other => {
            return Err(Error::Other(format!("json: cannot unmarshal {} into Go value of type map[string]interface {{}}", json_kind(other))));
        }
    };
    // Depending on the version try to parse one way or another
    let (key_bytes, key_id) = if matches!(obj.get("version"), Some(Value::String(s)) if s == "1") {
        let k = parse_encrypted_key(obj, "encryptedKeyJSONV1", true)?;
        decrypt_key_v1(&k, auth)?
    } else {
        let k = parse_encrypted_key(obj, "encryptedKeyJSONV3", false)?;
        decrypt_key_v3(&k, auth)?
    };
    Ok((key_bytes, key_id))
}

/// Go `encryptedKeyJSONV3`/`V1` after decoding.
pub struct EncryptedKeyJson {
    pub address: String,
    pub crypto: CryptoJson,
    pub id: String,
    pub version_int: i64,
    pub version_str: String,
}

fn parse_encrypted_key(obj: &Map<String, Value>, ty: &str, v1: bool) -> Result<EncryptedKeyJson, Error> {
    let str_field = |name: &str| -> Result<String, Error> {
        match get_field(obj, name) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(other) => Err(unmarshal_type_error(other, &format!("{}.{}", ty, name), "string")),
        }
    };
    let address = str_field("address")?;
    let cr = match get_field(obj, "crypto") {
        None | Some(Value::Null) => parse_crypto(&Map::new(), ty)?,
        Some(Value::Object(o)) => parse_crypto(o, ty)?,
        Some(other) => return Err(unmarshal_type_error(other, &format!("{}.crypto", ty), "keystore.CryptoJSON")),
    };
    let id = str_field("id")?;
    let (mut version_int, mut version_str) = (0, String::new());
    match get_field(obj, "version") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if v1 => version_str = s.clone(),
        Some(Value::Number(n)) if !v1 && (n.is_i64() || n.is_u64()) => version_int = n.as_i64().unwrap_or(i64::MAX),
        Some(other) => return Err(unmarshal_type_error(other, &format!("{}.version", ty), if v1 { "string" } else { "int" })),
    }
    Ok(EncryptedKeyJson { address, crypto: cr, id, version_int, version_str })
}

fn parse_crypto(o: &Map<String, Value>, ty: &str) -> Result<CryptoJson, Error> {
    let f = |name: &str| -> Result<String, Error> {
        match get_field(o, name) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(other) => Err(unmarshal_type_error(other, &format!("{}.crypto.{}", ty, name), "string")),
        }
    };
    let cipher = f("cipher")?;
    let ciphertext = f("ciphertext")?;
    let iv = match get_field(o, "cipherparams") {
        None | Some(Value::Null) => String::new(),
        Some(Value::Object(p)) => match get_field(p, "iv") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => return Err(unmarshal_type_error(other, &format!("{}.crypto.cipherparams.iv", ty), "string")),
        },
        Some(other) => return Err(unmarshal_type_error(other, &format!("{}.crypto.cipherparams", ty), "keystore.cipherparamsJSON")),
    };
    let kdf = f("kdf")?;
    let kdfparams = match get_field(o, "kdfparams") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(p)) => p.clone(),
        Some(other) => return Err(unmarshal_type_error(other, &format!("{}.crypto.kdfparams", ty), "map[string]interface {}")),
    };
    let mac = f("mac")?;
    Ok(CryptoJson { cipher, ciphertext, cipherparams: CipherParamsJson { iv }, kdf, kdfparams, mac })
}

/// Go `DecryptDataV3`: decrypts the scrypt/pbkdf2+aes-128-ctr protected data.
pub fn decrypt_data_v3(crypto_json: &CryptoJson, auth: &str) -> Result<Vec<u8>, Error> {
    if crypto_json.cipher != "aes-128-ctr" {
        return Err(Error::Other(format!("cipher not supported: {}", crypto_json.cipher)));
    }
    let mac = go_hex_decode(&crypto_json.mac)?;
    let iv = go_hex_decode(&crypto_json.cipherparams.iv)?;
    let cipher_text = go_hex_decode(&crypto_json.ciphertext)?;
    let derived_key = get_kdf_key(crypto_json, auth)?;
    if derived_key.len() < 32 {
        return Err(Error::other("derived key too short"));
    }
    let calculated_mac = keccak256_concat(&[&derived_key[16..32], &cipher_text]);
    if calculated_mac.0[..] != mac[..] {
        return Err(Error::Decrypt);
    }
    aes_ctr_xor(&derived_key[..16], &cipher_text, &iv)
}

fn decrypt_key_v3(k: &EncryptedKeyJson, auth: &str) -> Result<(Vec<u8>, [u8; 16]), Error> {
    if k.version_int != VERSION {
        return Err(Error::Other(format!("version not supported: {}", k.version_int)));
    }
    let key_id = uuid_parse(&k.id)?;
    let plain = decrypt_data_v3(&k.crypto, auth)?;
    Ok((plain, key_id))
}

fn decrypt_key_v1(k: &EncryptedKeyJson, auth: &str) -> Result<(Vec<u8>, [u8; 16]), Error> {
    let key_id = uuid_parse(&k.id)?;
    let mac = go_hex_decode(&k.crypto.mac)?;
    let iv = go_hex_decode(&k.crypto.cipherparams.iv)?;
    let cipher_text = go_hex_decode(&k.crypto.ciphertext)?;
    let derived_key = get_kdf_key(&k.crypto, auth)?;
    if derived_key.len() < 32 {
        return Err(Error::other("derived key too short"));
    }
    let calculated_mac = keccak256_concat(&[&derived_key[16..32], &cipher_text]);
    if calculated_mac.0[..] != mac[..] {
        return Err(Error::Decrypt);
    }
    let dk = keccak256_concat(&[&derived_key[..16]]);
    let plain = aes_cbc_decrypt(&dk.0[..16], &cipher_text, &iv)?;
    Ok((plain, key_id))
}

fn ensure_int(x: Option<&Value>, name: &str) -> Result<i64, Error> {
    // Go: `res, ok := x.(int); if !ok { res = int(x.(float64)) }` (panics for anything else)
    match x {
        Some(Value::Number(n)) => Ok(n.as_i64().unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0))),
        _ => Err(Error::Other(format!("invalid KDF parameter {:?}", name))),
    }
}

fn get_kdf_key(c: &CryptoJson, auth: &str) -> Result<Vec<u8>, Error> {
    let auth_array = auth.as_bytes();
    let salt = match c.kdfparams.get("salt") {
        Some(Value::String(s)) => go_hex_decode(s)?,
        _ => return Err(Error::other("invalid KDF parameter \"salt\"")),
    };
    let dk_len = ensure_int(c.kdfparams.get("dklen"), "dklen")?;
    if c.kdf == KEY_HEADER_KDF {
        let n = ensure_int(c.kdfparams.get("n"), "n")?;
        let r = ensure_int(c.kdfparams.get("r"), "r")?;
        let p = ensure_int(c.kdfparams.get("p"), "p")?;
        scrypt_key(auth_array, &salt, n, r, p, dk_len)
    } else if c.kdf == "pbkdf2" {
        let rounds = ensure_int(c.kdfparams.get("c"), "c")?;
        let prf = match c.kdfparams.get("prf") {
            Some(Value::String(s)) => s.clone(),
            _ => return Err(Error::other("invalid KDF parameter \"prf\"")),
        };
        if prf != "hmac-sha256" {
            return Err(Error::Other(format!("unsupported PBKDF2 PRF: {}", prf)));
        }
        if dk_len < 0 || dk_len > (1 << 30) {
            return Err(Error::other("invalid KDF parameter \"dklen\""));
        }
        let mut out = vec![0u8; dk_len as usize];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(auth_array, &salt, rounds.max(0) as u32, &mut out);
        Ok(out)
    } else {
        Err(Error::Other(format!("unsupported KDF: {}", c.kdf)))
    }
}

/// Go `aesCTRXOR`.
pub fn aes_ctr_xor(key: &[u8], in_text: &[u8], iv: &[u8]) -> Result<Vec<u8>, Error> {
    if key.len() != 16 && key.len() != 24 && key.len() != 32 {
        return Err(Error::Other(format!("crypto/aes: invalid key size {}", key.len())));
    }
    if iv.len() != 16 {
        return Err(Error::other("cipher.NewCTR: IV length must equal block size"));
    }
    let mut out = in_text.to_vec();
    match key.len() {
        16 => ctr::Ctr128BE::<aes::Aes128>::new(key.into(), iv.into()).apply_keystream(&mut out),
        24 => ctr::Ctr128BE::<aes::Aes192>::new(key.into(), iv.into()).apply_keystream(&mut out),
        _ => ctr::Ctr128BE::<aes::Aes256>::new(key.into(), iv.into()).apply_keystream(&mut out),
    }
    Ok(out)
}

/// Go `aesCBCDecrypt` (with PKCS#7 unpadding).
pub fn aes_cbc_decrypt(key: &[u8], cipher_text: &[u8], iv: &[u8]) -> Result<Vec<u8>, Error> {
    if key.len() != 16 && key.len() != 24 && key.len() != 32 {
        return Err(Error::Other(format!("crypto/aes: invalid key size {}", key.len())));
    }
    if iv.len() != 16 {
        return Err(Error::other("cipher.NewCBCDecrypter: IV length must equal block size"));
    }
    if cipher_text.len() % 16 != 0 {
        return Err(Error::other("crypto/cipher: input not full blocks"));
    }
    let mut buf = cipher_text.to_vec();
    macro_rules! cbc_dec {
        ($aes:ty) => {{
            let cipher = <$aes>::new(key.into());
            let mut prev = [0u8; 16];
            prev.copy_from_slice(iv);
            for chunk in buf.chunks_exact_mut(16) {
                let mut ct = [0u8; 16];
                ct.copy_from_slice(chunk);
                cipher.decrypt_block(chunk.into());
                for (c, p) in chunk.iter_mut().zip(prev.iter()) {
                    *c ^= p;
                }
                prev = ct;
            }
        }};
    }
    match key.len() {
        16 => cbc_dec!(aes::Aes128),
        24 => cbc_dec!(aes::Aes192),
        _ => cbc_dec!(aes::Aes256),
    }
    pkcs7_unpad(&buf).map(|s| s.to_vec()).ok_or(Error::Decrypt)
}

/// Go `pkcs7Unpad`: unpads a PKCS#7 padded block.
pub fn pkcs7_unpad(input: &[u8]) -> Option<&[u8]> {
    if input.is_empty() {
        return None;
    }
    let padding = input[input.len() - 1];
    if padding as usize > input.len() || padding > 16 {
        return None;
    } else if padding == 0 {
        return None;
    }
    for i in (input.len() - padding as usize..input.len()).rev() {
        if input[i] != padding {
            return None;
        }
    }
    Some(&input[..input.len() - padding as usize])
}

/// Go `keyStorePlain`.
pub struct KeyStorePlain {
    pub keys_dir_path: String,
}

impl KeyStoreBackend for KeyStorePlain {
    fn get_key(&self, addr: &Address, filename: &str, _auth: &str) -> Result<Key, Error> {
        let data = std::fs::read(filename).map_err(|e| io_err("open", filename, &e))?;
        // json.NewDecoder(fd).Decode: only the first JSON value is read
        let key = Key::unmarshal_json(first_json_value(&data)?)?;
        if key.address != *addr {
            return Err(Error::Other(format!(
                "key content mismatch: have address {}, want {}",
                hex::encode(key.address.0),
                hex::encode(addr.0)
            )));
        }
        Ok(key)
    }

    fn store_key(&self, filename: &str, key: &Key, _auth: &str) -> Result<(), Error> {
        write_key_file(filename, &key.marshal_json())
    }

    fn join_path(&self, filename: &str) -> String {
        join_keys_dir(&self.keys_dir_path, filename)
    }
}

/// The first JSON value of a stream (what `json.Decoder.Decode` consumes).
pub fn first_json_value(data: &[u8]) -> Result<&[u8], Error> {
    let mut de = serde_json::Deserializer::from_slice(data).into_iter::<serde::de::IgnoredAny>();
    match de.next() {
        None => Err(Error::other("EOF")),
        Some(Ok(_)) => Ok(&data[..de.byte_offset()]),
        Some(Err(_)) => {
            // Re-run Go's scanner over the data for its error text
            match go_json_parse(data) {
                Err(e) => Err(e),
                Ok(_) => Err(Error::other("unexpected EOF")),
            }
        }
    }
}

#[allow(dead_code)]
fn _unused(_: &dyn KeyStoreBackend) {}
