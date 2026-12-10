//! Port of `accounts/scwallet/securechannel.go`: the Keycard secure channel (ECDH, pairing,
//! AES-CBC encrypted and MAC'd APDUs).

use super::apdu::{CommandApdu, ResponseApdu};
use super::{transmit, SharedCard, CLA_SC_WALLET, SW1_OK};
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes256;
use sha2::{Digest, Sha256, Sha512};
use unicode_normalization::UnicodeNormalization;

const MAX_PAYLOAD_SIZE: usize = 223;
const PAIR_P1_FIRST_STEP: u8 = 0;
const PAIR_P1_LAST_STEP: u8 = 1;
const SC_SECRET_LENGTH: usize = 32;
const SC_BLOCK_SIZE: usize = 16;

const INS_OPEN_SECURE_CHANNEL: u8 = 0x10;
const INS_MUTUALLY_AUTHENTICATE: u8 = 0x11;
const INS_PAIR: u8 = 0x12;
const INS_UNPAIR: u8 = 0x13;

const PAIRING_SALT: &str = "Keycard Pairing Password Salt";

/// Go `SecureChannelSession`: a session that implements a secure channel for communication
/// with a smartcard.
pub struct SecureChannelSession {
    card: SharedCard,
    /// A shared secret generated from our ECDSA keys
    secret: Vec<u8>,
    /// Our own ephemeral public key
    public_key: Vec<u8>,
    /// A permanent shared secret for a pairing, if present
    pub pairing_key: Option<Vec<u8>>,
    session_enc_key: Vec<u8>,
    session_mac_key: Vec<u8>,
    /// The current IV (`None` is Go's nil: channel not open)
    iv: Option<Vec<u8>>,
    pub pairing_index: u8,
}

/// Go `crypto.UnmarshalPubkey` + `ScalarMult`: the shared secret is the big-endian x
/// coordinate with leading zero bytes stripped (`big.Int.Bytes()`).
fn ecdh_secret(key: &quorum_crypto::PrivateKey, card_public: &[u8]) -> Result<Vec<u8>, String> {
    let cp = quorum_crypto::unmarshal_pubkey(card_public).map_err(|e| format!("could not unmarshal public key from card: {}", e))?;
    let pk = secp256k1::PublicKey::from_slice(&cp.to_uncompressed()).map_err(|e| e.to_string())?;
    let scalar = secp256k1::Scalar::from_be_bytes(key.to_bytes()).map_err(|e| e.to_string())?;
    let shared = pk.mul_tweak(&scalar).map_err(|e| e.to_string())?;
    let x = &shared.serialize_uncompressed()[1..33];
    let first = x.iter().position(|b| *b != 0).unwrap_or(32);
    Ok(x[first..].to_vec())
}

impl SecureChannelSession {
    /// Go `NewSecureChannelSession`: creates a new secure channel for talking to a smartcard
    /// whose public key (`key_data`) was obtained when selecting the applet.
    pub fn new(card: SharedCard, key_data: &[u8]) -> Result<SecureChannelSession, String> {
        Self::new_with_key(card, key_data, quorum_crypto::generate_key())
    }

    /// `NewSecureChannelSession` with the ephemeral key supplied (Go draws it from the
    /// system RNG).
    pub fn new_with_key(card: SharedCard, key_data: &[u8], key: quorum_crypto::PrivateKey) -> Result<SecureChannelSession, String> {
        let secret = ecdh_secret(&key, key_data)?;
        Ok(SecureChannelSession {
            card,
            secret,
            // elliptic.Marshal: uncompressed 0x04 || X || Y
            public_key: key.public_key().to_uncompressed().to_vec(),
            pairing_key: None,
            session_enc_key: vec![],
            session_mac_key: vec![],
            iv: None,
            pairing_index: 0,
        })
    }

    /// Go `Pair`: establishes a new pairing with the smartcard.
    pub fn pair(&mut self, pairing_password: &[u8]) -> Result<(), String> {
        let mut challenge = [0u8; 32];
        getrandom::fill(&mut challenge).map_err(|e| e.to_string())?;
        self.pair_with_challenge(pairing_password, &challenge)
    }

    /// `Pair` with the challenge supplied (Go uses `crypto/rand`).
    pub fn pair_with_challenge(&mut self, pairing_password: &[u8], challenge: &[u8; 32]) -> Result<(), String> {
        // norm.NFKD.Bytes leaves invalid UTF-8 untouched
        let password: Vec<u8> = match std::str::from_utf8(pairing_password) {
            Ok(s) => s.nfkd().collect::<String>().into_bytes(),
            Err(_) => pairing_password.to_vec(),
        };
        let salt: String = PAIRING_SALT.nfkd().collect();
        let mut secret_hash = [0u8; 32];
        pbkdf2::pbkdf2::<hmac::Hmac<Sha256>>(&password, salt.as_bytes(), 50000, &mut secret_hash).map_err(|e| e.to_string())?;

        let response = self.pair_cmd(PAIR_P1_FIRST_STEP, challenge)?;

        let mut md = Sha256::new();
        md.update(secret_hash);
        md.update(challenge);
        let expected_cryptogram = md.finalize_reset();
        // Go slices `response.Data[:32]` and `[32:64]` and panics on a short reply
        if response.data.len() < 64 {
            return Err(format!("slice bounds out of range [:64] with capacity {}", response.data.len()));
        }
        let card_cryptogram = &response.data[..32];
        let card_challenge = &response.data[32..64];

        if expected_cryptogram.as_slice() != card_cryptogram {
            return Err(format!("invalid card cryptogram {} != {}", go_byte_slice(&expected_cryptogram), go_byte_slice(card_cryptogram)));
        }

        md.update(secret_hash);
        md.update(card_challenge);
        let response = self.pair_cmd(PAIR_P1_LAST_STEP, &md.finalize_reset())?;

        if response.data.is_empty() {
            return Err("index out of range [0] with length 0".into());
        }
        md.update(secret_hash);
        md.update(&response.data[1..]);
        self.pairing_key = Some(md.finalize().to_vec());
        self.pairing_index = response.data[0];
        Ok(())
    }

    /// Go `Unpair`: deletes an existing pairing.
    pub fn unpair(&mut self) -> Result<(), String> {
        if self.pairing_key.is_none() {
            return Err("cannot unpair: not paired".into());
        }
        let idx = self.pairing_index;
        self.transmit_encrypted(CLA_SC_WALLET, INS_UNPAIR, idx, 0, &[])?;
        self.pairing_key = None;
        self.iv = None;
        Ok(())
    }

    /// Go `Open`: initializes the secure channel.
    pub fn open(&mut self) -> Result<(), String> {
        let mut data = [0u8; SC_SECRET_LENGTH];
        getrandom::fill(&mut data).map_err(|e| e.to_string())?;
        self.open_with_auth_data(&data)
    }

    /// `Open` with the mutual-authentication challenge supplied (Go draws it from `crypto/rand`).
    pub fn open_with_auth_data(&mut self, auth_data: &[u8]) -> Result<(), String> {
        if self.iv.is_some() {
            return Err("session already opened".into());
        }
        let response = self.open_cmd()?;

        // Generate the encryption/mac key by hashing our shared secret, pairing key, and the
        // first bytes returned from the Keycard.
        if response.data.len() < SC_SECRET_LENGTH {
            return Err(format!("slice bounds out of range [:{}] with capacity {}", SC_SECRET_LENGTH, response.data.len()));
        }
        let mut md = Sha512::new();
        md.update(&self.secret);
        md.update(self.pairing_key.as_deref().unwrap_or(&[]));
        md.update(&response.data[..SC_SECRET_LENGTH]);
        let key_data = md.finalize();
        self.session_enc_key = key_data[..SC_SECRET_LENGTH].to_vec();
        self.session_mac_key = key_data[SC_SECRET_LENGTH..SC_SECRET_LENGTH * 2].to_vec();

        // The IV is the last bytes returned from the Keycard.
        self.iv = Some(response.data[SC_SECRET_LENGTH..].to_vec());

        self.mutually_authenticate(auth_data)
    }

    fn mutually_authenticate(&mut self, data: &[u8]) -> Result<(), String> {
        let response = self.transmit_encrypted(CLA_SC_WALLET, INS_MUTUALLY_AUTHENTICATE, 0, 0, data)?;
        if response.sw1 != 0x90 || response.sw2 != 0x00 {
            return Err(format!("got unexpected response from MUTUALLY_AUTHENTICATE: 0x{:x}{:x}", response.sw1, response.sw2));
        }
        if response.data.len() != SC_SECRET_LENGTH {
            return Err(format!("response from MUTUALLY_AUTHENTICATE was {} bytes, expected {}", response.data.len(), SC_SECRET_LENGTH));
        }
        Ok(())
    }

    fn open_cmd(&self) -> Result<ResponseApdu, String> {
        transmit(&self.card, &CommandApdu { cla: CLA_SC_WALLET, ins: INS_OPEN_SECURE_CHANNEL, p1: self.pairing_index, p2: 0, data: self.public_key.clone(), le: 0 })
    }

    fn pair_cmd(&self, p1: u8, data: &[u8]) -> Result<ResponseApdu, String> {
        transmit(&self.card, &CommandApdu { cla: CLA_SC_WALLET, ins: INS_PAIR, p1, p2: 0, data: data.to_vec(), le: 0 })
    }

    /// Go `transmitEncrypted`: sends an encrypted message, and decrypts and returns the answer.
    pub fn transmit_encrypted(&mut self, cla: u8, ins: u8, p1: u8, p2: u8, data: &[u8]) -> Result<ResponseApdu, String> {
        if self.iv.is_none() {
            return Err("channel not open".into());
        }
        let data = self.encrypt_apdu(data)?;
        let mut meta = [0u8; 16];
        meta[..5].copy_from_slice(&[cla, ins, p1, p2, (data.len() + SC_BLOCK_SIZE) as u8]);
        self.update_iv(&meta, &data)?;

        let iv = self.iv.clone().unwrap();
        let mut fulldata = iv.clone();
        fulldata.extend_from_slice(&data);

        let response = transmit(&self.card, &CommandApdu { cla, ins, p1, p2, data: fulldata, le: 0 })?;

        let mut rmeta = [0u8; 16];
        rmeta[0] = response.data.len() as u8;
        if response.data.len() < iv.len() {
            return Err(format!("slice bounds out of range [:{}] with capacity {}", iv.len(), response.data.len()));
        }
        let rmac = &response.data[..iv.len()];
        let rdata = &response.data[iv.len()..];
        let plain_data = self.decrypt_apdu(rdata)?;

        self.update_iv(&rmeta, rdata)?;
        if self.iv.as_deref() != Some(rmac) {
            return Err("invalid MAC in response".into());
        }

        // Go ignores the deserialize error and keeps the zero value
        let rapdu = ResponseApdu::deserialize(&plain_data).unwrap_or_default();
        if rapdu.sw1 != SW1_OK {
            return Err(format!("unexpected response status Cla=0x{:x}, Ins=0x{:x}, Sw=0x{:x}{:x}", cla, ins, rapdu.sw1, rapdu.sw2));
        }
        Ok(rapdu)
    }

    /// Go `encryptAPDU`: encrypts an APDU payload with the session key.
    fn encrypt_apdu(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        if data.len() > MAX_PAYLOAD_SIZE {
            return Err(format!("payload of {} bytes exceeds maximum of {}", data.len(), MAX_PAYLOAD_SIZE));
        }
        let mut data = pad(data, 0x80);
        let cipher = Aes256::new_from_slice(&self.session_enc_key).map_err(|_| format!("crypto/aes: invalid key size {}", self.session_enc_key.len()))?;
        cbc_encrypt(&cipher, self.iv.as_deref().unwrap_or(&[]), &mut data)?;
        Ok(data)
    }

    /// Go `decryptAPDU`: decrypts an APDU response with the session key.
    fn decrypt_apdu(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        let cipher = Aes256::new_from_slice(&self.session_enc_key).map_err(|_| format!("crypto/aes: invalid key size {}", self.session_enc_key.len()))?;
        let mut ret = data.to_vec();
        cbc_decrypt(&cipher, self.iv.as_deref().unwrap_or(&[]), &mut ret)?;
        unpad(&ret, 0x80)
    }

    /// Go `updateIV`: the session MAC, a CBC-MAC (zero IV) over `meta || pad(data)`; the new
    /// IV is the second to last ciphertext block.
    fn update_iv(&mut self, meta: &[u8; 16], data: &[u8]) -> Result<(), String> {
        self.iv = Some(mac_iv(&self.session_mac_key, meta, data)?);
        Ok(())
    }

    /// The shared ECDH secret (`big.Int.Bytes()` of the x coordinate).
    pub fn secret(&self) -> &[u8] {
        &self.secret
    }

    pub fn is_open(&self) -> bool {
        self.iv.is_some()
    }
}

pub(crate) fn cbc_encrypt(cipher: &Aes256, iv: &[u8], data: &mut [u8]) -> Result<(), String> {
    if iv.len() != 16 {
        return Err("cipher.NewCBCEncrypter: IV length must equal block size".into());
    }
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    for block in data.chunks_exact_mut(16) {
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
        prev.copy_from_slice(block);
    }
    Ok(())
}

pub(crate) fn cbc_decrypt(cipher: &Aes256, iv: &[u8], data: &mut [u8]) -> Result<(), String> {
    if iv.len() != 16 {
        return Err("cipher.NewCBCDecrypter: IV length must equal block size".into());
    }
    if data.len() % 16 != 0 {
        return Err("crypto/cipher: input not full blocks".into());
    }
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    for block in data.chunks_exact_mut(16) {
        let mut cur = [0u8; 16];
        cur.copy_from_slice(block);
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        prev = cur;
    }
    Ok(())
}

/// Go `pad`: applies the padding scheme from ISO7816-4 (the terminator, then zeroes).
pub(crate) fn pad(data: &[u8], terminator: u8) -> Vec<u8> {
    let mut padded = vec![0u8; (data.len() / 16 + 1) * 16];
    padded[..data.len()].copy_from_slice(data);
    padded[data.len()] = terminator;
    padded
}

/// Go `unpad`.
pub(crate) fn unpad(data: &[u8], terminator: u8) -> Result<Vec<u8>, String> {
    for i in 1..=16usize {
        if data.len() < i {
            return Err(format!("index out of range [{}]", data.len() as isize - i as isize));
        }
        match data[data.len() - i] {
            0 => continue,
            t if t == terminator => return Ok(data[..data.len() - i].to_vec()),
            other => return Err(format!("expected end of padding, got {}", other)),
        }
    }
    Err("expected end of padding, got 0".into())
}

/// Go `%v` of a `[]byte`: `[1 2 3]`.
fn go_byte_slice(b: &[u8]) -> String {
    format!("[{}]", b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(" "))
}

/// The body of Go `updateIV`: encrypt `meta` then `pad(data, 0)` as one CBC chain (zero IV)
/// under the MAC key and return the second to last block.
pub(crate) fn mac_iv(mac_key: &[u8], meta: &[u8; 16], data: &[u8]) -> Result<Vec<u8>, String> {
    let mut meta = *meta;
    let mut data = pad(data, 0);
    let cipher = Aes256::new_from_slice(mac_key).map_err(|_| format!("crypto/aes: invalid key size {}", mac_key.len()))?;
    // The Go crypter is stateful: the second CryptBlocks continues the chain of the first.
    let chain = [0u8; 16];
    cbc_encrypt(&cipher, &chain, &mut meta)?;
    cbc_encrypt(&cipher, &meta, &mut data)?;
    if data.len() < 32 {
        return Err(format!("slice bounds out of range [{}:{}]", data.len() as isize - 32, data.len() as isize - 16));
    }
    Ok(data[data.len() - 32..data.len() - 16].to_vec())
}
