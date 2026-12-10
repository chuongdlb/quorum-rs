//! Port of `accounts/scwallet/wallet.go`: the smartcard wallet and its session with the card.

use super::der::{self};
use super::derivation::{self, StartingPoint};
use super::hub::{HubInner, SmartcardPairing};
use super::securechannel::SecureChannelSession;
use super::{transmit, Card, CommandApdu, SharedCard, CLA_ISO7816, CLA_SC_WALLET};
use crate::error::Error;
use crate::ethereum::ChainStateReader;
use crate::hd::DerivationPath;
use crate::url::Url;
use crate::{text_hash, Account, Wallet, WalletEvent, WalletEventType};
use num_traits::Zero;
use quorum_common::{keccak256, Address, U256};
use quorum_types::{latest_signer_for_chain_id, Transaction};
use sha2::Sha512;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// Go `ErrPairingPasswordNeeded`.
pub const ERR_PAIRING_PASSWORD_NEEDED: &str = "smartcard: pairing password needed";
/// Go `ErrPINNeeded`.
pub const ERR_PIN_NEEDED: &str = "smartcard: pin needed";
/// Go `ErrPINUnblockNeeded`.
pub const ERR_PIN_UNBLOCK_NEEDED: &str = "smartcard: pin unblock needed";
/// Go `ErrAlreadyOpen`.
pub const ERR_ALREADY_OPEN: &str = "smartcard: already open";
/// Go `ErrPubkeyMismatch`.
pub const ERR_PUBKEY_MISMATCH: &str = "smartcard: recovered public key mismatch";

/// Go `appletAID`: the Keycard applet identifier.
const APPLET_AID: [u8; 9] = [0xA0, 0x00, 0x00, 0x08, 0x04, 0x00, 0x01, 0x01, 0x01];

/// Go `DerivationSignatureHash`: `sha256(common.Hash{})`.
pub const DERIVATION_SIGNATURE_HASH: [u8; 32] = [
    0x66, 0x68, 0x7a, 0xad, 0xf8, 0x62, 0xbd, 0x77, 0x6c, 0x8f, 0xc1, 0x8b, 0x8e, 0x9f, 0x8e, 0x20, 0x08, 0x97, 0x14, 0x85, 0x6e, 0xe2, 0x33, 0xb3, 0x90, 0x2a, 0x59, 0x1d,
    0x0d, 0x5f, 0x29, 0x25,
];

const INS_SELECT: u8 = 0xA4;
const INS_VERIFY_PIN: u8 = 0x20;
const INS_UNBLOCK_PIN: u8 = 0x22;
const INS_EXPORT_KEY: u8 = 0xC2;
const INS_SIGN: u8 = 0xC0;
const INS_LOAD_KEY: u8 = 0xD0;
const INS_DERIVE_KEY: u8 = 0xD1;
const INS_STATUS: u8 = 0xF2;

const P1_DERIVE_KEY_FROM_MASTER: u8 = 0x00;
const P1_DERIVE_KEY_FROM_PARENT: u8 = 0x01;
const P1_DERIVE_KEY_FROM_CURRENT: u8 = 0x10;
const STATUS_P1_WALLET_STATUS: u8 = 0x00;
const STATUS_P1_PATH: u8 = 0x01;
const SIGN_P1_PRECOMPUTED_HASH: u8 = 0x01;
const SIGN_P2_ONLY_BLOCK: u8 = 0x81;
const EXPORT_P1_ANY: u8 = 0x00;
const EXPORT_P2_PUBKEY: u8 = 0x01;

/// Go `selfDeriveThrottling`.
const SELF_DERIVE_THROTTLING: Duration = Duration::from_secs(1);

/// Go `Session`: a secure channel session with a smartcard.
struct Session {
    channel: SecureChannelSession,
    /// Whether the pin has been verified in this session.
    verified: bool,
}

enum DeriveMsg {
    Req(SyncSender<()>),
    Quit(Sender<Result<(), Error>>),
}

struct Inner {
    /// The wallet's public key (used for communication and identification, not signing!)
    public_key: Vec<u8>,
    session: Option<Session>,
    derive_next_paths: Vec<DerivationPath>,
    derive_next_addrs: Vec<Address>,
    derive_chain: Option<Arc<dyn ChainStateReader>>,
    derive_req: Option<SyncSender<DeriveMsg>>,
}

/// Go `scwallet.Wallet`: represents a smartcard wallet instance.
pub struct ScWallet {
    hub: Arc<HubInner>,
    card: SharedCard,
    /// Go `lock`: gates access to struct fields and communication with the card
    inner: Mutex<Inner>,
    me: Weak<ScWallet>,
}

fn err(s: impl Into<String>) -> Error {
    Error::Other(s.into())
}

struct WalletStatus {
    pin_retry_count: i64,
    puk_retry_count: i64,
    initialized: bool,
}

impl Session {
    fn paired(&self) -> bool {
        self.channel.pairing_key.is_some()
    }

    /// Go `Session.pair`.
    fn pair(&mut self, public_key: &[u8], secret: &[u8]) -> Result<SmartcardPairing, String> {
        self.channel.pair(secret)?;
        Ok(SmartcardPairing {
            public_key: public_key.to_vec(),
            pairing_index: self.channel.pairing_index,
            pairing_key: self.channel.pairing_key.clone().unwrap_or_default(),
            accounts: Default::default(),
        })
    }

    fn unpair(&mut self) -> Result<(), String> {
        if !self.verified {
            return Err("unpair requires that the PIN be verified".into());
        }
        self.channel.unpair()
    }

    fn verify_pin(&mut self, pin: &[u8]) -> Result<(), String> {
        self.channel.transmit_encrypted(CLA_SC_WALLET, INS_VERIFY_PIN, 0, 0, pin)?;
        self.verified = true;
        Ok(())
    }

    fn unblock_pin(&mut self, pukpin: &[u8]) -> Result<(), String> {
        self.channel.transmit_encrypted(CLA_SC_WALLET, INS_UNBLOCK_PIN, 0, 0, pukpin)?;
        self.verified = true;
        Ok(())
    }

    /// Go `authenticate`: uses an existing pairing to establish a secure channel.
    fn authenticate(&mut self, public_key: &[u8], pairing: &SmartcardPairing) -> Result<(), String> {
        if public_key != pairing.public_key.as_slice() {
            return Err(format!("cannot pair using another wallet's pairing; {} != {}", hex::encode(public_key), hex::encode(&pairing.public_key)));
        }
        self.channel.pairing_key = Some(pairing.pairing_key.clone());
        self.channel.pairing_index = pairing.pairing_index;
        self.channel.open()
    }

    fn wallet_status(&mut self) -> Result<WalletStatus, String> {
        let response = self.channel.transmit_encrypted(CLA_SC_WALLET, INS_STATUS, STATUS_P1_WALLET_STATUS, 0, &[])?;
        let s = der::parse_wallet_status(&response.data)?;
        Ok(WalletStatus { pin_retry_count: s.pin_retry_count, puk_retry_count: s.puk_retry_count, initialized: s.initialized })
    }

    /// Go `derivationPath`: fetches the current location of the derived key.
    #[allow(dead_code)]
    fn derivation_path(&mut self) -> Result<DerivationPath, String> {
        let response = self.channel.transmit_encrypted(CLA_SC_WALLET, INS_STATUS, STATUS_P1_PATH, 0, &[])?;
        Ok(DerivationPath(response.data.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect()))
    }

    /// Go `derive`: derives a key from the given path, returning the card's public key.
    fn derive_key(&mut self, path: &DerivationPath) -> Result<(Vec<u8>, DerivationPath), String> {
        let (starting_point, segments) = derivation::decode(&path.to_string())?;
        let p1 = match starting_point {
            StartingPoint::Master => P1_DERIVE_KEY_FROM_MASTER,
            StartingPoint::Parent => P1_DERIVE_KEY_FROM_PARENT,
            StartingPoint::Current => P1_DERIVE_KEY_FROM_CURRENT,
        };
        let mut data = vec![];
        for seg in &segments {
            data.extend_from_slice(&seg.to_be_bytes());
        }
        self.channel.transmit_encrypted(CLA_SC_WALLET, INS_DERIVE_KEY, p1, 0, &data)?;

        // Sign a fixed hash with the derived key to learn (and verify) its public key
        let response = self.channel.transmit_encrypted(CLA_SC_WALLET, INS_SIGN, 0, 0, &DERIVATION_SIGNATURE_HASH)?;
        let sigdata = der::parse_signature_data(&response.data)?;
        let sig = rs_to_sig(&sigdata.r, &sigdata.s);
        confirm_public_key(&sig, &sigdata.public_key)?;
        Ok((sigdata.public_key, DerivationPath(segments)))
    }

    /// Go `publicKey`.
    #[allow(dead_code)]
    fn public_key(&mut self) -> Result<Vec<u8>, String> {
        let response = self.channel.transmit_encrypted(CLA_SC_WALLET, INS_EXPORT_KEY, EXPORT_P1_ANY, EXPORT_P2_PUBKEY, &[])?;
        der::parse_key_export_public(&response.data)
    }

    /// Go `sign`: signs a hash with the key at `path`.
    fn sign(&mut self, path: &DerivationPath, hash: &[u8]) -> Result<Vec<u8>, String> {
        self.derive_key(path)?;
        let response = self.channel.transmit_encrypted(CLA_SC_WALLET, INS_SIGN, SIGN_P1_PRECOMPUTED_HASH, SIGN_P2_ONLY_BLOCK, hash)?;
        let sigdata = der::parse_signature_data(&response.data)?;
        let sig = rs_to_sig(&sigdata.r, &sigdata.s);
        make_recoverable_signature(hash, sig, &sigdata.public_key)
    }

    /// Go `initialize`: seeds a wallet with the given seed.
    fn initialize(&mut self, seed: &[u8]) -> Result<(), String> {
        use hmac::{Hmac, Mac};
        let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(b"Bitcoin seed").map_err(|e| e.to_string())?;
        mac.update(seed);
        let seed = mac.finalize().into_bytes();
        let key = quorum_crypto::to_ecdsa(&seed[..32]).map_err(|e| e.to_string())?;
        let public = quorum_crypto::from_ecdsa_pub(&key.public_key());
        let mut data = der::marshal_initialize_data(&public, &seed[..32], &seed[32..]);
        data[0] = 0xA1; // Replace the SEQUENCE tag with the card's [1] tag
        self.channel.transmit_encrypted(CLA_SC_WALLET, INS_LOAD_KEY, 0x02, 0, &data)?;
        Ok(())
    }
}

/// `R || S` left padded to 32 bytes each, plus room for V (`big.Int.Bytes()` is the magnitude).
fn rs_to_sig(r: &num_bigint::BigInt, s: &num_bigint::BigInt) -> Vec<u8> {
    let (_, rb) = r.to_bytes_be();
    let (_, sb) = s.to_bytes_be();
    let rb = if r.is_zero() { vec![] } else { rb };
    let sb = if s.is_zero() { vec![] } else { sb };
    let mut sig = vec![0u8; 65];
    // Go would panic on a component over 32 bytes (negative slice index); keep the low 32 bytes
    let rb = &rb[rb.len().saturating_sub(32)..];
    let sb = &sb[sb.len().saturating_sub(32)..];
    sig[32 - rb.len()..32].copy_from_slice(rb);
    sig[64 - sb.len()..64].copy_from_slice(sb);
    sig
}

/// Go `confirmPublicKey`.
fn confirm_public_key(sig: &[u8], pubkey: &[u8]) -> Result<(), String> {
    make_recoverable_signature(&DERIVATION_SIGNATURE_HASH, sig.to_vec(), pubkey).map(|_| ())
}

/// Go `makeRecoverableSignature`: the card signs without the recovery id, so try both and
/// keep the one that recovers to the card's public key.
fn make_recoverable_signature(hash: &[u8], mut sig: Vec<u8>, expected_pubkey: &[u8]) -> Result<Vec<u8>, String> {
    let mut library_error: Option<String> = None;
    for v in 0..2u8 {
        sig[64] = v;
        match quorum_crypto::ecrecover(hash, &sig) {
            Ok(pubkey) => {
                if pubkey.as_slice() == expected_pubkey {
                    return Ok(sig);
                }
            }
            Err(e) => library_error = Some(e.to_string()),
        }
    }
    Err(library_error.unwrap_or_else(|| ERR_PUBKEY_MISMATCH.to_string()))
}

impl ScWallet {
    /// Go `NewWallet`.
    pub(crate) fn new(hub: Arc<HubInner>, card: Box<dyn Card>) -> Arc<ScWallet> {
        Arc::new_cyclic(|me| ScWallet {
            hub,
            card: Arc::new(Mutex::new(card)),
            inner: Mutex::new(Inner { public_key: vec![], session: None, derive_next_paths: vec![], derive_next_addrs: vec![], derive_chain: None, derive_req: None }),
            me: me.clone(),
        })
    }

    pub(crate) fn disconnect_card(&self) {
        let _ = self.card.lock().unwrap().disconnect();
    }

    /// Go `connect`: connects to the wallet application and establishes the secure channel.
    pub(crate) fn connect(&self) -> Result<(), Error> {
        let mut inner = self.inner.lock().unwrap();
        let appinfo = self.do_select().map_err(err)?;
        let channel = SecureChannelSession::new(self.card.clone(), &appinfo.public_key).map_err(err)?;
        inner.public_key = appinfo.public_key;
        inner.session = Some(Session { channel, verified: false });
        Ok(())
    }

    /// Go `doselect`: selects the Keycard applet.
    fn do_select(&self) -> Result<der::ApplicationInfo, String> {
        let response = transmit(&self.card, &CommandApdu { cla: CLA_ISO7816, ins: INS_SELECT, p1: 4, p2: 0, data: APPLET_AID.to_vec(), le: 0 })?;
        der::parse_application_info(&response.data)
    }

    /// Go `ping`: checks that the card is still responsive.
    pub(crate) fn ping(&self) -> Result<(), Error> {
        let mut inner = self.inner.lock().unwrap();
        let s = inner.session.as_mut().ok_or_else(|| err("nil session"))?;
        if !s.paired() {
            return Ok(());
        }
        s.wallet_status().map(|_| ()).map_err(err)
    }

    /// Go `Unpair`: deletes the card's pairing with the host.
    pub fn unpair(&self, pin: &[u8]) -> Result<(), Error> {
        let mut inner = self.inner.lock().unwrap();
        let pk = inner.public_key.clone();
        let s = inner.session.as_mut().ok_or_else(|| err("nil session"))?;
        if !s.paired() {
            return Err(err(format!("wallet {} not paired", hex::encode(&pk))));
        }
        s.verify_pin(pin).map_err(|e| err(format!("failed to verify pin: {}", e)))?;
        s.unpair().map_err(|e| err(format!("failed to unpair: {}", e)))?;
        self.hub.set_pairing(&pk, None)
    }

    fn url_for(&self, public_key: &[u8]) -> Url {
        // Byte #0 isn't unique; 1:5 covers << 64K cards, bump to 1:9 for << 4M
        let path = if public_key.len() >= 5 { hex::encode(&public_key[1..5]) } else { String::new() };
        Url { scheme: self.hub.scheme.clone(), path }
    }

    fn make_account(&self, public_key: &[u8], address: Address, path: &DerivationPath) -> Account {
        let prefix = if public_key.len() >= 3 { hex::encode(&public_key[1..3]) } else { String::new() };
        Account { address, url: Url { scheme: self.hub.scheme.clone(), path: format!("{}/{}", prefix, path) } }
    }

    /// Go `pair`: attempts to pair the wallet with the smartcard (caller holds the lock).
    fn pair_locked(&self, inner: &mut Inner, puk: &[u8]) -> Result<(), Error> {
        let pk = inner.public_key.clone();
        let s = inner.session.as_mut().unwrap();
        if s.paired() {
            return Err(err("wallet already paired"));
        }
        let pairing = s.pair(&pk, puk).map_err(err)?;
        self.hub.set_pairing(&pk, Some(&pairing))?;
        s.authenticate(&pk, &pairing).map_err(err)
    }

    /// Go `Initialize`: seeds a wallet with the provided seed.
    pub fn initialize(&self, seed: &[u8]) -> Result<(), Error> {
        // Go also runs `go w.selfDerive()` here, but with nil channels (they are only made by Open)
        // it blocks forever, so there is nothing to start.
        let status = self.status()?;
        if status == "Online" {
            return Err(err("card is already initialized, cowardly refusing to proceed"));
        }
        let mut inner = self.inner.lock().unwrap();
        inner.session.as_mut().ok_or_else(|| err("nil session"))?.initialize(seed).map_err(err)
    }

    fn start_self_derive(&self) {
        let (tx, rx) = sync_channel::<DeriveMsg>(0);
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.derive_req.is_some() {
                return;
            }
            inner.derive_req = Some(tx);
        }
        if let Some(w) = self.me.upgrade() {
            std::thread::spawn(move || w.self_derive_loop(rx));
        }
    }

    /// Go `selfDerive`.
    #[allow(unused_assignments)]
    fn self_derive_loop(self: Arc<Self>, rx: std::sync::mpsc::Receiver<DeriveMsg>) {
        log::debug!("Smart card wallet self-derivation started");
        let mut error: Option<Error> = None;
        'outer: loop {
            let reqc = match rx.recv() {
                Ok(DeriveMsg::Quit(errc)) => {
                    let _ = errc.send(Ok(()));
                    break;
                }
                Ok(DeriveMsg::Req(r)) => r,
                Err(_) => break,
            };
            let mut inner = self.inner.lock().unwrap();
            if inner.session.is_none() || inner.derive_chain.is_none() {
                drop(inner);
                let _ = reqc.send(());
                continue;
            }
            let pk = inner.public_key.clone();
            let mut pairing = self.hub.pairing(&pk).unwrap_or_default();
            let mut paths: Vec<DerivationPath> = vec![];
            let mut next_paths = inner.derive_next_paths.clone();
            let mut next_addrs = inner.derive_next_addrs.clone();
            let chain = inner.derive_chain.clone().unwrap();

            for i in 0..next_addrs.len() {
                let mut empty = false;
                while !empty {
                    // Retrieve the next derived Ethereum account
                    if next_addrs[i] == Address::default() {
                        match self.derive_account(&mut inner, &next_paths[i]) {
                            Ok(acc) => {
                                next_addrs[i] = acc.address;
                                error = None;
                            }
                            Err(e) => {
                                log::warn!("Smartcard wallet account derivation failed err={}", e);
                                error = Some(e);
                                break;
                            }
                        }
                    }
                    // Check the account's status against the current chain state
                    let balance = match chain.balance_at(next_addrs[i], None) {
                        Ok(b) => {
                            error = None;
                            b
                        }
                        Err(e) => {
                            log::warn!("Smartcard wallet balance retrieval failed err={}", e);
                            error = Some(err(e));
                            break;
                        }
                    };
                    let nonce = match chain.nonce_at(next_addrs[i], None) {
                        Ok(n) => {
                            error = None;
                            n
                        }
                        Err(e) => {
                            log::warn!("Smartcard wallet nonce retrieval failed err={}", e);
                            error = Some(err(e));
                            break;
                        }
                    };
                    // If the next account is empty, stop self-derivation, but add for the last base account
                    if balance.is_zero() && nonce == 0 {
                        empty = true;
                        // If it indeed was empty, make a log output for it anyway. In the case of
                        // legacy-ledger, the first account on the legacy-path will be shown to
                        // the user, even if we don't actively track it
                        if i < next_addrs.len() - 1 {
                            break;
                        }
                    }
                    // We've just self-derived a new account, start tracking it locally
                    let path = next_paths[i].clone();
                    paths.push(path.clone());

                    // Display a log message to the user for new (or previously empty accounts)
                    if !pairing.accounts.contains_key(&next_addrs[i]) || !empty || next_addrs[i] != inner.derive_next_addrs[i] {
                        log::info!("Smartcard wallet discovered new account address={:?} path={} balance={} nonce={}", next_addrs[i], path, balance, nonce);
                    }
                    pairing.accounts.insert(next_addrs[i], path);

                    // Fetch the next potential account
                    if !empty {
                        next_addrs[i] = Address::default();
                        let n = next_paths[i].0.len();
                        next_paths[i].0[n - 1] += 1;
                    }
                }
            }
            // If there are new accounts, write them out
            if !paths.is_empty() {
                error = self.hub.set_pairing(&pk, Some(&pairing)).err();
            }
            inner.derive_next_addrs = next_addrs;
            inner.derive_next_paths = next_paths;
            drop(inner);

            // Notify the user of termination and loop after a bit of time (to avoid trashing)
            let _ = reqc.send(());
            if error.is_none() {
                let deadline = Instant::now() + SELF_DERIVE_THROTTLING;
                loop {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(DeriveMsg::Quit(errc)) => {
                            let _ = errc.send(Ok(()));
                            break 'outer;
                        }
                        Ok(DeriveMsg::Req(r)) => {
                            let _ = r.send(());
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => break 'outer,
                    }
                }
            } else {
                break;
            }
        }
        // In case of error, wait for termination
        if let Some(e) = error {
            log::debug!("Smartcard wallet self-derivation failed err={}", e);
            loop {
                match rx.recv() {
                    Ok(DeriveMsg::Quit(errc)) => {
                        let _ = errc.send(Err(e));
                        break;
                    }
                    Ok(DeriveMsg::Req(r)) => {
                        let _ = r.send(());
                    }
                    Err(_) => break,
                }
            }
        }
        log::debug!("Smart card wallet self-derivation stopped");
    }

    /// Go `Session.derive` plus `makeAccount`: the address of the key at `path`.
    fn derive_account(&self, inner: &mut Inner, path: &DerivationPath) -> Result<Account, Error> {
        let pk = inner.public_key.clone();
        let s = inner.session.as_mut().ok_or_else(|| err("nil session"))?;
        let (pubkey, p) = s.derive_key(path).map_err(err)?;
        let pubkey = quorum_crypto::unmarshal_pubkey(&pubkey).map_err(|e| err(e.to_string()))?;
        Ok(self.make_account(&pk, quorum_crypto::pubkey_to_address(&pubkey), &p))
    }

    /// Go `findAccountPath`: returns the derivation path of an account in this wallet.
    fn find_account_path(&self, inner: &Inner, account: &Account) -> Result<DerivationPath, Error> {
        let pairing = self.hub.pairing(&inner.public_key).ok_or_else(|| err("nil pairing"))?;
        if let Some(p) = pairing.accounts.get(&account.address) {
            return Ok(p.clone());
        }
        // Look for the path in the URL
        if account.url.scheme != self.hub.scheme {
            return Err(err(format!("scheme {} does not match wallet scheme {}", account.url.scheme, self.hub.scheme)));
        }
        let parts: Vec<&str> = account.url.path.splitn(2, '/').collect();
        if parts.len() != 2 {
            return Err(err(format!("invalid URL format: {}", account.url)));
        }
        let want = if inner.public_key.len() >= 3 { hex::encode(&inner.public_key[1..3]) } else { String::new() };
        if parts[0] != want {
            return Err(err(format!("URL {} is not for this wallet", account.url)));
        }
        crate::hd::parse_derivation_path(parts[1])
    }

    fn sign_hash(&self, account: &Account, hash: &[u8]) -> Result<Vec<u8>, Error> {
        let mut inner = self.inner.lock().unwrap();
        let path = self.find_account_path(&inner, account)?;
        inner.session.as_mut().ok_or_else(|| err("nil session"))?.sign(&path, hash).map_err(err)
    }

    fn sign_hash_with_passphrase(&self, account: &Account, passphrase: &str, hash: &[u8]) -> Result<Vec<u8>, Error> {
        let verified = self.inner.lock().unwrap().session.as_ref().map_or(false, |s| s.verified);
        if !verified {
            self.open(passphrase)?;
        }
        self.sign_hash(account, hash)
    }
}

impl Wallet for ScWallet {
    /// Go `URL`.
    fn url(&self) -> Url {
        let inner = self.inner.lock().unwrap();
        self.url_for(&inner.public_key)
    }

    /// Go `Status`: returns a textual status to aid the user in the current state of the wallet.
    fn status(&self) -> Result<String, Error> {
        let mut inner = self.inner.lock().unwrap();
        let s = inner.session.as_mut().ok_or_else(|| err("nil session"))?;
        if !s.paired() {
            return Ok("Unpaired, waiting for pairing password".into());
        }
        let status = match s.wallet_status() {
            Ok(st) => st,
            // Go returns the text and the error together; callers only see the error here
            Err(e) => return Err(err(e)),
        };
        let verified = s.verified;
        Ok(if !verified && status.pin_retry_count == 0 && status.puk_retry_count == 0 {
            "Bricked, waiting for full wipe".into()
        } else if !verified && status.pin_retry_count == 0 {
            format!("Blocked, waiting for PUK ({} attempts left) and new PIN", status.puk_retry_count)
        } else if !verified {
            format!("Locked, waiting for PIN ({} attempts left)", status.pin_retry_count)
        } else if !status.initialized {
            "Empty, waiting for initialization".into()
        } else {
            "Online".into()
        })
    }

    /// Go `Open`: unlocks the wallet. The passphrase is the pairing password, then the PIN
    /// (6+ digits), or the PUK (12+ digits) when the PIN is blocked.
    fn open(&self, passphrase: &str) -> Result<(), Error> {
        let mut passphrase = passphrase.to_string();
        let mut inner = self.inner.lock().unwrap();
        let pk = inner.public_key.clone();
        if inner.session.as_ref().ok_or_else(|| err("nil session"))?.verified {
            return Err(err(super::wallet::ERR_ALREADY_OPEN));
        }
        // If the session is not paired yet, try to pair
        if !inner.session.as_ref().unwrap().paired() {
            if let Some(pairing) = self.hub.pairing(&pk) {
                // A pairing already exists, authenticate using it
                inner.session.as_mut().unwrap().authenticate(&pk, &pairing).map_err(|e| err(format!("failed to authenticate card {}: {}", hex::encode(&pk[..pk.len().min(4)]), e)))?;
            } else {
                // No pairing yet, try to pair using the passphrase as the pairing password
                if passphrase.is_empty() {
                    return Err(err(ERR_PAIRING_PASSWORD_NEEDED));
                }
                self.pair_locked(&mut inner, passphrase.as_bytes())?;
                // Pairing succeeded, clear the passphrase so that the PIN is asked for next
                passphrase.clear();
            }
        }
        // The card is paired, check the PIN/PUK state
        let status = inner.session.as_mut().unwrap().wallet_status().map_err(err)?;
        let all_digits = |s: &str, n: usize| s.len() >= n && s.bytes().all(|b| b.is_ascii_digit());
        if passphrase.is_empty() && status.pin_retry_count > 0 {
            return Err(err(ERR_PIN_NEEDED));
        } else if passphrase.is_empty() {
            return Err(err(ERR_PIN_UNBLOCK_NEEDED));
        } else if status.pin_retry_count > 0 {
            if !all_digits(&passphrase, 6) {
                log::error!("PIN needs to be at least 6 digits");
                return Err(err(ERR_PIN_NEEDED));
            }
            inner.session.as_mut().unwrap().verify_pin(passphrase.as_bytes()).map_err(err)?;
        } else {
            if !all_digits(&passphrase, 12) {
                log::error!("PUK needs to be at least 12 digits");
                return Err(err(ERR_PIN_UNBLOCK_NEEDED));
            }
            inner.session.as_mut().unwrap().unblock_pin(passphrase.as_bytes()).map_err(err)?;
        }
        drop(inner);

        // Pairing and PIN succeeded: start self-derivation and announce the wallet
        self.start_self_derive();
        if let Some(w) = self.me.upgrade() {
            let hub = self.hub.clone();
            std::thread::spawn(move || {
                hub.update_feed.send(WalletEvent { wallet: w as Arc<dyn Wallet>, kind: WalletEventType::Opened });
            });
        }
        Ok(())
    }

    /// Go `Close`: stops the self-deriver and releases the card.
    fn close(&self) -> Result<(), Error> {
        let dquit = self.inner.lock().unwrap().derive_req.clone();
        let mut derr = None;
        if let Some(d) = dquit {
            let (errc_tx, errc_rx) = std::sync::mpsc::channel();
            if d.send(DeriveMsg::Quit(errc_tx)).is_ok() {
                derr = errc_rx.recv().ok().and_then(|r| r.err());
            }
        }
        let mut inner = self.inner.lock().unwrap();
        inner.derive_req = None;
        // Release the card, then report an error of the self-deriver
        if inner.session.is_some() {
            self.card.lock().unwrap().disconnect().map_err(err)?;
        }
        match derr {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Go `Accounts`: the accounts pinned to this card's pairing.
    fn accounts(&self) -> Vec<Account> {
        // Attempt self-derivation if it's running
        let derive = self.inner.lock().unwrap().derive_req.clone();
        if let Some(d) = derive {
            let (reqc_tx, reqc_rx) = sync_channel::<()>(1);
            if d.try_send(DeriveMsg::Req(reqc_tx)).is_ok() {
                let _ = reqc_rx.recv();
            }
        }
        let inner = self.inner.lock().unwrap();
        match self.hub.pairing(&inner.public_key) {
            Some(pairing) => {
                let mut ret: Vec<Account> = pairing.accounts.iter().map(|(a, p)| self.make_account(&inner.public_key, *a, p)).collect();
                crate::sort_accounts_by_url(&mut ret);
                ret
            }
            None => vec![],
        }
    }

    fn contains(&self, account: &Account) -> bool {
        let pk = self.inner.lock().unwrap().public_key.clone();
        self.hub.pairing(&pk).map_or(false, |p| p.accounts.contains_key(&account.address))
    }

    /// Go `Derive`: derives a new account, optionally pinning it in the pairing.
    fn derive(&self, path: &DerivationPath, pin: bool) -> Result<Account, Error> {
        let mut inner = self.inner.lock().unwrap();
        let account = self.derive_account(&mut inner, path)?;
        if pin {
            let pk = inner.public_key.clone();
            let mut pairing = self.hub.pairing(&pk).ok_or_else(|| err("nil pairing"))?;
            pairing.accounts.insert(account.address, path.clone());
            self.hub.set_pairing(&pk, Some(&pairing))?;
        }
        Ok(account)
    }

    fn self_derive(&self, bases: Vec<DerivationPath>, chain: Option<Arc<dyn ChainStateReader>>) {
        let mut inner = self.inner.lock().unwrap();
        inner.derive_next_addrs = vec![Address::default(); bases.len()];
        inner.derive_next_paths = bases;
        inner.derive_chain = chain;
    }

    fn sign_data(&self, account: &Account, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &keccak256(data).0)
    }

    fn sign_data_with_passphrase(&self, account: &Account, passphrase: &str, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash_with_passphrase(account, passphrase, &keccak256(data).0)
    }

    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &text_hash(text))
    }

    fn sign_text_with_passphrase(&self, account: &Account, passphrase: &str, text: &[u8]) -> Result<Vec<u8>, Error> {
        // Go hashes the already hashed text once more here
        self.sign_hash_with_passphrase(account, passphrase, &keccak256(&text_hash(text)).0)
    }

    /// Go `SignTx`: signs with the latest signer for the chain id.
    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let signer = latest_signer_for_chain_id(chain_id.copied());
        let hash = signer.hash(tx);
        let sig = self.sign_hash(account, &hash.0)?;
        tx.with_signature(signer.as_ref(), &sig).map_err(|e| err(e.to_string()))
    }

    fn sign_tx_with_passphrase(&self, account: &Account, passphrase: &str, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let verified = self.inner.lock().unwrap().session.as_ref().map_or(false, |s| s.verified);
        if !verified {
            self.open(passphrase)?;
        }
        self.sign_tx(account, tx, chain_id)
    }
}
