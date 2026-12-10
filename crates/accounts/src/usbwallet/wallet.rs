//! Port of `accounts/usbwallet/wallet.go`: the vendor independent hardware wallet state
//! machine (open/close, heartbeat, account self-derivation and signing).

use super::hub::HubShared;
use super::{DeviceInfo, SharedDevice, UsbBackend};
use crate::error::Error;
use crate::ethereum::ChainStateReader;
use crate::hd::DerivationPath;
use crate::url::Url;
use crate::{text_hash, Account, Wallet, WalletEvent, WalletEventType, MIMETYPE_TYPED_DATA};
use quorum_common::{keccak256, Address, U256};
use quorum_types::Transaction;
use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

/// Go `heartbeatCycle`: time interval to check for the status of the device.
const HEARTBEAT_CYCLE: Duration = Duration::from_secs(1);

/// Go `selfDeriveThrottling`: time interval to throttle self derivations to avoid the device
/// being flooded with requests.
const SELF_DERIVE_THROTTLING: Duration = Duration::from_secs(1);

/// Go `driver`: the vendor specific operations a hardware wallet implements (Ledger, Trezor).
pub trait Driver: Send + Sync {
    /// Returns a textual status to aid the user in the current state of the wallet. It also
    /// returns an error indicating any failure the wallet might have encountered.
    fn status(&self) -> (String, Option<Error>);
    /// Initializes access to a wallet instance.
    fn open(&self, device: SharedDevice, passphrase: &str) -> Result<(), Error>;
    /// Releases any resources held by an open wallet instance.
    fn close(&self) -> Result<(), Error>;
    /// Performs a sanity check against the hardware wallet to see if it is still online.
    fn heartbeat(&self) -> Result<(), Error>;
    /// Sends a derivation request to the USB device and returns the Ethereum address located on that path.
    fn derive(&self, path: &DerivationPath) -> Result<Address, Error>;
    /// Sends the transaction to the USB device and waits for the user to confirm or deny the transaction.
    fn sign_tx(&self, path: &DerivationPath, tx: &Transaction, chain_id: Option<&U256>) -> Result<(Address, Transaction), Error>;
    fn sign_typed_message(&self, path: &DerivationPath, message_hash: &[u8], domain_hash: &[u8]) -> Result<Vec<u8>, Error>;
}

enum DeriveMsg {
    /// a self derivation request; the sender is signalled when it finished
    Req(SyncSender<()>),
    Quit(Sender<Result<(), Error>>),
}

#[derive(Default)]
struct State {
    /// USB device advertising itself as a hardware wallet
    device: Option<SharedDevice>,
    /// List of derive accounts pinned on the hardware wallet
    accounts: Vec<Account>,
    /// Known derivation paths for signing operations (`None` is Go's nil map: wallet not open)
    paths: Option<HashMap<Address, DerivationPath>>,
    derive_next_paths: Vec<DerivationPath>,
    derive_next_addrs: Vec<Address>,
    derive_chain: Option<Arc<dyn ChainStateReader>>,
    derive_req: Option<SyncSender<DeriveMsg>>,
    health_quit: Option<SyncSender<Sender<Result<(), Error>>>>,
}

/// Go `usbwallet.wallet`: the common logic of the hardware wallets.
pub struct UsbWallet {
    hub: Arc<HubShared>,
    driver: Box<dyn Driver>,
    url: Url,
    info: DeviceInfo,
    backend: Arc<dyn UsbBackend>,
    /// Protects read and write access to the wallet struct fields
    state: RwLock<State>,
    /// Mutex for the USB comms without keeping the state locked
    comms: Mutex<()>,
    me: Weak<UsbWallet>,
}

impl UsbWallet {
    pub(crate) fn new(hub: Arc<HubShared>, driver: Box<dyn Driver>, url: Url, info: DeviceInfo, backend: Arc<dyn UsbBackend>) -> Arc<UsbWallet> {
        Arc::new_cyclic(|me| UsbWallet { hub, driver, url, info, backend, state: RwLock::new(State::default()), comms: Mutex::new(()), me: me.clone() })
    }

    fn arc(&self) -> Arc<UsbWallet> {
        self.me.upgrade().expect("wallet is alive while its methods run")
    }

    /// Go `heartbeat`: performs sanity checks on the hardware wallet to see if it is still
    /// online, tearing the wallet down when it is not.
    fn heartbeat_loop(self: Arc<Self>, quit: std::sync::mpsc::Receiver<Sender<Result<(), Error>>>) {
        log::debug!("USB wallet health-check started");
        loop {
            match quit.recv_timeout(HEARTBEAT_CYCLE) {
                Ok(errc) => {
                    let _ = errc.send(Ok(()));
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Execute a tiny data exchange to see responsiveness
            let err = {
                let st = self.state.read().unwrap();
                if st.device.is_none() {
                    continue;
                }
                let _c = self.comms.lock().unwrap(); // Don't lock state while resolving version
                self.driver.heartbeat().err()
            };
            if err.is_some() {
                let mut st = self.state.write().unwrap(); // Lock state to tear the wallet down
                let _ = self.close_locked(&mut st);
            }
        }
        log::debug!("USB wallet health-check stopped");
    }

    /// Go `close`: the internal wallet closer; the state lock must be held.
    fn close_locked(&self, st: &mut State) -> Result<(), Error> {
        // Allow duplicate closes, especially for health-check failures
        let device = match st.device.take() {
            None => return Ok(()),
            Some(d) => d,
        };
        // Close the device, clear everything, then return
        let _ = device.lock().unwrap().close();
        st.accounts = vec![];
        st.paths = None;
        self.driver.close()
    }

    /// Go `selfDerive`: an account derivation loop that upon request attempts to find new
    /// non-zero accounts.
    fn self_derive_loop(self: Arc<Self>, rx: std::sync::mpsc::Receiver<DeriveMsg>) {
        log::debug!("USB wallet self-derivation started");
        let mut err: Option<Error> = None;
        'outer: loop {
            // Wait until either derivation or termination is requested
            let reqc = match rx.recv() {
                Ok(DeriveMsg::Quit(errc)) => {
                    let _ = errc.send(Ok(()));
                    break;
                }
                Ok(DeriveMsg::Req(r)) => r,
                Err(_) => break,
            };
            // Derivation needs a chain and device access, skip if either unavailable
            let st = self.state.read().unwrap();
            if st.device.is_none() || st.derive_chain.is_none() {
                drop(st);
                let _ = reqc.send(());
                continue;
            }
            let comms = match self.comms.try_lock() {
                Ok(g) => g,
                Err(_) => {
                    drop(st);
                    let _ = reqc.send(());
                    continue;
                }
            };
            // Device lock obtained, derive the next batch of accounts
            let mut accs: Vec<Account> = vec![];
            let mut paths: Vec<DerivationPath> = vec![];
            let mut next_paths = st.derive_next_paths.clone();
            let mut next_addrs = st.derive_next_addrs.clone();
            let chain = st.derive_chain.clone().unwrap();

            for i in 0..next_addrs.len() {
                let mut empty = false;
                while !empty {
                    // Retrieve the next derived Ethereum account
                    if next_addrs[i] == Address::default() {
                        match self.driver.derive(&next_paths[i]) {
                            Ok(a) => {
                                next_addrs[i] = a;
                                err = None;
                            }
                            Err(e) => {
                                log::warn!("USB wallet account derivation failed err={}", e);
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    // Check the account's status against the current chain state
                    let balance = match chain.balance_at(next_addrs[i], None) {
                        Ok(b) => {
                            err = None;
                            b
                        }
                        Err(e) => {
                            log::warn!("USB wallet balance retrieval failed err={}", e);
                            err = Some(Error::other(e));
                            break;
                        }
                    };
                    let nonce = match chain.nonce_at(next_addrs[i], None) {
                        Ok(n) => {
                            err = None;
                            n
                        }
                        Err(e) => {
                            log::warn!("USB wallet nonce retrieval failed err={}", e);
                            err = Some(Error::other(e));
                            break;
                        }
                    };
                    // We've just self-derived a new account, start tracking it locally
                    // unless the account was empty.
                    let path = next_paths[i].clone();
                    if balance.is_zero() && nonce == 0 {
                        empty = true;
                        // If it indeed was empty, make a log output for it anyway. In the case
                        // of legacy-ledger, the first account on the legacy-path will
                        // be shown to the user, even if we don't actively track it
                        if i < next_addrs.len() - 1 {
                            log::info!("Skipping trakcking first account on legacy path, use personal.deriveAccount(<url>,<path>, false) to track path={} address={:?}", path, next_addrs[i]);
                            break;
                        }
                    }
                    paths.push(path.clone());
                    let account = Account { address: next_addrs[i], url: Url { scheme: self.url.scheme.clone(), path: format!("{}/{}", self.url.path, path) } };
                    accs.push(account);

                    // Display a log message to the user for new (or previously empty accounts)
                    let known = st.paths.as_ref().map_or(false, |p| p.contains_key(&next_addrs[i]));
                    if !known || (!empty && next_addrs[i] == st.derive_next_addrs[i]) {
                        log::info!("USB wallet discovered new account address={:?} path={} balance={} nonce={}", next_addrs[i], path, balance, nonce);
                    }
                    // Fetch the next potential account
                    if !empty {
                        next_addrs[i] = Address::default();
                        let n = next_paths[i].0.len();
                        next_paths[i].0[n - 1] += 1;
                    }
                }
            }
            // Self derivation complete, release device lock
            drop(comms);
            drop(st);

            // Insert any accounts successfully derived
            {
                let mut st = self.state.write().unwrap();
                if let Some(known) = st.paths.as_mut() {
                    let mut added = vec![];
                    for (a, p) in accs.iter().zip(paths.iter()) {
                        if !known.contains_key(&a.address) {
                            added.push(a.clone());
                            known.insert(a.address, p.clone());
                        }
                    }
                    st.accounts.extend(added);
                }
                st.derive_next_addrs = next_addrs;
                st.derive_next_paths = next_paths;
            }
            // Notify the user of termination and loop after a bit of time (to avoid trashing)
            let _ = reqc.send(());
            if err.is_none() {
                let deadline = Instant::now() + SELF_DERIVE_THROTTLING;
                loop {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(DeriveMsg::Quit(errc)) => {
                            let _ = errc.send(Ok(()));
                            break 'outer;
                        }
                        // Go's try-send finds nobody listening while throttling; answer at once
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
        if let Some(e) = err {
            log::debug!("USB wallet self-derivation failed err={}", e);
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
        log::debug!("USB wallet self-derivation stopped");
    }

    fn account_for(&self, path: &DerivationPath, address: Address) -> Account {
        Account { address, url: Url { scheme: self.url.scheme.clone(), path: format!("{}/{}", self.url.path, path) } }
    }

    /// Runs `f` with the pending-comms counter bumped (the hub does not enumerate meanwhile).
    fn with_comms_pending<T>(&self, f: impl FnOnce() -> T) -> T {
        *self.hub.comms.lock().unwrap() += 1;
        let r = f();
        *self.hub.comms.lock().unwrap() -= 1;
        r
    }

    fn sign_hash(&self, _account: &Account, _hash: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::NotSupported)
    }
}

impl Wallet for UsbWallet {
    /// Go `URL`: implements accounts.Wallet, returning the URL of the USB hardware device.
    fn url(&self) -> Url {
        self.url.clone()
    }

    /// Go `Status`: implements accounts.Wallet, returning a custom status message from the
    /// underlying vendor-specific hardware wallet implementation.
    fn status(&self) -> Result<String, Error> {
        let st = self.state.read().unwrap(); // No device communication, state lock is enough
        let (status, failure) = self.driver.status();
        let r = if st.device.is_none() { "Closed".to_string() } else { status };
        match failure {
            Some(f) => Err(f),
            None => Ok(r),
        }
    }

    /// Go `Open`: implements accounts.Wallet, attempting to open a USB connection to the
    /// hardware wallet.
    fn open(&self, passphrase: &str) -> Result<(), Error> {
        let mut st = self.state.write().unwrap(); // State lock is enough since there's no connection yet at this point
        // If the device was already opened once, refuse to try again
        if st.paths.is_some() {
            return Err(Error::WalletAlreadyOpen);
        }
        // Make sure the actual device connection is done only once
        if st.device.is_none() {
            let device = self.backend.open(&self.info).map_err(|e| Error::other(super::io_error_text(&e)))?;
            st.device = Some(Arc::new(Mutex::new(device)));
        }
        // Delegate device initialization to the underlying driver
        self.driver.open(st.device.clone().unwrap(), passphrase)?;
        // Connection successful, start life-cycle management
        st.paths = Some(HashMap::new());

        let (derive_tx, derive_rx) = sync_channel::<DeriveMsg>(0);
        let (health_tx, health_rx) = sync_channel::<Sender<Result<(), Error>>>(0);
        st.derive_req = Some(derive_tx);
        st.health_quit = Some(health_tx);

        let w = self.arc();
        std::thread::spawn({
            let w = w.clone();
            move || w.heartbeat_loop(health_rx)
        });
        std::thread::spawn({
            let w = w.clone();
            move || w.self_derive_loop(derive_rx)
        });

        // Notify anyone listening for wallet events that a new device is accessible
        let hub = self.hub.clone();
        std::thread::spawn(move || {
            hub.update_feed.send(WalletEvent { wallet: w as Arc<dyn Wallet>, kind: WalletEventType::Opened });
        });
        Ok(())
    }

    /// Go `Close`: implements accounts.Wallet, closing the USB connection to the device.
    fn close(&self) -> Result<(), Error> {
        // Terminate the health checks
        let (health, derive) = {
            let st = self.state.read().unwrap();
            (st.health_quit.clone(), st.derive_req.clone())
        };
        let mut herr = None;
        if let Some(h) = health {
            let (errc_tx, errc_rx) = std::sync::mpsc::channel();
            if h.send(errc_tx).is_ok() {
                herr = errc_rx.recv().ok().and_then(|r| r.err()); // Save for later, we *must* close the USB
            }
        }
        // Terminate the self-derivations
        let mut derr = None;
        if let Some(d) = derive {
            let (errc_tx, errc_rx) = std::sync::mpsc::channel();
            if d.send(DeriveMsg::Quit(errc_tx)).is_ok() {
                derr = errc_rx.recv().ok().and_then(|r| r.err());
            }
        }
        // Terminate the device connection
        let mut st = self.state.write().unwrap();
        st.health_quit = None;
        st.derive_req = None;

        self.close_locked(&mut st)?;
        if let Some(e) = herr {
            return Err(e);
        }
        match derr {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Go `Accounts`: implements accounts.Wallet, returning the list of accounts pinned to
    /// the USB hardware wallet. If self-derivation was enabled, the account list is
    /// periodically expanded based on current chain state.
    fn accounts(&self) -> Vec<Account> {
        // Attempt self-derivation if it's running
        let derive = self.state.read().unwrap().derive_req.clone();
        if let Some(d) = derive {
            let (reqc_tx, reqc_rx) = sync_channel::<()>(1);
            // `select { case deriveReq <- reqc: ...; default: }`: only when the deriver is waiting
            if d.try_send(DeriveMsg::Req(reqc_tx)).is_ok() {
                let _ = reqc_rx.recv();
            }
        }
        // Return whatever account list we ended up with
        self.state.read().unwrap().accounts.clone()
    }

    fn contains(&self, account: &Account) -> bool {
        let st = self.state.read().unwrap();
        st.paths.as_ref().map_or(false, |p| p.contains_key(&account.address))
    }

    /// Go `Derive`: implements accounts.Wallet, deriving a new account at the specific
    /// derivation path. If pin is set to true, the account will be added to the list of
    /// tracked accounts.
    fn derive(&self, path: &DerivationPath, pin: bool) -> Result<Account, Error> {
        let address = {
            let st = self.state.read().unwrap(); // Avoid device disappearing during derivation
            if st.device.is_none() {
                return Err(Error::WalletClosed);
            }
            let _c = self.comms.lock().unwrap(); // Avoid concurrent hardware access
            self.driver.derive(path)?
        };
        let account = self.account_for(path, address);
        if !pin {
            return Ok(account);
        }
        // Pinning needs to modify the state
        let mut st = self.state.write().unwrap();
        if let Some(known) = st.paths.as_mut() {
            if !known.contains_key(&address) {
                known.insert(address, path.clone());
                st.accounts.push(account.clone());
            }
        } else {
            // Go would write into a nil map (panic) when the wallet closed in between
        }
        Ok(account)
    }

    /// Go `SelfDerive`: sets a base account derivation path from which the wallet attempts to
    /// discover non zero accounts and automatically add them to list of tracked accounts.
    fn self_derive(&self, bases: Vec<DerivationPath>, chain: Option<Arc<dyn ChainStateReader>>) {
        let mut st = self.state.write().unwrap();
        st.derive_next_paths = bases;
        st.derive_next_addrs = vec![Address::default(); st.derive_next_paths.len()];
        st.derive_chain = chain;
    }

    /// Go `SignData`: signs hash(data) with the given account. Only EIP-712 typed data
    /// (`data/typed` with a 66 byte `\x19\x01 || domain || message` payload) is supported.
    fn sign_data(&self, account: &Account, mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        // Unless we are doing 712 signing, simply dispatch to signHash
        if !(mime_type == MIMETYPE_TYPED_DATA && data.len() == 66 && data[0] == 0x19 && data[1] == 0x01) {
            return self.sign_hash(account, &keccak256(data).0);
        }
        // dispatch to 712 signing if the mimetype is TypedData and the format matches
        let st = self.state.read().unwrap(); // Comms have own mutex, this is for the state fields
        // If the wallet is closed, abort
        if st.device.is_none() {
            return Err(Error::WalletClosed);
        }
        // Make sure the requested account is contained within
        let path = st.paths.as_ref().and_then(|p| p.get(&account.address)).cloned().ok_or(Error::UnknownAccount)?;
        // All infos gathered and metadata checks out, request signing
        let _c = self.comms.lock().unwrap();
        // Ensure the device isn't screwed with while user confirmation is pending
        self.with_comms_pending(|| self.driver.sign_typed_message(&path, &data[2..34], &data[34..66]))
    }

    fn sign_data_with_passphrase(&self, account: &Account, _passphrase: &str, mime_type: &str, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_data(account, mime_type, data)
    }

    fn sign_text(&self, account: &Account, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &text_hash(text))
    }

    /// Go `SignTx`: implements accounts.Wallet. It sends the transaction over to the Ledger
    /// wallet to request a confirmation from the user. It returns either the signed
    /// transaction or a failure if the user denied the transaction.
    ///
    /// Note, if the version of the Ethereum application running on the Ledger wallet is too
    /// old to sign EIP-155 transactions, but such is requested nonetheless, an error will be
    /// returned opposed to silently signing in Homestead mode.
    fn sign_tx(&self, account: &Account, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        let st = self.state.read().unwrap(); // Comms have own mutex, this is for the state fields

        // Quorum
        if tx.is_private() {
            return Err(Error::other("Signing Quorum Private transactions with a USB wallet not yet supported"));
        }
        // If the wallet is closed, abort
        if st.device.is_none() {
            return Err(Error::WalletClosed);
        }
        // Make sure the requested account is contained within
        let path = st.paths.as_ref().and_then(|p| p.get(&account.address)).cloned().ok_or(Error::UnknownAccount)?;
        // All infos gathered and metadata checks out, request signing
        let _c = self.comms.lock().unwrap();
        // Ensure the device isn't screwed with while user confirmation is pending
        let (sender, signed) = self.with_comms_pending(|| self.driver.sign_tx(&path, tx, chain_id))?;
        // Make sure we get the same sender we expected
        if sender != account.address {
            return Err(Error::other(format!("signer mismatch: expected {}, got {}", account.address.hex(), sender.hex())));
        }
        Ok(signed)
    }

    fn sign_text_with_passphrase(&self, account: &Account, _passphrase: &str, text: &[u8]) -> Result<Vec<u8>, Error> {
        self.sign_hash(account, &text_hash(text))
    }

    fn sign_tx_with_passphrase(&self, account: &Account, _passphrase: &str, tx: &Transaction, chain_id: Option<&U256>) -> Result<Transaction, Error> {
        self.sign_tx(account, tx, chain_id)
    }
}

#[allow(dead_code)]
fn _unused(_: TryRecvError) {}
