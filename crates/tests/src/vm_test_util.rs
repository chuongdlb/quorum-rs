//! Port of `tests/vm_test_util.go`: runs the VM tests of ethereum/tests.

use quorum_common::{Address, Hash, UnprefixedAddress, UnprefixedHash, U256};
use quorum_core::evm::can_transfer;
use quorum_core::genesis::{alloc_from_value, GenesisAlloc};
use quorum_params::MAINNET_CHAIN_CONFIG;
use quorum_vm::contract::AccountRef;
use quorum_vm::evm::{BlockContext, Evm, StateHandle, TxContext};
use quorum_vm::interpreter::Config as VmConfig;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::state_test_util::{field, hex_bytes, hex_or_dec256, hex_or_dec64, make_pre_state, rlp_hash_logs, str_of, vm_test_block_hash};

/// VMTest checks EVM execution without block or transaction context.
/// See https://github.com/ethereum/tests/wiki/VM-Tests for the test format specification.
#[derive(Debug)]
pub struct VmTest {
    env: crate::state_test_util::StEnv,
    exec: VmExec,
    logs: Hash,
    gas_remaining: Option<u64>,
    out: Vec<u8>,
    pre: GenesisAlloc,
    post: GenesisAlloc,
}

#[derive(Debug)]
struct VmExec {
    address: Address,
    caller: Address,
    origin: Address,
    #[allow(dead_code)]
    code: Vec<u8>,
    data: Vec<u8>,
    value: U256,
    gas_limit: u64,
    gas_price: U256,
}

fn unprefixed_addr(v: &Value) -> Result<Address, String> {
    let s = str_of(v, "common.UnprefixedAddress")?;
    Ok(UnprefixedAddress::unmarshal_text(s.as_bytes()).map_err(|e| e.to_string())?.0)
}

fn req<'a>(o: &'a serde_json::Map<String, Value>, name: &str) -> Result<&'a Value, String> {
    field(o, name).ok_or_else(|| format!("missing required field '{name}' for vmExec"))
}

impl VmTest {
    /// Go `(*VMTest).UnmarshalJSON`.
    pub fn from_value(v: &Value) -> Result<VmTest, String> {
        let o = v.as_object().ok_or("json: cannot unmarshal non-object into tests.VMTest")?;
        // `env` has the same shape as the state tests'.
        let env_v = field(o, "env").ok_or("missing required field 'env'")?;
        let eo = env_v.as_object().ok_or("json: cannot unmarshal non-object into stEnv")?;
        let req_env = |name: &str| field(eo, name).ok_or_else(|| format!("missing required field '{name}' for stEnv"));
        let env = crate::state_test_util::StEnv {
            coinbase: unprefixed_addr(req_env("currentCoinbase")?)?,
            difficulty: hex_or_dec256(req_env("currentDifficulty")?, "math.HexOrDecimal256")?,
            gas_limit: hex_or_dec64(req_env("currentGasLimit")?, "math.HexOrDecimal64")?,
            number: hex_or_dec64(req_env("currentNumber")?, "math.HexOrDecimal64")?,
            timestamp: hex_or_dec64(req_env("currentTimestamp")?, "math.HexOrDecimal64")?,
        };
        let xo = field(o, "exec").and_then(|e| e.as_object()).ok_or("missing required field 'exec'")?;
        let exec = VmExec {
            address: unprefixed_addr(req(xo, "address")?)?,
            caller: unprefixed_addr(req(xo, "caller")?)?,
            origin: unprefixed_addr(req(xo, "origin")?)?,
            code: hex_bytes(req(xo, "code")?, "hexutil.Bytes")?,
            data: hex_bytes(req(xo, "data")?, "hexutil.Bytes")?,
            value: hex_or_dec256(req(xo, "value")?, "math.HexOrDecimal256")?,
            gas_limit: hex_or_dec64(req(xo, "gas")?, "math.HexOrDecimal64")?,
            gas_price: hex_or_dec256(req(xo, "gasPrice")?, "math.HexOrDecimal256")?,
        };
        let logs = match field(o, "logs") {
            Some(l) => UnprefixedHash::unmarshal_text(str_of(l, "common.UnprefixedHash")?.as_bytes()).map_err(|e| e.to_string())?.0,
            None => Hash::ZERO,
        };
        let gas_remaining = match field(o, "gas") {
            Some(g) => Some(hex_or_dec64(g, "math.HexOrDecimal64")?),
            None => None,
        };
        let out = match field(o, "out") {
            Some(b) => hex_bytes(b, "hexutil.Bytes")?,
            None => Vec::new(),
        };
        let pre = match field(o, "pre") {
            Some(p) => alloc_from_value(p)?,
            None => GenesisAlloc::new(),
        };
        let post = match field(o, "post") {
            Some(p) => alloc_from_value(p)?,
            None => GenesisAlloc::new(),
        };
        Ok(VmTest { env, exec, logs, gas_remaining, out, pre, post })
    }

    pub fn gas_limit(&self) -> u64 {
        self.exec.gas_limit
    }

    /// Run executes the test; `Err` carries Go's failure text.
    pub fn run(&self, vmconfig: VmConfig) -> Result<(), String> {
        let statedb = make_pre_state(&self.pre);
        let (ret, gas_remaining, err) = self.exec(&statedb, vmconfig);

        let want_gas = match self.gas_remaining {
            None => {
                if err.is_none() {
                    return Err("gas unspecified (indicating an error), but VM returned no error".into());
                }
                if gas_remaining > 0 {
                    return Err("gas unspecified (indicating an error), but VM returned gas remaining > 0".into());
                }
                return Ok(());
            }
            Some(g) => g,
        };
        // Test declares gas, expecting outputs to match.
        if ret != self.out {
            return Err(format!("return data mismatch: got {}, want {}", hex::encode(&ret), hex::encode(&self.out)));
        }
        if gas_remaining != want_gas {
            return Err(format!("remaining gas {gas_remaining}, want {want_gas}"));
        }
        for (addr, account) in &self.post {
            for (k, want_v) in &account.storage {
                let have_v = statedb.get_state(addr, k);
                if have_v != *want_v {
                    return Err(format!(
                        "wrong storage value at {}:\n  got  {}\n  want {}",
                        hex::encode(k.as_bytes()),
                        hex::encode(have_v.as_bytes()),
                        hex::encode(want_v.as_bytes())
                    ));
                }
            }
        }
        let logs = rlp_hash_logs(&statedb.logs());
        if logs != self.logs {
            return Err(format!(
                "post state logs hash mismatch: got {}, want {}",
                hex::encode(logs.as_bytes()),
                hex::encode(self.logs.as_bytes())
            ));
        }
        Ok(())
    }

    fn exec(&self, statedb: &std::rc::Rc<StateDbHandle>, vmconfig: VmConfig) -> (Vec<u8>, u64, Option<quorum_vm::VmError>) {
        let mut evm = self.new_evm(statedb, vmconfig);
        let e = &self.exec;
        evm.call(&AccountRef(e.caller), e.address, &e.data, e.gas_limit, &e.value)
    }

    fn new_evm(&self, statedb: &std::rc::Rc<StateDbHandle>, vmconfig: VmConfig) -> Evm {
        let initial_call = Arc::new(AtomicBool::new(true));
        let can = move |db: &dyn quorum_vm::StateDB, address: &Address, amount: &U256| -> bool {
            if initial_call.swap(false, Ordering::SeqCst) {
                return true;
            }
            can_transfer(db, address, amount)
        };
        let tx_context = TxContext { origin: self.exec.origin, gas_price: self.exec.gas_price };
        let context = BlockContext {
            can_transfer: Arc::new(can),
            transfer: Arc::new(|_db, _s, _r, _a| {}),
            get_hash: Arc::new(vm_test_block_hash),
            coinbase: self.env.coinbase,
            block_number: U256::from(self.env.number),
            time: U256::from(self.env.timestamp),
            gas_limit: self.env.gas_limit,
            difficulty: self.env.difficulty,
        };
        let mut vmconfig = vmconfig;
        vmconfig.no_recursion = true;
        let handle: StateHandle = statedb.clone();
        Evm::new(context, tx_context, handle.clone(), handle, Arc::new(MAINNET_CHAIN_CONFIG.clone()), vmconfig)
    }
}

type StateDbHandle = quorum_state::StateDb;
