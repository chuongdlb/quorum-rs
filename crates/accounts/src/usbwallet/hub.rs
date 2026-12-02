//! Port of `accounts/usbwallet/hub.go`: the USB device scanner that tracks hardware wallets.

use super::ledger::LedgerDriver;
use super::trezor::TrezorDriver;
use super::wallet::{Driver, UsbWallet};
use super::{DeviceInfo, UsbBackend};
use crate::event::{Feed, Subscription};
use crate::url::Url;
use crate::{Backend, Wallet, WalletEvent, WalletEventType};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Go `LedgerScheme`: the protocol scheme prefixing account and wallet URLs.
pub const LEDGER_SCHEME: &str = "ledger";
/// Go `TrezorScheme`: the protocol scheme prefixing account and wallet URLs.
pub const TREZOR_SCHEME: &str = "trezor";

/// Go `refreshCycle`: the maximum time between wallet refreshes (if USB hotplug notifications
/// don't work).
const REFRESH_CYCLE: Duration = Duration::from_secs(1);
/// Go `refreshThrottling`: the minimum time between wallet refreshes to avoid USB trashing.
const REFRESH_THROTTLING: Duration = Duration::from_millis(500);

/// What the wallets share with their hub.
pub(crate) struct HubShared {
    pub(crate) update_feed: Feed<WalletEvent>,
    /// Go `commsLock`/`commsPend`: the number of operations blocking enumeration (the lock
    /// also serialises enumeration on Linux)
    pub(crate) comms: Mutex<u32>,
}

struct HubState {
    /// Time instance when the list of wallets was last refreshed
    refreshed: Option<Instant>,
    /// List of USB wallet devices currently tracking
    wallets: Vec<Arc<UsbWallet>>,
    /// Whether the event notification loop is running
    updating: bool,
}

type MakeDriver = fn() -> Box<dyn Driver>;

/// Go `Hub`: a accounts.Backend that can find and handle generic USB hardware wallets.
pub struct Hub {
    inner: Arc<HubInner>,
}

struct HubInner {
    /// Protocol scheme prefixing account and wallet URLs.
    scheme: &'static str,
    /// USB vendor identifier used for device discovery
    vendor_id: u16,
    /// USB product identifiers used for device discovery
    product_ids: Vec<u16>,
    /// USB usage page identifier used for macOS device discovery
    usage_id: u16,
    /// USB endpoint identifier used for non-macOS device discovery
    endpoint_id: i32,
    /// Factory method to construct a vendor specific driver
    make_driver: MakeDriver,
    backend: Arc<dyn UsbBackend>,
    shared: Arc<HubShared>,
    state: RwLock<HubState>,
    /// Number of times enumeration has failed
    enum_fails: AtomicU32,
    /// Number of live subscriptions (Go `updateScope.Count`)
    subscribers: Arc<AtomicU32>,
}

impl Hub {
    /// Go `NewLedgerHub`: creates a new hardware wallet manager for Ledger devices.
    pub fn new_ledger_hub(backend: Arc<dyn UsbBackend>) -> Result<Hub, String> {
        Hub::new(
            backend,
            LEDGER_SCHEME,
            0x2c97,
            vec![
                0x0000, /* Ledger Blue */
                0x0001, /* Ledger Nano S */
                0x0004, /* Ledger Nano X */
                0x0015, /* HID + U2F + WebUSB Ledger Blue */
                0x1015, /* HID + U2F + WebUSB Ledger Nano S */
                0x4015, /* HID + U2F + WebUSB Ledger Nano X */
                0x0011, /* HID + WebUSB Ledger Blue */
                0x1011, /* HID + WebUSB Ledger Nano S */
                0x4011, /* HID + WebUSB Ledger Nano X */
            ],
            0xffa0,
            0,
            || Box::new(LedgerDriver::new()),
        )
    }

    /// Go `NewTrezorHubWithHID`: creates a new hardware wallet manager for Trezor devices.
    pub fn new_trezor_hub_with_hid(backend: Arc<dyn UsbBackend>) -> Result<Hub, String> {
        Hub::new(backend, TREZOR_SCHEME, 0x534c, vec![0x0001 /* Trezor HID */], 0xff00, 0, || Box::new(TrezorDriver::new()))
    }

    /// Go `NewTrezorHubWithWebUSB`: creates a new hardware wallet manager for Trezor devices
    /// with firmware version > 1.8.0.
    pub fn new_trezor_hub_with_webusb(backend: Arc<dyn UsbBackend>) -> Result<Hub, String> {
        // 0xffff: no usage id on webusb, don't match unset (0)
        Hub::new(backend, TREZOR_SCHEME, 0x1209, vec![0x53c1 /* Trezor WebUSB */], 0xffff, 0, || Box::new(TrezorDriver::new()))
    }

    /// Go `newHub`: creates a new hardware wallet manager for generic USB devices.
    pub fn new(
        backend: Arc<dyn UsbBackend>,
        scheme: &'static str,
        vendor_id: u16,
        product_ids: Vec<u16>,
        usage_id: u16,
        endpoint_id: i32,
        make_driver: MakeDriver,
    ) -> Result<Hub, String> {
        if !backend.supported() {
            return Err("unsupported platform".into());
        }
        let inner = Arc::new(HubInner {
            scheme,
            vendor_id,
            product_ids,
            usage_id,
            endpoint_id,
            make_driver,
            backend,
            shared: Arc::new(HubShared { update_feed: Feed::new(), comms: Mutex::new(0) }),
            state: RwLock::new(HubState { refreshed: None, wallets: vec![], updating: false }),
            enum_fails: AtomicU32::new(0),
            subscribers: Arc::new(AtomicU32::new(0)),
        });
        inner.refresh_wallets();
        Ok(Hub { inner })
    }

    /// Refreshes the wallet list now (subject to the throttling Go applies).
    pub fn refresh_wallets(&self) {
        self.inner.refresh_wallets();
    }
}

impl HubInner {
    /// Go `refreshWallets`: scans the USB devices attached to the machine and updates the list
    /// of wallets based on the found devices.
    fn refresh_wallets(self: &Arc<Self>) {
        // Don't scan the USB like crazy it the user fetches wallets in a loop
        let elapsed = self.state.read().unwrap().refreshed.map(|r| r.elapsed());
        if let Some(e) = elapsed {
            if e < REFRESH_THROTTLING {
                return;
            }
        }
        // If USB enumeration continually fails, don't keep trying indefinitely
        if self.enum_fails.load(Ordering::SeqCst) > 2 {
            return;
        }
        // Retrieve the current list of USB wallet devices
        let linux = cfg!(target_os = "linux");
        let comms_guard = if linux {
            let g = self.shared.comms.lock().unwrap();
            if *g > 0 {
                // A confirmation is pending, don't refresh
                return;
            }
            Some(g)
        } else {
            None
        };
        let infos = match self.backend.enumerate(self.vendor_id, 0) {
            Ok(i) => i,
            Err(e) => {
                let failcount = self.enum_fails.fetch_add(1, Ordering::SeqCst) + 1;
                drop(comms_guard);
                log::error!("Failed to enumerate USB devices hub={} vendor={} failcount={} err={}", self.scheme, self.vendor_id, failcount, e);
                return;
            }
        };
        self.enum_fails.store(0, Ordering::SeqCst);

        let mut devices: Vec<DeviceInfo> = vec![];
        for info in infos {
            for id in &self.product_ids {
                if info.product_id == *id && (info.usage_page == self.usage_id || info.interface == self.endpoint_id) {
                    devices.push(info.clone());
                    break;
                }
            }
        }
        drop(comms_guard);

        // Transform the current list of wallets into the new one
        let mut st = self.state.write().unwrap();
        let mut wallets: Vec<Arc<UsbWallet>> = Vec::with_capacity(devices.len());
        let mut events: Vec<WalletEvent> = vec![];
        let mut old: std::collections::VecDeque<Arc<UsbWallet>> = std::mem::take(&mut st.wallets).into();

        for device in devices {
            let url = Url { scheme: self.scheme.to_string(), path: device.path.clone() };

            // Drop wallets in front of the next device or those that failed for some reason
            while let Some(first) = old.front() {
                let failure = first.status().err();
                if first.url().cmp_url(&url) >= 0 || failure.is_none() {
                    break;
                }
                events.push(WalletEvent { wallet: old.pop_front().unwrap() as Arc<dyn Wallet>, kind: WalletEventType::Dropped });
            }
            // If there are no more wallets or the device is before the next, wrap new wallet
            if old.is_empty() || old.front().unwrap().url().cmp_url(&url) > 0 {
                log::debug!("New USB wallet url={}", url);
                let wallet = UsbWallet::new(self.shared.clone(), (self.make_driver)(), url, device, self.backend.clone());
                events.push(WalletEvent { wallet: wallet.clone() as Arc<dyn Wallet>, kind: WalletEventType::Arrived });
                wallets.push(wallet);
                continue;
            }
            // If the device is the same as the first wallet, keep it
            if old.front().unwrap().url().cmp_url(&url) == 0 {
                wallets.push(old.pop_front().unwrap());
                continue;
            }
        }
        // Drop any leftover wallets and set the new batch
        for w in old {
            events.push(WalletEvent { wallet: w as Arc<dyn Wallet>, kind: WalletEventType::Dropped });
        }
        st.refreshed = Some(Instant::now());
        st.wallets = wallets;
        drop(st);

        // Fire all wallet events and return
        for ev in events {
            self.shared.update_feed.send(ev);
        }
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
    /// Go `Wallets`: implements accounts.Backend, returning all the currently tracked USB
    /// devices that appear to be hardware wallets.
    fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        // Make sure the list of wallets is up to date
        self.inner.refresh_wallets();
        let st = self.inner.state.read().unwrap();
        st.wallets.iter().map(|w| w.clone() as Arc<dyn Wallet>).collect()
    }

    /// Go `Subscribe`: implements accounts.Backend, creating an async subscription to receive
    /// notifications on the addition or removal of USB wallets.
    fn subscribe(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        // We need the mutex to reliably start/stop the update loop
        let mut st = self.inner.state.write().unwrap();
        // Subscribe the caller and track the subscriber count
        let sub = self.inner.shared.update_feed.subscribe(sink);
        self.inner.subscribers.fetch_add(1, Ordering::SeqCst);
        let sub: Arc<dyn Subscription> = Arc::new(HubSubscription { inner: sub, live: AtomicBool::new(true), count: self.inner.subscribers.clone() });
        // Subscribers require an active notifier, start it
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

impl HubInner {
    /// Go `updater`: is based on the USB hotplug notifications; here a periodic refresh that
    /// runs while there are subscribers.
    fn updater(self: Arc<Self>) {
        loop {
            std::thread::sleep(REFRESH_CYCLE);
            // Run the wallet refresher
            self.refresh_wallets();
            // If all our subscribers left, stop the updater
            let mut st = self.state.write().unwrap();
            if self.subscribers.load(Ordering::SeqCst) == 0 {
                st.updating = false;
                return;
            }
        }
    }
}
