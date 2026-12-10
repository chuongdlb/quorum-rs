//! Port of `accounts/external`: a wallet backend that proxies signing requests to an external
//! signer (clef) over JSON-RPC (`account_list`, `account_version`, `account_signData`,
//! `account_signTransaction`).
//!
//! The wallet traits are synchronous while the RPC client is async, so every signer owns a
//! small tokio runtime and blocks on it.

use crate::error::Error;
use crate::ethereum::ChainStateReader;
use crate::event::Subscription;
use crate::hd::DerivationPath;
use crate::url::Url;
use crate::{Account, Backend, Wallet, WalletEvent, MIMETYPE_CLIQUE, MIMETYPE_TEXT_PLAIN};
use quorum_common::{hexutil, Address, MixedcaseAddress, U256};
use quorum_types::{Transaction, ACCESS_LIST_TX_TYPE, LEGACY_TX_TYPE};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use tokio::runtime::Runtime;

/// Go `ExternalBackend`.
pub struct ExternalBackend {
    signers: Vec<Arc<ExternalSigner>>,
}

impl ExternalBackend {
    /// Go `NewExternalBackend`.
    pub fn new(endpoint: &str) -> Result<ExternalBackend, Error> {
        let signer = ExternalSigner::new(endpoint)?;
        Ok(ExternalBackend { signers: vec![Arc::new(signer)] })
    }
}

struct NoopSubscription;

impl Subscription for NoopSubscription {
    fn unsubscribe(&self) {}
}

impl Backend for ExternalBackend {
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        self.signers.iter().map(|s| s.clone() as Arc<dyn Wallet>).collect()
    }

    fn subscribe(&self, _sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        Arc::new(NoopSubscription)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Go `ExternalSigner`: provides an API to interact with an external signer (clef). It proxies
/// requests to the external signer.
pub struct ExternalSigner {
    runtime: Runtime,
    client: quorum_rpc::Client,
    endpoint: String,
    status: String,
    cache: RwLock<Option<Vec<Account>>>,
    /// serialises the cache refresh, like Go's `Contains` which drops the read lock to call `Accounts`
    refresh: Mutex<()>,
}

fn rpc_err(e: quorum_rpc::Error) -> Error {
    Error::Other(e.to_string())
}

fn not_supported(msg: &str) -> Error {
    Error::Other(msg.to_string())
}

impl ExternalSigner {
    /// Go `NewExternalSigner`.
    pub fn new(endpoint: &str) -> Result<ExternalSigner, Error> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| Error::Other(e.to_string()))?;
        let client = runtime.block_on(quorum_rpc::dial(endpoint)).map_err(rpc_err)?;
        let mut signer = ExternalSigner { runtime, client, endpoint: endpoint.to_string(), status: String::new(), cache: RwLock::new(None), refresh: Mutex::new(()) };
        // Check if reachable
        let version = signer.ping_version()?;
        signer.status = format!("ok [version={}]", version);
        Ok(signer)
    }

    fn call<R: DeserializeOwned>(&self, method: &str, args: impl serde::Serialize) -> Result<R, Error> {
        self.runtime.block_on(self.client.call(method, args)).map_err(rpc_err)
    }

    fn own_url(&self) -> Url {
        Url { scheme: "extapi".into(), path: self.endpoint.clone() }
    }

    fn list_accounts(&self) -> Result<Vec<Address>, Error> {
        // a JSON `null` result is a nil slice
        let res: Option<Vec<Address>> = self.call("account_list", ())?;
        Ok(res.unwrap_or_default())
    }

    fn ping_version(&self) -> Result<String, Error> {
        self.call("account_version", ())
    }
}

/// `hexutil.Big` JSON of a `*big.Int`.
fn hex_big(v: &U256) -> String {
    format!("0x{:x}", v)
}

/// The JSON of `core.SendTxArgs` in Go's field order.
fn send_tx_args_json(account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap();
    let mut s = String::from("{");
    s += &format!("\"from\":{}", MixedcaseAddress::new(account.address).marshal_json());
    s += &format!(",\"to\":{}", tx.to().map(|t| MixedcaseAddress::new(t).marshal_json()).unwrap_or_else(|| "null".into()));
    s += &format!(",\"gas\":{}", q(&hexutil::encode_u64(tx.gas())));
    s += &format!(",\"gasPrice\":{}", q(&hex_big(&tx.gas_price())));
    s += &format!(",\"value\":{}", q(&hex_big(&tx.value())));
    s += &format!(",\"nonce\":{}", q(&hexutil::encode_u64(tx.nonce())));
    s += &format!(",\"data\":{}", q(&hexutil::encode(tx.data())));
    // We should request the default chain id that we're operating with (the chain we're
    // executing on); however, if the user asked for a particular chain id, use that instead.
    let mut args_chain_id = chain_id.copied();
    if tx.tx_type() != LEGACY_TX_TYPE && tx.chain_id() != U256::ZERO {
        args_chain_id = Some(tx.chain_id());
    }
    if tx.tx_type() == ACCESS_LIST_TX_TYPE {
        s += &format!(",\"accessList\":{}", serde_json::to_string(&tx.access_list()).unwrap());
    }
    if let Some(c) = args_chain_id {
        s += &format!(",\"chainId\":{}", q(&hex_big(&c)));
    }
    // Quorum
    if tx.is_private() {
        s += ",\"isPrivate\":true";
    }
    s + "}"
}

#[derive(serde::Deserialize)]
struct SignTransactionResult {
    #[allow(dead_code)]
    raw: Option<String>,
    tx: Option<Transaction>,
}

impl Wallet for ExternalSigner {
    fn url(&self) -> Url {
        self.own_url()
    }

    fn status(&self) -> Result<String, Error> {
        Ok(self.status.clone())
    }

    fn open(&self, _passphrase: &str) -> Result<(), Error> {
        Err(not_supported("operation not supported on external signers"))
    }

    fn close(&self) -> Result<(), Error> {
        Err(not_supported("operation not supported on external signers"))
    }

    fn accounts(&self) -> Vec<Account> {
        let res = match self.list_accounts() {
            Ok(r) => r,
            Err(e) => {
                log::error!("account listing failed error={}", e);
                return vec![];
            }
        };
        let accnts: Vec<Account> = res.into_iter().map(|address| Account { address, url: self.own_url() }).collect();
        *self.cache.write().unwrap() = Some(accnts.clone());
        accnts
    }

    fn contains(&self, account: &Account) -> bool {
        let needs_fetch = self.cache.read().unwrap().is_none();
        if needs_fetch {
            // If we haven't already fetched the accounts, it's time to do so now
            let _g = self.refresh.lock().unwrap();
            self.accounts();
        }
        let cache = self.cache.read().unwrap();
        cache.iter().flatten().any(|a| a.address == account.address && (account.url == Url::default() || account.url == self.own_url()))
    }

    fn derive(&self, _path: &DerivationPath, _pin: bool) -> Result<Account, Error> {
        Err(not_supported("operation not supported on external signers"))
    }

    fn self_derive(&self, _bases: Vec<DerivationPath>, _chain: Option<Arc<dyn ChainStateReader>>) {
        log::error!("operation SelfDerive not supported on external signers");
    }

    fn sign_data(&self, account: &Account, mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        let sign_address = MixedcaseAddress::new(account.address);
        let addr = RawValue::from_string(sign_address.marshal_json()).unwrap();
        let res: String = self.call("account_signData", (mime_type, addr, hexutil::encode(data)))?;
        let mut res = hexutil::decode(&res).map_err(|e| Error::Other(e.to_string()))?;
        // If V is on 27/28-form, convert to 0/1 for Clique
        if mime_type == MIMETYPE_CLIQUE && (res[64] == 27 || res[64] == 28) {
            res[64] -= 27; // Transform V from 27/28 to 0/1 for Clique use
        }
        Ok(res)
    }

    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error> {
        let sign_address = MixedcaseAddress::new(account.address);
        let addr = RawValue::from_string(sign_address.marshal_json()).unwrap();
        let sig: String = self.call("account_signData", (MIMETYPE_TEXT_PLAIN, addr, hexutil::encode(text)))?;
        let mut signature = hexutil::decode(&sig).map_err(|e| Error::Other(e.to_string()))?;
        if signature[64] == 27 || signature[64] == 28 {
            // If clef is used as a backend, it may already have transformed the signature to
            // an ethereum-type signature.
            signature[64] -= 27; // Transform V from Ethereum-legacy to 0/1
        }
        Ok(signature)
    }

    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let args = RawValue::from_string(send_tx_args_json(account, tx, chain_id)).unwrap();
        let res: SignTransactionResult = self.call("account_signTransaction", (args,))?;
        // Go returns `res.Tx` which is nil when clef omits it
        res.tx.ok_or_else(|| Error::Other("clef returned no transaction".into()))
    }

    fn sign_text_with_passphrase(&self, _account: &Account, _passphrase: &str, _text: &[u8]) -> Result<Vec<u8>, Error> {
        Err(not_supported("password-operations not supported on external signers"))
    }

    fn sign_tx_with_passphrase(&self, _account: &Account, _passphrase: &str, _tx: &Transaction, _chain_id: Option<&U256>) -> Result<Transaction, Error> {
        Err(not_supported("password-operations not supported on external signers"))
    }

    fn sign_data_with_passphrase(&self, _account: &Account, _passphrase: &str, _mime_type: &str, _data: &[u8]) -> Result<Vec<u8>, Error> {
        Err(not_supported("password-operations not supported on external signers"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strings produced by Go `json.Marshal(&core.SendTxArgs{...})` (oracle program in
    /// quorum-rs-toolchain/scratch/chain/sendtx) for the same inputs.
    #[test]
    fn send_tx_args_json_matches_go_bytes() {
        let acct = Account { address: Address::from_hex("0x4d6d744b6da435b5bbdde2526dc20e9a41cb72e5"), url: Url::default() };
        let to = Address::from_hex("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4");
        let mut tx = Transaction::new_transaction(7, to, U256::from(5u64), 21000, U256::from(3u64), vec![1, 2]);
        assert_eq!(
            send_tx_args_json(&acct, &tx, Some(&U256::from(20u64))),
            r#"{"from":"0x4D6d744b6dA435B5BBDDe2526Dc20e9A41Cb72E5","to":"0x2332f90a329c2c55bA120B1449D36a144D1f9fe4","gas":"0x5208","gasPrice":"0x3","value":"0x5","nonce":"0x7","data":"0x0102","chainId":"0x14"}"#
        );
        tx.set_private();
        assert_eq!(
            send_tx_args_json(&acct, &tx, None),
            r#"{"from":"0x4D6d744b6dA435B5BBDDe2526Dc20e9A41Cb72E5","to":"0x2332f90a329c2c55bA120B1449D36a144D1f9fe4","gas":"0x5208","gasPrice":"0x3","value":"0x5","nonce":"0x7","data":"0x0102","isPrivate":true}"#
        );
    }
}
