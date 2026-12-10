//! Hub and wallet behaviour over a scripted transport (no Go tests exist for this package;
//! the driver protocols are checked against Go transcripts in tests/usb_transcripts.rs).

use super::*;
use crate::ethereum::ChainStateReader;
use crate::hd::{parse_derivation_path, DEFAULT_BASE_DERIVATION_PATH};
use crate::{Account, Backend, Error, Wallet, WalletEventType};
use quorum_common::{Address, Hash, U256};
use quorum_types::Transaction;
use std::collections::VecDeque;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

fn ledger_frame(payload: &[u8]) -> Vec<u8> {
    let mut data = payload.to_vec();
    data.extend_from_slice(&[0x90, 0x00]);
    let mut out = vec![];
    let mut i = 0u16;
    let mut first = true;
    while !data.is_empty() || first {
        let mut chunk = vec![0u8; 64];
        chunk[..3].copy_from_slice(&[1, 1, 5]);
        chunk[3..5].copy_from_slice(&i.to_be_bytes());
        let mut off = 5;
        if first {
            chunk[5..7].copy_from_slice(&(data.len() as u16).to_be_bytes());
            off = 7;
        }
        let n = data.len().min(64 - off);
        chunk[off..off + n].copy_from_slice(&data[..n]);
        data.drain(..n);
        out.extend(chunk);
        first = false;
        i += 1;
    }
    out
}

fn derive_reply(addr: Address) -> Vec<u8> {
    let h = hex::encode(addr.0);
    let mut p = vec![65u8];
    p.extend(vec![4u8; 65]);
    p.push(h.len() as u8);
    p.extend(h.as_bytes());
    ledger_frame(&p)
}

fn version_reply() -> Vec<u8> {
    ledger_frame(&[1, 1, 0, 4])
}

struct Dev {
    replies: Arc<Mutex<VecDeque<u8>>>,
    closed: Arc<Mutex<bool>>,
}

impl UsbDevice for Dev {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut q = self.replies.lock().unwrap();
        let mut n = 0;
        while n < buf.len() {
            match q.pop_front() {
                Some(b) => {
                    buf[n] = b;
                    n += 1;
                }
                None => break,
            }
        }
        Ok(n)
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn close(&mut self) -> io::Result<()> {
        *self.closed.lock().unwrap() = true;
        Ok(())
    }
}

#[derive(Default)]
struct MockBackend {
    infos: Mutex<Vec<DeviceInfo>>,
    replies: Arc<Mutex<VecDeque<u8>>>,
    closed: Arc<Mutex<bool>>,
    enumerations: Mutex<u32>,
    fail_enumeration: Mutex<bool>,
}

impl UsbBackend for MockBackend {
    fn supported(&self) -> bool {
        true
    }
    fn enumerate(&self, vendor_id: u16, _product_id: u16) -> Result<Vec<DeviceInfo>, String> {
        *self.enumerations.lock().unwrap() += 1;
        if *self.fail_enumeration.lock().unwrap() {
            return Err("boom".into());
        }
        Ok(self.infos.lock().unwrap().iter().filter(|i| i.vendor_id == vendor_id).cloned().collect())
    }
    fn open(&self, _: &DeviceInfo) -> io::Result<Box<dyn UsbDevice>> {
        *self.closed.lock().unwrap() = false;
        Ok(Box::new(Dev { replies: self.replies.clone(), closed: self.closed.clone() }))
    }
}

fn info(path: &str, product: u16, usage: u16) -> DeviceInfo {
    DeviceInfo { path: path.into(), vendor_id: 0x2c97, product_id: product, usage_page: usage, interface: -1 }
}

fn addr(n: u8) -> Address {
    let mut a = [0u8; 20];
    a[19] = n;
    a[0] = 0xa0;
    Address(a)
}

fn push(b: &MockBackend, bytes: Vec<u8>) {
    b.replies.lock().unwrap().extend(bytes);
}

#[test]
fn hub_filters_devices_and_tracks_wallets() {
    let b = Arc::new(MockBackend::default());
    *b.infos.lock().unwrap() = vec![
        info("b-path", 0x0001, 0xffa0),  // Nano S, right usage page
        info("a-path", 0x4011, 0xffa0),  // Nano X WebUSB
        info("c-path", 0x0002, 0xffa0),  // unknown product
        info("d-path", 0x0001, 0x0001),  // wrong usage page and interface
        DeviceInfo { path: "e-path".into(), vendor_id: 0x1111, product_id: 1, usage_page: 0xffa0, interface: 0 },
    ];
    let hub = Hub::new_ledger_hub(b.clone()).unwrap();
    let ws = hub.wallets();
    // wallets keep the enumeration order of the backend
    let urls: Vec<String> = ws.iter().map(|w| w.url().to_string()).collect();
    assert_eq!(urls, vec!["ledger://b-path", "ledger://a-path"]);
    // within the throttling window the device list is not re-enumerated
    let n = *b.enumerations.lock().unwrap();
    let _ = hub.wallets();
    assert_eq!(*b.enumerations.lock().unwrap(), n);
}

#[test]
fn hub_emits_arrival_and_drop_events() {
    let b = Arc::new(MockBackend::default());
    let hub = Hub::new_ledger_hub(b.clone()).unwrap();
    assert!(hub.wallets().is_empty());
    let (tx, rx) = sync_channel(16);
    let sub = hub.subscribe(tx);
    *b.infos.lock().unwrap() = vec![info("x", 0x0001, 0xffa0)];
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(hub.wallets().len(), 1);
    let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(ev.kind, WalletEventType::Arrived);
    assert_eq!(ev.wallet.url().to_string(), "ledger://x");
    // the device goes away
    b.infos.lock().unwrap().clear();
    std::thread::sleep(Duration::from_millis(600));
    assert!(hub.wallets().is_empty());
    let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(ev.kind, WalletEventType::Dropped);
    sub.unsubscribe();
}

#[test]
fn hub_gives_up_after_repeated_enumeration_failures() {
    let b = Arc::new(MockBackend::default());
    *b.fail_enumeration.lock().unwrap() = true;
    let hub = Hub::new_ledger_hub(b.clone()).unwrap();
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(520));
        hub.refresh_wallets();
    }
    // 1 (at construction) + 2 more failures, then the hub stops asking (Go: > 2 failures)
    assert_eq!(*b.enumerations.lock().unwrap(), 3);
}

fn one_wallet(b: &Arc<MockBackend>) -> (Hub, Arc<dyn Wallet>) {
    *b.infos.lock().unwrap() = vec![info("dev", 0x0001, 0xffa0)];
    let hub = Hub::new_ledger_hub(b.clone()).unwrap();
    let w = hub.wallets().remove(0);
    (hub, w)
}

#[test]
fn wallet_open_derive_close() {
    let b = Arc::new(MockBackend::default());
    let (hub, w) = one_wallet(&b);
    assert_eq!(w.status().unwrap(), "Closed");
    let (tx, rx) = sync_channel(16);
    let _sub = hub.subscribe(tx);

    push(&b, derive_reply(addr(1)));
    push(&b, version_reply());
    w.open("").unwrap();
    assert_eq!(w.status().unwrap(), "Ethereum app v1.0.4 online");
    assert!(matches!(w.open(""), Err(Error::WalletAlreadyOpen)));
    let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(ev.kind, WalletEventType::Opened);

    // derive without pinning does not track the account
    let path = parse_derivation_path("m/44'/60'/0'/0/3").unwrap();
    push(&b, derive_reply(addr(2)));
    let acc = w.derive(&path, false).unwrap();
    assert_eq!(acc.address, addr(2));
    assert_eq!(acc.url.to_string(), "ledger://dev/m/44'/60'/0'/0/3");
    assert!(!w.contains(&acc));
    assert!(w.accounts().is_empty());
    // pinning does, and is idempotent
    push(&b, derive_reply(addr(2)));
    w.derive(&path, true).unwrap();
    push(&b, derive_reply(addr(2)));
    w.derive(&path, true).unwrap();
    assert!(w.contains(&acc));
    assert_eq!(w.accounts(), vec![acc.clone()]);

    // signing: private transactions are rejected, unknown accounts too
    let mut tx = Transaction::new_transaction(0, addr(9), U256::ZERO, 21000, U256::from(1u64), vec![]);
    let e = w.sign_tx(&acc, &tx, None).unwrap_err();
    // the scripted device has no reply left: the exchange fails with Go's io.EOF text
    assert_eq!(e.to_string(), "EOF");
    let stranger = Account { address: addr(7), url: Default::default() };
    assert!(matches!(w.sign_tx(&stranger, &tx, None), Err(Error::UnknownAccount)));
    tx.set_private();
    assert_eq!(w.sign_tx(&acc, &tx, None).unwrap_err().to_string(), "Signing Quorum Private transactions with a USB wallet not yet supported");
    // text/data signing by hash is not supported by the hardware wallets
    assert!(matches!(w.sign_text(&acc, b"x"), Err(Error::NotSupported)));
    assert!(matches!(w.sign_data(&acc, "text/plain", b"x"), Err(Error::NotSupported)));

    w.close().unwrap();
    assert!(*b.closed.lock().unwrap());
    assert_eq!(w.status().unwrap(), "Closed");
    assert!(w.accounts().is_empty());
    assert!(!w.contains(&acc));
    let plain = Transaction::new_transaction(0, addr(9), U256::ZERO, 21000, U256::from(1u64), vec![]);
    assert!(matches!(w.sign_tx(&acc, &plain, None), Err(Error::WalletClosed)));
    assert!(matches!(w.derive(&path, false), Err(Error::WalletClosed)));
    // a closed wallet can be reopened
    push(&b, derive_reply(addr(1)));
    push(&b, version_reply());
    w.open("").unwrap();
    w.close().unwrap();
}

struct Chain {
    funded: Vec<Address>,
}

impl ChainStateReader for Chain {
    fn balance_at(&self, a: Address, _: Option<&U256>) -> Result<U256, String> {
        Ok(if self.funded.contains(&a) { U256::from(5u64) } else { U256::ZERO })
    }
    fn storage_at(&self, _: Address, _: Hash, _: Option<&U256>) -> Result<Vec<u8>, String> {
        Ok(vec![])
    }
    fn code_at(&self, _: Address, _: Option<&U256>) -> Result<Vec<u8>, String> {
        Ok(vec![])
    }
    fn nonce_at(&self, _: Address, _: Option<&U256>) -> Result<u64, String> {
        Ok(0)
    }
}

#[test]
fn wallet_self_derive_discovers_funded_accounts() {
    let b = Arc::new(MockBackend::default());
    let (_hub, w) = one_wallet(&b);
    push(&b, derive_reply(addr(1)));
    push(&b, version_reply());
    w.open("").unwrap();
    w.self_derive(vec![crate::hd::DerivationPath(DEFAULT_BASE_DERIVATION_PATH.to_vec())], Some(Arc::new(Chain { funded: vec![addr(10), addr(11)] })));
    // three derivations: two funded accounts and the first empty one
    push(&b, derive_reply(addr(10)));
    push(&b, derive_reply(addr(11)));
    push(&b, derive_reply(addr(12)));
    // Accounts() triggers the derivation when the deriver is waiting
    let mut accs = vec![];
    for _ in 0..50 {
        accs = w.accounts();
        if accs.len() == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let addrs: Vec<Address> = accs.iter().map(|a| a.address).collect();
    assert_eq!(addrs, vec![addr(10), addr(11), addr(12)]);
    assert_eq!(accs[1].url.path, "dev/m/44'/60'/0'/0/1");
    assert!(w.contains(&accs[2]));
    w.close().unwrap();
}
