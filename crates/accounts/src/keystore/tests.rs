//! Port of `accounts/keystore/{keystore,account_cache,passphrase,plain}_test.go`.

use super::*;
use crate::{sort_accounts_by_url, Account, Error, Url, Wallet, WalletEventType};
use quorum_common::Address;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

const VERY_LIGHT_SCRYPT_N: i32 = 2;
const VERY_LIGHT_SCRYPT_P: i32 = 1;

fn testdata() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/keystore")
}

fn tmp_dir(tag: &str) -> String {
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).unwrap();
    let d = std::env::temp_dir().join(format!("eth-keystore-{}-{}-{}", tag, std::process::id(), u64::from_le_bytes(r)));
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

fn tmp_keystore(encrypted: bool) -> (String, Arc<KeyStore>) {
    let d = tmp_dir("test");
    let ks = if encrypted { KeyStore::new(&d, VERY_LIGHT_SCRYPT_N, VERY_LIGHT_SCRYPT_P) } else { KeyStore::new_plaintext(&d) };
    (d, ks)
}

fn addr(s: &str) -> Address {
    Address::from_hex_lossy(s)
}

fn cache_test_dir() -> String {
    abs_path(testdata().join("keystore").to_str().unwrap())
}

fn cache_test_accounts() -> Vec<Account> {
    let dir = cache_test_dir();
    vec![
        Account {
            address: addr("7ef5a6135f1fd6a02593eedc869c6d41d934aef8"),
            url: Url::new(KEYSTORE_SCHEME, &format!("{dir}/UTC--2016-03-22T12-57-55.920751759Z--7ef5a6135f1fd6a02593eedc869c6d41d934aef8")),
        },
        Account { address: addr("f466859ead1932d743d622cb74fc058882e8648a"), url: Url::new(KEYSTORE_SCHEME, &format!("{dir}/aaa")) },
        Account { address: addr("289d485d9771714cce91d3393d764e1311907acc"), url: Url::new(KEYSTORE_SCHEME, &format!("{dir}/zzz")) },
    ]
}

fn read_json_map(file: &str) -> serde_json::Map<String, serde_json::Value> {
    match serde_json::from_slice::<serde_json::Value>(&std::fs::read(file).unwrap()).unwrap() {
        serde_json::Value::Object(o) => o,
        _ => panic!("not an object"),
    }
}

// ---------------- passphrase_test.go ----------------

/// Go `TestKeyEncryptDecrypt`.
#[test]
fn key_encrypt_decrypt() {
    let mut keyjson = std::fs::read(testdata().join("very-light-scrypt.json")).unwrap();
    let mut password = String::new();
    let address = addr("45dea0fb0bba44f4fcf290bba71fd57d7117cbb8");
    for i in 0..3 {
        assert!(decrypt_key(&keyjson, &format!("{password}bad")).is_err(), "test {i}: json key decrypted with bad password");
        let key = decrypt_key(&keyjson, &password).unwrap_or_else(|e| panic!("test {i}: json key failed to decrypt: {e}"));
        assert_eq!(key.address, address, "test {i}: key address mismatch");
        password.push_str("new data appended");
        keyjson = encrypt_key(&key, &password, VERY_LIGHT_SCRYPT_N, VERY_LIGHT_SCRYPT_P).unwrap_or_else(|e| panic!("test {i}: failed to recrypt key {e}"));
    }
}

// ---------------- plain_test.go ----------------

fn tmp_key_store_iface(encrypted: bool) -> (String, Box<dyn KeyStoreBackend>) {
    let d = tmp_dir("iface");
    let ks: Box<dyn KeyStoreBackend> = if encrypted {
        Box::new(KeyStorePassphrase { keys_dir_path: d.clone(), scrypt_n: VERY_LIGHT_SCRYPT_N, scrypt_p: VERY_LIGHT_SCRYPT_P, skip_key_file_verification: true })
    } else {
        Box::new(KeyStorePlain { keys_dir_path: d.clone() })
    };
    (d, ks)
}

#[test]
fn key_store_plain() {
    let (dir, ks) = tmp_key_store_iface(false);
    let (k1, account) = store_new_key(ks.as_ref(), "").unwrap();
    let k2 = ks.get_key(&k1.address, &account.url.path, "").unwrap();
    assert_eq!(k1.address, k2.address);
    assert_eq!(k1.private_bytes(), k2.private_bytes());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn key_store_passphrase() {
    let (dir, ks) = tmp_key_store_iface(true);
    let (k1, account) = store_new_key(ks.as_ref(), "foo").unwrap();
    let k2 = ks.get_key(&k1.address, &account.url.path, "foo").unwrap();
    assert_eq!(k1.address, k2.address);
    assert_eq!(k1.private_bytes(), k2.private_bytes());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn key_store_passphrase_decryption_fail() {
    let (dir, ks) = tmp_key_store_iface(true);
    let (k1, account) = store_new_key(ks.as_ref(), "foo").unwrap();
    assert_eq!(ks.get_key(&k1.address, &account.url.path, "bar").err(), Some(Error::Decrypt));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_pre_sale_key_file() {
    let (dir, ks) = tmp_key_store_iface(true);
    // file content of a presale key file generated with: python pyethsaletool.py genwallet
    // with password "foo"
    let file_content = r#"{"encseed": "26d87f5f2bf9835f9a47eefae571bc09f9107bb13d54ff12a4ec095d01f83897494cf34f7bed2ed34126ecba9db7b62de56c9d7cd136520a0427bfb11b8954ba7ac39b90d4650d3448e31185affcd74226a68f1e94b1108e6e0a4a91cdd83eba", "ethaddr": "d4584b5f6229b7be90727b0fc8c6b91bb427821f", "email": "gustav.simonsson@gmail.com", "btcaddr": "1EVknXyFC68kKNLkh6YnKzW41svSRoaAcx"}"#;
    let (account, _) = import_pre_sale_key(ks.as_ref(), file_content.as_bytes(), "foo").unwrap();
    assert_eq!(account.address, addr("d4584b5f6229b7be90727b0fc8c6b91bb427821f"));
    assert!(account.url.path.starts_with(&dir), "imported account file not in keystore directory: {}", account.url);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Test and utils for the key store tests in the Ethereum JSON tests.
struct KeyStoreTest {
    json: EncryptedJson,
    password: String,
    priv_hex: String,
}

type EncryptedJson = serde_json::Map<String, serde_json::Value>;

fn load_key_store_tests(file: &std::path::Path) -> HashMap<String, KeyStoreTest> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, t)| {
            (
                k.clone(),
                KeyStoreTest {
                    json: t["json"].as_object().unwrap().clone(),
                    password: t["password"].as_str().unwrap().to_string(),
                    priv_hex: t["priv"].as_str().unwrap().to_string(),
                },
            )
        })
        .collect()
}

/// Go `testDecryptV3`/`testDecryptV1`: decrypts the Json and compares the private key bytes.
fn test_decrypt(test: &KeyStoreTest) {
    let blob = serde_json::to_vec(&test.json).unwrap();
    // Go compares the raw decrypted bytes (decryptKeyV3/V1), which are not padded to 32 bytes.
    let (bytes, _) = decrypt_key_raw(&blob, &test.password).unwrap();
    assert_eq!(test.priv_hex, hex::encode(bytes), "Decrypted bytes not equal to test");
}

fn v3() -> HashMap<String, KeyStoreTest> {
    load_key_store_tests(&testdata().join("v3_test_vector.json"))
}

fn basic() -> HashMap<String, KeyStoreTest> {
    load_key_store_tests(&testdata().join("ethereum_tests_basic_tests.json"))
}

#[test]
fn v3_pbkdf2_1() {
    test_decrypt(&v3()["wikipage_test_vector_pbkdf2"]);
}

#[test]
fn v3_pbkdf2_2() {
    test_decrypt(&basic()["test1"]);
}

#[test]
fn v3_pbkdf2_3() {
    test_decrypt(&basic()["python_generated_test_with_odd_iv"]);
}

#[test]
fn v3_pbkdf2_4() {
    test_decrypt(&basic()["evilnonce"]);
}

#[test]
fn v3_scrypt_1() {
    test_decrypt(&v3()["wikipage_test_vector_scrypt"]);
}

#[test]
fn v3_scrypt_2() {
    test_decrypt(&basic()["test2"]);
}

#[test]
fn v1_1() {
    let tests = load_key_store_tests(&testdata().join("v1_test_vector.json"));
    test_decrypt(&tests["test1"]);
}

#[test]
fn v1_2() {
    let ks = KeyStorePassphrase { keys_dir_path: "testdata/v1".into(), scrypt_n: LIGHT_SCRYPT_N, scrypt_p: LIGHT_SCRYPT_P, skip_key_file_verification: true };
    let a = addr("cb61d5a9c4896fb9658090b597ef0e7be6f7b67e");
    let file = testdata().join("v1/cb61d5a9c4896fb9658090b597ef0e7be6f7b67e/cb61d5a9c4896fb9658090b597ef0e7be6f7b67e");
    let k = ks.get_key(&a, file.to_str().unwrap(), "g").unwrap();
    assert_eq!(hex::encode(k.private_bytes()), "d1b1178d3529626a1a93e073f65028370d14c7eb0936eb42abef05db6f37ad7d");
}

#[test]
fn key_for_direct_icap() {
    let key = new_key_for_direct_icap();
    assert!(key.address.to_string().starts_with("0x00"), "Expected first address byte to be zero, have: {}", key.address);
}

#[test]
fn v3_31_byte_key() {
    test_decrypt(&v3()["31_byte_key"]);
}

#[test]
fn v3_30_byte_key() {
    test_decrypt(&v3()["30_byte_key"]);
}

// ---------------- keystore_test.go ----------------

const TEST_SIG_DATA: [u8; 32] = [0u8; 32];

#[test]
fn key_store_lifecycle() {
    let (dir, ks) = tmp_keystore(true);
    let a = ks.new_account("foo").unwrap();
    assert!(a.url.path.starts_with(&dir), "account file {} doesn't have dir prefix", a.url);
    use std::os::unix::fs::PermissionsExt;
    let stat = std::fs::metadata(&a.url.path).unwrap_or_else(|e| panic!("account file {} doesn't exist ({e})", a.url));
    assert_eq!(stat.permissions().mode() & 0o777, 0o600, "account file has wrong mode");
    assert!(ks.has_address(&a.address), "HasAccount should've returned true");
    ks.update(&a, "foo", "bar").unwrap();
    ks.delete(&a, "bar").unwrap();
    assert!(!std::path::Path::new(&a.url.path).exists(), "account file should be gone after Delete");
    assert!(!ks.has_address(&a.address), "HasAccount should've returned false after Delete");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sign() {
    let (dir, ks) = tmp_keystore(true);
    let a1 = ks.new_account("").unwrap();
    ks.unlock(&a1, "").unwrap();
    ks.sign_hash(&Account { address: a1.address, ..Default::default() }, &TEST_SIG_DATA).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sign_with_passphrase() {
    let (dir, ks) = tmp_keystore(true);
    let pass = "passwd";
    let acc = ks.new_account(pass).unwrap();
    assert!(!ks.is_unlocked(&acc.address), "expected account to be locked");
    ks.sign_hash_with_passphrase(&acc, pass, &TEST_SIG_DATA).unwrap();
    assert!(!ks.is_unlocked(&acc.address), "expected account to be locked");
    assert!(ks.sign_hash_with_passphrase(&acc, "invalid passwd", &TEST_SIG_DATA).is_err(), "expected SignHashWithPassphrase to fail with invalid password");
    std::fs::remove_dir_all(dir).unwrap();
}

fn only_address(a: &Account) -> Account {
    Account { address: a.address, ..Default::default() }
}

#[test]
fn timed_unlock() {
    let (dir, ks) = tmp_keystore(true);
    let pass = "foo";
    let a1 = ks.new_account(pass).unwrap();
    // Signing without passphrase fails because account is locked
    assert_eq!(ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).err(), Some(Error::Locked));
    // Signing with passphrase works
    ks.timed_unlock(&a1, pass, Duration::from_millis(100)).unwrap();
    // Signing without passphrase works because account is temp unlocked
    ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).expect("Signing shouldn't return an error after unlocking");
    // Signing fails again after automatic locking
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).err(), Some(Error::Locked));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn override_unlock() {
    let (dir, ks) = tmp_keystore(false);
    let pass = "foo";
    let a1 = ks.new_account(pass).unwrap();
    ks.timed_unlock(&a1, pass, Duration::from_secs(300)).unwrap();
    ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).expect("Signing shouldn't return an error after unlocking");
    // reset unlock to a shorter period, invalidates the previous unlock
    ks.timed_unlock(&a1, pass, Duration::from_millis(100)).unwrap();
    ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).expect("Signing shouldn't return an error after unlocking");
    // Signing fails again after automatic locking
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA).err(), Some(Error::Locked));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sign_race() {
    let (dir, ks) = tmp_keystore(false);
    let a1 = ks.new_account("").expect("could not create the test account");
    ks.timed_unlock(&a1, "", Duration::from_millis(15)).expect("could not unlock the test account");
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        match ks.sign_hash(&only_address(&a1), &TEST_SIG_DATA) {
            Err(Error::Locked) => {
                std::fs::remove_dir_all(dir).unwrap();
                return;
            }
            Err(e) => panic!("Sign error: {e}"),
            Ok(_) => {}
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("Account did not lock within the timeout");
}

/// Go `TestWalletNotifierLifecycle`.
#[test]
fn wallet_notifier_lifecycle() {
    let (dir, ks) = tmp_keystore(false);
    // Ensure that the notification updater is not running yet
    std::thread::sleep(Duration::from_millis(250));
    assert!(!ks.state.read().unwrap().updating, "wallet notifier running without subscribers");
    // Subscribe to the wallet feed and ensure the updater boots up
    let (tx, _rx) = sync_channel(0);
    let mut subs = Vec::new();
    for i in 0..2 {
        subs.push(ks.subscribe_wallets(tx.clone()));
        std::thread::sleep(Duration::from_millis(250));
        assert!(ks.state.read().unwrap().updating, "sub {i}: wallet notifier not running after subscription");
    }
    // Unsubscribe and ensure the updater terminates eventually
    for i in 0..subs.len() {
        subs[i].unsubscribe();
        // Ensure the notifier shuts down at and only at the last close
        for _ in 0..(WALLET_REFRESH_CYCLE.as_millis() / 250 + 2) {
            let updating = ks.state.read().unwrap().updating;
            if i < subs.len() - 1 && !updating {
                panic!("sub {i}: event notifier stopped prematurely");
            }
            if i == subs.len() - 1 && !updating {
                std::fs::remove_dir_all(dir).unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    panic!("wallet notifier didn't terminate after unsubscribe");
}

struct WalletEv {
    kind: WalletEventType,
    a: Account,
}

/// Go `TestWalletNotifications`.
#[test]
fn wallet_notifications() {
    let (dir, ks) = tmp_keystore(false);
    // Subscribe to the wallet feed and collect events.
    let (tx, rx) = sync_channel::<crate::WalletEvent>(0);
    let sub = ks.subscribe_wallets(tx);
    let collector = std::thread::spawn(move || {
        let mut events = Vec::new();
        while let Ok(ev) = rx.recv() {
            let a = ev.wallet.accounts()[0].clone();
            events.push(WalletEv { kind: ev.kind, a });
        }
        events
    });

    // Randomly add and remove accounts.
    let mut live: HashMap<Address, Account> = HashMap::new();
    let mut want_events: Vec<WalletEv> = Vec::new();
    let mut rng = 0x9e3779b97f4a7c15u64;
    let mut rand = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    for _ in 0..1024 {
        if live.is_empty() || rand() % 4 > 0 {
            // Add a new account and ensure wallet notifications arrives
            let account = ks.new_account("").expect("failed to create test account");
            live.insert(account.address, account.clone());
            want_events.push(WalletEv { kind: WalletEventType::Arrived, a: account });
        } else {
            // Delete a random account.
            let account = live.values().next().unwrap().clone();
            ks.delete(&account, "").expect("failed to delete test account");
            live.remove(&account.address);
            want_events.push(WalletEv { kind: WalletEventType::Dropped, a: account });
        }
    }
    // Shut down the event collector and check events.
    sub.unsubscribe();
    drop(ks.update_feed.subscriber_count());
    let wallets = ks.wallets();
    // the feed is dropped with the keystore; the collector ends when all senders are gone
    let ks2 = ks.clone();
    drop(ks);
    // Take the feed's sender out of the equation: unsubscribing removed it already.
    let events = {
        // closing the feed's last sender: sub.unsubscribe removed it and tx was moved into it
        collector.join().unwrap()
    };
    drop(ks2);
    check_accounts(&live, &wallets);
    check_events(&want_events, &events);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_ecdsa() {
    let (dir, ks) = tmp_keystore(true);
    let key = quorum_crypto::generate_key();
    ks.import_ecdsa(&key, "old").expect("importing failed");
    assert!(ks.import_ecdsa(&key, "old").is_err(), "importing same key twice succeeded");
    assert!(ks.import_ecdsa(&key, "new").is_err(), "importing same key twice succeeded");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_export() {
    let (dir, ks) = tmp_keystore(true);
    let acc = ks.new_account("old").unwrap();
    let json = ks.export(&acc, "old", "new").unwrap();
    let (dir2, ks2) = tmp_keystore(true);
    assert!(ks2.import(&json, "old", "old").is_err(), "importing with invalid password succeeded");
    let acc2 = ks2.import(&json, "new", "new").expect("importing failed");
    assert_eq!(acc.address, acc2.address, "imported account does not match exported account");
    assert!(ks2.import(&json, "new", "new").is_err(), "importing a key twice succeeded");
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(dir2).unwrap();
}

#[test]
fn import_race() {
    let (dir, ks) = tmp_keystore(true);
    let acc = ks.new_account("old").unwrap();
    let json = ks.export(&acc, "old", "new").unwrap();
    let (dir2, ks2) = tmp_keystore(true);
    let errs = std::sync::atomic::AtomicU32::new(0);
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                if ks2.import(&json, "new", "new").is_err() {
                    errs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
        }
    });
    assert_eq!(errs.load(std::sync::atomic::Ordering::SeqCst), 1, "Import is racy");
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(dir2).unwrap();
}

/// Go `checkAccounts`: all known live accounts are present in the wallet list.
fn check_accounts(live: &HashMap<Address, Account>, wallets: &[Arc<dyn Wallet>]) {
    assert_eq!(live.len(), wallets.len(), "wallet list doesn't match required accounts");
    let mut live_list: Vec<Account> = live.values().cloned().collect();
    sort_accounts_by_url(&mut live_list);
    for (j, w) in wallets.iter().enumerate() {
        let accs = w.accounts();
        assert_eq!(accs.len(), 1, "wallet {j}: contains invalid number of accounts");
        assert_eq!(accs[0], live_list[j], "wallet {j}: account mismatch");
    }
}

/// Go `checkEvents`: all events in `want` are present in `have`. Events may be present multiple times.
fn check_events(want: &[WalletEv], mut have: &[WalletEv]) {
    for w in want {
        let mut nmatch = 0;
        while !have.is_empty() {
            if have[0].kind != w.kind || have[0].a != w.a {
                break;
            }
            have = &have[1..];
            nmatch += 1;
        }
        assert!(nmatch > 0, "can't find event with Kind={:?} for {:x?}", w.kind, w.a.address);
    }
}

// ---------------- account_cache_test.go ----------------

fn copy_file(dst: &str, src: &str) {
    std::fs::copy(src, dst).unwrap();
}

fn wait_for_accounts(want: &[Account], ks: &KeyStore) -> Result<(), String> {
    let mut d = Duration::from_millis(200);
    let mut list = Vec::new();
    while d < Duration::from_secs(16) {
        list = ks.accounts();
        if list == want {
            // ks should have also received change notifications
            if ks.try_recv_change() {
                return Ok(());
            }
            return Err("wasn't notified of new accounts".into());
        }
        std::thread::sleep(d);
        d *= 2;
    }
    Err(format!("\ngot  {:?}\nwant {:?}", list, want))
}

#[test]
fn watch_new_file() {
    let (dir, ks) = tmp_keystore(false);
    // Ensure the watcher is started before adding any files.
    ks.accounts();
    std::thread::sleep(Duration::from_millis(1000));

    // Move in the files.
    let mut want = Vec::new();
    for a in cache_test_accounts() {
        let base = std::path::Path::new(&a.url.path).file_name().unwrap().to_string_lossy().into_owned();
        let w = Account { address: a.address, url: Url::new(KEYSTORE_SCHEME, &format!("{dir}/{base}")) };
        copy_file(&w.url.path, &a.url.path);
        want.push(w);
    }
    // ks should see the accounts.
    let mut d = Duration::from_millis(200);
    while d < Duration::from_secs(5) {
        let list = ks.accounts();
        if list == want {
            assert!(ks.try_recv_change(), "wasn't notified of new accounts");
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        std::thread::sleep(d);
        d *= 2;
    }
    panic!("got {:?}, want {:?}", ks.accounts(), want);
}

#[test]
fn watch_no_dir() {
    // Create ks but not the directory that it watches.
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).unwrap();
    let dir = std::env::temp_dir().join(format!("eth-keystore-watch-test-{}-{}", std::process::id(), u64::from_le_bytes(r))).to_string_lossy().into_owned();
    let ks = KeyStore::new(&dir, LIGHT_SCRYPT_N, LIGHT_SCRYPT_P);
    let list = ks.accounts();
    assert!(list.is_empty(), "initial account list not empty: {list:?}");
    std::thread::sleep(Duration::from_millis(100));

    // Create the directory and copy a key file into it.
    std::fs::create_dir_all(&dir).unwrap();
    let file = format!("{dir}/aaa");
    copy_file(&file, &cache_test_accounts()[0].url.path);

    // ks should see the account.
    let mut want = vec![cache_test_accounts()[0].clone()];
    want[0].url = Url::new(KEYSTORE_SCHEME, &file);
    let mut d = Duration::from_millis(200);
    while d < Duration::from_secs(8) {
        let list = ks.accounts();
        if list == want {
            assert!(ks.try_recv_change(), "wasn't notified of new accounts");
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        std::thread::sleep(d);
        d *= 2;
    }
    panic!("\ngot  {:?}\nwant {:?}", ks.accounts(), want);
}

#[test]
fn cache_initial_reload() {
    let (cache, _) = AccountCache::new(&cache_test_dir());
    let accounts = cache.accounts();
    assert_eq!(accounts, cache_test_accounts());
}

#[test]
fn cache_add_delete_order() {
    let (cache, _) = AccountCache::new("testdata/no-such-dir");
    cache.set_watcher_running_for_test(true); // prevent unexpected reloads
    let mk = |a: &str, p: &str| Account { address: addr(a), url: Url::new(KEYSTORE_SCHEME, p) };
    let accs = vec![
        mk("095e7baea6a6c7c4c2dfeb977efac326af552d87", "-309830980"),
        mk("2cac1adea150210703ba75ed097ddfe24e14f213", "ggg"),
        mk("8bda78331c916a08481428e4b07c96d3e916d165", "zzzzzz-the-very-last-one.keyXXX"),
        mk("d49ff4eeb0b2686ed89c0fc0f2b6ea533ddbbd5e", "SOMETHING.key"),
        mk("7ef5a6135f1fd6a02593eedc869c6d41d934aef8", "UTC--2016-03-22T12-57-55.920751759Z--7ef5a6135f1fd6a02593eedc869c6d41d934aef8"),
        mk("f466859ead1932d743d622cb74fc058882e8648a", "aaa"),
        mk("289d485d9771714cce91d3393d764e1311907acc", "zzz"),
    ];
    for a in &accs {
        cache.add(a.clone());
    }
    // Add some of them twice to check that they don't get reinserted.
    cache.add(accs[0].clone());
    cache.add(accs[2].clone());

    // Check that the account list is sorted by filename.
    let mut want = accs.clone();
    sort_accounts_by_url(&mut want);
    let list = cache.accounts();
    assert_eq!(list, want);
    for a in &accs {
        assert!(cache.has_address(&a.address), "expected hasAccount({:x?}) to return true", a.address);
    }
    assert!(!cache.has_address(&addr("fd9bd350f08ee3c0c19b85a8e16114a11a60aa4e")));

    // Delete a few keys from the cache.
    for i in (0..accs.len()).step_by(2) {
        cache.delete(&want[i]);
    }
    cache.delete(&mk("fd9bd350f08ee3c0c19b85a8e16114a11a60aa4e", "something"));

    // Check content again after deletion.
    let after = vec![want[1].clone(), want[3].clone(), want[5].clone()];
    let list = cache.accounts();
    assert_eq!(list, after);
    for a in &after {
        assert!(cache.has_address(&a.address));
    }
    assert!(!cache.has_address(&want[0].address));
}

#[test]
fn cache_find() {
    let dir = "testdata/dir";
    let (cache, _) = AccountCache::new(dir);
    cache.set_watcher_running_for_test(true); // prevent unexpected reloads
    let mk = |a: &str, p: &str| Account { address: addr(a), url: Url::new(KEYSTORE_SCHEME, &format!("{dir}/{p}")) };
    let accs = vec![
        mk("095e7baea6a6c7c4c2dfeb977efac326af552d87", "a.key"),
        mk("2cac1adea150210703ba75ed097ddfe24e14f213", "b.key"),
        mk("d49ff4eeb0b2686ed89c0fc0f2b6ea533ddbbd5e", "c.key"),
        mk("d49ff4eeb0b2686ed89c0fc0f2b6ea533ddbbd5e", "c2.key"),
    ];
    for a in &accs {
        cache.add(a.clone());
    }
    let nomatch = mk("f466859ead1932d743d622cb74fc058882e8648a", "something");
    let base = |p: &str| Account { url: Url::new(KEYSTORE_SCHEME, p.rsplit('/').next().unwrap()), ..Default::default() };
    struct T {
        query: Account,
        want: Result<Account, Error>,
    }
    let ambiguous = AmbiguousAddr { addr: accs[2].address, matches: vec![accs[2].clone(), accs[3].clone()] }.into_error();
    let tests = vec![
        // by address
        T { query: Account { address: accs[0].address, ..Default::default() }, want: Ok(accs[0].clone()) },
        // by file
        T { query: Account { url: accs[0].url.clone(), ..Default::default() }, want: Ok(accs[0].clone()) },
        // by basename
        T { query: base(&accs[0].url.path), want: Ok(accs[0].clone()) },
        // by file and address
        T { query: accs[0].clone(), want: Ok(accs[0].clone()) },
        // ambiguous address, tie resolved by file
        T { query: accs[2].clone(), want: Ok(accs[2].clone()) },
        // ambiguous address error
        T { query: Account { address: accs[2].address, ..Default::default() }, want: Err(ambiguous) },
        // no match error
        T { query: nomatch.clone(), want: Err(Error::NoMatch) },
        T { query: Account { url: nomatch.url.clone(), ..Default::default() }, want: Err(Error::NoMatch) },
        T { query: base(&nomatch.url.path), want: Err(Error::NoMatch) },
        T { query: Account { address: nomatch.address, ..Default::default() }, want: Err(Error::NoMatch) },
    ];
    for (i, t) in tests.iter().enumerate() {
        assert_eq!(cache.find(&t.query), t.want, "test {i}: query {:?}", t.query);
    }
}

/// Go `forceCopyFile`: like cp.CopyFile, but doesn't complain if the destination exists.
fn force_copy_file(dst: &str, src: &str) {
    let data = std::fs::read(src).unwrap();
    std::fs::write(dst, data).unwrap();
}

#[test]
fn updated_keyfile_contents() {
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).unwrap();
    let dir = std::env::temp_dir().join(format!("eth-keystore-watch-test-{}-{}", std::process::id(), u64::from_le_bytes(r))).to_string_lossy().into_owned();
    let ks = KeyStore::new(&dir, LIGHT_SCRYPT_N, LIGHT_SCRYPT_P);
    let list = ks.accounts();
    assert!(list.is_empty(), "initial account list not empty: {list:?}");
    std::thread::sleep(Duration::from_millis(100));

    // Create the directory and copy a key file into it.
    std::fs::create_dir_all(&dir).unwrap();
    let file = format!("{dir}/aaa");
    let cta = cache_test_accounts();
    // Place one of our testfiles in there
    copy_file(&file, &cta[0].url.path);

    // ks should see the account.
    let mut want = vec![cta[0].clone()];
    want[0].url = Url::new(KEYSTORE_SCHEME, &file);
    wait_for_accounts(&want, &ks).unwrap();

    // needed so that modTime of `file` is different to its current value after forceCopyFile
    std::thread::sleep(Duration::from_millis(1000));
    // Now replace file contents
    force_copy_file(&file, &cta[1].url.path);
    let mut want = vec![cta[1].clone()];
    want[0].url = Url::new(KEYSTORE_SCHEME, &file);
    wait_for_accounts(&want, &ks).unwrap_or_else(|e| panic!("First replacement failed {e}"));

    std::thread::sleep(Duration::from_millis(1000));
    // Now replace file contents again
    force_copy_file(&file, &cta[2].url.path);
    let mut want = vec![cta[2].clone()];
    want[0].url = Url::new(KEYSTORE_SCHEME, &file);
    wait_for_accounts(&want, &ks).unwrap_or_else(|e| panic!("Second replacement failed {e}"));

    std::thread::sleep(Duration::from_millis(1000));
    // Now replace file contents with crap
    std::fs::write(&file, b"foo").unwrap();
    wait_for_accounts(&[], &ks).unwrap_or_else(|e| panic!("Emptying account file failed {e}"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The own scrypt agrees with the `scrypt` crate where the crate accepts the parameters.
#[test]
fn scrypt_matches_crate() {
    for (n, r, p) in [(16usize, 8usize, 1usize), (1024, 8, 2), (4096, 1, 3), (2, 2, 1)] {
        let params = scrypt::Params::new(n.trailing_zeros() as u8, r as u32, p as u32, 32).unwrap();
        let mut want = [0u8; 32];
        scrypt::scrypt(b"pw", b"salty", &params, &mut want).unwrap();
        assert_eq!(super::passphrase::scrypt_for_test(b"pw", b"salty", n, r, p, 32), want, "n={n} r={r} p={p}");
    }
}

#[allow(dead_code)]
fn _unused() {
    let _ = read_json_map;
}
