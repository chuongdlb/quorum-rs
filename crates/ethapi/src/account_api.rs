//! `PublicAccountAPI` (`eth_accounts`) and `PrivateAccountAPI` (the `personal` namespace) of
//! `internal/ethapi/api.go`.

use crate::addrlock::AddrLocker;
use crate::args::*;
use crate::backend::{ApiError, Backend};
use crate::eth_api::err;
use crate::tx_api::*;
use quorum_accounts::manager::Manager;
use quorum_accounts::{Account, Backend as AccountsBackend};
use quorum_common::{Address, Bytes, Hash};
use quorum_rpc::{CallContext, Service};
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;

/// `PublicAccountAPI` provides an API to access accounts managed by this node. It offers only
/// methods that can retrieve accounts.
#[derive(Clone)]
pub struct PublicAccountApi {
    am: Arc<Manager>,
}

impl PublicAccountApi {
    pub fn new(am: Arc<Manager>) -> PublicAccountApi {
        PublicAccountApi { am }
    }

    /// `Accounts` returns the collection of accounts this node manages
    pub fn accounts(&self) -> Result<Vec<Address>, ApiError> {
        Ok(self.am.accounts())
    }

    pub fn service(self) -> Service {
        Service::named("*ethapi.PublicAccountAPI").method("accounts", move || self.accounts())
    }
}

/// `rawWallet` is a JSON representation of an accounts.Wallet interface, with its data
/// contents extracted into plain fields.
#[derive(Serialize)]
pub struct RawWallet {
    pub url: String,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub failure: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<Account>,
}

/// `PrivateAccountAPI` provides an API to access accounts managed by this node. It offers
/// methods to create, (un)lock en list accounts. Some methods accept passwords and are
/// therefore considered private by default.
#[derive(Clone)]
pub struct PrivateAccountApi {
    am: Arc<Manager>,
    nonce_lock: Arc<AddrLocker>,
    b: Arc<dyn Backend>,
    /// the transaction API used for the shared signing helpers
    tx: PublicTransactionPoolApi,
    /// `PrivateAccountProxyAPI.proxyClient`: the QLight server node
    proxy: Option<Arc<dyn crate::tx_api::ProxyClient>>,
}

fn keystore(am: &Manager) -> Result<Arc<dyn AccountsBackend>, ApiError> {
    am.backends_of::<quorum_accounts::keystore::KeyStore>().into_iter().next().ok_or_else(|| err("local keystore not used"))
}

impl PrivateAccountApi {
    pub fn new(b: Arc<dyn Backend>, nonce_lock: Arc<AddrLocker>) -> PrivateAccountApi {
        let tx = PublicTransactionPoolApi::new(b.clone(), nonce_lock.clone());
        PrivateAccountApi { am: b.account_manager(), nonce_lock, b, tx, proxy: None }
    }

    /// `NewPrivateAccountProxyAPI`: with a proxy client the signing and sending calls are forwarded.
    pub fn new_proxy(b: Arc<dyn Backend>, nonce_lock: Arc<AddrLocker>, proxy: Option<Arc<dyn crate::tx_api::ProxyClient>>) -> PrivateAccountApi {
        let mut a = PrivateAccountApi::new(b, nonce_lock);
        a.proxy = proxy;
        a
    }

    /// `ListAccounts` will return a list of addresses for accounts this node manages.
    pub fn list_accounts(&self) -> Result<Vec<Address>, ApiError> {
        Ok(self.am.accounts())
    }

    /// `ListWallets` will return a list of wallets this node manages.
    pub fn list_wallets(&self) -> Result<Vec<RawWallet>, ApiError> {
        let mut wallets = Vec::new(); // return [] instead of nil if empty
        for wallet in self.am.wallets() {
            let (status, failure) = match wallet.status() {
                Ok(s) => (s, String::new()),
                Err(e) => (String::new(), e.to_string()),
            };
            wallets.push(RawWallet { url: wallet.url().to_string(), status, failure, accounts: wallet.accounts() });
        }
        Ok(wallets)
    }

    /// `OpenWallet` initiates a hardware wallet opening procedure.
    pub fn open_wallet(&self, url: String, passphrase: Option<String>) -> Result<(), ApiError> {
        let wallet = self.am.wallet(&url).map_err(|e| err(e.to_string()))?;
        wallet.open(&passphrase.unwrap_or_default()).map_err(|e| err(e.to_string()))
    }

    /// `InitializeWallet` initializes a new wallet at the provided URL, by generating and returning
    /// a new private key (a BIP-39 mnemonic) and seeding the smartcard wallet with it.
    pub fn initialize_wallet(&self, url: String) -> Result<String, ApiError> {
        let wallet = self.am.wallet(&url).map_err(|e| err(e.to_string()))?;
        if wallet.url().scheme == quorum_accounts::scwallet::SCHEME {
            // Go draws 256 bits of entropy, turns them into a BIP-39 mnemonic and seeds the card
            return Err(err("smartcard initialization needs BIP-39 mnemonic generation, which this node does not have"));
        }
        Err(err("specified wallet does not support initialization"))
    }

    /// `Unpair` deletes a pairing between wallet and geth.
    pub fn unpair(&self, url: String, pin: String) -> Result<(), ApiError> {
        let wallet = self.am.wallet(&url).map_err(|e| err(e.to_string()))?;
        let _ = pin;
        if wallet.url().scheme == quorum_accounts::scwallet::SCHEME {
            // the `Wallet` trait has no `unpair`; the smartcard wallet's own method is not reachable here
            return Err(err("unpairing a smartcard wallet is not available through the account manager of this node"));
        }
        Err(err("specified wallet does not support pairing"))
    }

    /// `DeriveAccount` requests a HD wallet to derive a new account, optionally pinning it for
    /// later reuse.
    pub fn derive_account(&self, url: String, path: String, pin: Option<bool>) -> Result<Account, ApiError> {
        let wallet = self.am.wallet(&url).map_err(|e| err(e.to_string()))?;
        let deriv_path = quorum_accounts::hd::parse_derivation_path(&path).map_err(|e| err(e.to_string()))?;
        wallet.derive(&deriv_path, pin.unwrap_or(false)).map_err(|e| err(e.to_string()))
    }

    /// `NewAccount` will create a new account and returns the address for the new account.
    pub fn new_account(&self, password: String) -> Result<Address, ApiError> {
        let ks = keystore(&self.am)?;
        let ks = ks.as_any().downcast_ref::<quorum_accounts::keystore::KeyStore>().expect("keystore");
        let acc = ks.new_account(&password).map_err(|e| err(e.to_string()))?;
        log::info!("Your new key was generated address={}", acc.address);
        log::warn!("Please backup your key file! path={}", acc.url.path);
        log::warn!("Please remember your password!");
        Ok(acc.address)
    }

    /// `ImportRawKey` stores the given hex encoded ECDSA key into the key directory,
    /// encrypting it with the passphrase.
    pub fn import_raw_key(&self, privkey: String, password: String) -> Result<Address, ApiError> {
        let key = quorum_crypto::hex_to_ecdsa(&privkey).map_err(|e| err(e.to_string()))?;
        let ks = keystore(&self.am)?;
        let ks = ks.as_any().downcast_ref::<quorum_accounts::keystore::KeyStore>().expect("keystore");
        ks.import_ecdsa(&key, &password).map(|a| a.address).map_err(|e| err(e.to_string()))
    }

    /// `UnlockAccount` will unlock the account associated with the given address with the
    /// given password for duration seconds. If duration is nil it will use a default of 300
    /// seconds. It returns an indication if the account was unlocked.
    pub fn unlock_account(&self, addr: Address, password: String, duration: Option<u64>) -> Result<bool, ApiError> {
        // When the API is exposed by external RPC(http, ws etc), unless the user explicitly
        // specifies to allow the insecure account unlocking, otherwise it is disabled.
        if self.b.ext_rpc_enabled() && !self.b.account_manager().config().insecure_unlock_allowed {
            return Err(err("account unlock with HTTP access is forbidden"));
        }
        const MAX: u64 = (i64::MAX as u64) / 1_000_000_000;
        let d = match duration {
            None => Duration::from_secs(300),
            Some(d) if d > MAX => return Err(err("unlock duration too large")),
            Some(d) => Duration::from_secs(d),
        };
        let r = self.unlock(addr, &password, d);
        if let Err(e) = &r {
            log::warn!("Failed account unlock attempt address={} err={}", addr, e);
        }
        r.map(|_| true)
    }

    fn unlock(&self, addr: Address, password: &str, d: Duration) -> Result<(), ApiError> {
        let acct = Account { address: addr, url: Default::default() };
        let backend = self.am.backend(&acct).map_err(|e| err(e.to_string()))?;
        if let Some(b) = backend.as_any().downcast_ref::<quorum_accounts::pluggable::Backend>() {
            return b.timed_unlock(&acct, password, d).map_err(|e| err(e.to_string()));
        }
        if let Some(b) = backend.as_any().downcast_ref::<quorum_accounts::keystore::KeyStore>() {
            return b.timed_unlock(&acct, password, d).map_err(|e| err(e.to_string()));
        }
        Err(err("unlock only supported for keystore or plugin wallets"))
    }

    /// `LockAccount` will lock the account associated with the given address when it's
    /// unlocked.
    pub fn lock_account(&self, addr: Address) -> Result<bool, ApiError> {
        let r = (|| {
            let acct = Account { address: addr, url: Default::default() };
            let backend = self.am.backend(&acct).map_err(|e| err(e.to_string()))?;
            if let Some(b) = backend.as_any().downcast_ref::<quorum_accounts::pluggable::Backend>() {
                return b.lock(&acct).map_err(|e| err(e.to_string()));
            }
            if let Some(b) = backend.as_any().downcast_ref::<quorum_accounts::keystore::KeyStore>() {
                return b.lock(&addr).map_err(|e| err(e.to_string()));
            }
            Err(err("lock only supported for keystore or plugin wallets"))
        })();
        if let Err(e) = &r {
            log::warn!("Failed account lock attempt address={} err={}", addr, e);
        }
        Ok(r.is_ok())
    }

    /// `signTransaction` sets defaults and signs the given transaction. NOTE: the caller needs
    /// to ensure that the nonceLock is held, if applicable, and release it after the
    /// transaction has been submitted to the tx pool.
    fn sign_transaction_with_passphrase(&self, ctx: &CallContext, args: &mut SendTxArgs, passwd: &str) -> Result<quorum_types::Transaction, ApiError> {
        // Look up the wallet containing the requested signer
        let account = Account { address: args.from, url: Default::default() };
        let wallet = self.am.find(&account).map_err(|e| err(e.to_string()))?;
        // Set some sanity defaults and terminate on failure
        set_defaults(ctx, &*self.b, args)?;
        // Assemble the transaction and sign with the wallet
        let mut tx = to_transaction(args);

        if args.is_private() {
            tx.set_private();
        }
        let config = self.b.chain_config();
        let chain_id = if config.is_eip155(&self.b.current_block().number()) && !tx.is_private() { config.chain_id } else { None };

        wallet.sign_tx_with_passphrase(&account, passwd, &tx, chain_id.as_ref()).map_err(|e| err(e.to_string()))
    }

    /// `SendTransaction` will create a transaction from the given arguments and tries to sign
    /// it with the key associated with args.From. If the given password isn't able to decrypt
    /// the key it fails.
    pub fn send_transaction(&self, ctx: &CallContext, mut args: SendTxArgs, passwd: String) -> Result<Hash, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("personal_sendTransaction", vec![serde_json::to_value(&args).expect("args"), serde_json::Value::String(passwd)])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        let locked = args.nonce.is_none();
        if locked {
            self.nonce_lock.lock_addr(&args.from);
        }
        let r = self.send_transaction_locked(ctx, &mut args, &passwd);
        if locked {
            self.nonce_lock.unlock_addr(&args.from);
        }
        r
    }

    fn send_transaction_locked(&self, ctx: &CallContext, args: &mut SendTxArgs, passwd: &str) -> Result<Hash, ApiError> {
        // Set some sanity defaults and terminate on failure
        set_defaults(ctx, &*self.b, args)?;

        let (_, replace_data_with_hash, data) = check_and_handle_private_transaction(ctx, &*self.b, &to_transaction(args), &mut args.private, args.from, TransactionType::NormalTransaction)?;
        if replace_data_with_hash {
            args.data = Some(Bytes(data.as_ref().to_vec()));
        }

        let mut signed = match self.sign_transaction_with_passphrase(ctx, args, passwd) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("Failed transaction send attempt from={} to={:?} err={}", args.from, args.to, e);
                return Err(e);
            }
        };

        if signed.is_private() && self.b.is_privacy_marker_transaction_creation_enabled() {
            let account = Account { address: args.from, url: Default::default() };
            let wallet = self.am.find(&account).map_err(|e| err(e.to_string()))?;

            let pmt = match create_privacy_marker_transaction(&*self.b, &signed, &args.private) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("Failed to create privacy marker transaction for private transaction from={} to={:?} err={}", args.from, args.to, e);
                    return Err(e);
                }
            };

            // PMT is public so will have different chainID used in signing compared to the
            // internal tx
            let config = self.b.chain_config();
            let pmt_chain_id = if config.is_eip155(&self.b.current_block().number()) { config.chain_id } else { None };

            signed = match wallet.sign_tx_with_passphrase(&account, passwd, &pmt, pmt_chain_id.as_ref()) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("Failed to sign privacy marker transaction for private transaction from={} to={:?} err={}", args.from, args.to, e);
                    return Err(err(e.to_string()));
                }
            };
        }

        submit_transaction(ctx, &*self.b, &Arc::new(signed), &args.private.private_from, false)
    }

    /// `SignTransaction` will create a transaction from the given arguments and tries to sign
    /// it with the key associated with args.From.
    pub fn sign_transaction(&self, ctx: &CallContext, mut args: SendTxArgs, passwd: String) -> Result<SignTransactionResult, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            return crate::tx_api::sign_result_of(p.call("personal_signTransaction", vec![serde_json::to_value(&args).expect("args"), serde_json::Value::String(passwd)])?);
        }
        if args.gas.is_none() {
            return Err(err("gas not specified"));
        }
        if args.gas_price.is_none() {
            return Err(err("gasPrice not specified"));
        }
        if args.nonce.is_none() {
            return Err(err("nonce not specified"));
        }
        // before actually signing the transaction, ensure the transaction fee is reasonable.
        check_tx_fee(&big_to_u256(args.gas_price.as_ref().unwrap()), args.gas.unwrap().0, self.b.rpc_tx_fee_cap())?;
        let signed = match self.sign_transaction_with_passphrase(ctx, &mut args, &passwd) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("Failed transaction sign attempt from={} to={:?} err={}", args.from, args.to, e);
                return Err(e);
            }
        };
        let data = signed.marshal_binary();
        Ok(SignTransactionResult { raw: Bytes(data), tx: signed })
    }

    /// `Sign` calculates an Ethereum ECDSA signature for:
    /// keccack256("\x19Ethereum Signed Message:\n" + len(message) + message)
    ///
    /// The key used to calculate the signature is decrypted with the given password.
    pub fn sign(&self, _ctx: &CallContext, data: Bytes, addr: Address, passwd: String) -> Result<Bytes, ApiError> {
        if let Some(p) = &self.proxy {
            log::info!("QLight - proxy enabled");
            let v = p.call("personal_sign", vec![serde_json::to_value(&data).expect("bytes"), serde_json::to_value(addr).expect("addr"), serde_json::Value::String(passwd)])?;
            return serde_json::from_value(v).map_err(|e| err(e.to_string()));
        }
        // Look up the wallet containing the requested signer
        let account = Account { address: addr, url: Default::default() };
        let wallet = self.b.account_manager().find(&account).map_err(|e| err(e.to_string()))?;
        // Assemble sign the data with the wallet
        let mut signature = match wallet.sign_text_with_passphrase(&account, &passwd, &data.0) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("Failed data sign attempt address={} err={}", addr, e);
                return Err(err(e.to_string()));
            }
        };
        signature[64] += 27; // Transform V from 0/1 to 27/28 according to the yellow paper
        Ok(Bytes(signature))
    }

    /// `EcRecover` returns the address for the account that was used to create the signature.
    pub fn ec_recover(&self, data: Bytes, sig: Bytes) -> Result<Address, ApiError> {
        let mut sig = sig.0;
        if sig.len() != 65 {
            return Err(err("signature must be 65 bytes long"));
        }
        if sig[64] != 27 && sig[64] != 28 {
            return Err(err("invalid Ethereum signature (V is not 27 or 28)"));
        }
        sig[64] -= 27; // Transform yellow paper V from 27/28 to 0/1

        let rpk = quorum_crypto::sig_to_pub(&quorum_accounts::text_hash(&data.0), &sig).map_err(|e| err(e.to_string()))?;
        Ok(quorum_crypto::pubkey_to_address(&rpk))
    }

    pub fn service(self) -> Service {
        let mut s = Service::named("*ethapi.PrivateAccountAPI");
        macro_rules! reg {
            ($name:expr, $a:ident, $f:expr) => {{
                let $a = self.clone();
                s = s.method_ctx($name, $f);
            }};
        }
        reg!("listAccounts", a, move |_c: CallContext| a.list_accounts());
        reg!("listWallets", a, move |_c: CallContext| a.list_wallets());
        reg!("openWallet", a, move |_c: CallContext, u: String, p: Option<String>| a.open_wallet(u, p));
        reg!("initializeWallet", a, move |_c: CallContext, u: String| a.initialize_wallet(u));
        reg!("unpair", a, move |_c: CallContext, u: String, p: String| a.unpair(u, p));
        reg!("deriveAccount", a, move |_c: CallContext, u: String, p: String, pin: Option<bool>| a.derive_account(u, p, pin));
        reg!("newAccount", a, move |_c: CallContext, p: String| a.new_account(p));
        reg!("importRawKey", a, move |_c: CallContext, k: String, p: String| a.import_raw_key(k, p));
        reg!("unlockAccount", a, move |_c: CallContext, ad: Address, p: String, d: Option<u64>| a.unlock_account(ad, p, d));
        reg!("lockAccount", a, move |_c: CallContext, ad: Address| a.lock_account(ad));
        reg!("sendTransaction", a, move |c: CallContext, args: SendTxArgs, p: String| a.send_transaction(&c, args, p));
        reg!("signTransaction", a, move |c: CallContext, args: SendTxArgs, p: String| a.sign_transaction(&c, args, p));
        reg!("sign", a, move |c: CallContext, d: Bytes, ad: Address, p: String| a.sign(&c, d, ad, p));
        reg!("ecRecover", a, move |_c: CallContext, d: Bytes, sig: Bytes| a.ec_recover(d, sig));
        reg!("signAndSendTransaction", a, move |c: CallContext, args: SendTxArgs, p: String| a.send_transaction(&c, args, p));
        let _ = &self.tx;
        s
    }
}
