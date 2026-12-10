//! Port of `accounts/pluggable`: the account backend whose single wallet delegates everything
//! to an account plugin (`plugin/account.Service`).

use crate::error::Error;
use crate::ethereum::ChainStateReader;
use crate::event::Subscription;
use crate::hd::DerivationPath;
use crate::url::Url;
use crate::{text_hash, Account, Backend as AccountsBackend, Wallet, WalletEvent};
use quorum_common::{keccak256, U256};
use quorum_types::{latest_signer_for_chain_id, QuorumPrivateTxSigner, Signer};
use quorum_types::Transaction;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The `interface{}` configuration Go passes through to the plugin when creating accounts
/// (the plugin client marshals it to JSON).
pub type NewAccountConfig = serde_json::Value;

/// Go `plugin/account.CreatorService`.
pub trait CreatorService: Send + Sync {
    fn new_account(&self, new_account_config: &NewAccountConfig) -> Result<Account, Error>;
    fn import_raw_key(&self, raw_key: &str, new_account_config: &NewAccountConfig) -> Result<Account, Error>;
}

/// Go `plugin/account.Service`: what an account plugin provides. The Go `context.Context`
/// argument of every method is dropped (the callers always pass `context.Background()`).
pub trait Service: CreatorService {
    fn status(&self) -> Result<String, Error>;
    fn open(&self, passphrase: &str) -> Result<(), Error>;
    fn close(&self) -> Result<(), Error>;
    fn accounts(&self) -> Vec<Account>;
    fn contains(&self, account: &Account) -> bool;
    fn sign(&self, account: &Account, to_sign: &[u8]) -> Result<Vec<u8>, Error>;
    fn unlock_and_sign(&self, account: &Account, to_sign: &[u8], passphrase: &str) -> Result<Vec<u8>, Error>;
    fn timed_unlock(&self, account: &Account, password: &str, duration: Duration) -> Result<(), Error>;
    fn lock(&self, account: &Account) -> Result<(), Error>;
}

/// Go `AccountCreator`.
pub trait AccountCreator {
    fn new_account(&self, new_account_config: &NewAccountConfig) -> Result<Account, Error>;
    fn import_raw_key(&self, raw_key: &str, new_account_config: &NewAccountConfig) -> Result<Account, Error>;
}

/// Go `pluggable.Backend`.
pub struct Backend {
    wallets: Vec<Arc<PluggableWallet>>,
}

impl Default for Backend {
    fn default() -> Self {
        Backend::new()
    }
}

impl Backend {
    /// Go `NewBackend`.
    pub fn new() -> Backend {
        Backend { wallets: vec![Arc::new(PluggableWallet::new(Url { scheme: "plugin".into(), path: "account".into() }))] }
    }

    /// Replaces the wallets (Go tests assign `b.wallets` directly).
    pub fn with_wallets(wallets: Vec<Arc<PluggableWallet>>) -> Backend {
        Backend { wallets }
    }

    /// Go `SetPluginService`.
    pub fn set_plugin_service(&self, s: Arc<dyn Service>) -> Result<(), Error> {
        self.wallet().set_plugin_service(s)
    }

    /// Go `TimedUnlock`.
    pub fn timed_unlock(&self, account: &Account, password: &str, duration: Duration) -> Result<(), Error> {
        self.wallet().timed_unlock(account, password, duration)
    }

    /// Go `Lock`.
    pub fn lock(&self, account: &Account) -> Result<(), Error> {
        self.wallet().lock(account)
    }

    fn wallet(&self) -> &Arc<PluggableWallet> {
        &self.wallets[0]
    }
}

impl AccountCreator for Backend {
    /// Go `NewAccount`.
    fn new_account(&self, new_account_config: &NewAccountConfig) -> Result<Account, Error> {
        self.wallet().new_account(new_account_config)
    }

    /// Go `ImportRawKey`.
    fn import_raw_key(&self, raw_key: &str, new_account_config: &NewAccountConfig) -> Result<Account, Error> {
        self.wallet().import_raw_key(raw_key, new_account_config)
    }
}

impl AccountsBackend for Backend {
    /// Go `Wallets`: a copy of the wallet list.
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        self.wallets.iter().map(|w| w.clone() as Arc<dyn Wallet>).collect()
    }

    /// Go `Subscribe`: a no-op subscription (the pluggable backend never emits events).
    fn subscribe(&self, _sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        Arc::new(NoopSubscription)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Go `event.NewSubscription(func(quit) { <-quit; return nil })`: nothing to cancel.
struct NoopSubscription;

impl Subscription for NoopSubscription {
    fn unsubscribe(&self) {}
}

/// Go `pluggable.wallet`.
pub struct PluggableWallet {
    url: Url,
    plugin_service: Mutex<Option<Arc<dyn Service>>>,
}

impl PluggableWallet {
    pub fn new(url: Url) -> PluggableWallet {
        PluggableWallet { url, plugin_service: Mutex::new(None) }
    }

    pub fn with_service(url: Url, s: Arc<dyn Service>) -> PluggableWallet {
        PluggableWallet { url, plugin_service: Mutex::new(Some(s)) }
    }

    fn set_plugin_service(&self, s: Arc<dyn Service>) -> Result<(), Error> {
        *self.plugin_service.lock().unwrap() = Some(s);
        Ok(())
    }

    /// Go dereferences the nil interface (a panic) when no plugin service is set.
    fn svc(&self) -> Arc<dyn Service> {
        self.plugin_service.lock().unwrap().clone().expect("pluggable wallet: plugin service is not set (nil pointer dereference in Go)")
    }

    fn timed_unlock(&self, account: &Account, password: &str, duration: Duration) -> Result<(), Error> {
        self.svc().timed_unlock(account, password, duration)
    }

    fn lock(&self, account: &Account) -> Result<(), Error> {
        self.svc().lock(account)
    }

    fn new_account(&self, c: &NewAccountConfig) -> Result<Account, Error> {
        self.svc().new_account(c)
    }

    fn import_raw_key(&self, raw_key: &str, c: &NewAccountConfig) -> Result<Account, Error> {
        self.svc().import_raw_key(raw_key, c)
    }
}

/// Go `prepareTxForSign`: the hash to sign and the signer to attach the signature with.
fn prepare_tx_for_sign(tx: &Transaction, chain_id: Option<&U256>) -> (Vec<u8>, Box<dyn Signer>) {
    let s: Box<dyn Signer> = if tx.is_private() { Box::new(QuorumPrivateTxSigner) } else { latest_signer_for_chain_id(chain_id.copied()) };
    (s.hash(tx).0.to_vec(), s)
}

impl Wallet for PluggableWallet {
    fn url(&self) -> Url {
        self.url.clone()
    }

    fn status(&self) -> Result<String, Error> {
        self.svc().status()
    }

    fn open(&self, passphrase: &str) -> Result<(), Error> {
        self.svc().open(passphrase)
    }

    fn close(&self) -> Result<(), Error> {
        self.svc().close()
    }

    fn accounts(&self) -> Vec<Account> {
        match self.plugin_service.lock().unwrap().clone() {
            None => vec![],
            Some(s) => s.accounts(),
        }
    }

    fn contains(&self, account: &Account) -> bool {
        self.svc().contains(account)
    }

    fn derive(&self, _path: &DerivationPath, _pin: bool) -> Result<Account, Error> {
        Err(Error::NotSupported)
    }

    fn self_derive(&self, _bases: Vec<DerivationPath>, _chain: Option<Arc<dyn ChainStateReader>>) {}

    fn sign_data(&self, account: &Account, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.svc().sign(account, &keccak256(data).0)
    }

    fn sign_data_with_passphrase(&self, account: &Account, passphrase: &str, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.svc().unlock_and_sign(account, &keccak256(data).0, passphrase)
    }

    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.svc().sign(account, &text_hash(text))
    }

    fn sign_text_with_passphrase(&self, account: &Account, passphrase: &str, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.svc().unlock_and_sign(account, &text_hash(text), passphrase)
    }

    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let (to_sign, signer) = prepare_tx_for_sign(tx, chain_id);
        let sig = self.svc().sign(account, &to_sign)?;
        tx.with_signature(signer.as_ref(), &sig).map_err(|e| Error::Other(e.to_string()))
    }

    fn sign_tx_with_passphrase(&self, account: &Account, passphrase: &str, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let (to_sign, signer) = prepare_tx_for_sign(tx, chain_id);
        let sig = self.svc().unlock_and_sign(account, &to_sign, passphrase)?;
        tx.with_signature(signer.as_ref(), &sig).map_err(|e| Error::Other(e.to_string()))
    }
}

#[cfg(test)]
mod tests;
