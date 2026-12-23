//! Port of `core/vm/evm.go`, including all the GoQuorum additions (dual public/private state,
//! read-only enforcement, affected-contract tracking for privacy enhancements, inner-apply hook
//! for privacy marker transactions).

use crate::common::to_address;
use crate::contract::{AccountRef, Contract, ContractRef, JumpDests};
use crate::contracts::{
    precompile_for_rules, quorum_precompile_for_rules, run_precompiled_contract, run_quorum_precompiled_contract,
    PrecompiledContract, QuorumPrecompiledContract,
};
use crate::errors::VmError;
use crate::interface::{Code, StateDB};
use crate::interpreter::Config;
use crate::jump_table::JumpTable;
use crate::privacy::PrivacyMetadata;
use crate::ext::TxPrivacyMetadata;
use crate::stack::Stack;
use quorum_common::{keccak256, Address, Hash, U256, EMPTY_CODE_HASH};
use quorum_params::{ChainConfig, Rules, CALL_CREATE_DEPTH, CREATE_DATA_GAS, MAX_CODE_SIZE};
use crate::ext::{Receipt, Transaction};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

// note: Quorum, States, and Value Transfer
//
// In Quorum there is a tricky issue in one specific case when there is call from private state to public state:
// * The state db is selected based on the callee (public)
// * With every call there is an associated value transfer -- in our case this is 0
// * Thus, there is an implicit transfer of 0 value from the caller to callee on the public state
// * However in our scenario the caller is private
// * Thus, the transfer creates a ghost of the private account on the public state with no value, code, or storage
//
// The solution is to skip this transfer of 0 value under Quorum

/// A shared handle on a state database. Public and private state may be the same object.
pub type StateHandle = Rc<dyn StateDB>;

/// `CanTransferFunc` is the signature of a transfer guard function.
pub type CanTransferFunc = Arc<dyn Fn(&dyn StateDB, &Address, &U256) -> bool + Send + Sync>;
/// `TransferFunc` is the signature of a transfer function.
pub type TransferFunc = Arc<dyn Fn(&dyn StateDB, &Address, &Address, &U256) + Send + Sync>;
/// `GetHashFunc` returns the n'th block hash in the blockchain and is used by the BLOCKHASH EVM op code.
pub type GetHashFunc = Arc<dyn Fn(u64) -> Hash + Send + Sync>;

/// The callback a privacy marker transaction uses to apply its inner private transaction.
/// Go closes over the EVM; here the EVM is passed in.
pub type InnerApplyFunc = Rc<dyn Fn(&mut Evm, &Transaction) -> Result<(), String>>;

/// BlockContext provides the EVM with auxiliary information. Once provided
/// it shouldn't be modified.
#[derive(Clone)]
pub struct BlockContext {
    /// CanTransfer returns whether the account contains sufficient ether to transfer the value
    pub can_transfer: CanTransferFunc,
    /// Transfer transfers ether from one account to the other
    pub transfer: TransferFunc,
    /// GetHash returns the hash corresponding to n
    pub get_hash: GetHashFunc,

    // Block information
    pub coinbase: Address,    // Provides information for COINBASE
    pub gas_limit: u64,       // Provides information for GASLIMIT
    pub block_number: U256,   // Provides information for NUMBER
    pub time: U256,           // Provides information for TIME
    pub difficulty: U256,     // Provides information for DIFFICULTY
}

/// TxContext provides the EVM with information about a transaction.
/// All fields can change between transactions.
#[derive(Clone, Debug, Default)]
pub struct TxContext {
    /// Provides information for ORIGIN
    pub origin: Address,
    /// Provides information for GASPRICE
    pub gas_price: U256,
}

/// AffectedReason defines a type of operation that was applied to a contract.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AffectedReason {
    Creation = 1,
    MessageCall = 2,
}

/// The result of an EVM call: return data, leftover gas and the error if any.
pub type CallResult = (Vec<u8>, u64, Option<VmError>);

/// Ties the given `EVM` to a `ScopeContext`-independent state: see `EVM` in Go.
///
/// The EVM is the Ethereum Virtual Machine base object and provides the necessary tools to run a
/// contract on the given state with the provided context. It should be noted that any error
/// generated through any of the calls should be considered a revert-state-and-consume-all-gas
/// operation, no checks on specific errors should ever be performed. The interpreter makes
/// sure that any errors generated are to be considered faulty code.
///
/// The EVM should never be reused and is not thread safe.
pub struct Evm {
    /// Context provides auxiliary blockchain related information
    pub context: BlockContext,
    pub tx_context: TxContext,
    /// StateDB gives access to the underlying state
    pub state_db: StateHandle,
    /// Depth is the current call stack
    pub(crate) depth: i32,

    /// chainConfig contains information about the current chain
    chain_config: Arc<ChainConfig>,
    /// chain rules contains the chain rules for the current epoch
    pub(crate) chain_rules: Rules,
    /// virtual machine configuration options used to initialise the evm.
    pub(crate) vm_config: Config,
    /// abort is used to abort the EVM calling operations
    abort: Arc<AtomicBool>,
    /// callGasTemp holds the gas available for the current call. This is needed because the
    /// available gas is calculated in gasCall* according to the 63/64 rule and later
    /// applied in opCall*.
    pub(crate) call_gas_temp: u64,

    // Quorum additions:
    public_state: StateHandle,
    private_state: StateHandle,
    /// `public_state`, `private_state` and `state_db` are the same object (no private state).
    dual_state_unified: bool,
    states: Vec<StateHandle>,
    current_state_depth: usize,

    /// This flag has different semantics from the `Interpreter:readOnly` flag (though they interact and could maybe
    /// be simplified). This is set by Quorum when it's inside a Private State -> Public State read.
    pub(crate) quorum_read_only: bool,
    read_only_depth: usize,

    // Quorum: these are for privacy enhancements and multitenancy
    affected_contracts: BTreeMap<Address, AffectedReason>, // affected contract account address -> type
    pub(crate) current_tx: Option<Arc<Transaction>>,       // transaction currently being applied on this EVM
    /// `currentTx.PrivacyMetadata()`: Go mutates the shared transaction through
    /// `SetTxPrivacyMetadata`; `quorum_types::Transaction` is not interior-mutable so the EVM keeps
    /// its own copy of the metadata (initialised from the transaction in `set_current_tx`).
    pub(crate) current_tx_pm: Option<TxPrivacyMetadata>,

    // Quorum: these are for privacy marker transactions
    pub inner_apply: Option<InnerApplyFunc>,
    pub inner_private_receipt: Option<Receipt>,

    // Interpreter state (Go `EVMInterpreter`).
    pub(crate) interp_read_only: bool, // Whether to throw on stateful modifications
    pub(crate) op_ret: Vec<u8>,        // data produced by the operation that just executed
    pub(crate) return_data: Vec<u8>,   // Last CALL's return data for subsequent reuse
    pub(crate) jump_table: Arc<JumpTable>,
    /// The caller supplied its own jump table (`Config.jump_table`): the interpreter must call the
    /// functions it holds instead of its built-in inlined fast paths.
    pub(crate) custom_jump_table: bool,
    pub jumpdests: JumpDests,
    stack_pool: Vec<Stack>,
}

impl Evm {
    /// NewEVM returns a new EVM. The returned EVM is not thread safe and should
    /// only ever be used *once*.
    pub fn new(
        block_ctx: BlockContext,
        tx_ctx: TxContext,
        statedb: StateHandle,
        private_state: StateHandle,
        chain_config: Arc<ChainConfig>,
        vm_config: Config,
    ) -> Evm {
        let chain_rules = chain_config.rules(&block_ctx.block_number);
        if chain_config.is_ewasm(&block_ctx.block_number) {
            // to be implemented by EVM-C and Wagon PRs.
            panic!("No supported ewasm interpreter yet.");
        }
        let mut vm_config = vm_config;
        let custom_jump_table = vm_config.jump_table.as_ref().map_or(false, |jt| jt[crate::opcodes::OpCode::STOP.0 as usize].is_some());
        let jump_table = crate::interpreter::select_jump_table(&chain_rules, &mut vm_config);
        // Without private state (non-privacy operation, and all test/evm runs) both handles are
        // the same object: dual-state selection is then just that object, no per-op lookup.
        let dual_state_unified = Rc::ptr_eq(&statedb, &private_state);
        let mut evm = Evm {
            context: block_ctx,
            tx_context: tx_ctx,
            state_db: Rc::clone(&statedb),
            depth: 0,
            chain_config,
            chain_rules,
            vm_config,
            abort: Arc::new(AtomicBool::new(false)),
            call_gas_temp: 0,
            public_state: statedb,
            private_state: Rc::clone(&private_state),
            dual_state_unified,
            states: Vec::with_capacity(8),
            current_state_depth: 0,
            quorum_read_only: false,
            read_only_depth: 0,
            affected_contracts: BTreeMap::new(),
            current_tx: None,
            current_tx_pm: None,
            inner_apply: None,
            inner_private_receipt: None,
            interp_read_only: false,
            op_ret: Vec::new(),
            return_data: Vec::new(),
            jump_table,
            custom_jump_table,
            jumpdests: Default::default(),
            stack_pool: Vec::new(),
        };
        evm.push(private_state);
        evm
    }

    /// Reset resets the EVM with a new transaction context.Reset
    /// This is not threadsafe and should only be done very cautiously.
    pub fn reset(&mut self, tx_ctx: TxContext, statedb: StateHandle, _private_state_db: StateHandle) {
        self.tx_context = tx_ctx;
        self.state_db = statedb;
        self.refresh_dual_state_unified();
    }

    /// Recompute the dual-state fast-path flag after `state_db` changed. The fast path is
    /// only valid while the current state is also both the public and private state object.
    #[inline]
    fn refresh_dual_state_unified(&mut self) {
        self.dual_state_unified = Rc::ptr_eq(&self.state_db, &self.private_state) && Rc::ptr_eq(&self.state_db, &self.public_state);
    }

    /// Cancel cancels any running EVM operation. This may be called concurrently (through
    /// [`Evm::cancel_handle`]) and it's safe to be called multiple times.
    pub fn cancel(&self) {
        self.abort.store(true, Ordering::SeqCst);
    }

    /// A handle another thread can use to abort this EVM (store `true`).
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abort)
    }

    /// Cancelled returns true if Cancel has been called
    pub fn cancelled(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }

    #[inline(always)]
    pub(crate) fn aborted(&self) -> bool {
        self.abort.load(Ordering::Relaxed)
    }

    pub(crate) fn take_stack(&mut self) -> Stack {
        match self.stack_pool.pop() {
            Some(s) => s,
            None => Stack::new(),
        }
    }

    pub(crate) fn return_stack(&mut self, mut s: Stack) {
        s.reset();
        self.stack_pool.push(s);
    }

    /// The vm configuration the EVM was created with.
    pub fn config(&self) -> &Config {
        &self.vm_config
    }

    /// Current call depth.
    pub fn depth(&self) -> i32 {
        self.depth
    }

    /// ChainConfig returns the environment's chain configuration
    pub fn chain_config(&self) -> &Arc<ChainConfig> {
        &self.chain_config
    }

    /// The rules in force for the block being processed.
    pub fn chain_rules(&self) -> &Rules {
        &self.chain_rules
    }

    /// The state DB currently selected by the dual state logic (`evm.StateDB`).
    pub fn state_db(&self) -> &StateHandle {
        &self.state_db
    }

    // ------------------------------------------------------------------ precompile selection

    fn precompile(&self, addr: &Address) -> Option<&'static dyn PrecompiledContract> {
        precompile_for_rules(&self.chain_rules, addr)
    }

    // Quorum
    fn quorum_precompile(&self, addr: &Address) -> Option<&'static dyn QuorumPrecompiledContract> {
        if self.chain_rules.is_privacy_precompile {
            return quorum_precompile_for_rules(addr);
        }
        None
    }

    /// run runs the given contract and takes care of running precompiles with a fallback to the byte code interpreter.
    fn run(&mut self, contract: &mut Contract, input: &[u8], read_only: bool) -> (Vec<u8>, Option<VmError>) {
        // Quorum
        if let Some(address) = contract.code_addr {
            // Using CodeAddr is favour over contract.Address()
            // During DelegateCall() CodeAddr is the address of the delegated account
            self.affected_contracts.entry(address).or_insert(AffectedReason::MessageCall);
        }
        // End Quorum
        self.run_interpreter(contract, input, read_only)
    }

    // ------------------------------------------------------------------------- calls

    /// Call executes the contract associated with the addr with the given input as
    /// parameters. It also handles any necessary value transfer required and takes
    /// the necessary steps to create accounts and reverses the state in case of an
    /// execution error or failed value transfer.
    pub fn call(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64, value: &U256) -> CallResult {
        if self.vm_config.no_recursion && self.depth > 0 {
            return (Vec::new(), gas, None);
        }

        let st = self.get_dual_state(&addr);
        self.push(st);
        let r = self.call_inner(caller, addr, input, gas, value);
        self.pop();
        r
    }

    fn call_inner(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64, value: &U256) -> CallResult {
        let mut gas = gas;
        // Fail if we're trying to execute above the call depth limit
        if self.depth > CALL_CREATE_DEPTH as i32 {
            return (Vec::new(), gas, Some(VmError::Depth));
        }
        // Fail if we're trying to transfer more than the available balance
        if !value.is_zero() && !(self.context.can_transfer)(&*self.state_db, &caller.address(), value) {
            return (Vec::new(), gas, Some(VmError::InsufficientBalance));
        }
        let snapshot = self.state_db.snapshot();
        let p = self.precompile(&addr);
        let qp = self.quorum_precompile(&addr); // Quorum
        let is_precompile = p.is_some();
        let is_quorum_precompile = qp.is_some();

        if !self.state_db.exist(&addr) {
            if !is_precompile && !is_quorum_precompile && self.chain_rules.is_eip158 && value.is_zero() {
                // Calling a non existing account, don't do anything, but ping the tracer
                if self.vm_config.debug && self.depth == 0 {
                    self.tracer_start(&caller.address(), &addr, false, input, gas, value);
                    self.tracer_end(&[], 0, std::time::Duration::ZERO, None);
                }
                return (Vec::new(), gas, None);
            }
            // If we are executing the quorum PMT precompile, then don't add it to state.
            // (When executing the PMT precompile, we are using private state - adding the account can cause differences in private state root when using with MPS.)
            if !is_quorum_precompile {
                self.state_db.create_account(&addr);
            }
        }

        // Quorum
        if self.chain_config.is_quorum {
            // skip transfer if value == 0 (see note: Quorum, States, and Value Transfer)
            if !value.is_zero() {
                if self.quorum_read_only {
                    return (Vec::new(), gas, Some(VmError::ReadOnlyValueTransfer));
                }
                (self.context.transfer)(&*self.state_db, &caller.address(), &addr, value);
            }
            // End Quorum
        } else {
            (self.context.transfer)(&*self.state_db, &caller.address(), &addr, value);
        }

        // Capture the tracer start/end events in debug mode
        let trace_end = self.vm_config.debug && self.depth == 0;
        let (start_gas, start_time) = (gas, Instant::now());
        if trace_end {
            self.tracer_start(&caller.address(), &addr, false, input, gas, value);
        }

        let mut ret;
        let mut err;
        if let Some(qp) = qp {
            let r = run_quorum_precompiled_contract(self, qp, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else if let Some(p) = p {
            let r = run_precompiled_contract(p, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else {
            // Initialise a new contract and set the code that is to be used by the EVM.
            // The contract is a scoped environment for this execution context only.
            let code = self.state_db.get_code(&addr);
            let code_hash = self.state_db.get_code_hash(&addr);
            // If the account has no code, we can abort here
            // The depth-check is already done, and precompiles handled above
            let jd = Rc::clone(&self.jumpdests);
            let mut contract = Contract::new(caller, addr, *value, gas, &jd);
            contract.set_call_code(addr, code_hash, code);
            let r = self.run(&mut contract, input, false);
            ret = r.0;
            err = r.1;
            gas = contract.gas;
        }
        // When an error was returned by the EVM or when setting the creation code
        // above we revert to the snapshot and consume any gas remaining. Additionally
        // when we're in homestead this also counts for code storage gas errors.
        if err.is_some() {
            self.state_db.revert_to_snapshot(snapshot);
            if err != Some(VmError::ExecutionReverted) {
                gas = 0;
            }
        }
        if trace_end {
            self.tracer_end(&ret, start_gas - gas, start_time.elapsed(), err.as_ref());
        }
        let _ = (&mut ret, &mut err);
        (ret, gas, err)
    }

    /// CallCode executes the contract associated with the addr with the given input
    /// as parameters. It also handles any necessary value transfer required and takes
    /// the necessary steps to create accounts and reverses the state in case of an
    /// execution error or failed value transfer.
    ///
    /// CallCode differs from Call in the sense that it executes the given address'
    /// code with the caller as context.
    pub fn call_code(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64, value: &U256) -> CallResult {
        if self.vm_config.no_recursion && self.depth > 0 {
            return (Vec::new(), gas, None);
        }

        // Quorum
        let st = self.get_dual_state(&addr);
        self.push(st);
        let r = self.call_code_inner(caller, addr, input, gas, value);
        self.pop();
        r
        // End Quorum
    }

    fn call_code_inner(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64, value: &U256) -> CallResult {
        let mut gas = gas;
        // Fail if we're trying to execute above the call depth limit
        if self.depth > CALL_CREATE_DEPTH as i32 {
            return (Vec::new(), gas, Some(VmError::Depth));
        }
        // Fail if we're trying to transfer more than the available balance
        // Note although it's noop to transfer X ether to caller itself. But
        // if caller doesn't have enough balance, it would be an error to allow
        // over-charging itself. So the check here is necessary.
        if !(self.context.can_transfer)(&*self.state_db, &caller.address(), value) {
            return (Vec::new(), gas, Some(VmError::InsufficientBalance));
        }
        let snapshot = self.state_db.snapshot();

        let ret;
        let err;
        // It is allowed to call precompiles, even via delegatecall
        if let Some(qp) = self.quorum_precompile(&addr) {
            // Quorum
            let r = run_quorum_precompiled_contract(self, qp, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else if let Some(p) = self.precompile(&addr) {
            let r = run_precompiled_contract(p, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else {
            // Initialise a new contract and set the code that is to be used by the EVM.
            // The contract is a scoped environment for this execution context only.
            let jd = Rc::clone(&self.jumpdests);
            let mut contract = Contract::new(caller, caller.address(), *value, gas, &jd);
            contract.set_call_code(addr, self.state_db.get_code_hash(&addr), self.state_db.get_code(&addr));
            let r = self.run(&mut contract, input, false);
            ret = r.0;
            err = r.1;
            gas = contract.gas;
        }
        if err.is_some() {
            self.state_db.revert_to_snapshot(snapshot);
            if err != Some(VmError::ExecutionReverted) {
                gas = 0;
            }
        }
        (ret, gas, err)
    }

    /// DelegateCall executes the contract associated with the addr with the given input
    /// as parameters. It reverses the state in case of an execution error.
    ///
    /// DelegateCall differs from CallCode in the sense that it executes the given address'
    /// code with the caller as context and the caller is set to the caller of the caller.
    pub fn delegate_call(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64) -> CallResult {
        if self.vm_config.no_recursion && self.depth > 0 {
            return (Vec::new(), gas, None);
        }

        // Quorum
        let st = self.get_dual_state(&addr);
        self.push(st);
        let r = self.delegate_call_inner(caller, addr, input, gas);
        self.pop();
        r
        // End Quorum
    }

    fn delegate_call_inner(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64) -> CallResult {
        let mut gas = gas;
        // Fail if we're trying to execute above the call depth limit
        if self.depth > CALL_CREATE_DEPTH as i32 {
            return (Vec::new(), gas, Some(VmError::Depth));
        }
        let snapshot = self.state_db.snapshot();

        let ret;
        let err;
        // It is allowed to call precompiles, even via delegatecall
        if let Some(qp) = self.quorum_precompile(&addr) {
            // Quorum
            let r = run_quorum_precompiled_contract(self, qp, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else if let Some(p) = self.precompile(&addr) {
            let r = run_precompiled_contract(p, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else {
            // Initialise a new contract and make initialise the delegate values
            let jd = Rc::clone(&self.jumpdests);
            let mut contract = Contract::new(caller, caller.address(), U256::ZERO, gas, &jd).as_delegate(caller);
            contract.set_call_code(addr, self.state_db.get_code_hash(&addr), self.state_db.get_code(&addr));
            let r = self.run(&mut contract, input, false);
            ret = r.0;
            err = r.1;
            gas = contract.gas;
        }
        if err.is_some() {
            self.state_db.revert_to_snapshot(snapshot);
            if err != Some(VmError::ExecutionReverted) {
                gas = 0;
            }
        }
        (ret, gas, err)
    }

    /// StaticCall executes the contract associated with the addr with the given input
    /// as parameters while disallowing any modifications to the state during the call.
    /// Opcodes that attempt to perform such modifications will result in exceptions
    /// instead of performing the modifications.
    pub fn static_call(&mut self, caller: &dyn ContractRef, addr: Address, input: &[u8], gas: u64) -> CallResult {
        if self.vm_config.no_recursion && self.depth > 0 {
            return (Vec::new(), gas, None);
        }
        // Fail if we're trying to execute above the call depth limit
        if self.depth > CALL_CREATE_DEPTH as i32 {
            return (Vec::new(), gas, Some(VmError::Depth));
        }
        let mut gas = gas;
        // Quorum
        // use the right state (public or private)
        let state_db = self.get_dual_state(&addr);
        // End Quorum

        // We take a snapshot here. This is a bit counter-intuitive, and could probably be skipped.
        // However, even a staticcall is considered a 'touch'. On mainnet, static calls were introduced
        // after all empty accounts were deleted, so this is not required. However, if we omit this,
        // then certain tests start failing; stRevertTest/RevertPrecompiledTouchExactOOG.json.
        // We could change this, but for now it's left for legacy reasons
        let snapshot = state_db.snapshot();

        // We do an AddBalance of zero here, just in order to trigger a touch.
        // This doesn't matter on Mainnet, where all empties are gone at the time of Byzantium,
        // but is the correct thing to do and matters on other networks, in tests, and potential
        // future scenarios
        state_db.add_balance(&addr, &U256::ZERO);

        let ret;
        let err;
        if let Some(qp) = self.quorum_precompile(&addr) {
            // Quorum
            let r = run_quorum_precompiled_contract(self, qp, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else if let Some(p) = self.precompile(&addr) {
            let r = run_precompiled_contract(p, input, gas);
            ret = r.0;
            gas = r.1;
            err = r.2;
        } else {
            // Initialise a new contract and set the code that is to be used by the EVM.
            // The contract is a scoped environment for this execution context only.
            let jd = Rc::clone(&self.jumpdests);
            let mut contract = Contract::new(caller, addr, U256::ZERO, gas, &jd);
            contract.set_call_code(addr, state_db.get_code_hash(&addr), state_db.get_code(&addr));
            // When an error was returned by the EVM or when setting the creation code
            // above we revert to the snapshot and consume any gas remaining. Additionally
            // when we're in Homestead this also counts for code storage gas errors.
            let r = self.run(&mut contract, input, true);
            ret = r.0;
            err = r.1;
            gas = contract.gas;
        }
        if err.is_some() {
            state_db.revert_to_snapshot(snapshot);
            if err != Some(VmError::ExecutionReverted) {
                gas = 0;
            }
        }
        (ret, gas, err)
    }

    /// create creates a new contract using code as deployment code.
    fn create_contract(
        &mut self,
        caller: &dyn ContractRef,
        code: Vec<u8>,
        code_hash: Hash,
        gas: u64,
        value: &U256,
        address: Address,
    ) -> (Vec<u8>, Address, u64, Option<VmError>) {
        // Depth check execution. Fail if we're trying to execute above the
        // limit.
        if self.depth > CALL_CREATE_DEPTH as i32 {
            return (Vec::new(), Address::ZERO, gas, Some(VmError::Depth));
        }
        if !(self.context.can_transfer)(&*self.state_db, &caller.address(), value) {
            return (Vec::new(), Address::ZERO, gas, Some(VmError::InsufficientBalance));
        }

        // We add this to the access list _before_ taking a snapshot. Even if the creation fails,
        // the access-list change should not be rolled back
        if self.chain_rules.is_berlin {
            self.state_db.add_address_to_access_list(&address);
        }

        // Quorum
        // Get the right state in case of a dual state environment. If a sender
        // is a transaction (depth == 0) use the public state to derive the address
        // and increment the nonce of the public state. If the sender is a contract
        // (depth > 0) use the private state to derive the nonce and increment the
        // nonce on the private state only.
        //
        // If the transaction went to a public contract the private and public state
        // are the same.
        let creator_state_db = if self.depth > 0 { &self.private_state } else { &self.public_state };

        let nonce = creator_state_db.get_nonce(&caller.address());
        creator_state_db.set_nonce(&caller.address(), nonce.wrapping_add(1));

        // Ensure there's no existing contract already at the designated address
        let contract_hash = self.state_db.get_code_hash(&address);
        if self.state_db.get_nonce(&address) != 0 || (contract_hash != Hash::ZERO && contract_hash != EMPTY_CODE_HASH) {
            return (Vec::new(), Address::ZERO, 0, Some(VmError::ContractAddressCollision));
        }
        // Create a new account on the state
        let snapshot = self.state_db.snapshot();
        self.state_db.create_account(&address);
        // Quorum
        self.affected_contracts.insert(address, AffectedReason::Creation);
        // End Quorum
        if self.chain_rules.is_eip158 {
            self.state_db.set_nonce(&address, 1);
        }
        if let Some(tx) = &self.current_tx {
            if tx.is_private() {
                if let Some(pm) = self.current_tx_pm {
                    // for calls (reading contract state) or finding the affected contracts there is no transaction
                    if pm.privacy_flag.is_not_standard_private() {
                        let pm = PrivacyMetadata::new(quorum_common::EncryptedPayloadHash::from_slice(tx.data()), pm.privacy_flag);
                        self.state_db.set_privacy_metadata(&address, Some(pm));
                    }
                }
            }
        }
        if self.chain_config.is_quorum {
            // skip transfer if value == 0 (see note: Quorum, States, and Value Transfer)
            if !value.is_zero() {
                if self.quorum_read_only {
                    return (Vec::new(), Address::ZERO, gas, Some(VmError::ReadOnlyValueTransfer));
                }
                (self.context.transfer)(&*self.state_db, &caller.address(), &address, value);
            }
        } else {
            (self.context.transfer)(&*self.state_db, &caller.address(), &address, value);
        }

        // Initialise a new contract and set the code that is to be used by the EVM.
        // The contract is a scoped environment for this execution context only.
        let jd = Rc::clone(&self.jumpdests);
        let mut contract = Contract::new(caller, address, *value, gas, &jd);
        let code: Code = Arc::new(code);
        contract.set_code_optional_hash(address, Arc::clone(&code), code_hash);

        if self.vm_config.no_recursion && self.depth > 0 {
            return (Vec::new(), address, gas, None);
        }

        if self.vm_config.debug && self.depth == 0 {
            self.tracer_start(&caller.address(), &address, true, &code, gas, value);
        }
        let start = Instant::now();

        let (mut ret, mut err) = self.run(&mut contract, &[], false);

        let mut max_code_size = self.chain_config.get_max_code_size(&self.context.block_number);
        if max_code_size < MAX_CODE_SIZE {
            max_code_size = MAX_CODE_SIZE;
        }

        // Check whether the max code size has been exceeded, assign err if the case.
        if err.is_none() && self.chain_rules.is_eip158 && ret.len() > max_code_size {
            err = Some(VmError::MaxCodeSizeExceeded);
        }

        // if the contract creation ran successfully and no errors were returned
        // calculate the gas required to store the code. If the code could not
        // be stored due to not enough gas set an error and let it be handled
        // by the error checking condition below.
        if err.is_none() {
            let create_data_gas = ret.len() as u64 * CREATE_DATA_GAS;
            if contract.use_gas(create_data_gas) {
                self.state_db.set_code(&address, ret.clone());
            } else {
                err = Some(VmError::CodeStoreOutOfGas);
            }
        }

        // When an error was returned by the EVM or when setting the creation code
        // above we revert to the snapshot and consume any gas remaining. Additionally
        // when we're in homestead this also counts for code storage gas errors.
        if err.is_some() && (self.chain_rules.is_homestead || err != Some(VmError::CodeStoreOutOfGas)) {
            self.state_db.revert_to_snapshot(snapshot);
            if err != Some(VmError::ExecutionReverted) {
                contract.use_gas(contract.gas);
            }
        }

        if self.vm_config.debug && self.depth == 0 {
            self.tracer_end(&ret, gas - contract.gas, start.elapsed(), err.as_ref());
        }
        let _ = &mut ret;
        (ret, address, contract.gas, err)
    }

    /// Create creates a new contract using code as deployment code.
    pub fn create(&mut self, caller: &dyn ContractRef, code: Vec<u8>, gas: u64, value: &U256) -> (Vec<u8>, Address, u64, Option<VmError>) {
        // Quorum
        // Get the right state in case of a dual state environment. If a sender
        // is a transaction (depth == 0) use the public state to derive the address
        // and increment the nonce of the public state. If the sender is a contract
        // (depth > 0) use the private state to derive the nonce and increment the
        // nonce on the private state only.
        //
        // If the transaction went to a public contract the private and public state
        // are the same.
        let creator_state_db = if self.depth > 0 { &self.private_state } else { &self.public_state };

        // Ensure there's no existing contract already at the designated address
        let nonce = creator_state_db.get_nonce(&caller.address());
        let contract_addr = create_address(&caller.address(), nonce);
        self.create_contract(caller, code, Hash::ZERO, gas, value, contract_addr)
    }

    /// Create2 creates a new contract using code as deployment code.
    ///
    /// The different between Create2 with Create is Create2 uses sha3(0xff ++ msg.sender ++ salt ++ sha3(init_code))[12:]
    /// instead of the usual sender-and-nonce-hash as the address where the contract is initialized at.
    pub fn create2(
        &mut self,
        caller: &dyn ContractRef,
        code: Vec<u8>,
        gas: u64,
        endowment: &U256,
        salt: &U256,
    ) -> (Vec<u8>, Address, u64, Option<VmError>) {
        let code_hash = keccak256(&code);
        let contract_addr = create_address2(&caller.address(), &salt.to_be_bytes::<32>(), &code_hash.0);
        self.create_contract(caller, code, code_hash, gas, endowment, contract_addr)
    }

    // ------------------------------------------------------------------ Quorum dual state

    /// Quorum functions for dual state: picks the private state if the account exists there,
    /// else the public state if it exists there, else the current state.
    #[inline]
    pub fn get_dual_state_ref(&self, addr: &Address) -> &StateHandle {
        // priv: (a) -> (b)  (private)
        // pub:   a  -> [b]  (private -> public)
        // priv: (a) ->  b   (public)
        if self.dual_state_unified {
            return &self.state_db;
        }
        if self.private_state.exist(addr) {
            &self.private_state
        } else if self.public_state.exist(addr) {
            &self.public_state
        } else {
            &self.state_db
        }
    }

    #[inline]
    pub fn get_dual_state(&self, addr: &Address) -> StateHandle {
        Rc::clone(self.get_dual_state_ref(addr))
    }

    pub fn public_state(&self) -> &StateHandle {
        &self.public_state
    }

    pub fn private_state(&self) -> &StateHandle {
        &self.private_state
    }

    /// Sets the call depth (only meaningful for tests that start a precompile directly).
    #[doc(hidden)]
    pub fn set_depth(&mut self, depth: i32) {
        self.depth = depth;
    }

    pub fn set_current_tx(&mut self, tx: Option<Arc<Transaction>>) {
        self.current_tx_pm = tx.as_ref().and_then(|t| t.privacy_metadata().copied());
        self.current_tx = tx;
    }

    pub fn current_tx(&self) -> Option<&Arc<Transaction>> {
        self.current_tx.as_ref()
    }

    pub fn set_tx_privacy_metadata(&mut self, pm: Option<TxPrivacyMetadata>) {
        // Go: evm.currentTx.SetTxPrivacyMetadata(pm) mutates the shared transaction.
        if self.current_tx.is_some() {
            self.current_tx_pm = pm;
        }
    }

    pub fn push(&mut self, statedb: StateHandle) {
        // Quorum : the read only depth to be set up only once for the entire
        // op code execution. This will be set first time transition from
        // private state to public state happens
        // statedb will be the state of the contract being called.
        // if a private contract is calling a public contract make it readonly.
        if !self.quorum_read_only && !same_state(&self.private_state, &statedb) {
            self.quorum_read_only = true;
            self.read_only_depth = self.current_state_depth;
        }

        self.states.truncate(self.current_state_depth);
        self.states.push(Rc::clone(&statedb));
        self.current_state_depth += 1;

        self.state_db = statedb;
        self.refresh_dual_state_unified();
    }

    pub fn pop(&mut self) {
        self.current_state_depth -= 1;
        if self.quorum_read_only && self.current_state_depth == self.read_only_depth {
            self.quorum_read_only = false;
        }
        self.state_db = Rc::clone(&self.states[self.current_state_depth - 1]);
        self.refresh_dual_state_unified();
    }

    /// We only need to revert the current state because when we call from private
    /// public state it's read only, there wouldn't be anything to reset.
    /// (A)->(B)->C->(B): A failure in (B) wouldn't need to reset C, as C was flagged
    /// read only.
    pub fn revert_to_snapshot(&self, snapshot: i32) {
        self.state_db.revert_to_snapshot(snapshot);
    }

    /// Quorum
    ///
    /// Returns addresses of contracts which are newly created
    pub fn created_contracts(&self) -> Vec<Address> {
        self.affected_contracts
            .iter()
            .filter(|(_, t)| **t == AffectedReason::Creation)
            .map(|(a, _)| *a)
            .collect()
    }

    /// Quorum
    ///
    /// AffectedContracts returns all affected contracts that are the results of
    /// MessageCall transaction
    pub fn affected_contracts(&self) -> Vec<Address> {
        self.affected_contracts
            .iter()
            .filter(|(_, t)| **t == AffectedReason::MessageCall)
            .map(|(a, _)| *a)
            .collect()
    }

    /// Quorum
    ///
    /// Return MerkleRoot of all affected contracts (due to both creation and message call)
    pub fn calculate_merkle_root(&self) -> Result<Hash, crate::interface::StateError> {
        let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(self.affected_contracts.len());
        for addr in self.affected_contracts.keys() {
            let data = self.get_dual_state(addr).get_rlp_encoded_state_object(addr)?;
            entries.push((addr.0.to_vec(), data));
        }
        Ok(crate::merkle::trie_root(entries))
    }

    // --------------------------------------------------------------------- tracer plumbing

    pub(crate) fn tracer_start(&self, from: &Address, to: &Address, create: bool, input: &[u8], gas: u64, value: &U256) {
        if let Some(t) = &self.vm_config.tracer {
            t.lock().unwrap().capture_start(self, from, to, create, input, gas, value);
        }
    }

    pub(crate) fn tracer_end(&self, output: &[u8], gas_used: u64, t: std::time::Duration, err: Option<&VmError>) {
        if let Some(tr) = &self.vm_config.tracer {
            tr.lock().unwrap().capture_end(output, gas_used, t, err);
        }
    }
}

fn same_state(a: &StateHandle, b: &StateHandle) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

/// `crypto.CreateAddress`: keccak256(rlp([sender, nonce]))[12:].
pub fn create_address(b: &Address, nonce: u64) -> Address {
    let mut enc = Vec::with_capacity(32);
    quorum_rlp::encode_list(&mut enc, |o| {
        quorum_rlp::append_bytes(o, &b.0);
        quorum_rlp::append_uint_be(o, &nonce.to_be_bytes());
    });
    Address::from_slice(&keccak256(&enc).0[12..])
}

/// `crypto.CreateAddress2`: keccak256(0xff ++ sender ++ salt ++ inithash)[12:].
pub fn create_address2(b: &Address, salt: &[u8; 32], inithash: &[u8; 32]) -> Address {
    let h = quorum_common::keccak256_concat(&[&[0xff], &b.0, salt, inithash]);
    Address::from_slice(&h.0[12..])
}

#[allow(dead_code)]
fn _unused(_: AccountRef, _: &dyn Fn(&Address) -> Address) {
    let _ = to_address;
}
