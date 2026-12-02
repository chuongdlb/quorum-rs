//! Port of `core/vm/runtime`: a basic harness that sets up an EVM and runs code in it.

use crate::contract::AccountRef;
use crate::contracts::active_precompiles;
use crate::errors::VmError;
use crate::evm::{BlockContext, Evm, GetHashFunc, StateHandle, TxContext};
use crate::ext::AccessList;
use crate::interpreter::Config as VmConfig;
use crate::memstate::MemoryStateDB;
use quorum_common::{keccak256, Address, Hash, U256};
use quorum_params::ChainConfig;
use std::rc::Rc;
use std::sync::Arc;

/// Config is a basic type specifying certain configuration flags for running the EVM.
#[derive(Clone, Default)]
pub struct Config {
    pub chain_config: Option<Arc<ChainConfig>>,
    pub difficulty: Option<U256>,
    pub origin: Address,
    pub coinbase: Address,
    pub block_number: Option<U256>,
    pub time: Option<U256>,
    pub gas_limit: u64,
    pub gas_price: Option<U256>,
    pub value: Option<U256>,
    pub debug: bool,
    pub evm_config: VmConfig,

    pub state: Option<StateHandle>,
    pub get_hash_fn: Option<GetHashFunc>,
}

/// `core.CanTransfer`: checks whether there are enough funds in the address' account to make a transfer.
pub fn can_transfer(db: &dyn crate::interface::StateDB, addr: &Address, amount: &U256) -> bool {
    db.get_balance(addr) >= *amount
}

/// `core.Transfer`: subtracts amount from sender and adds amount to recipient using the given Db.
pub fn transfer(db: &dyn crate::interface::StateDB, sender: &Address, recipient: &Address, amount: &U256) {
    db.sub_balance(sender, amount);
    db.add_balance(recipient, amount);
}

/// The chain configuration `setDefaults` installs when none is given: every fork up to Berlin
/// active from block zero.
pub fn default_chain_config() -> ChainConfig {
    ChainConfig {
        chain_id: Some(U256::from(1u8)),
        homestead_block: Some(U256::ZERO),
        dao_fork_block: Some(U256::ZERO),
        dao_fork_support: false,
        eip150_block: Some(U256::ZERO),
        eip150_hash: Hash::ZERO,
        eip155_block: Some(U256::ZERO),
        eip158_block: Some(U256::ZERO),
        byzantium_block: Some(U256::ZERO),
        constantinople_block: Some(U256::ZERO),
        petersburg_block: Some(U256::ZERO),
        istanbul_block: Some(U256::ZERO),
        muir_glacier_block: Some(U256::ZERO),
        berlin_block: Some(U256::ZERO),
        yolo_v3_block: None,
        ..Default::default()
    }
}

/// sets defaults on the config
pub fn set_defaults(cfg: &mut Config) {
    if cfg.chain_config.is_none() {
        cfg.chain_config = Some(Arc::new(default_chain_config()));
    }
    if cfg.difficulty.is_none() {
        cfg.difficulty = Some(U256::ZERO);
    }
    if cfg.time.is_none() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        cfg.time = Some(U256::from(now));
    }
    if cfg.gas_limit == 0 {
        cfg.gas_limit = u64::MAX;
    }
    if cfg.gas_price.is_none() {
        cfg.gas_price = Some(U256::ZERO);
    }
    if cfg.value.is_none() {
        cfg.value = Some(U256::ZERO);
    }
    if cfg.block_number.is_none() {
        cfg.block_number = Some(U256::ZERO);
    }
    if cfg.get_hash_fn.is_none() {
        cfg.get_hash_fn = Some(Arc::new(|n: u64| keccak256(n.to_string().as_bytes())));
    }
}

/// NewEnv builds the EVM for the (defaulted) config.
pub fn new_env(cfg: &Config) -> Evm {
    let tx_context = TxContext { origin: cfg.origin, gas_price: cfg.gas_price.unwrap_or(U256::ZERO) };
    let block_context = BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, v| transfer(db, s, r, v)),
        get_hash: cfg.get_hash_fn.clone().expect("defaults set"),
        coinbase: cfg.coinbase,
        block_number: cfg.block_number.unwrap_or(U256::ZERO),
        time: cfg.time.unwrap_or(U256::ZERO),
        difficulty: cfg.difficulty.unwrap_or(U256::ZERO),
        gas_limit: cfg.gas_limit,
    };
    let state = cfg.state.clone().expect("state set");
    Evm::new(
        block_context,
        tx_context,
        Rc::clone(&state),
        state,
        cfg.chain_config.clone().expect("defaults set"),
        cfg.evm_config.clone(),
    )
}

/// Execute executes the code using the input as call data during the execution.
/// It returns the EVM's return value, the new state and an error if it failed.
///
/// Execute sets up an in-memory, temporary, environment for the execution of
/// the given code. It makes sure that it's restored to its original state afterwards.
pub fn execute(code: &[u8], input: &[u8], cfg: Option<Config>) -> (Vec<u8>, StateHandle, Option<VmError>) {
    let mut cfg = cfg.unwrap_or_default();
    set_defaults(&mut cfg);

    if cfg.state.is_none() {
        cfg.state = Some(Rc::new(MemoryStateDB::new()));
    }
    let address = Address::from_slice(b"contract");
    let mut vmenv = new_env(&cfg);
    let sender = AccountRef(cfg.origin);
    let state = cfg.state.clone().unwrap();
    let rules = cfg.chain_config.as_ref().unwrap().rules(&vmenv.context.block_number);
    if rules.is_berlin {
        state.prepare_access_list(&cfg.origin, Some(&address), &active_precompiles(&rules), &AccessList::default());
    }
    state.create_account(&address);
    // set the receiver's (the executing contract) code for execution.
    state.set_code(&address, code.to_vec());
    // Call the code with the given configuration.
    let (ret, _, err) = vmenv.call(&sender, address, input, cfg.gas_limit, &cfg.value.unwrap());

    (ret, state, err)
}

/// Create executes the code using the EVM create method
pub fn create(input: Vec<u8>, cfg: Option<Config>) -> (Vec<u8>, Address, u64, Option<VmError>) {
    let mut cfg = cfg.unwrap_or_default();
    set_defaults(&mut cfg);

    if cfg.state.is_none() {
        cfg.state = Some(Rc::new(MemoryStateDB::new()));
    }
    let mut vmenv = new_env(&cfg);
    let sender = AccountRef(cfg.origin);
    let state = cfg.state.clone().unwrap();
    let rules = cfg.chain_config.as_ref().unwrap().rules(&vmenv.context.block_number);
    if rules.is_berlin {
        state.prepare_access_list(&cfg.origin, None, &active_precompiles(&rules), &AccessList::default());
    }
    // Call the code with the given configuration.
    vmenv.create(&sender, input, cfg.gas_limit, &cfg.value.unwrap())
}

/// Call executes the code given by the contract's address. It will return the
/// EVM's return value or an error if it failed.
///
/// Call, unlike Execute, requires a config and also requires the State field to
/// be set.
pub fn call(address: Address, input: &[u8], cfg: &mut Config) -> (Vec<u8>, u64, Option<VmError>) {
    set_defaults(cfg);

    let mut vmenv = new_env(cfg);

    let state = cfg.state.clone().expect("Call requires the State field to be set");
    // sender := cfg.State.GetOrNewStateObject(cfg.Origin)
    state.add_balance(&cfg.origin, &U256::ZERO);
    let sender = AccountRef(cfg.origin);

    let rules = cfg.chain_config.as_ref().unwrap().rules(&vmenv.context.block_number);
    if rules.is_berlin {
        state.prepare_access_list(&cfg.origin, Some(&address), &active_precompiles(&rules), &AccessList::default());
    }
    // Call the code with the given configuration.
    vmenv.call(&sender, address, input, cfg.gas_limit, &cfg.value.unwrap())
}
