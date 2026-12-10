//! Go `crypto/ecies`: ECIES over secp256k1 as used by the RLPx handshake.
//!
//! Wire format of a ciphertext: `04 || X || Y || IV || AES-CTR(m) || HMAC(H(Km), IV||ct || s2)`.
//! Only the secp256k1 curve is supported (the Go package also registers P-256/384/521 which
//! no GoQuorum code path uses); all four Go parameter sets are available.

use crate::{PrivateKey as EcdsaPrivate, PublicKey as EcdsaPublic};
use aes::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha384, Sha512};
use subtle::ConstantTimeEq;

/// Go error values; `Display` equals the Go message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("ecies: failed to import key")]
    Import,
    #[error("ecies: invalid elliptic curve")]
    InvalidCurve,
    #[error("ecies: invalid public key")]
    InvalidPublicKey,
    #[error("ecies: shared key is point at infinity")]
    SharedKeyIsPointAtInfinity,
    #[error("ecies: shared key params are too big")]
    SharedKeyTooBig,
    #[error("ecies: shared secret is too long")]
    SharedTooLong,
    #[error("ecies: invalid message")]
    InvalidMessage,
    #[error("ecies: unsupported ECDH algorithm")]
    UnsupportedEcdhAlgorithm,
    #[error("ecies: unsupported ECIES parameters")]
    UnsupportedEciesParameters,
    #[error("ecies: invalid key size (> 512) in ECIESParams")]
    InvalidKeyLen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgo {
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlgo {
    /// Digest size in bytes.
    pub fn size(self) -> usize {
        match self {
            HashAlgo::Sha256 => 32,
            HashAlgo::Sha384 => 48,
            HashAlgo::Sha512 => 64,
        }
    }
    fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        fn go<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut h = D::new();
            for p in parts {
                h.update(p);
            }
            h.finalize().to_vec()
        }
        match self {
            HashAlgo::Sha256 => go::<Sha256>(parts),
            HashAlgo::Sha384 => go::<Sha384>(parts),
            HashAlgo::Sha512 => go::<Sha512>(parts),
        }
    }
    fn hmac(self, key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        fn go<M: Mac + hmac::digest::KeyInit>(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
            let mut m = <M as Mac>::new_from_slice(key).expect("hmac accepts any key length");
            for p in parts {
                m.update(p);
            }
            m.finalize().into_bytes().to_vec()
        }
        match self {
            HashAlgo::Sha256 => go::<Hmac<Sha256>>(key, parts),
            HashAlgo::Sha384 => go::<Hmac<Sha384>>(key, parts),
            HashAlgo::Sha512 => go::<Hmac<Sha512>>(key, parts),
        }
    }
}

/// Go `ECIESParams` (AES is the only symmetric cipher).
#[derive(Debug, PartialEq, Eq)]
pub struct EciesParams {
    pub hash: HashAlgo,
    /// AES block size (16).
    pub block_size: usize,
    /// AES key length (16 or 32).
    pub key_len: usize,
}

pub static ECIES_AES128_SHA256: EciesParams = EciesParams { hash: HashAlgo::Sha256, block_size: 16, key_len: 16 };
pub static ECIES_AES256_SHA256: EciesParams = EciesParams { hash: HashAlgo::Sha256, block_size: 16, key_len: 32 };
pub static ECIES_AES256_SHA384: EciesParams = EciesParams { hash: HashAlgo::Sha384, block_size: 16, key_len: 32 };
pub static ECIES_AES256_SHA512: EciesParams = EciesParams { hash: HashAlgo::Sha512, block_size: 16, key_len: 32 };

const MAX_KEY_LEN: usize = 512;

/// secp256k1 coordinate size; Go `MaxSharedKeyLength`.
pub const MAX_SHARED_KEY_LENGTH: usize = 32;

/// Go `ecies.PublicKey`: a public key plus optional ECIES parameters (default for S256 is
/// `ECIES_AES128_SHA256`).
#[derive(Clone, Debug)]
pub struct PublicKey {
    pub key: EcdsaPublic,
    pub params: Option<&'static EciesParams>,
}

/// Go `ecies.PrivateKey`.
#[derive(Clone, Debug)]
pub struct PrivateKey {
    pub public: PublicKey,
    pub d: EcdsaPrivate,
}

impl PublicKey {
    /// Go `ImportECDSAPublic`.
    pub fn import_ecdsa(key: &EcdsaPublic) -> PublicKey {
        PublicKey { key: *key, params: Some(&ECIES_AES128_SHA256) }
    }
    /// Go `ExportECDSA`.
    pub fn export_ecdsa(&self) -> EcdsaPublic {
        self.key
    }
}

impl PrivateKey {
    /// Go `ImportECDSA`.
    pub fn import_ecdsa(key: &EcdsaPrivate) -> PrivateKey {
        PrivateKey { public: PublicKey::import_ecdsa(&key.public_key()), d: key.clone() }
    }
    /// Go `ExportECDSA`.
    pub fn export_ecdsa(&self) -> EcdsaPrivate {
        self.d.clone()
    }
    /// Go `GenerateKey(rand.Reader, S256, params)`.
    pub fn generate(params: Option<&'static EciesParams>) -> PrivateKey {
        let d = crate::generate_key();
        let key = d.public_key();
        PrivateKey { public: PublicKey { key, params: params.or(Some(&ECIES_AES128_SHA256)) }, d }
    }

    /// Go `GenerateShared`: ECDH shared secret (x coordinate, left-padded to `sk_len + mac_len`).
    ///
    /// Deviation: Go panics (negative slice index) when `sk_len + mac_len` is smaller than the
    /// significant bytes of x; this returns `Error::SharedKeyTooBig` instead.
    pub fn generate_shared(&self, pubkey: &PublicKey, sk_len: usize, mac_len: usize) -> Result<Vec<u8>, Error> {
        if sk_len + mac_len > MAX_SHARED_KEY_LENGTH {
            return Err(Error::SharedKeyTooBig);
        }
        let x = self.d.ecdh_x(&pubkey.key).ok_or(Error::SharedKeyIsPointAtInfinity)?;
        let total = sk_len + mac_len;
        // x.Bytes() strips leading zeros, then is right-aligned in sk.
        let first = x.iter().position(|&b| b != 0).unwrap_or(32);
        let xb = &x[first..];
        if xb.len() > total {
            return Err(Error::SharedKeyTooBig);
        }
        let mut sk = vec![0u8; total];
        sk[total - xb.len()..].copy_from_slice(xb);
        Ok(sk)
    }

    /// Go `PrivateKey.Decrypt`.
    pub fn decrypt(&self, c: &[u8], s1: &[u8], s2: &[u8]) -> Result<Vec<u8>, Error> {
        if c.is_empty() {
            return Err(Error::InvalidMessage);
        }
        let params = pubkey_params(&self.public)?;
        let h_len = params.hash.size();
        let r_len = match c[0] {
            2 | 3 | 4 => {
                let r_len = (256 + 7) / 4;
                if c.len() < r_len + h_len + 1 {
                    return Err(Error::InvalidMessage);
                }
                r_len
            }
            _ => return Err(Error::InvalidPublicKey),
        };
        let m_start = r_len;
        let m_end = c.len() - h_len;

        // elliptic.Unmarshal: exactly 65 bytes with prefix 4 (compressed forms fail).
        let r = crate::unmarshal_pubkey(&c[..r_len]).map_err(|_| Error::InvalidPublicKey)?;
        let r = PublicKey { key: r, params: self.public.params };

        let z = self.generate_shared(&r, params.key_len, params.key_len)?;
        let (ke, km) = derive_keys(params.hash, &z, s1, params.key_len);

        let d = message_tag(params.hash, &km, &c[m_start..m_end], s2);
        if !bool::from(c[m_end..].ct_eq(&d)) {
            return Err(Error::InvalidMessage);
        }
        sym_decrypt(params, &ke, &c[m_start..m_end])
    }
}

/// Go `ecies.Encrypt` with a fresh random ephemeral key and IV.
///
/// Like Go, an empty message yields `Ok(vec![])` (Go returns `nil, nil`).
pub fn encrypt(pubkey: &PublicKey, m: &[u8], s1: &[u8], s2: &[u8]) -> Result<Vec<u8>, Error> {
    let ephemeral = crate::generate_key();
    let mut iv = [0u8; 16];
    getrandom::fill(&mut iv).expect("system randomness unavailable");
    encrypt_with(&ephemeral, iv, pubkey, m, s1, s2)
}

/// Deterministic [`encrypt`] taking the ephemeral key and IV (for test vectors).
///
/// Go reads the ephemeral key first and then the IV from the same reader; callers reproducing
/// Go's output must supply the same values.
pub fn encrypt_with(
    ephemeral: &EcdsaPrivate,
    iv: [u8; 16],
    pubkey: &PublicKey,
    m: &[u8],
    s1: &[u8],
    s2: &[u8],
) -> Result<Vec<u8>, Error> {
    let params = pubkey_params(pubkey)?;
    let r = PrivateKey {
        public: PublicKey { key: ephemeral.public_key(), params: Some(params) },
        d: ephemeral.clone(),
    };
    let z = r.generate_shared(pubkey, params.key_len, params.key_len)?;
    let (ke, km) = derive_keys(params.hash, &z, s1, params.key_len);

    let em = sym_encrypt(params, &ke, iv, m)?;
    if em.len() <= params.block_size {
        return Ok(Vec::new());
    }
    let d = message_tag(params.hash, &km, &em, s2);

    let rb = r.public.key.to_uncompressed();
    let mut ct = Vec::with_capacity(rb.len() + em.len() + d.len());
    ct.extend_from_slice(&rb);
    ct.extend_from_slice(&em);
    ct.extend_from_slice(&d);
    Ok(ct)
}

fn pubkey_params(key: &PublicKey) -> Result<&'static EciesParams, Error> {
    let params = key.params.unwrap_or(&ECIES_AES128_SHA256);
    if params.key_len > MAX_KEY_LEN {
        return Err(Error::InvalidKeyLen);
    }
    Ok(params)
}

/// Go `concatKDF` (NIST SP 800-56 Concatenation KDF).
pub fn concat_kdf(hash: HashAlgo, z: &[u8], s1: &[u8], kd_len: usize) -> Vec<u8> {
    let mut k = Vec::with_capacity(kd_len + hash.size());
    let mut counter = 1u32;
    while k.len() < kd_len {
        let c = counter.to_be_bytes();
        k.extend_from_slice(&hash.digest(&[&c, z, s1]));
        counter += 1;
    }
    k.truncate(kd_len);
    k
}

fn derive_keys(hash: HashAlgo, z: &[u8], s1: &[u8], key_len: usize) -> (Vec<u8>, Vec<u8>) {
    let k = concat_kdf(hash, z, s1, 2 * key_len);
    let ke = k[..key_len].to_vec();
    let km = hash.digest(&[&k[key_len..]]);
    (ke, km)
}

fn message_tag(hash: HashAlgo, km: &[u8], msg: &[u8], shared: &[u8]) -> Vec<u8> {
    hash.hmac(km, &[msg, shared])
}

fn ctr_apply(key: &[u8], iv: &[u8], data: &mut [u8]) -> Result<(), Error> {
    type Ctr128<A> = ctr::Ctr128BE<A>;
    match key.len() {
        16 => Ctr128::<aes::Aes128>::new_from_slices(key, iv).map_err(|_| Error::InvalidMessage)?.apply_keystream(data),
        32 => Ctr128::<aes::Aes256>::new_from_slices(key, iv).map_err(|_| Error::InvalidMessage)?.apply_keystream(data),
        _ => return Err(Error::UnsupportedEciesParameters),
    }
    Ok(())
}

fn sym_encrypt(params: &EciesParams, key: &[u8], iv: [u8; 16], m: &[u8]) -> Result<Vec<u8>, Error> {
    let mut ct = Vec::with_capacity(m.len() + params.block_size);
    ct.extend_from_slice(&iv);
    ct.extend_from_slice(m);
    let (iv_part, body) = ct.split_at_mut(params.block_size);
    ctr_apply(key, iv_part, body)?;
    Ok(ct)
}

fn sym_decrypt(params: &EciesParams, key: &[u8], ct: &[u8]) -> Result<Vec<u8>, Error> {
    if ct.len() < params.block_size {
        // Go would panic on a negative length; unreachable for authenticated messages.
        return Err(Error::InvalidMessage);
    }
    let mut m = ct[params.block_size..].to_vec();
    ctr_apply(key, &ct[..params.block_size], &mut m)?;
    Ok(m)
}
