//! Port of `accounts/keystore/wallet.go`.

use super::KeyStore;
use crate::ethereum::ChainStateReader;
use crate::{text_hash, Account, DerivationPath, Error, Url, Wallet};
use quorum_common::{keccak256, U256};
use quorum_types::Transaction;
use std::sync::{Arc, Weak};

/// Go `keystoreWallet`: a single key wallet that implements [`Wallet`] on top of the key store.
pub struct KeystoreWallet {
    /// Single account contained in this wallet
    pub(crate) account: Account,
    /// Keystore where the account originates from
    pub(crate) keystore: Weak<KeyStore>,
}

impl KeystoreWallet {
    fn ks(&self) -> Result<Arc<KeyStore>, Error> {
        self.keystore.upgrade().ok_or_else(|| Error::other("keystore closed"))
    }

    fn sign_hash(&self, account: &Account, hash: &[u8]) -> Result<Vec<u8>, Error> {
        // Make sure the requested account is contained within
        if !self.contains(account) {
            return Err(Error::UnknownAccount);
        }
        // Account seems valid, request the keystore to sign
        self.ks()?.sign_hash(account, hash)
    }
}

impl Wallet for KeystoreWallet {
    fn url(&self) -> Url {
        self.account.url.clone()
    }

    fn status(&self) -> Result<String, Error> {
        let ks = self.ks()?;
        if ks.is_unlocked(&self.account.address) {
            return Ok("Unlocked".into());
        }
        Ok("Locked".into())
    }

    fn open(&self, _passphrase: &str) -> Result<(), Error> {
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }

    fn accounts(&self) -> Vec<Account> {
        vec![self.account.clone()]
    }

    fn contains(&self, account: &Account) -> bool {
        account.address == self.account.address && (account.url == Url::default() || account.url == self.account.url)
    }

    fn derive(&self, _path: &DerivationPath, _pin: bool) -> Result<Account, Error> {
        Err(Error::NotSupported)
    }

    fn self_derive(&self, _bases: Vec<DerivationPath>, _chain: Option<Arc<dyn ChainStateReader>>) {}

    fn sign_data(&self, account: &Account, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &keccak256(data).0)
    }

    fn sign_data_with_passphrase(&self, account: &Account, passphrase: &str, _mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        // Make sure the requested account is contained within
        if !self.contains(account) {
            return Err(Error::UnknownAccount);
        }
        self.ks()?.sign_hash_with_passphrase(account, passphrase, &keccak256(data).0)
    }

    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &text_hash(text))
    }

    fn sign_text_with_passphrase(&self, account: &Account, passphrase: &str, text: &[u8]) -> Result<Vec<u8>, Error> {
        if !self.contains(account) {
            return Err(Error::UnknownAccount);
        }
        self.ks()?.sign_hash_with_passphrase(account, passphrase, &text_hash(text))
    }

    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        if !self.contains(account) {
            return Err(Error::UnknownAccount);
        }
        self.ks()?.sign_tx(account, tx, chain_id)
    }

    fn sign_tx_with_passphrase(&self, account: &Account, passphrase: &str, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        if !self.contains(account) {
            return Err(Error::UnknownAccount);
        }
        self.ks()?.sign_tx_with_passphrase(account, passphrase, tx, chain_id)
    }
}
