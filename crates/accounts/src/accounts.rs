//! Port of `accounts/accounts.go` and `accounts/sort.go`.

use crate::error::Error;
use crate::ethereum::ChainStateReader;
use crate::event::Subscription;
use crate::hd::DerivationPath;
use crate::url::Url;
use quorum_common::{keccak256, Address, U256};
use quorum_types::Transaction;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// Go `Account`: an Ethereum account located at a specific location defined by the optional URL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Account {
    /// Ethereum account address derived from the key.
    pub address: Address,
    /// Optional resource locator within a backend.
    pub url: Url,
}

pub const MIMETYPE_DATA_WITH_VALIDATOR: &str = "data/validator";
pub const MIMETYPE_TYPED_DATA: &str = "data/typed";
pub const MIMETYPE_CLIQUE: &str = "application/x-clique-header";
pub const MIMETYPE_TEXT_PLAIN: &str = "text/plain";

/// Go `Wallet`: a software or hardware wallet that may contain one or more accounts.
pub trait Wallet: Send + Sync {
    /// Retrieves the canonical path under which this wallet is reachable.
    fn url(&self) -> Url;
    /// Returns a textual status to aid the user in the current state of the wallet.
    fn status(&self) -> Result<String, Error>;
    /// Initializes access to a wallet instance.
    fn open(&self, passphrase: &str) -> Result<(), Error>;
    /// Releases any resources held by an open wallet instance.
    fn close(&self) -> Result<(), Error>;
    /// Returns the list of signing accounts the wallet is currently aware of.
    fn accounts(&self) -> Vec<Account>;
    /// Returns whether an account is part of this particular wallet.
    fn contains(&self, account: &Account) -> bool;
    /// Attempts to explicitly derive a hierarchical deterministic account at the specified path.
    fn derive(&self, path: &DerivationPath, pin: bool) -> Result<Account, Error>;
    /// Sets a base account derivation path from which the wallet attempts to discover non
    /// zero accounts and automatically add them to list of tracked accounts.
    fn self_derive(&self, bases: Vec<DerivationPath>, chain: Option<Arc<dyn ChainStateReader>>);
    fn sign_data(&self, account: &Account, mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error>;
    fn sign_data_with_passphrase(&self, account: &Account, passphrase: &str, mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error>;
    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error>;
    fn sign_text_with_passphrase(&self, account: &Account, passphrase: &str, hash: &[u8]) -> Result<Vec<u8>, Error>;
    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error>;
    fn sign_tx_with_passphrase(
        &self,
        account: &Account,
        passphrase: &str,
        tx: &Transaction,
        chain_id: Option<&U256>,
    ) -> Result<Transaction, Error>;
}

/// Go `Backend`: a "wallet provider" that may contain a batch of accounts they can sign
/// transactions with and upon request, do so.
pub trait Backend: Send + Sync {
    /// Retrieves the list of wallets the backend is currently aware of.
    fn wallets(&self) -> Vec<Arc<dyn Wallet>>;
    /// Creates an async subscription to receive notifications on the addition or removal of wallets.
    fn subscribe(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription>;
    /// Concrete-type identity for `Manager::backends` (Go uses `reflect.TypeOf`).
    fn as_any(&self) -> &dyn std::any::Any;
}

/// Go `TextHash`: a hash of the text that is safe to sign (EIP-191 version 0x45).
pub fn text_hash(data: &[u8]) -> Vec<u8> {
    text_and_hash(data).0
}

/// Go `TextAndHash`: the hash and the message that was hashed.
pub fn text_and_hash(data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut msg = format!("\x19Ethereum Signed Message:\n{}", data.len()).into_bytes();
    msg.extend_from_slice(data);
    (keccak256(&msg).0.to_vec(), msg)
}

/// Go `WalletEventType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalletEventType {
    /// Emitted when a new wallet is detected either via USB or via a filesystem event in the keystore.
    Arrived,
    /// Emitted when a wallet was successfully opened.
    Opened,
    /// Emitted when a wallet was dropped.
    Dropped,
}

/// Go `WalletEvent`.
#[derive(Clone)]
pub struct WalletEvent {
    pub wallet: Arc<dyn Wallet>,
    pub kind: WalletEventType,
}

/// Go `AccountsByURL`: sorts accounts by URL.
pub fn sort_accounts_by_url(a: &mut [Account]) {
    a.sort_by(|x, y| x.url.cmp_url(&y.url).cmp(&0));
}

/// Go `WalletsByURL`: sorts wallets by URL.
pub fn sort_wallets_by_url(w: &mut [Arc<dyn Wallet>]) {
    w.sort_by(|x, y| x.url().cmp_url(&y.url()).cmp(&0));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go `TestTextHash`.
    #[test]
    fn text_hash_vector() {
        let hash = text_hash(b"Hello Joe");
        assert_eq!(hex::encode(hash), "a080337ae51c4e064c189e113edd0ba391df9206e2f49db658bb32cf2911730b");
    }
}
