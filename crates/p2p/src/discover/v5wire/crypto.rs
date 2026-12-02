//! Port of `p2p/discover/v5wire/crypto.go`.

use super::session::Session;
use crate::enode::{Node, ID};
use crate::enr::BytesEntry;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use quorum_crypto::{self as crypto, PrivateKey, PublicKey};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Encryption/authentication parameters.
pub const AES_KEY_SIZE: usize = 16;
pub const GCM_NONCE_SIZE: usize = 12;
const GCM_TAG_SIZE: usize = 16;

/// Go `Nonce`: a nonce used for AES/GCM.
pub type Nonce = [u8; GCM_NONCE_SIZE];

/// Go `EncodePubkey`: encodes a public key (compressed secp256k1).
pub fn encode_pubkey(key: &PublicKey) -> [u8; 33] {
    crypto::compress_pubkey(key)
}

/// Go `DecodePubkey`: decodes a public key in compressed format.
pub fn decode_pubkey(e: &[u8]) -> Result<PublicKey, String> {
    if e.len() != 33 {
        return Err("wrong size public key data".into());
    }
    crypto::decompress_pubkey(e).map_err(|e| e.to_string())
}

/// Go `idNonceHash`: computes the ID signature hash used in the handshake.
fn id_nonce_hash(challenge: &[u8], ephkey: &[u8], dest_id: &ID) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"discovery v5 identity proof");
    h.update(challenge);
    h.update(ephkey);
    h.update(dest_id.0);
    h.finalize().into()
}

/// Go `makeIDSignature`: creates the ID nonce signature.
pub fn make_id_signature(key: &PrivateKey, challenge: &[u8], ephkey: &[u8], dest_id: &ID) -> Result<Vec<u8>, String> {
    let input = id_nonce_hash(challenge, ephkey, dest_id);
    let idsig = crypto::sign(&input, key).map_err(|e| e.to_string())?;
    Ok(idsig[..idsig.len() - 1].to_vec()) // remove recovery ID
}

/// Go `verifyIDSignature`: checks that signature over idnonce was made by the given node.
pub fn verify_id_signature(sig: &[u8], n: &Node, challenge: &[u8], ephkey: &[u8], dest_id: &ID) -> Result<(), super::Error> {
    match n.record().identity_scheme().as_str() {
        "v4" => {
            let mut pubkey = BytesEntry::new("secp256k1", vec![]);
            if n.load(&mut pubkey).is_err() {
                return Err(super::Error::Other("no secp256k1 public key in record".into()));
            }
            let input = id_nonce_hash(challenge, ephkey, dest_id);
            if !crypto::verify_signature(&pubkey.value, &input, sig) {
                return Err(super::Error::InvalidNonceSig);
            }
            Ok(())
        }
        scheme => Err(super::Error::Other(format!("can't verify ID nonce signature against scheme {scheme:?}"))),
    }
}

/// Go `deriveKeys`: creates the session keys.
pub fn derive_keys(priv_: &PrivateKey, pub_: &PublicKey, n1: &ID, n2: &ID, challenge: &[u8]) -> Option<Session> {
    const TEXT: &[u8] = b"discovery v5 key agreement";
    let mut info = Vec::with_capacity(TEXT.len() + 64);
    info.extend_from_slice(TEXT);
    info.extend_from_slice(&n1.0);
    info.extend_from_slice(&n2.0);

    let eph = ecdh(priv_, pub_)?;
    // HKDF-SHA256 (RFC 5869) with salt = challenge. Two 16 byte keys fit into one block.
    let prk = {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(challenge).expect("hmac accepts any key length");
        m.update(&eph);
        m.finalize().into_bytes()
    };
    let okm = {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&prk).expect("hmac accepts any key length");
        m.update(&info);
        m.update(&[1]);
        m.finalize().into_bytes()
    };
    Some(Session { write_key: okm[..AES_KEY_SIZE].to_vec(), read_key: okm[AES_KEY_SIZE..2 * AES_KEY_SIZE].to_vec(), nonce_counter: 0 })
}

/// Go `ecdh`: creates a shared secret (compressed point of the product).
pub fn ecdh(privkey: &PrivateKey, pubkey: &PublicKey) -> Option<[u8; 33]> {
    let scalar = secp256k1::Scalar::from_be_bytes(privkey.to_bytes()).ok()?;
    let pk = secp256k1::PublicKey::from_slice(&pubkey.to_compressed()).ok()?;
    let p = pk.mul_tweak(&scalar).ok()?;
    Some(p.serialize())
}

// ---- AES-128-GCM with a 12 byte nonce (Go `cipher.NewGCMWithNonceSize`) -----------------------

fn ghash_mul(x: u128, h: u128) -> u128 {
    let mut z = 0u128;
    let mut v = h;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb == 1 {
            v ^= 0xe1u128 << 120;
        }
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    for data in [aad, ct] {
        for chunk in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = ghash_mul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
    ghash_mul(y ^ lens, h)
}

fn ctr_xor(c: &Aes128, nonce: &[u8], data: &mut [u8]) {
    let mut counter = 2u32;
    for chunk in data.chunks_mut(16) {
        let mut blk = [0u8; 16];
        blk[..12].copy_from_slice(nonce);
        blk[12..].copy_from_slice(&counter.to_be_bytes());
        let mut g = GenericArray::from(blk);
        c.encrypt_block(&mut g);
        for (d, k) in chunk.iter_mut().zip(g.iter()) {
            *d ^= k;
        }
        counter = counter.wrapping_add(1);
    }
}

fn gcm_tag(c: &Aes128, nonce: &[u8], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut hb = GenericArray::from([0u8; 16]);
    c.encrypt_block(&mut hb);
    let h = u128::from_be_bytes(hb.into());
    let s = ghash(h, aad, ct);
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;
    let mut g = GenericArray::from(j0);
    c.encrypt_block(&mut g);
    (s ^ u128::from_be_bytes(g.into())).to_be_bytes()
}

/// Go `encryptGCM`: the result is the ciphertext followed by the 16 byte authentication tag.
pub fn encrypt_gcm(key: &[u8], nonce: &[u8], plaintext: &[u8], auth_data: &[u8]) -> Result<Vec<u8>, String> {
    let c = Aes128::new_from_slice(key).map_err(|_| "can't create block cipher".to_string())?;
    if nonce.len() != GCM_NONCE_SIZE {
        return Err(format!("invalid GCM nonce size: {}", nonce.len()));
    }
    let mut out = plaintext.to_vec();
    ctr_xor(&c, nonce, &mut out);
    let tag = gcm_tag(&c, nonce, auth_data, &out);
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Go `decryptGCM`.
pub fn decrypt_gcm(key: &[u8], nonce: &[u8], ct: &[u8], auth_data: &[u8]) -> Result<Vec<u8>, String> {
    let c = Aes128::new_from_slice(key).map_err(|e| format!("can't create block cipher: {e}"))?;
    if nonce.len() != GCM_NONCE_SIZE {
        return Err(format!("invalid GCM nonce size: {}", nonce.len()));
    }
    if ct.len() < GCM_TAG_SIZE {
        return Err("cipher: message authentication failed".into());
    }
    let (body, tag) = ct.split_at(ct.len() - GCM_TAG_SIZE);
    let want = gcm_tag(&c, nonce, auth_data, body);
    if !bool::from(want.ct_eq(tag)) {
        return Err("cipher: message authentication failed".into());
    }
    let mut pt = body.to_vec();
    ctr_xor(&c, nonce, &mut pt);
    Ok(pt)
}
