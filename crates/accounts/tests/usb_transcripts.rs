//! Replays transcripts produced by the real Go Ledger and Trezor drivers (copied from
//! `accounts/usbwallet` into quorum-rs-toolchain/scratch/chain/usbdrv and run against a
//! scripted device). The device replies come from the fixture; the Rust drivers must write
//! the same bytes and produce the same results (statuses, errors, addresses, signed
//! transactions).

use quorum_accounts::hd::parse_derivation_path;
use quorum_accounts::usbwallet::{Driver, LedgerDriver, SharedDevice, TrezorDriver, UsbDevice};
use quorum_common::{Address, U256};
use quorum_types::Transaction;
use serde::Deserialize;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

#[derive(Deserialize)]
struct TxSpec {
    nonce: u64,
    gas_price: String,
    gas: u64,
    to: String,
    value: String,
    data: String,
}

#[derive(Deserialize)]
struct Op {
    kind: String,
    #[serde(default)]
    passphrase: String,
    #[serde(default)]
    path: String,
    tx: Option<TxSpec>,
    chain_id: Option<i64>,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    driver: String,
    replies: Vec<String>,
    ops: Vec<Op>,
    writes: Option<Vec<String>>,
    results: Vec<String>,
}

struct FakeDevice {
    replies: VecDeque<u8>,
    writes: Arc<Mutex<Vec<String>>>,
}

impl UsbDevice for FakeDevice {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.replies.pop_front() {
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
        self.writes.lock().unwrap().push(hex::encode(buf));
        Ok(buf.len())
    }
    fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn mk_tx(s: &TxSpec) -> Transaction {
    let gp: U256 = U256::from_str_radix(&s.gas_price, 10).unwrap();
    let val: U256 = U256::from_str_radix(&s.value, 10).unwrap();
    let data = hex::decode(&s.data).unwrap();
    if s.to.is_empty() {
        Transaction::new_contract_creation(s.nonce, val, s.gas, gp, data)
    } else {
        Transaction::new_transaction(s.nonce, Address::from_hex(&s.to), val, s.gas, gp, data)
    }
}

fn res<T>(r: Result<T, quorum_accounts::Error>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("err: {}", e),
    }
}

fn run(sc: &Scenario) -> (Vec<String>, Vec<String>) {
    let writes = Arc::new(Mutex::new(vec![]));
    let mut replies = VecDeque::new();
    for r in &sc.replies {
        replies.extend(hex::decode(r).unwrap());
    }
    let dev: SharedDevice = Arc::new(Mutex::new(Box::new(FakeDevice { replies, writes: writes.clone() })));
    let drv: Box<dyn Driver> = if sc.driver == "ledger" { Box::new(LedgerDriver::new()) } else { Box::new(TrezorDriver::new()) };
    let mut results = vec![];
    for op in &sc.ops {
        let r = match op.kind.as_str() {
            "open" => res(drv.open(dev.clone(), &op.passphrase)),
            "close" => res(drv.close()),
            "status" => {
                let (s, f) = drv.status();
                format!("{}|{}", s, res(f.map_or(Ok(()), Err)))
            }
            "heartbeat" => res(drv.heartbeat()),
            "derive" => match drv.derive(&parse_derivation_path(&op.path).unwrap()) {
                Ok(a) => format!("{}|ok", a.hex()),
                Err(e) => format!("{}|err: {}", Address::default().hex(), e),
            },
            "sign" => {
                let tx = mk_tx(op.tx.as_ref().unwrap());
                let cid = op.chain_id.map(|c| U256::from(c as u64));
                match drv.sign_tx(&parse_derivation_path(&op.path).unwrap(), &tx, cid.as_ref()) {
                    Ok((sender, signed)) => format!("{}|{}|{}", sender.hex(), signed.hash().hex(), hex::encode(signed.marshal_binary())),
                    Err(e) => format!("err: {}", e),
                }
            }
            "signtyped" => match drv.sign_typed_message(&parse_derivation_path(&op.path).unwrap(), &hex::decode(&op.domain).unwrap(), &hex::decode(&op.message).unwrap()) {
                Ok(sig) => hex::encode(sig),
                Err(e) => format!("err: {}", e),
            },
            k => panic!("unknown op {k}"),
        };
        results.push(r);
    }
    let w = writes.lock().unwrap().clone();
    (w, results)
}

#[test]
fn go_driver_transcripts_replay_identically() {
    let scenarios: Vec<Scenario> = serde_json::from_slice(include_bytes!("testdata/usb_transcripts.json")).unwrap();
    assert!(scenarios.len() >= 12);
    let mut total_writes = 0;
    for sc in &scenarios {
        let (writes, results) = run(sc);
        let want_writes = sc.writes.clone().unwrap_or_default();
        assert_eq!(results, sc.results, "{}: results", sc.name);
        assert_eq!(writes, want_writes, "{}: bytes written to the device", sc.name);
        total_writes += writes.len();
    }
    assert!(total_writes > 100);
}
