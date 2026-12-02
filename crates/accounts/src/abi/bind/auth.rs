//! Port of `accounts/abi/bind/auth.go`: transaction signers for the bound contracts.

use super::{BindError, SignerFn, TransactOpts};
use crate::external::ExternalSigner;
use crate::keystore::{decrypt_key, KeyStore};
use crate::{Account, Wallet};
use quorum_common::{Address, U256};
use quorum_crypto::PrivateKey;
use quorum_types::{latest_signer_for_chain_id, HomesteadSigner, QuorumPrivateTxSigner, Signer, Transaction};
use std::sync::Arc;

/// Go `ErrNoChainID`.
pub const ERR_NO_CHAIN_ID: &str = "no chain id specified";
/// Go `ErrNotAuthorized`.
pub const ERR_NOT_AUTHORIZED: &str = "not authorized to sign this account";

/// Signs with `signer` (or the Quorum private signer for private transactions) using `sign_hash`.
fn sign_with(
    signer: &dyn Signer,
    tx: &Transaction,
    sign_hash: &dyn Fn(&[u8]) -> Result<Vec<u8>, BindError>,
) -> Result<Transaction, BindError> {
    let private = QuorumPrivateTxSigner;
    let signer: &dyn Signer = if tx.is_private() { &private } else { signer };
    let signature = sign_hash(&signer.hash(tx).0)?;
    tx.with_signature(signer, &signature).map_err(|e| BindError(e.to_string()))
}

fn opts_with(from: Address, signer: SignerFn) -> TransactOpts {
    TransactOpts { from, signer: Some(signer), ..Default::default() }
}

/// Go `NewTransactor` (deprecated): decrypts a keyfile and builds a homestead signer.
pub fn new_transactor(keyin: &mut dyn std::io::Read, passphrase: &str) -> Result<TransactOpts, BindError> {
    log::warn!("WARNING: NewTransactor has been deprecated in favour of NewTransactorWithChainID");
    let mut json = Vec::new();
    keyin.read_to_end(&mut json).map_err(|e| BindError(e.to_string()))?;
    let key = decrypt_key(&json, passphrase).map_err(|e| BindError(e.to_string()))?;
    Ok(new_keyed_transactor(key.private_key()))
}

/// Go `NewKeyStoreTransactor` (deprecated).
pub fn new_key_store_transactor(keystore: Arc<KeyStore>, account: Account) -> Result<TransactOpts, BindError> {
    log::warn!("WARNING: NewKeyStoreTransactor has been deprecated in favour of NewTransactorWithChainID");
    let acc = account.clone();
    Ok(opts_with(
        account.address,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != acc.address {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            sign_with(&HomesteadSigner, tx, &|h| keystore.sign_hash(&acc, h).map_err(|e| BindError(e.to_string())))
        }),
    ))
}

/// Go `NewKeyedTransactor` (deprecated).
pub fn new_keyed_transactor(key: PrivateKey) -> TransactOpts {
    log::warn!("WARNING: NewKeyedTransactor has been deprecated in favour of NewKeyedTransactorWithChainID");
    let key_addr = quorum_crypto::pubkey_to_address(&key.public_key());
    opts_with(
        key_addr,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != key_addr {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            sign_with(&HomesteadSigner, tx, &|h| quorum_crypto::sign(h, &key).map(|s| s.to_vec()).map_err(|e| BindError(e.to_string())))
        }),
    )
}

/// Go `NewTransactorWithChainID`: a transaction signer from an encrypted json key stream and
/// the associated passphrase.
pub fn new_transactor_with_chain_id(keyin: &mut dyn std::io::Read, passphrase: &str, chain_id: Option<&U256>) -> Result<TransactOpts, BindError> {
    let mut json = Vec::new();
    keyin.read_to_end(&mut json).map_err(|e| BindError(e.to_string()))?;
    let key = decrypt_key(&json, passphrase).map_err(|e| BindError(e.to_string()))?;
    new_keyed_transactor_with_chain_id(key.private_key(), chain_id)
}

/// Go `NewKeyStoreTransactorWithChainID`.
pub fn new_key_store_transactor_with_chain_id(keystore: Arc<KeyStore>, account: Account, chain_id: Option<&U256>) -> Result<TransactOpts, BindError> {
    let chain_id = chain_id.copied().ok_or_else(|| BindError(ERR_NO_CHAIN_ID.into()))?;
    let latest: Arc<dyn Signer> = Arc::from(latest_signer_for_chain_id(Some(chain_id)));
    log::info!("NewKeyStoreTransactorWithChainID latestSigner=signer");
    let acc = account.clone();
    Ok(opts_with(
        account.address,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != acc.address {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            sign_with(latest.as_ref(), tx, &|h| keystore.sign_hash(&acc, h).map_err(|e| BindError(e.to_string())))
        }),
    ))
}

/// Go `NewKeyedTransactorWithChainID`: a transaction signer from a single private key.
pub fn new_keyed_transactor_with_chain_id(key: PrivateKey, chain_id: Option<&U256>) -> Result<TransactOpts, BindError> {
    let key_addr = quorum_crypto::pubkey_to_address(&key.public_key());
    let chain_id = chain_id.copied().ok_or_else(|| BindError(ERR_NO_CHAIN_ID.into()))?;
    let latest: Arc<dyn Signer> = Arc::from(latest_signer_for_chain_id(Some(chain_id)));
    Ok(opts_with(
        key_addr,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != key_addr {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            sign_with(latest.as_ref(), tx, &|h| quorum_crypto::sign(h, &key).map(|s| s.to_vec()).map_err(|e| BindError(e.to_string())))
        }),
    ))
}

/// Go `NewClefTransactor`: a transaction signer that uses the external signer (clef). Clef
/// enforces its own chain id, so the transaction's own chain id is passed along.
pub fn new_clef_transactor(clef: Arc<ExternalSigner>, account: Account) -> TransactOpts {
    let acc = account.clone();
    opts_with(
        account.address,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != acc.address {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            log::info!("Signing with NewClefTransactor");
            clef.sign_tx(&acc, tx, Some(&tx.chain_id())).map_err(|e| BindError(e.to_string()))
        }),
    )
}

/// Go `NewWalletTransactor`: a transaction signer backed by an accounts wallet. (Go's
/// `if transaction.ChainId() == nil` is dead code: `ChainId` never returns nil.)
pub fn new_wallet_transactor(w: Arc<dyn Wallet>, account: Account, chain_id: Option<U256>) -> TransactOpts {
    let acc = account.clone();
    opts_with(
        account.address,
        Arc::new(move |address: Address, tx: &Transaction| {
            if address != acc.address {
                return Err(BindError(ERR_NOT_AUTHORIZED.into()));
            }
            w.sign_tx(&acc, tx, chain_id.as_ref()).map_err(|e| BindError(e.to_string()))
        }),
    )
}
