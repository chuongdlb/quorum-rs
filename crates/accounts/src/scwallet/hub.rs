//! Port of `accounts/scwallet/hub.go`: the smartcard reader scanner and the persisted pairings.

use super::wallet::ScWallet;
use super::PcscContext;
use crate::event::{Feed, Subscription};
use crate::hd::DerivationPath;
use crate::{Backend, Error, Wallet, WalletEvent, WalletEventType};
use quorum_common::Address;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Go `Scheme`: the protocol scheme prefixing account and wallet URLs.
pub const SCHEME: &str = "keycard";

/// Go `refreshCycle`.
const REFRESH_CYCLE: Duration = Duration::from_secs(1);
/// Go `refreshThrottling`.
const REFRESH_THROTTLING: Duration = Duration::from_millis(500);

/// Go `smartcardPairing`: the persisted pairing of a card (`smartcards.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmartcardPairing {
    pub public_key: Vec<u8>,
    pub pairing_index: u8,
    pub pairing_key: Vec<u8>,
    pub accounts: BTreeMap<Address, DerivationPath>,
}

#[derive(Serialize, Deserialize)]
struct PairingJson {
    #[serde(rename = "publicKey", with = "b64", default)]
    public_key: Vec<u8>,
    #[serde(rename = "pairingIndex", default)]
    pairing_index: u8,
    #[serde(rename = "pairingKey", with = "b64", default)]
    pairing_key: Vec<u8>,
    #[serde(default)]
    accounts: Option<BTreeMap<String, DerivationPath>>,
}

/// Go `[]byte` JSON: standard base64 (`null` is nil).
mod b64 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&quorum_common::base64::encode_std(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let o: Option<String> = Option::deserialize(d)?;
        match o {
            None => Ok(vec![]),
            Some(s) => quorum_common::base64::decode_std(s.as_bytes()).map_err(|e| serde::de::Error::custom(format!("illegal base64 data at input byte {:?}", e))),
        }
    }
}

impl SmartcardPairing {
    fn to_json(&self) -> PairingJson {
        PairingJson {
            public_key: self.public_key.clone(),
            pairing_index: self.pairing_index,
            pairing_key: self.pairing_key.clone(),
            // addresses marshal as lower case 0x hex (Go `Address.MarshalText`)
            accounts: Some(self.accounts.iter().map(|(a, p)| (format!("0x{}", hex::encode(a.0)), p.clone())).collect()),
        }
    }

    fn from_json(j: PairingJson) -> Result<SmartcardPairing, String> {
        let mut accounts = BTreeMap::new();
        for (k, v) in j.accounts.unwrap_or_default() {
            let a = quorum_common::hexutil::decode(&k).map_err(|e| e.to_string())?;
            if a.len() != 20 {
                return Err(format!("hex string has length {}, want 40 for Address", a.len() * 2));
            }
            accounts.insert(Address::from_slice(&a), v);
        }
        Ok(SmartcardPairing { public_key: j.public_key, pairing_index: j.pairing_index, pairing_key: j.pairing_key, accounts })
    }
}

pub(crate) struct HubInner {
    pub(crate) scheme: String,
    context: Arc<dyn PcscContext>,
    datadir: PathBuf,
    pairings: Mutex<HashMap<Vec<u8>, SmartcardPairing>>,
    pub(crate) update_feed: Feed<WalletEvent>,
    state: RwLock<State>,
    subscribers: Arc<AtomicU32>,
}

struct State {
    refreshed: Option<Instant>,
    /// Mapping from reader names to wallet instances
    wallets: HashMap<String, Arc<ScWallet>>,
    updating: bool,
}

/// Go `Hub`: an accounts.Backend that can find and handle generic PCSC hardware wallets.
pub struct Hub {
    inner: Arc<HubInner>,
}

impl HubInner {
    /// Go `readPairings`.
    fn read_pairings(&self) -> Result<(), Error> {
        let mut pairings = HashMap::new();
        let file = self.datadir.join("smartcards.json");
        let data = match std::fs::read(&file) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.pairings.lock().unwrap() = pairings;
                return Ok(());
            }
            Err(e) => return Err(Error::Other(format!("open {}: {}", file.display(), crate::error::go_io_error(&e)))),
        };
        let list: Vec<PairingJson> = serde_json::from_slice(&data).map_err(|e| Error::Other(e.to_string()))?;
        for j in list {
            let p = SmartcardPairing::from_json(j).map_err(Error::Other)?;
            pairings.insert(p.public_key.clone(), p);
        }
        *self.pairings.lock().unwrap() = pairings;
        Ok(())
    }

    /// Go `writePairings`. Unlike Go (`O_RDWR|O_CREATE` without truncation, which leaves stale
    /// trailing bytes when the file shrinks) the file is truncated.
    fn write_pairings(&self) -> Result<(), Error> {
        let pairings = self.pairings.lock().unwrap();
        let mut keys: Vec<&Vec<u8>> = pairings.keys().collect();
        keys.sort();
        let list: Vec<PairingJson> = keys.into_iter().map(|k| pairings[k].to_json()).collect();
        let data = serde_json::to_vec(&list).map_err(|e| Error::Other(e.to_string()))?;
        let file = self.datadir.join("smartcards.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o755).open(&file)?;
            std::io::Write::write_all(&mut f, &data)?;
        }
        #[cfg(not(unix))]
        std::fs::write(&file, &data)?;
        Ok(())
    }

    /// Go `pairing`: returns the pairing of the given card.
    pub(crate) fn pairing(&self, public_key: &[u8]) -> Option<SmartcardPairing> {
        self.pairings.lock().unwrap().get(public_key).cloned()
    }

    /// Go `setPairing`: stores the pairing (or deletes it for `None`) and persists the file.
    pub(crate) fn set_pairing(&self, public_key: &[u8], pairing: Option<&SmartcardPairing>) -> Result<(), Error> {
        {
            let mut p = self.pairings.lock().unwrap();
            match pairing {
                None => {
                    p.remove(public_key);
                }
                Some(pr) => {
                    p.insert(public_key.to_vec(), pr.clone());
                }
            }
        }
        self.write_pairings()
    }

    /// Go `refreshWallets`: scans the smartcard readers and updates the list of wallets.
    fn refresh_wallets(self: &Arc<Self>) {
        // Don't scan the readers like crazy it the user fetches wallets in a loop
        let elapsed = self.state.read().unwrap().refreshed.map(|r| r.elapsed());
        if let Some(e) = elapsed {
            if e < REFRESH_THROTTLING {
                return;
            }
        }
        // Retrieve the current list of readers
        let readers = match self.context.list_readers() {
            Ok(r) => r,
            Err(e) => {
                if e != "scard: Cannot find a smart card reader." {
                    log::error!("Failed to enumerate smart card readers err={}", e);
                    return;
                }
                vec![]
            }
        };
        let mut st = self.state.write().unwrap();
        let mut events: Vec<WalletEvent> = vec![];
        let mut seen = std::collections::HashSet::new();

        for reader in &readers {
            seen.insert(reader.clone());
            // If we already know about this card, skip to the next reader, otherwise clean up
            if let Some(wallet) = st.wallets.get(reader).cloned() {
                if wallet.ping().is_ok() {
                    continue;
                }
                let _ = wallet.close();
                events.push(WalletEvent { wallet: wallet as Arc<dyn Wallet>, kind: WalletEventType::Dropped });
                st.wallets.remove(reader);
            }
            // New card detected, try to connect to it
            let card = match self.context.connect(reader) {
                Ok(c) => c,
                Err(e) => {
                    log::debug!("Failed to open smart card reader={} err={}", reader, e);
                    continue;
                }
            };
            let wallet = ScWallet::new(self.clone(), card);
            if let Err(e) = wallet.connect() {
                log::debug!("Failed to connect to smart card reader={} err={}", reader, e);
                wallet.disconnect_card();
                continue;
            }
            // Card connected, start tracking in amongs the wallets
            st.wallets.insert(reader.clone(), wallet.clone());
            events.push(WalletEvent { wallet: wallet as Arc<dyn Wallet>, kind: WalletEventType::Arrived });
        }
        // Remove any wallets we no longer see
        let gone: Vec<String> = st.wallets.keys().filter(|r| !seen.contains(*r)).cloned().collect();
        for reader in gone {
            let wallet = st.wallets.remove(&reader).unwrap();
            let _ = wallet.close();
            events.push(WalletEvent { wallet: wallet as Arc<dyn Wallet>, kind: WalletEventType::Dropped });
        }
        st.refreshed = Some(Instant::now());
        drop(st);

        for ev in events {
            self.update_feed.send(ev);
        }
    }

    fn updater(self: Arc<Self>) {
        loop {
            std::thread::sleep(REFRESH_CYCLE);
            self.refresh_wallets();
            let mut st = self.state.write().unwrap();
            if self.subscribers.load(Ordering::SeqCst) == 0 {
                st.updating = false;
                return;
            }
        }
    }
}

impl Hub {
    /// The tracked wallets as concrete [`ScWallet`]s: the Rust spelling of Go callers
    /// type-asserting `accounts.Wallet` to `*scwallet.Wallet` for `Initialize`/`Unpair`.
    pub fn smartcard_wallets(&self) -> Vec<Arc<ScWallet>> {
        let st = self.inner.state.read().unwrap();
        let mut v: Vec<Arc<ScWallet>> = st.wallets.values().cloned().collect();
        v.sort_by_key(|w| w.url().to_string());
        v
    }

    #[cfg(test)]
    pub(crate) fn pairings_for_test(&self) -> Vec<SmartcardPairing> {
        self.inner.pairings.lock().unwrap().values().cloned().collect()
    }

    #[cfg(test)]
    pub(crate) fn rewrite_pairings_for_test(&self) -> Result<(), Error> {
        self.inner.write_pairings()
    }

    /// Go `NewHub`: creates a new hardware wallet manager for smartcards (the PC/SC context
    /// is established by the caller).
    pub fn new(context: Arc<dyn PcscContext>, scheme: &str, datadir: impl Into<PathBuf>) -> Result<Hub, Error> {
        let inner = Arc::new(HubInner {
            scheme: scheme.to_string(),
            context,
            datadir: datadir.into(),
            pairings: Mutex::new(HashMap::new()),
            update_feed: Feed::new(),
            state: RwLock::new(State { refreshed: None, wallets: HashMap::new(), updating: false }),
            subscribers: Arc::new(AtomicU32::new(0)),
        });
        inner.read_pairings()?;
        inner.refresh_wallets();
        Ok(Hub { inner })
    }
}

struct HubSubscription {
    inner: Arc<dyn Subscription>,
    live: AtomicBool,
    count: Arc<AtomicU32>,
}

impl Subscription for HubSubscription {
    fn unsubscribe(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            self.count.fetch_sub(1, Ordering::SeqCst);
            self.inner.unsubscribe();
        }
    }
}

impl Backend for Hub {
    /// Go `Wallets`: implements accounts.Backend, returning all the currently tracked smartcard wallets.
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        self.inner.refresh_wallets();
        let st = self.inner.state.read().unwrap();
        let mut cpy: Vec<Arc<dyn Wallet>> = st.wallets.values().map(|w| w.clone() as Arc<dyn Wallet>).collect();
        crate::sort_wallets_by_url(&mut cpy);
        cpy
    }

    fn subscribe(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        let mut st = self.inner.state.write().unwrap();
        let sub = self.inner.update_feed.subscribe(sink);
        self.inner.subscribers.fetch_add(1, Ordering::SeqCst);
        let sub: Arc<dyn Subscription> = Arc::new(HubSubscription { inner: sub, live: AtomicBool::new(true), count: self.inner.subscribers.clone() });
        if !st.updating {
            st.updating = true;
            let inner = self.inner.clone();
            std::thread::spawn(move || inner.updater());
        }
        sub
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
