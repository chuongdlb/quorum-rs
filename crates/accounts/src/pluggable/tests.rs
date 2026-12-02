//! Ports of `accounts/pluggable/backend_test.go` and `wallet_test.go`. gomock's recorded
//! expectations become a recording `MockService` with queued canned answers.

use super::*;
use quorum_common::{keccak256, Address};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq)]
enum Call {
    Status,
    Open(String),
    Close,
    Accounts,
    Contains(Account),
    Sign(Account, Vec<u8>),
    UnlockAndSign(Account, Vec<u8>, String),
    TimedUnlock(Account, String, Duration),
    Lock(Account),
    NewAccount(serde_json::Value),
    ImportRawKey(String, serde_json::Value),
}

#[derive(Default)]
struct MockService {
    calls: Mutex<Vec<Call>>,
    status: String,
    accounts: Vec<Account>,
    contains: bool,
    sig: Vec<u8>,
    account: Account,
}

impl MockService {
    fn rec(&self, c: Call) {
        self.calls.lock().unwrap().push(c);
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl CreatorService for MockService {
    fn new_account(&self, c: &NewAccountConfig) -> Result<Account, Error> {
        self.rec(Call::NewAccount(c.clone()));
        Ok(self.account.clone())
    }
    fn import_raw_key(&self, k: &str, c: &NewAccountConfig) -> Result<Account, Error> {
        self.rec(Call::ImportRawKey(k.into(), c.clone()));
        Ok(self.account.clone())
    }
}

impl Service for MockService {
    fn status(&self) -> Result<String, Error> {
        self.rec(Call::Status);
        Ok(self.status.clone())
    }
    fn open(&self, p: &str) -> Result<(), Error> {
        self.rec(Call::Open(p.into()));
        Ok(())
    }
    fn close(&self) -> Result<(), Error> {
        self.rec(Call::Close);
        Ok(())
    }
    fn accounts(&self) -> Vec<Account> {
        self.rec(Call::Accounts);
        self.accounts.clone()
    }
    fn contains(&self, a: &Account) -> bool {
        self.rec(Call::Contains(a.clone()));
        self.contains
    }
    fn sign(&self, a: &Account, d: &[u8]) -> Result<Vec<u8>, Error> {
        self.rec(Call::Sign(a.clone(), d.to_vec()));
        Ok(self.sig.clone())
    }
    fn unlock_and_sign(&self, a: &Account, d: &[u8], p: &str) -> Result<Vec<u8>, Error> {
        self.rec(Call::UnlockAndSign(a.clone(), d.to_vec(), p.into()));
        Ok(self.sig.clone())
    }
    fn timed_unlock(&self, a: &Account, p: &str, d: Duration) -> Result<(), Error> {
        self.rec(Call::TimedUnlock(a.clone(), p.into(), d));
        Ok(())
    }
    fn lock(&self, a: &Account) -> Result<(), Error> {
        self.rec(Call::Lock(a.clone()));
        Ok(())
    }
}

fn wlt_url() -> Url {
    Url { scheme: "scheme".into(), path: "uripath".into() }
}

fn acct(addr: &str, path: &str) -> Account {
    Account { address: Address::from_hex(addr), url: Url { scheme: "scheme".into(), path: path.into() } }
}

fn acct1() -> Account {
    Account { address: Address::from_hex("0x4d6d744b6da435b5bbdde2526dc20e9a41cb72e5"), url: wlt_url() }
}

fn four() -> Vec<Account> {
    vec![acct1(), acct("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4", "path/to/file2.json"), acct("0x992d7a8fca612c963796ecbfe78b300370b9545a", "path/to/file3.json"), acct("0x39ac8f3ae3681b4422fdf808ae18ba4365e37da8", "path/to/file4.json")]
}

fn valid_wallet(m: Arc<MockService>) -> PluggableWallet {
    PluggableWallet::with_service(wlt_url(), m)
}

// ---- backend_test.go ----

#[test]
fn backend_subscribe_no_op() {
    let b = Backend::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let sub = b.subscribe(tx);
    assert!(rx.try_recv().is_err());
    sub.unsubscribe();
    sub.unsubscribe();
    assert!(rx.try_recv().is_err());
}

#[test]
fn backend_wallets_returns_copy() {
    let mk = |p: &str| Arc::new(PluggableWallet::new(Url { scheme: "http".into(), path: p.into() }));
    let b = Backend::with_wallets(vec![mk("url1"), mk("url2")]);
    let mut got = b.wallets();
    got[0] = mk("changedurl");
    assert_eq!(got[0].url().path, "changedurl");
    assert_eq!(b.wallets()[0].url().path, "url1");
}

#[test]
fn backend_timed_unlock() {
    let m = Arc::new(MockService::default());
    let b = Backend::new();
    b.set_plugin_service(m.clone()).unwrap();
    b.timed_unlock(&acct1(), "pwd", Duration::from_secs(60)).unwrap();
    assert_eq!(m.calls(), vec![Call::TimedUnlock(acct1(), "pwd".into(), Duration::from_secs(60))]);
}

#[test]
fn backend_lock() {
    let m = Arc::new(MockService::default());
    let b = Backend::new();
    b.set_plugin_service(m.clone()).unwrap();
    b.lock(&acct1()).unwrap();
    assert_eq!(m.calls(), vec![Call::Lock(acct1())]);
}

#[test]
fn backend_new_account() {
    let m = Arc::new(MockService::default());
    let b = Backend::new();
    b.set_plugin_service(m.clone()).unwrap();
    let cfg = serde_json::json!({"config": "someconfig"});
    let got = b.new_account(&cfg).unwrap();
    assert_eq!(got, Account::default());
    assert_eq!(m.calls(), vec![Call::NewAccount(cfg)]);
}

#[test]
fn backend_import_raw_key() {
    let m = Arc::new(MockService::default());
    let b = Backend::new();
    b.set_plugin_service(m.clone()).unwrap();
    let cfg = serde_json::json!({"config": "someconfig"});
    let got = b.import_raw_key("rawkey", &cfg).unwrap();
    assert_eq!(got, Account::default());
    assert_eq!(m.calls(), vec![Call::ImportRawKey("rawkey".into(), cfg)]);
}

#[test]
fn backend_default_wallet_url_and_downcast() {
    let b = Backend::new();
    assert_eq!(b.wallets()[0].url(), Url { scheme: "plugin".into(), path: "account".into() });
    // `Manager::backends` identifies the backend by concrete type (Go `BackendType`)
    assert!(b.as_any().downcast_ref::<Backend>().is_some());
    // without a plugin service the wallet lists no accounts
    assert!(b.wallets()[0].accounts().is_empty());
}

// ---- wallet_test.go ----

#[test]
fn wallet_url() {
    assert_eq!(valid_wallet(Arc::new(MockService::default())).url(), wlt_url());
}

#[test]
fn wallet_status_open_close() {
    let m = Arc::new(MockService { status: "status".into(), ..Default::default() });
    let w = valid_wallet(m.clone());
    assert_eq!(w.status().unwrap(), "status");
    w.open("pwd").unwrap();
    w.close().unwrap();
    assert_eq!(m.calls(), vec![Call::Status, Call::Open("pwd".into()), Call::Close]);
}

#[test]
fn wallet_accounts_and_contains() {
    let m = Arc::new(MockService { accounts: four(), contains: true, ..Default::default() });
    let w = valid_wallet(m.clone());
    assert_eq!(w.accounts(), four());
    assert!(w.contains(&acct1()));
    assert_eq!(m.calls(), vec![Call::Accounts, Call::Contains(acct1())]);
}

#[test]
fn wallet_derive_is_not_supported() {
    let w = valid_wallet(Arc::new(MockService::default()));
    assert!(matches!(w.derive(&DerivationPath::default(), true), Err(Error::NotSupported)));
}

#[test]
fn wallet_self_derive_does_nothing() {
    valid_wallet(Arc::new(MockService::default())).self_derive(vec![], None);
}

#[test]
fn wallet_sign_data_and_text() {
    let to_sign = b"somedata";
    let m = Arc::new(MockService { sig: b"signeddata".to_vec(), ..Default::default() });
    let w = valid_wallet(m.clone());
    assert_eq!(w.sign_data(&acct1(), "", to_sign).unwrap(), b"signeddata");
    assert_eq!(w.sign_data_with_passphrase(&acct1(), "pwd", "", to_sign).unwrap(), b"signeddata");
    assert_eq!(w.sign_text(&acct1(), to_sign).unwrap(), b"signeddata");
    assert_eq!(w.sign_text_with_passphrase(&acct1(), "pwd", to_sign).unwrap(), b"signeddata");
    let kh = keccak256(to_sign).0.to_vec();
    let th = text_hash(to_sign);
    assert_eq!(m.calls(), vec![Call::Sign(acct1(), kh.clone()), Call::UnlockAndSign(acct1(), kh, "pwd".into()), Call::Sign(acct1(), th.clone()), Call::UnlockAndSign(acct1(), th, "pwd".into())]);
}

fn check_sign_tx(with_passphrase: bool) {
    use quorum_types::{EIP155Signer, HomesteadSigner};
    let cases: Vec<(&str, bool, Option<U256>, Box<dyn Signer>)> = vec![
        ("Public EIP155 tx", false, Some(U256::from(20u64)), Box::new(EIP155Signer::new(Some(U256::from(20u64))))),
        ("Public Homestead tx", false, None, Box::new(HomesteadSigner)),
        ("Private tx", true, None, Box::new(QuorumPrivateTxSigner)),
    ];
    // the Go test mutates one transaction across the sub tests (SetPrivate is sticky)
    let mut to_sign = Transaction::new_transaction(1, Address::from_hex("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4"), U256::from(1u64), 0, U256::from(1u64), vec![]);
    for (name, is_private, chain_id, signer) in cases {
        if is_private {
            to_sign.set_private();
        }
        let hash_to_sign = signer.hash(&to_sign);
        let mut sig = [0u8; 65];
        getrandom::fill(&mut sig).unwrap();
        let m = Arc::new(MockService { sig: sig.to_vec(), ..Default::default() });
        let w = valid_wallet(m.clone());
        let got = if with_passphrase { w.sign_tx_with_passphrase(&acct1(), "pwd", &to_sign, chain_id.as_ref()) } else { w.sign_tx(&acct1(), &to_sign, chain_id.as_ref()) }.unwrap();
        let expected_call = if with_passphrase { Call::UnlockAndSign(acct1(), hash_to_sign.0.to_vec(), "pwd".into()) } else { Call::Sign(acct1(), hash_to_sign.0.to_vec()) };
        assert_eq!(m.calls(), vec![expected_call], "{name}");
        let (v, r, s) = got.raw_signature_values();
        let empty = Transaction::new_transaction(0, Address::default(), U256::ZERO, 0, U256::ZERO, vec![]);
        let (want_r, want_s, want_v) = signer.signature_values(&empty, &sig).unwrap();
        assert_eq!((v, r, s), (want_v, want_r, want_s), "{name}");
        assert_eq!(got.nonce(), to_sign.nonce());
        assert_eq!(got.gas_price(), to_sign.gas_price());
        assert_eq!(got.gas(), to_sign.gas());
        assert_eq!(got.to(), to_sign.to());
        assert_eq!(got.value(), to_sign.value());
        assert_eq!(got.data(), to_sign.data());
    }
}

#[test]
fn wallet_sign_tx() {
    check_sign_tx(false);
}

#[test]
fn wallet_sign_tx_with_passphrase() {
    check_sign_tx(true);
}
