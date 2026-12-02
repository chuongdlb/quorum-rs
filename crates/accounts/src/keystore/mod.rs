//! Port of `accounts/keystore`: an account backend that stores keys as web3 secret storage
//! (or plaintext) files in a directory and signs with unlocked keys.

mod account_cache;
mod file_cache;
mod key;
mod passphrase;
mod presale;
pub(crate) mod util;
mod wallet;
#[cfg(test)]
mod tests;

pub use account_cache::{AccountCache, AmbiguousAddr};
pub use file_cache::FileCache;
pub use key::{
    new_key, new_key_for_direct_icap, new_key_from_ecdsa, store_new_key, write_key_file, write_temporary_key_file, Key,
    KeyStoreBackend, VERSION,
};
pub use passphrase::{first_json_value, 
    aes_cbc_decrypt, aes_ctr_xor, decrypt_data_v3, decrypt_key, decrypt_key_raw, encrypt_data_v3, encrypt_key, pkcs7_unpad, store_key,
    CipherParamsJson, CryptoJson, KeyStorePassphrase, KeyStorePlain, KEY_HEADER_KDF, LIGHT_SCRYPT_N, LIGHT_SCRYPT_P,
    STANDARD_SCRYPT_N, STANDARD_SCRYPT_P,
};
pub use presale::{decrypt_pre_sale_key, import_pre_sale_key};
pub use util::{abs_path, key_file_name, new_uuid, to_iso8601, uuid_parse, uuid_string};
pub use wallet::KeystoreWallet;

use crate::event::{Feed, FuncSubscription, Subscription};
use crate::{Account, Backend, Error, Url, Wallet, WalletEvent, WalletEventType};
use quorum_common::{Address, U256};
use quorum_crypto::PrivateKey;
use quorum_types::{QuorumPrivateTxSigner, Transaction};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

/// Go `KeyStoreScheme`: the URL scheme of key store accounts.
pub const KEYSTORE_SCHEME: &str = "keystore";

/// Go `walletRefreshCycle`: the minimum time between wallet refreshes.
const WALLET_REFRESH_CYCLE: Duration = Duration::from_secs(3);

struct Unlocked {
    key: Key,
}

/// An unlocked account. Dropping the entry drops `abort`, which wakes and ends the expiry
/// thread of a timed unlock (Go `close(u.abort)`).
struct UnlockedEntry {
    u: Arc<Unlocked>,
    abort: Option<SyncSender<()>>,
}

struct State {
    /// Currently unlocked accounts (decrypted private keys)
    unlocked: HashMap<Address, UnlockedEntry>,
    /// Wallet wrappers around the individual key files
    wallets: Vec<Arc<dyn Wallet>>,
    /// Whether the event notification loop is running
    updating: bool,
}

/// Go `KeyStore`: manages a key storage directory on disk.
pub struct KeyStore {
    /// Storage backend, might be cleartext or encrypted
    storage: Box<dyn KeyStoreBackend>,
    /// In-memory account cache over the filesystem storage
    cache: Arc<AccountCache>,
    /// Channel receiving change notifications from the cache
    changes: Mutex<Option<Receiver<()>>>,
    state: RwLock<State>,
    /// Event feed to notify wallet additions/removals
    update_feed: Feed<WalletEvent>,
    import_mu: Mutex<()>,
    self_ref: Weak<KeyStore>,
}

impl KeyStore {
    /// Go `NewKeyStore`: creates a keystore for the given directory.
    pub fn new(keydir: &str, scrypt_n: i32, scrypt_p: i32) -> Arc<KeyStore> {
        let keydir = abs_path(keydir);
        let storage = Box::new(KeyStorePassphrase {
            keys_dir_path: keydir.clone(),
            scrypt_n,
            scrypt_p,
            skip_key_file_verification: false,
        });
        KeyStore::init(&keydir, storage)
    }

    /// Go `NewPlaintextKeyStore`: creates a keystore for the given directory. Deprecated: always
    /// use NewKeyStore instead.
    pub fn new_plaintext(keydir: &str) -> Arc<KeyStore> {
        let keydir = abs_path(keydir);
        let storage = Box::new(KeyStorePlain { keys_dir_path: keydir.clone() });
        KeyStore::init(&keydir, storage)
    }

    /// A keystore over an arbitrary storage backend (Go tests build `KeyStore{storage: ...}`).
    pub fn with_storage(keydir: &str, storage: Box<dyn KeyStoreBackend>) -> Arc<KeyStore> {
        KeyStore::init(&abs_path(keydir), storage)
    }

    fn init(keydir: &str, storage: Box<dyn KeyStoreBackend>) -> Arc<KeyStore> {
        let (cache, changes) = AccountCache::new(keydir);
        let ks = Arc::new_cyclic(|w| KeyStore {
            storage,
            cache,
            changes: Mutex::new(Some(changes)),
            state: RwLock::new(State { unlocked: HashMap::new(), wallets: Vec::new(), updating: false }),
            update_feed: Feed::new(),
            import_mu: Mutex::new(()),
            self_ref: w.clone(),
        });
        // Initialize the set of unlocked keys and the account cache
        let accs = ks.cache.accounts();
        let wallets: Vec<Arc<dyn Wallet>> = accs.into_iter().map(|a| ks.new_wallet(a)).collect();
        ks.state.write().unwrap().wallets = wallets;
        ks
    }

    fn new_wallet(&self, account: Account) -> Arc<dyn Wallet> {
        Arc::new(KeystoreWallet { account, keystore: self.self_ref.clone() })
    }

    /// Whether a change notification is pending (Go tests receive from `ks.changes`).
    #[cfg(test)]
    pub(crate) fn try_recv_change(&self) -> bool {
        match self.changes.lock().unwrap().as_ref() {
            Some(c) => c.try_recv().is_ok(),
            None => false,
        }
    }

    /// The directory of the key files.
    pub fn keydir(&self) -> &str {
        self.cache.keydir()
    }

    /// The account cache (exposed for the tests of the cache itself).
    pub fn cache(&self) -> &Arc<AccountCache> {
        &self.cache
    }

    /// Go `Wallets`: implements `accounts.Backend`, returning all single-key wallets from the
    /// keystore directory.
    pub fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        // Make sure the list of wallets is in sync with the account cache
        self.refresh_wallets();
        self.state.read().unwrap().wallets.clone()
    }

    /// Go `refreshWallets`: retrieves the current account list and based on that does any
    /// necessary wallet refreshes.
    fn refresh_wallets(&self) {
        let (events, ()) = {
            let mut st = self.state.write().unwrap();
            let accs = self.cache.accounts();
            let mut wallets: Vec<Arc<dyn Wallet>> = Vec::with_capacity(accs.len());
            let mut events: Vec<WalletEvent> = Vec::new();
            let mut old = std::mem::take(&mut st.wallets);
            old.reverse(); // pop from the front
            for account in accs {
                // Drop wallets while they were in front of the next account
                while old.last().map_or(false, |w| w.url().cmp_url(&account.url) < 0) {
                    let w = old.pop().unwrap();
                    events.push(WalletEvent { wallet: w, kind: WalletEventType::Dropped });
                }
                // If there are no more wallets or the account is before the next, wrap new wallet
                if old.last().map_or(true, |w| w.url().cmp_url(&account.url) > 0) {
                    let wallet = self.new_wallet(account);
                    events.push(WalletEvent { wallet: wallet.clone(), kind: WalletEventType::Arrived });
                    wallets.push(wallet);
                    continue;
                }
                // If the account is the same as the first wallet, keep it
                if old.last().unwrap().accounts()[0] == account {
                    wallets.push(old.pop().unwrap());
                    continue;
                }
            }
            // Drop any leftover wallets and set the new batch
            while let Some(w) = old.pop() {
                events.push(WalletEvent { wallet: w, kind: WalletEventType::Dropped });
            }
            st.wallets = wallets;
            (events, ())
        };
        // Fire all wallet events and return
        for ev in events {
            self.update_feed.send(ev);
        }
    }

    /// Go `Subscribe`: implements `accounts.Backend`, creating an async subscription to
    /// receive notifications on the addition or removal of keystore wallets.
    pub fn subscribe_wallets(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        // We need the mutex to reliably start/stop the update loop
        let mut st = self.state.write().unwrap();
        let sub = self.update_feed.subscribe(sink);
        // Subscribers require an active notification loop, start it
        if !st.updating {
            st.updating = true;
            let weak = self.self_ref.clone();
            let changes = self.changes.lock().unwrap().take();
            if let Some(changes) = changes {
                std::thread::spawn(move || KeyStore::updater(weak, changes));
            }
        }
        sub
    }

    /// Go `updater`: listens for changes on the account cache and the refresh timer and
    /// pushes wallet events.
    fn updater(weak: Weak<KeyStore>, changes: Receiver<()>) {
        loop {
            // Wait for an account update or a refresh timeout
            match changes.recv_timeout(WALLET_REFRESH_CYCLE) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    // the cache was closed; keep the refresh cycle like Go's time.After
                    std::thread::sleep(WALLET_REFRESH_CYCLE);
                }
            }
            let ks = match weak.upgrade() {
                Some(k) => k,
                None => return,
            };
            // Run the wallet refresher
            ks.refresh_wallets();
            // If all our subscribers left, stop the updater
            let mut st = ks.state.write().unwrap();
            if ks.update_feed.subscriber_count() == 0 {
                st.updating = false;
                *ks.changes.lock().unwrap() = Some(changes);
                return;
            }
        }
    }

    /// Go `HasAddress`: reports whether a key with the given address is present.
    pub fn has_address(&self, addr: &Address) -> bool {
        self.cache.has_address(addr)
    }

    /// Go `Accounts`: returns all key files present in the directory.
    pub fn accounts(&self) -> Vec<Account> {
        self.cache.accounts()
    }

    /// Go `Delete`: deletes the key matched by account if the passphrase is correct. If the
    /// account contains no filename, the address must match a unique key.
    pub fn delete(&self, a: &Account, passphrase: &str) -> Result<(), Error> {
        // Decrypting the key isn't really necessary, but we do it anyway to check the
        // password and zero out the key immediately afterwards.
        let (a, _key) = self.get_decrypted_key(a, passphrase)?;
        // The order is crucial here. The key is dropped from the cache after the file is gone
        // so that a reload happening in between doesn't insert it again.
        std::fs::remove_file(&a.url.path).map_err(|e| passphrase::io_err("remove", &a.url.path, &e))?;
        self.cache.delete(&a);
        self.refresh_wallets();
        Ok(())
    }

    pub(crate) fn is_unlocked(&self, addr: &Address) -> bool {
        self.state.read().unwrap().unlocked.contains_key(addr)
    }

    /// Go `SignHash`: calculates a ECDSA signature for the given hash. The produced signature
    /// is in the [R || S || V] format where V is 0 or 1.
    pub fn sign_hash(&self, a: &Account, hash: &[u8]) -> Result<Vec<u8>, Error> {
        // Look up the key to sign with and abort if it cannot be found
        let st = self.state.read().unwrap();
        let unlocked = &st.unlocked.get(&a.address).ok_or(Error::Locked)?.u;
        quorum_crypto::sign(hash, &unlocked.key.private_key()).map(|s| s.to_vec()).map_err(|e| Error::Other(e.to_string()))
    }

    /// Go `SignTx`: signs the given transaction with the requested account (Quorum: private
    /// transactions use the `QuorumPrivateTxSigner`).
    pub fn sign_tx(&self, a: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let st = self.state.read().unwrap();
        let unlocked = &st.unlocked.get(&a.address).ok_or(Error::Locked)?.u;
        sign_with(tx, chain_id, &unlocked.key.private_key(), true)
    }

    /// Go `SignHashWithPassphrase`: signs hash if the private key matching the given address
    /// can be decrypted with the given passphrase.
    pub fn sign_hash_with_passphrase(&self, a: &Account, passphrase: &str, hash: &[u8]) -> Result<Vec<u8>, Error> {
        let (_, key) = self.get_decrypted_key(a, passphrase)?;
        quorum_crypto::sign(hash, &key.private_key()).map(|s| s.to_vec()).map_err(|e| Error::Other(e.to_string()))
    }

    /// Go `SignTxWithPassphrase`: signs the transaction if the private key matching the given
    /// address can be decrypted with the given passphrase.
    pub fn sign_tx_with_passphrase(&self, a: &Account, passphrase: &str, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let (_, key) = self.get_decrypted_key(a, passphrase)?;
        sign_with(tx, chain_id, &key.private_key(), false)
    }

    /// Go `Unlock`: unlocks the given account indefinitely.
    pub fn unlock(&self, a: &Account, passphrase: &str) -> Result<(), Error> {
        self.timed_unlock(a, passphrase, Duration::ZERO)
    }

    /// Go `Lock`: removes the private key with the given address from memory.
    pub fn lock(&self, addr: &Address) -> Result<(), Error> {
        let u = self.state.read().unwrap().unlocked.get(addr).map(|e| e.u.clone());
        if let Some(u) = u {
            self.expire(addr, &u);
        }
        Ok(())
    }

    /// Go `TimedUnlock`: unlocks the given account with the passphrase. The account stays
    /// unlocked for the duration of timeout. A timeout of 0 unlocks the account until the
    /// program exits. The account must match a unique key file.
    pub fn timed_unlock(&self, a: &Account, passphrase: &str, timeout: Duration) -> Result<(), Error> {
        let (a, key) = self.get_decrypted_key(a, passphrase)?;
        let mut st = self.state.write().unwrap();
        if let Some(e) = st.unlocked.get(&a.address) {
            if e.abort.is_none() {
                // The address was unlocked indefinitely, so unlocking it with a timeout
                // would be confusing. (Go zeroes the freshly decrypted key here; ours is
                // zeroed on drop.)
                return Ok(());
            }
            // Terminate the expire thread (dropping the entry below closes its channel).
        }
        let u = Arc::new(Unlocked { key });
        if timeout > Duration::ZERO {
            let (tx, rx) = std::sync::mpsc::sync_channel::<()>(0);
            st.unlocked.insert(a.address, UnlockedEntry { u: u.clone(), abort: Some(tx) });
            let weak = self.self_ref.clone();
            let addr = a.address;
            std::thread::spawn(move || {
                // wait for the timeout or for the abort (sender dropped)
                if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(timeout) {
                    if let Some(ks) = weak.upgrade() {
                        ks.expire(&addr, &u);
                    }
                }
            });
        } else {
            st.unlocked.insert(a.address, UnlockedEntry { u, abort: None });
        }
        Ok(())
    }

    /// Go `expire`'s timeout branch: drops the unlocked key when it is still the current one.
    fn expire(&self, addr: &Address, u: &Arc<Unlocked>) {
        let mut st = self.state.write().unwrap();
        if st.unlocked.get(addr).map_or(false, |e| Arc::ptr_eq(&e.u, u)) {
            // The key is zeroed when its last reference is dropped.
            st.unlocked.remove(addr);
        }
    }

    /// Go `Find`: resolves the given account into a unique entry in the keystore.
    pub fn find(&self, a: &Account) -> Result<Account, Error> {
        self.cache.find_reloading(a)
    }

    fn get_decrypted_key(&self, a: &Account, auth: &str) -> Result<(Account, Key), Error> {
        let a = self.find(a)?;
        let key = self.storage.get_key(&a.address, &a.url.path, auth)?;
        Ok((a, key))
    }

    /// Go `NewAccount`: generates a new key and stores it into the key directory, encrypting
    /// it with the passphrase.
    pub fn new_account(&self, passphrase: &str) -> Result<Account, Error> {
        let (_, account) = store_new_key(self.storage.as_ref(), passphrase)?;
        // Add the account to the cache immediately rather than waiting for file system
        // notifications to pick it up.
        self.cache.add(account.clone());
        self.refresh_wallets();
        Ok(account)
    }

    /// Go `Export`: exports as a JSON key, encrypted with newPassphrase.
    pub fn export(&self, a: &Account, passphrase: &str, new_passphrase: &str) -> Result<Vec<u8>, Error> {
        let (_, key) = self.get_decrypted_key(a, passphrase)?;
        let (n, p) = self.storage.scrypt_params().unwrap_or((STANDARD_SCRYPT_N, STANDARD_SCRYPT_P));
        encrypt_key(&key, new_passphrase, n, p)
    }

    /// Go `Import`: stores the given encrypted JSON key into the key directory.
    pub fn import(&self, key_json: &[u8], passphrase: &str, new_passphrase: &str) -> Result<Account, Error> {
        let key = decrypt_key(key_json, passphrase)?;
        let _g = self.import_mu.lock().unwrap();
        if self.cache.has_address(&key.address) {
            return Err(Error::AccountAlreadyExists);
        }
        self.import_key(&key, new_passphrase)
    }

    /// Go `ImportECDSA`: stores the given key into the key directory, encrypting it with the
    /// passphrase.
    pub fn import_ecdsa(&self, priv_key: &PrivateKey, passphrase: &str) -> Result<Account, Error> {
        let _g = self.import_mu.lock().unwrap();
        let key = new_key_from_ecdsa(priv_key);
        if self.cache.has_address(&key.address) {
            return Err(Error::AccountAlreadyExists);
        }
        self.import_key(&key, passphrase)
    }

    fn import_key(&self, key: &Key, passphrase: &str) -> Result<Account, Error> {
        let a = Account {
            address: key.address,
            url: Url { scheme: KEYSTORE_SCHEME.into(), path: self.storage.join_path(&key_file_name(&key.address)) },
        };
        self.storage.store_key(&a.url.path, key, passphrase)?;
        self.cache.add(a.clone());
        self.refresh_wallets();
        Ok(a)
    }

    /// Go `Update`: changes the passphrase of an existing account.
    pub fn update(&self, a: &Account, passphrase: &str, new_passphrase: &str) -> Result<(), Error> {
        let (a, key) = self.get_decrypted_key(a, passphrase)?;
        self.storage.store_key(&a.url.path, &key, new_passphrase)
    }

    /// Go `ImportPreSaleKey`: decrypts the given Ethereum presale wallet and stores a key file
    /// in the key directory. The key file is encrypted with the same passphrase.
    pub fn import_pre_sale_key(&self, key_json: &[u8], passphrase: &str) -> Result<Account, Error> {
        let (a, _) = import_pre_sale_key(self.storage.as_ref(), key_json, passphrase)?;
        self.cache.add(a.clone());
        self.refresh_wallets();
        Ok(a)
    }
}

impl Drop for KeyStore {
    fn drop(&mut self) {
        self.cache.close();
    }
}

fn sign_with(tx: &Transaction, chain_id: Option<&U256>, key: &PrivateKey, log_private: bool) -> Result<Transaction, Error> {
    // Quorum
    if tx.is_private() {
        if log_private {
            log::info!("Private transaction signing with QuorumPrivateTxSigner");
        }
        return quorum_types::sign_tx(tx, &QuorumPrivateTxSigner, key).map_err(|e| Error::Other(e.to_string()));
    } // End quorum specific

    // Depending on the presence of the chain ID, sign with 2718 or homestead
    let signer = quorum_types::latest_signer_for_chain_id(chain_id.copied());
    quorum_types::sign_tx(tx, signer.as_ref(), key).map_err(|e| Error::Other(e.to_string()))
}

/// The keystore as an `accounts.Backend`. [`KeyStore::new`] returns `Arc<KeyStore>`, which is
/// what the manager registers.
impl Backend for KeyStore {
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        KeyStore::wallets(self)
    }

    fn subscribe(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        self.subscribe_wallets(sink)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[allow(dead_code)]
fn _func_sub() -> Arc<dyn Subscription> {
    FuncSubscription::new(|| {})
}
