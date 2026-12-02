//! Port of `accounts/keystore/key.go`.

use super::util::*;
use crate::{Account, Error, Url};
use quorum_common::Address;
use quorum_crypto::PrivateKey;
use serde_json::Value;

/// Go `version`: the key file format version written.
pub const VERSION: i64 = 3;

/// Go `Key`. The private key is kept as its 32 bytes, which are zeroed when the key is
/// dropped (Go `zeroKey`); [`Key::private_key`] rebuilds the curve key on demand.
pub struct Key {
    /// Version 4 "random" for unique id not derived from key data.
    pub id: [u8; 16],
    /// To simplify lookups we also store the address.
    pub address: Address,
    d: [u8; 32],
}

impl Drop for Key {
    fn drop(&mut self) {
        self.zero();
    }
}

impl Key {
    pub fn new(id: [u8; 16], address: Address, key: &PrivateKey) -> Key {
        Key { id, address, d: key.to_bytes() }
    }

    /// The private key (Go `Key.PrivateKey`).
    pub fn private_key(&self) -> PrivateKey {
        quorum_crypto::to_ecdsa_unsafe(&self.d).expect("a key is always valid")
    }

    /// The 32 byte big-endian private scalar.
    pub fn private_bytes(&self) -> [u8; 32] {
        self.d
    }

    /// Go `zeroKey`.
    pub fn zero(&mut self) {
        for b in self.d.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Go `Key.MarshalJSON` (the plaintext key format).
    pub fn marshal_json(&self) -> Vec<u8> {
        // field order of plainKeyJSON
        let s = format!(
            "{{\"address\":\"{}\",\"privatekey\":\"{}\",\"id\":\"{}\",\"version\":{}}}",
            hex::encode(self.address.0),
            hex::encode(self.d),
            uuid_string(&self.id),
            VERSION
        );
        s.into_bytes()
    }

    /// Go `Key.UnmarshalJSON`.
    pub fn unmarshal_json(j: &[u8]) -> Result<Key, Error> {
        let v = go_json_parse(j)?;
        let obj = match &v {
            Value::Object(o) => o,
            Value::Null => {
                return Err(Error::other("invalid UUID length: 0"));
            }
            other => {
                return Err(Error::Other(format!("json: cannot unmarshal {} into Go value of type keystore.plainKeyJSON", json_kind(other))))
            }
        };
        let field_str = |name: &str| -> Result<String, Error> {
            match get_field(obj, name) {
                None | Some(Value::Null) => Ok(String::new()),
                Some(Value::String(s)) => Ok(s.clone()),
                Some(other) => Err(unmarshal_type_error(other, &format!("plainKeyJSON.{}", name), "string")),
            }
        };
        let address = field_str("address")?;
        let privatekey = field_str("privatekey")?;
        let id = field_str("id")?;
        if let Some(ver) = get_field(obj, "version") {
            if !matches!(ver, Value::Null) && !(ver.is_i64() || ver.is_u64()) {
                return Err(unmarshal_type_error(ver, "plainKeyJSON.version", "int"));
            }
        }
        let id = uuid_parse(&id)?;
        let addr = go_hex_decode(&address)?;
        let privkey = quorum_crypto::hex_to_ecdsa(&privatekey).map_err(|e| Error::Other(e.to_string()))?;
        Ok(Key { id, address: Address::from_slice(&addr), d: privkey.to_bytes() })
    }
}

/// Go `newKeyFromECDSA`.
pub fn new_key_from_ecdsa(k: &PrivateKey) -> Key {
    Key::new(new_uuid(), quorum_crypto::pubkey_to_address(&k.public_key()), k)
}

/// Go `NewKeyForDirectICAP`: generates a key whose address starts with `0x00`.
pub fn new_key_for_direct_icap() -> Key {
    loop {
        let key = new_key_from_ecdsa(&quorum_crypto::generate_key());
        if key.address.0[0] == 0 {
            return key;
        }
    }
}

/// Go `newKey`.
pub fn new_key() -> Key {
    new_key_from_ecdsa(&quorum_crypto::generate_key())
}

/// Go `keyStore`: the storage backend of the key store.
pub trait KeyStoreBackend: Send + Sync {
    fn get_key(&self, addr: &Address, filename: &str, auth: &str) -> Result<Key, Error>;
    fn store_key(&self, filename: &str, k: &Key, auth: &str) -> Result<(), Error>;
    fn join_path(&self, filename: &str) -> String;
    /// `(scryptN, scryptP)` when the backend encrypts with scrypt (Go type assertion in `Export`).
    fn scrypt_params(&self) -> Option<(i32, i32)> {
        None
    }
}

/// Go `storeNewKey`.
pub fn store_new_key(ks: &dyn KeyStoreBackend, auth: &str) -> Result<(Key, Account), Error> {
    let key = new_key();
    let a = Account {
        address: key.address,
        url: Url { scheme: super::KEYSTORE_SCHEME.into(), path: ks.join_path(&key_file_name(&key.address)) },
    };
    ks.store_key(&a.url.path, &key, auth)?;
    Ok((key, a))
}

/// Go `writeTemporaryKeyFile`: writes `content` to a fresh temp file next to `file`.
pub fn write_temporary_key_file(file: &str, content: &[u8]) -> Result<String, Error> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = std::path::Path::new(file).parent().map(|p| p.to_path_buf()).unwrap_or_else(|| ".".into());
    // Create the keystore directory with appropriate permissions in case it is not present yet.
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    }
    let base = std::path::Path::new(file).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // ioutil.TempFile(dir, "."+base+".tmp"): prefix + random digits, mode 0600
    let mut last = None;
    for _ in 0..10000 {
        let mut r = [0u8; 4];
        getrandom::fill(&mut r).expect("randomness");
        let name = format!("{}/.{}.tmp{}", dir.display(), base, u32::from_le_bytes(r));
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&name) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(content) {
                    drop(f);
                    let _ = std::fs::remove_file(&name);
                    return Err(e.into());
                }
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(last.map(Error::from).unwrap_or_else(|| Error::other("pattern exhausted")))
}

/// Go `writeKeyFile`.
pub fn write_key_file(file: &str, content: &[u8]) -> Result<(), Error> {
    let name = write_temporary_key_file(file, content)?;
    std::fs::rename(&name, file).map_err(|e| {
        Error::Other(format!("rename {} {}: {}", name, file, crate::error::go_io_error(&e)))
    })
}
