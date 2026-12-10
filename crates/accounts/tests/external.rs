//! `accounts/external` has no Go tests; these exercise the clef JSON-RPC protocol against a
//! small in-process HTTP JSON-RPC server and check the exact request bodies Go would send.

use quorum_accounts::external::{ExternalBackend, ExternalSigner};
use quorum_accounts::{Account, Backend, Error, Url, Wallet, MIMETYPE_CLIQUE, MIMETYPE_TEXT_PLAIN};
use quorum_common::{Address, U256};
use quorum_types::Transaction;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

struct Mock {
    url: String,
    log: Arc<Mutex<Vec<serde_json::Value>>>,
}

/// `handler(method, params) -> result JSON`
fn serve(handler: impl Fn(&str, &serde_json::Value) -> serde_json::Value + Send + 'static) -> Mock {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let mut c = match conn {
                Ok(c) => c,
                Err(_) => break,
            };
            let mut buf = vec![];
            let mut tmp = [0u8; 4096];
            let (head_end, clen) = loop {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let cl = head.lines().find_map(|l| l.strip_prefix("content-length:")).map(|v| v.trim().parse::<usize>().unwrap()).unwrap_or(0);
                    break (p + 4, cl);
                }
            };
            if head_end == 0 {
                continue;
            }
            while buf.len() < head_end + clen {
                let n = c.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            let req: serde_json::Value = serde_json::from_slice(&buf[head_end..head_end + clen]).unwrap();
            log2.lock().unwrap().push(req.clone());
            let result = handler(req["method"].as_str().unwrap(), &req["params"]);
            let body = serde_json::json!({"jsonrpc":"2.0","id":req["id"],"result":result}).to_string();
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        }
    });
    Mock { url, log }
}

const A1: &str = "0x4d6d744b6da435b5bbdde2526dc20e9a41cb72e5";

fn clef() -> Mock {
    serve(|m, _| match m {
        "account_version" => serde_json::json!("6.1.0"),
        "account_list" => serde_json::json!([A1]),
        "account_signData" => serde_json::json!(format!("0x{}1b", "11".repeat(64))),
        other => panic!("unexpected {other}"),
    })
}

#[test]
fn status_url_and_unsupported() {
    let m = clef();
    let s = ExternalSigner::new(&m.url).unwrap();
    assert_eq!(s.status().unwrap(), "ok [version=6.1.0]");
    assert_eq!(s.url(), Url { scheme: "extapi".into(), path: m.url.clone() });
    let a = Account::default();
    for e in [s.open("x").unwrap_err(), s.close().unwrap_err(), s.derive(&Default::default(), false).unwrap_err()] {
        assert_eq!(e.to_string(), "operation not supported on external signers");
    }
    assert_eq!(s.sign_text_with_passphrase(&a, "p", b"x").unwrap_err().to_string(), "password-operations not supported on external signers");
    assert_eq!(s.sign_data_with_passphrase(&a, "p", "m", b"x").unwrap_err().to_string(), "password-operations not supported on external signers");
    assert!(matches!(s.sign_tx_with_passphrase(&a, "p", &Transaction::new_transaction(0, Address::default(), U256::ZERO, 0, U256::ZERO, vec![]), None), Err(Error::Other(_))));
    let log = m.log.lock().unwrap();
    assert_eq!(log[0]["method"], "account_version");
    // Go's Call with no arguments omits "params"
    assert!(log[0].get("params").is_none());
}

#[test]
fn accounts_and_contains() {
    let m = clef();
    let b = ExternalBackend::new(&m.url).unwrap();
    let w = &b.wallets()[0];
    // contains before any listing triggers one account_list
    let addr = Address::from_hex(A1);
    assert!(w.contains(&Account { address: addr, url: Url::default() }));
    assert!(w.contains(&Account { address: addr, url: w.url() }));
    assert!(!w.contains(&Account { address: addr, url: Url { scheme: "x".into(), path: "y".into() } }));
    assert!(!w.contains(&Account { address: Address::default(), url: Url::default() }));
    let accts = w.accounts();
    assert_eq!(accts, vec![Account { address: addr, url: w.url() }]);
    let lists = m.log.lock().unwrap().iter().filter(|r| r["method"] == "account_list").count();
    assert_eq!(lists, 2);
}

#[test]
fn account_listing_failure_returns_empty() {
    let m = serve(|m, _| match m {
        "account_version" => serde_json::json!("1"),
        _ => serde_json::json!("not a list"),
    });
    let s = ExternalSigner::new(&m.url).unwrap();
    assert!(s.accounts().is_empty());
}

#[test]
fn sign_text_and_data_requests() {
    let m = clef();
    let s = ExternalSigner::new(&m.url).unwrap();
    let a = Account { address: Address::from_hex(A1), url: Url::default() };
    let sig = s.sign_text(&a, b"hello").unwrap();
    assert_eq!(sig.len(), 65);
    assert_eq!(sig[64], 0); // 27 -> 0
    let sig = s.sign_data(&a, MIMETYPE_CLIQUE, b"hello").unwrap();
    assert_eq!(sig[64], 0);
    let sig = s.sign_data(&a, "data/typed", b"hello").unwrap();
    assert_eq!(sig[64], 27);
    let log = m.log.lock().unwrap();
    let r = &log[1];
    assert_eq!(r["method"], "account_signData");
    assert_eq!(r["params"], serde_json::json!([MIMETYPE_TEXT_PLAIN, &Address::from_hex(A1).hex(), "0x68656c6c6f"]));
}

#[test]
fn sign_tx_request_body_and_result() {
    use std::sync::Mutex as M;
    let seen: Arc<M<Option<serde_json::Value>>> = Arc::new(M::new(None));
    let seen2 = seen.clone();
    // the clef answer carries the signed tx in the standard JSON form
    let signed = Transaction::new_transaction(7, Address::from_hex("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4"), U256::from(5u64), 21000, U256::from(3u64), vec![1, 2]);
    let signed_json = serde_json::to_value(&signed).unwrap();
    let m = serve(move |m, p| match m {
        "account_version" => serde_json::json!("1"),
        "account_signTransaction" => {
            *seen2.lock().unwrap() = Some(p.clone());
            serde_json::json!({"raw": "0x00", "tx": signed_json})
        }
        other => panic!("unexpected {other}"),
    });
    let s = ExternalSigner::new(&m.url).unwrap();
    let a = Account { address: Address::from_hex(A1), url: Url::default() };
    let mut tx = Transaction::new_transaction(7, Address::from_hex("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4"), U256::from(5u64), 21000, U256::from(3u64), vec![1, 2]);
    let got = s.sign_tx(&a, &tx, Some(&U256::from(20u64))).unwrap();
    assert_eq!(got.nonce(), 7);
    let p = seen.lock().unwrap().take().unwrap();
    assert_eq!(
        p,
        serde_json::json!([{"from":Address::from_hex(A1).hex(),"to":Address::from_hex("0x2332f90a329c2c55ba120b1449d36a144d1f9fe4").hex(),"gas":"0x5208","gasPrice":"0x3","value":"0x5","nonce":"0x7","data":"0x0102","chainId":"0x14"}])
    );
    // private transactions carry isPrivate and no chainId when none is given
    tx.set_private();
    s.sign_tx(&a, &tx, None).unwrap();
    let p = seen.lock().unwrap().take().unwrap();
    assert_eq!(p[0]["isPrivate"], true);
    assert!(p[0].get("chainId").is_none());
}

#[test]
fn unreachable_endpoint_errors() {
    assert!(ExternalBackend::new("http://127.0.0.1:1").is_err());
}
