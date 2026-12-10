//! Port of `accounts/keystore/presale.go`.

use super::key::*;
use super::passphrase::aes_cbc_decrypt;
use super::util::*;
use crate::{Account, Error, Url};
use quorum_common::keccak256;
use serde_json::Value;

/// Go `importPreSaleKey`: creates a keyfile from a presale ethereum JSON key file.
pub fn import_pre_sale_key(key_store: &dyn KeyStoreBackend, key_json: &[u8], password: &str) -> Result<(Account, Option<Key>), Error> {
    let mut key = decrypt_pre_sale_key(key_json, password)?;
    key.id = new_uuid();
    let a = Account {
        address: key.address,
        url: Url { scheme: super::KEYSTORE_SCHEME.into(), path: key_store.join_path(&key_file_name(&key.address)) },
    };
    key_store.store_key(&a.url.path, &key, password)?;
    Ok((a, Some(key)))
}

/// Go `decryptPreSaleKey`. Like Go, a mismatching address is an error that still returns the key,
/// which is why callers get `Err` only; the key is not exposed on mismatch.
pub fn decrypt_pre_sale_key(file_content: &[u8], password: &str) -> Result<Key, Error> {
    let v = go_json_parse(file_content)?;
    let obj = match &v {
        Value::Object(o) => o,
        other => {
            return Err(Error::Other(format!("json: cannot unmarshal {} into Go value of type struct {{ EncSeed string; EthAddr string; Email string; BtcAddr string }}", json_kind(other))));
        }
    };
    let field = |name: &str| -> Result<String, Error> {
        match get_field(obj, name) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(other) => Err(Error::Other(format!(
                "json: cannot unmarshal {} into Go struct field .{} of type string",
                json_kind(other),
                name
            ))),
        }
    };
    let enc_seed = field("EncSeed")?;
    let eth_addr = field("EthAddr")?;
    let _ = (field("Email")?, field("BtcAddr")?);
    let enc_seed_bytes = go_hex_decode(&enc_seed).map_err(|_| Error::other("invalid hex in encSeed"))?;
    if enc_seed_bytes.len() < 16 {
        return Err(Error::other("invalid encSeed, too short"));
    }
    let iv = &enc_seed_bytes[..16];
    let cipher_text = &enc_seed_bytes[16..];
    /*
     * See https://github.com/ethereum/pyethsaletool
     *
     * pyethsaletool generates the encryption key from password by 2000 rounds of PBKDF2 with
     * HMAC-SHA-256 using password as salt. 16 byte key length within PBKDF2 and resulting key
     * is used as AES key
     */
    let pass = password.as_bytes();
    let mut derived_key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pass, pass, 2000, &mut derived_key);
    let plain_text = aes_cbc_decrypt(&derived_key, cipher_text, iv)?;
    let eth_priv = keccak256(&plain_text);
    let ec_key = quorum_crypto::to_ecdsa_unsafe(&eth_priv.0).ok_or_else(|| Error::other("invalid private key"))?;
    let address = quorum_crypto::pubkey_to_address(&ec_key.public_key());
    let key = Key::new([0u8; 16], address, &ec_key);
    let derived_addr = hex::encode(address.0);
    if derived_addr != eth_addr {
        return Err(Error::Other(format!("decrypted addr '{}' not equal to expected addr '{}'", derived_addr, eth_addr)));
    }
    Ok(key)
}
