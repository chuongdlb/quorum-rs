//! Port of `core/vm/runtime/runtime_test.go` (benchmarks excluded).

use num_bigint::BigUint;
use quorum_common::{keccak256, Address, Hash, U256};
use quorum_vm::interface::{MinimalApiState, StateDB};
use quorum_vm::interpreter::Config as VmConfig;
use quorum_vm::logger::{MdLogger, SharedTracer, StructLogger};
use quorum_vm::memstate::MemoryStateDB;
use quorum_vm::runtime::{call, execute, set_defaults, Config};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const PUSH1: u8 = 0x60;
const MSTORE: u8 = 0x52;
const RETURN: u8 = 0xf3;

#[test]
fn test_defaults() {
    let mut cfg = Config::default();
    set_defaults(&mut cfg);
    assert!(cfg.difficulty.is_some(), "expected difficulty to be non nil");
    assert!(cfg.time.is_some(), "expected time to be non nil");
    assert_ne!(cfg.gas_limit, 0, "didn't expect gaslimit to be zero");
    assert!(cfg.gas_price.is_some());
    assert!(cfg.value.is_some());
    assert!(cfg.get_hash_fn.is_some());
    assert!(cfg.block_number.is_some(), "expected block number to be non nil");
}

#[test]
fn test_evm() {
    // DIFFICULTY TIMESTAMP GASLIMIT PUSH1 ORIGIN BLOCKHASH COINBASE: must not crash
    let _ = execute(&[0x44, 0x42, 0x45, PUSH1, 0x32, 0x40, 0x41], &[], None);
}

fn store10_and_return() -> Vec<u8> {
    vec![PUSH1, 10, PUSH1, 0, MSTORE, PUSH1, 32, PUSH1, 0, RETURN]
}

#[test]
fn test_execute() {
    let (ret, _, err) = execute(&store10_and_return(), &[], None);
    assert!(err.is_none(), "didn't expect error {:?}", err);
    assert_eq!(BigUint::from_bytes_be(&ret), BigUint::from(10u32));
}

#[test]
fn test_call() {
    let state = Rc::new(MemoryStateDB::new());
    let mut a = [0u8; 20];
    a[19] = 0x0a;
    let address = Address(a);
    state.set_code(&address, store10_and_return());
    let mut cfg = Config { state: Some(state), ..Default::default() };
    let (ret, _, err) = call(address, &[], &mut cfg);
    assert!(err.is_none(), "didn't expect error {:?}", err);
    assert_eq!(BigUint::from_bytes_be(&ret), BigUint::from(10u32));
}

// ---- TestBlockhash -------------------------------------------------------------------------

struct FakeHeader {
    number: u64,
    parent_hash: Hash,
}

fn fake_header(n: u64, parent_hash: Hash) -> FakeHeader {
    FakeHeader { number: n, parent_hash }
}

fn left_pad_hash(n: u64) -> Hash {
    // common.LeftPadBytes(big.NewInt(n).Bytes(), 32) copied into a Hash
    let mut h = [0u8; 32];
    h[24..].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

/// `core.GetHashFn(ref, chain)` (core/evm.go) with a chain that counts `GetHeader` calls.
fn get_hash_fn(refh: FakeHeader, counter: Arc<Mutex<i32>>) -> quorum_vm::evm::GetHashFunc {
    let cache: Mutex<Vec<Hash>> = Mutex::new(Vec::new());
    Arc::new(move |n: u64| {
        let mut cache = cache.lock().unwrap();
        if cache.is_empty() {
            cache.push(refh.parent_hash);
        }
        let idx = refh.number.wrapping_sub(n).wrapping_sub(1);
        if idx < cache.len() as u64 {
            return cache[idx as usize];
        }
        let mut last_known_hash = *cache.last().unwrap();
        let mut last_known_number = refh.number - cache.len() as u64;
        loop {
            // dummyChain.GetHeader
            *counter.lock().unwrap() += 1;
            let header = fake_header(last_known_number, left_pad_hash(last_known_number - 1));
            let _ = last_known_hash;
            cache.push(header.parent_hash);
            last_known_hash = header.parent_hash;
            last_known_number = header.number - 1;
            if n == last_known_number {
                return last_known_hash;
            }
        }
    })
}

#[test]
fn test_blockhash() {
    let n = 1000u64;
    let header = fake_header(n, left_pad_hash(n - 1));
    let data = hex::decode("6080604052348015600f57600080fd5b50600436106045576000357c010000000000000000000000000000000000000000000000000000000090048063f8a8fd6d14604a575b600080fd5b60506074565b60405180848152602001838152602001828152602001935050505060405180910390f35b600080600080439050600080600083409050600184034092506000600290505b61010481101560c35760008186034090506000816001900414151560b6578093505b5080806001019150506094565b508083839650965096505050505090919256fea165627a7a72305820462d71b510c1725ff35946c20b415b0d50b468ea157c8c77dff9466c9cb85f560029").unwrap();
    let input = hex::decode("f8a8fd6d").unwrap();
    let counter = Arc::new(Mutex::new(0));
    let number = header.number;
    let cfg = Config { get_hash_fn: Some(get_hash_fn(header, counter.clone())), block_number: Some(U256::from(number)), ..Default::default() };
    let (ret, _, err) = execute(&data, &input, Some(cfg));
    assert!(err.is_none(), "expected no error, got {:?}", err);
    assert_eq!(ret.len(), 96, "expected returndata to be 96 bytes");
    let zero = BigUint::from_bytes_be(&ret[0..32]);
    let first = BigUint::from_bytes_be(&ret[32..64]);
    let last = BigUint::from_bytes_be(&ret[64..96]);
    assert_eq!(zero.bits(), 0, "expected zeroes, got {}", hex::encode(&ret[0..32]));
    assert_eq!(first, BigUint::from(999u32), "second block should be 999");
    assert_eq!(last, BigUint::from(744u32), "last block should be 744");
    assert_eq!(*counter.lock().unwrap(), 255, "suboptimal; too much chain iteration");
}

// ---- TestEip2929Cases / TestColdAccountAccessCost -----------------------------------------

#[derive(Clone)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);
impl Write for SharedBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn test_eip2929_cases() {
    let cases: Vec<Vec<u8>> = vec![
        // First eip testcase
        vec![
            0x60, 1, 0x3f, 0x50, 0x60, 2, 0x3b, 0x50, 0x60, 3, 0x31, 0x50, 0x60, 0xf1, 0x3f, 0x50, 0x60, 0xf2, 0x3b, 0x50, 0x60, 0xf3, 0x31, 0x50, 0x60, 0xf2,
            0x3f, 0x50, 0x60, 0xf3, 0x3b, 0x50, 0x60, 0xf1, 0x31, 0x50, 0x32, 0x31, 0x50, 0x30, 0x31, 0x50, 0x00,
        ],
        // EXTCODECOPY
        vec![
            0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0xff, 0x3c, 0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0xff, 0x3c, 0x60, 0, 0x60, 0, 0x60, 0, 0x30, 0x3c, 0x00,
        ],
        // SLOAD + SSTORE
        vec![
            0x60, 0x01, 0x54, 0x50, 0x60, 0x11, 0x60, 0x01, 0x55, 0x60, 0x11, 0x60, 0x02, 0x55, 0x60, 0x11, 0x60, 0x02, 0x55, 0x60, 0x02, 0x54, 0x60, 0x01, 0x54,
        ],
        // Call variants
        vec![
            0x60, 0x0, 0x80, 0x80, 0x80, 0x80, 0x60, 0x04, 0x60, 0x0, 0xf1, 0x50, 0x60, 0x0, 0x80, 0x80, 0x80, 0x80, 0x60, 0xff, 0x60, 0x0, 0xf1, 0x50, 0x60,
            0x0, 0x80, 0x80, 0x80, 0x80, 0x60, 0xff, 0x60, 0x0, 0xfa, 0x50,
        ],
    ];
    for code in cases {
        let buf = SharedBuf(Arc::new(Mutex::new(Vec::new())));
        let tracer: SharedTracer = Arc::new(Mutex::new(MdLogger::new(None, buf.clone())));
        let cfg = Config { evm_config: VmConfig { debug: true, tracer: Some(tracer), extra_eips: vec![2929], ..Default::default() }, ..Default::default() };
        let _ = execute(&code, &[], Some(cfg));
        assert!(!buf.0.lock().unwrap().is_empty());
    }
}

#[test]
fn test_cold_account_access_cost() {
    let cases: Vec<(Vec<u8>, usize, u64)> = vec![
        // EXTCODEHASH(0xff)
        (vec![0x60, 0xFF, 0x3f, 0x50], 1, 2600),
        // BALANCE(0xff)
        (vec![0x60, 0xFF, 0x31, 0x50], 1, 2600),
        // CALL(0xff)
        (vec![0x60, 0x0, 0x80, 0x80, 0x80, 0x80, 0x60, 0xff, 0x80, 0xf1, 0x50], 7, 2855),
        // CALLCODE(0xff)
        (vec![0x60, 0x0, 0x80, 0x80, 0x80, 0x80, 0x60, 0xff, 0x80, 0xf2, 0x50], 7, 2855),
        // DELEGATECALL(0xff)
        (vec![0x60, 0x0, 0x80, 0x80, 0x80, 0x60, 0xff, 0x80, 0xf4, 0x50], 6, 2855),
        // STATICCALL(0xff)
        (vec![0x60, 0x0, 0x80, 0x80, 0x80, 0x60, 0xff, 0x80, 0xfa, 0x50], 6, 2855),
        // SELFDESTRUCT(0xff)
        (vec![0x60, 0xff, 0xff], 1, 7600),
    ];
    for (i, (code, step, want)) in cases.into_iter().enumerate() {
        let logger = Arc::new(Mutex::new(StructLogger::new(None)));
        let tracer: SharedTracer = logger.clone();
        let cfg = Config { evm_config: VmConfig { debug: true, tracer: Some(tracer), ..Default::default() }, ..Default::default() };
        let _ = execute(&code, &[], Some(cfg));
        let l = logger.lock().unwrap();
        let have = l.struct_logs()[step].gas_cost;
        assert_eq!(have, want, "testcase {}, gas report wrong, step {}", i, step);
    }
    let _ = keccak256(&[]);
}
