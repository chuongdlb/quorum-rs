use super::{Error, ID};
use crate::enr::{self, Entry, IdentityScheme, Record, SchemeMap};
use quorum_crypto::{self as crypto, PrivateKey, PublicKey};
use std::sync::OnceLock;

/// Go `enode.ValidSchemes`: the identity schemes supported by default.
pub fn valid_schemes() -> &'static SchemeMap {
    static S: OnceLock<SchemeMap> = OnceLock::new();
    S.get_or_init(|| {
        let mut m = SchemeMap::default();
        m.0.insert("v4".into(), Box::new(V4ID));
        m
    })
}

/// Go `enode.ValidSchemesForTesting`: also includes the "null" scheme.
pub fn valid_schemes_for_testing() -> &'static SchemeMap {
    static S: OnceLock<SchemeMap> = OnceLock::new();
    S.get_or_init(|| {
        let mut m = SchemeMap::default();
        m.0.insert("v4".into(), Box::new(V4ID));
        m.0.insert("null".into(), Box::new(NullID));
        m
    })
}

/// Go `enode.V4ID`: the "v4" identity scheme.
pub struct V4ID;

fn record_hash(r: &Record) -> [u8; 32] {
    let mut buf = Vec::new();
    quorum_rlp::encode_list(&mut buf, |o| r.append_elements(o));
    quorum_common::keccak256(&buf).0
}

/// Go `enode.SignV4`: signs a record using the v4 scheme. On failure the record is not
/// modified.
pub fn sign_v4(r: &mut Record, privkey: &PrivateKey) -> Result<(), Error> {
    let mut cpy = r.clone();
    cpy.set(&enr::ID(enr::ID_V4.to_string()));
    cpy.set(&Secp256k1(Some(privkey.public_key())));

    let h = record_hash(&cpy);
    let sig = crypto::sign(&h, privkey).map_err(|e| Error(e.to_string()))?;
    let sig = &sig[..sig.len() - 1]; // remove v
    cpy.set_sig(Some((&V4ID, sig)))?;
    *r = cpy;
    Ok(())
}

impl IdentityScheme for V4ID {
    fn verify(&self, r: &Record, sig: &[u8]) -> Result<(), enr::Error> {
        let mut entry = S256Raw::default();
        r.load(&mut entry)?;
        if entry.0.len() != 33 {
            return Err(enr::Error::Other("invalid public key".into()));
        }
        let h = record_hash(r);
        if !crypto::verify_signature(&entry.0, &h, sig) {
            return Err(enr::Error::InvalidSig);
        }
        Ok(())
    }

    fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        let mut pubkey = Secp256k1::default();
        r.load(&mut pubkey).ok()?;
        let key = pubkey.0?;
        let mut buf = [0u8; 64];
        buf[..32].copy_from_slice(&key.x());
        buf[32..].copy_from_slice(&key.y());
        Some(crypto::keccak256(&buf).0.to_vec())
    }
}

/// Go `enode.Secp256k1`: an ENR entry holding a secp256k1 public key (compressed form).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Secp256k1(pub Option<PublicKey>);

impl Entry for Secp256k1 {
    fn enr_key(&self) -> String {
        "secp256k1".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        let k = self.0.as_ref().ok_or("nil public key")?;
        Ok(quorum_rlp::encode(&crypto::compress_pubkey(k)[..]))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let buf = super::super::enr::decode_string_bytes(raw)?;
        let pk = crypto::decompress_pubkey(&buf).map_err(|e| e.to_string())?;
        self.0 = Some(pk);
        Ok(())
    }
}

/// Go `enode.s256raw`: the raw compressed public key bytes under the "secp256k1" key.
#[derive(Clone, Debug, Default)]
pub(crate) struct S256Raw(pub Vec<u8>);

impl Entry for S256Raw {
    fn enr_key(&self) -> String {
        "secp256k1".into()
    }
    fn encode_value(&self) -> Result<Vec<u8>, String> {
        Ok(quorum_rlp::encode(&self.0[..]))
    }
    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        self.0 = crate::enr::decode_typed_bytes_pub(raw, "enode.s256raw")?;
        Ok(())
    }
}

/// Go `enode.v4CompatID`: a weaker scheme that doesn't verify signatures, used to build
/// nodes from URLs.
pub(crate) struct V4CompatID;

impl IdentityScheme for V4CompatID {
    fn verify(&self, r: &Record, _sig: &[u8]) -> Result<(), enr::Error> {
        let mut pubkey = Secp256k1::default();
        r.load(&mut pubkey)
    }
    fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        V4ID.node_addr(r)
    }
}

pub(crate) fn sign_v4_compat(r: &mut Record, pubkey: &PublicKey) {
    r.set(&Secp256k1(Some(*pubkey)));
    r.set_sig(Some((&V4CompatID, &[]))).expect("v4compat sign");
}

/// Go `enode.NullID`: the "null" identity scheme, only used for testing.
pub struct NullID;

impl IdentityScheme for NullID {
    fn verify(&self, _r: &Record, _sig: &[u8]) -> Result<(), enr::Error> {
        Ok(())
    }
    fn node_addr(&self, r: &Record) -> Option<Vec<u8>> {
        let mut id = enr::WithEntry::new("nulladdr", ID::default());
        let _ = r.load(&mut id);
        Some(id.value.0.to_vec())
    }
}

impl quorum_rlp::Encodable for ID {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&quorum_rlp::encode(&self.0));
    }
}

impl quorum_rlp::Decodable for ID {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(ID(<[u8; 32] as quorum_rlp::Decodable>::rlp_decode(buf)?))
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "enode.ID".into()
    }
}

/// Go `enode.SignNull`.
pub fn sign_null(r: &mut Record, id: ID) -> super::Node {
    r.set(&enr::ID("null".into()));
    r.set(&enr::WithEntry::new("nulladdr", id));
    r.set_sig(Some((&NullID, &[]))).expect("null sign");
    super::Node::from_parts(r.clone(), id)
}
