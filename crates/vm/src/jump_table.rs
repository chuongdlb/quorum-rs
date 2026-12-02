//! Port of `core/vm/jump_table.go`, `stack_table.go`: the per-fork instruction sets.

use crate::errors::VmError;
use crate::evm::Evm;
use crate::gas::*;
use crate::gas_table::*;
use crate::instructions::*;
use crate::interpreter::ScopeContext;
use crate::memory_table::*;
use crate::opcodes::OpCode;
use crate::stack::Stack;
use quorum_params::*;
use quorum_params::Rules;
use std::sync::{Arc, LazyLock};

/// The result of executing one instruction: data produced by the instruction (return data).
/// Operations that produce return data (RETURN, REVERT, the CALL and CREATE families) leave it in
/// `Evm::op_ret`, which keeps the result of every other operation small enough to travel in registers.
pub type OpResult = Result<(), VmError>;

pub type ExecutionFunc = fn(&mut u64, &mut Evm, &mut ScopeContext<'_>) -> OpResult;
/// The last parameter is the requested memory size as a u64.
pub type GasFunc = fn(&mut Evm, &mut ScopeContext<'_>, u64) -> Result<u64, VmError>;
/// Returns the required size, and whether the operation overflowed a u64.
pub type MemorySizeFunc = fn(&Stack) -> (u64, bool);

#[derive(Clone, Copy)]
pub struct Operation {
    /// execute is the operation function
    pub execute: ExecutionFunc,
    pub constant_gas: u64,
    pub dynamic_gas: Option<GasFunc>,
    /// minStack tells how many stack items are required
    pub min_stack: usize,
    /// maxStack specifies the max length the stack can have for this operation
    /// to not overflow the stack.
    pub max_stack: usize,

    /// memorySize returns the memory size required for the operation
    pub memory_size: Option<MemorySizeFunc>,

    pub halts: bool,   // indicates whether the operation should halt further execution
    pub jumps: bool,   // indicates whether the program counter should not increment
    pub writes: bool,  // determines whether this a state modifying operation
    pub reverts: bool, // determines whether the operation reverts state (implicitly halts)
    pub returns: bool, // determines whether the operations sets the return data content
    /// Derived by [`finalize`]: the operation has no dynamic gas, no memory expansion and does not
    /// write, so the interpreter can skip the general gas/memory/read-only machinery for it.
    /// `false` (always correct, just slower) until the table is finalized.
    pub plain: bool,
}

/// JumpTable contains the EVM opcodes supported at a given fork.
pub type JumpTable = [Option<Operation>; 256];

pub fn min_swap_stack(n: usize) -> usize {
    min_stack(n, n)
}
pub fn max_swap_stack(n: usize) -> usize {
    max_stack(n, n)
}
pub fn min_dup_stack(n: usize) -> usize {
    min_stack(n, n + 1)
}
pub fn max_dup_stack(n: usize) -> usize {
    max_stack(n, n + 1)
}
pub fn max_stack(pop: usize, push: usize) -> usize {
    STACK_LIMIT as usize + pop - push
}
pub fn min_stack(pops: usize, _push: usize) -> usize {
    pops
}

const fn base(execute: ExecutionFunc, constant_gas: u64, pops: usize, pushes: usize) -> Operation {
    Operation {
        execute,
        constant_gas,
        dynamic_gas: None,
        min_stack: pops,
        max_stack: STACK_LIMIT as usize + pops - pushes,
        memory_size: None,
        halts: false,
        jumps: false,
        writes: false,
        reverts: false,
        returns: false,
        plain: false,
    }
}

impl Operation {
    fn dyn_gas(mut self, f: GasFunc) -> Self {
        self.dynamic_gas = Some(f);
        self
    }
    fn mem(mut self, f: MemorySizeFunc) -> Self {
        self.memory_size = Some(f);
        self
    }
    fn halts(mut self) -> Self {
        self.halts = true;
        self
    }
    fn jumps(mut self) -> Self {
        self.jumps = true;
        self
    }
    fn writes(mut self) -> Self {
        self.writes = true;
        self
    }
    fn reverts(mut self) -> Self {
        self.reverts = true;
        self
    }
    fn returns(mut self) -> Self {
        self.returns = true;
        self
    }
}

static FRONTIER: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_frontier_instruction_set())));
static HOMESTEAD: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_homestead_instruction_set())));
static TANGERINE_WHISTLE: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_tangerine_whistle_instruction_set())));
static SPURIOUS_DRAGON: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_spurious_dragon_instruction_set())));
static BYZANTIUM: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_byzantium_instruction_set())));
static CONSTANTINOPLE: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_constantinople_instruction_set())));
static ISTANBUL: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_istanbul_instruction_set())));
static BERLIN: LazyLock<Arc<JumpTable>> = LazyLock::new(|| Arc::new(finalize(new_berlin_instruction_set())));

pub fn frontier_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&FRONTIER)
}
pub fn homestead_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&HOMESTEAD)
}
pub fn tangerine_whistle_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&TANGERINE_WHISTLE)
}
pub fn spurious_dragon_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&SPURIOUS_DRAGON)
}
pub fn byzantium_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&BYZANTIUM)
}
pub fn constantinople_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&CONSTANTINOPLE)
}
pub fn istanbul_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&ISTANBUL)
}
pub fn berlin_instruction_set() -> Arc<JumpTable> {
    Arc::clone(&BERLIN)
}

/// The instruction set selected by the chain rules (`NewEVMInterpreter`).
pub fn instruction_set_for_rules(rules: &Rules) -> Arc<JumpTable> {
    if rules.is_berlin {
        berlin_instruction_set()
    } else if rules.is_istanbul {
        istanbul_instruction_set()
    } else if rules.is_constantinople {
        constantinople_instruction_set()
    } else if rules.is_byzantium {
        byzantium_instruction_set()
    } else if rules.is_eip158 {
        spurious_dragon_instruction_set()
    } else if rules.is_eip150 {
        tangerine_whistle_instruction_set()
    } else if rules.is_homestead {
        homestead_instruction_set()
    } else {
        frontier_instruction_set()
    }
}

/// newBerlinInstructionSet returns the frontier, homestead, byzantium,
/// contantinople, istanbul, petersburg and berlin instructions.
pub fn new_berlin_instruction_set() -> JumpTable {
    let mut instruction_set = new_istanbul_instruction_set();
    crate::eips::enable2929(&mut instruction_set); // Access lists for trie accesses https://eips.ethereum.org/EIPS/eip-2929
    instruction_set
}

/// newIstanbulInstructionSet returns the frontier, homestead, byzantium,
/// contantinople, istanbul and petersburg instructions.
pub fn new_istanbul_instruction_set() -> JumpTable {
    let mut instruction_set = new_constantinople_instruction_set();

    crate::eips::enable1344(&mut instruction_set); // ChainID opcode - https://eips.ethereum.org/EIPS/eip-1344
    crate::eips::enable1884(&mut instruction_set); // Reprice reader opcodes - https://eips.ethereum.org/EIPS/eip-1884
    crate::eips::enable2200(&mut instruction_set); // Net metered SSTORE - https://eips.ethereum.org/EIPS/eip-2200

    instruction_set
}

/// newConstantinopleInstructionSet returns the frontier, homestead,
/// byzantium and contantinople instructions.
pub fn new_constantinople_instruction_set() -> JumpTable {
    let mut t = new_byzantium_instruction_set();
    t[OpCode::SHL.0 as usize] = Some(base(op_shl, GAS_FASTEST_STEP, 2, 1));
    t[OpCode::SHR.0 as usize] = Some(base(op_shr, GAS_FASTEST_STEP, 2, 1));
    t[OpCode::SAR.0 as usize] = Some(base(op_sar, GAS_FASTEST_STEP, 2, 1));
    t[OpCode::EXTCODEHASH.0 as usize] = Some(base(op_ext_code_hash, EXTCODE_HASH_GAS_CONSTANTINOPLE, 1, 1));
    t[OpCode::CREATE2.0 as usize] =
        Some(base(op_create2, CREATE2_GAS, 4, 1).dyn_gas(gas_create2).mem(memory_create2).writes().returns());
    t
}

/// newByzantiumInstructionSet returns the frontier, homestead and
/// byzantium instructions.
pub fn new_byzantium_instruction_set() -> JumpTable {
    let mut t = new_spurious_dragon_instruction_set();
    t[OpCode::STATICCALL.0 as usize] =
        Some(base(op_static_call, CALL_GAS_EIP150, 6, 1).dyn_gas(gas_static_call).mem(memory_static_call).returns());
    t[OpCode::RETURNDATASIZE.0 as usize] = Some(base(op_return_data_size, GAS_QUICK_STEP, 0, 1));
    t[OpCode::RETURNDATACOPY.0 as usize] =
        Some(base(op_return_data_copy, GAS_FASTEST_STEP, 3, 0).dyn_gas(gas_return_data_copy).mem(memory_return_data_copy));
    t[OpCode::REVERT.0 as usize] = Some(base(op_revert, 0, 2, 0).dyn_gas(gas_revert).mem(memory_revert).reverts().returns());
    t
}

/// EIP 158 a.k.a Spurious Dragon
pub fn new_spurious_dragon_instruction_set() -> JumpTable {
    let mut t = new_tangerine_whistle_instruction_set();
    t[OpCode::EXP.0 as usize].as_mut().unwrap().dynamic_gas = Some(gas_exp_eip158);
    t
}

/// EIP 150 a.k.a Tangerine Whistle
pub fn new_tangerine_whistle_instruction_set() -> JumpTable {
    let mut t = new_homestead_instruction_set();
    let set = |t: &mut JumpTable, op: OpCode, gas: u64| t[op.0 as usize].as_mut().unwrap().constant_gas = gas;
    set(&mut t, OpCode::BALANCE, BALANCE_GAS_EIP150);
    set(&mut t, OpCode::EXTCODESIZE, EXTCODE_SIZE_GAS_EIP150);
    set(&mut t, OpCode::SLOAD, SLOAD_GAS_EIP150);
    set(&mut t, OpCode::EXTCODECOPY, EXTCODE_COPY_BASE_EIP150);
    set(&mut t, OpCode::CALL, CALL_GAS_EIP150);
    set(&mut t, OpCode::CALLCODE, CALL_GAS_EIP150);
    set(&mut t, OpCode::DELEGATECALL, CALL_GAS_EIP150);
    t
}

/// newHomesteadInstructionSet returns the frontier and homestead
/// instructions that can be executed during the homestead phase.
pub fn new_homestead_instruction_set() -> JumpTable {
    let mut t = new_frontier_instruction_set();
    t[OpCode::DELEGATECALL.0 as usize] =
        Some(base(op_delegate_call, CALL_GAS_FRONTIER, 6, 1).dyn_gas(gas_delegate_call).mem(memory_delegate_call).returns());
    t
}

macro_rules! push_fns {
    ($($n:literal),*) => { [$(op_push::<$n>),*] };
}
macro_rules! dup_fns {
    ($($n:literal),*) => { [$(op_dup::<$n>),*] };
}
macro_rules! swap_fns {
    ($($n:literal),*) => { [$(op_swap::<$n>),*] };
}

/// newFrontierInstructionSet returns the frontier instructions
/// that can be executed during the frontier phase.
pub fn new_frontier_instruction_set() -> JumpTable {
    let mut t: JumpTable = [None; 256];
    macro_rules! set {
        ($op:ident, $o:expr) => {
            t[OpCode::$op.0 as usize] = Some($o)
        };
    }
    set!(STOP, base(op_stop, 0, 0, 0).halts());
    set!(ADD, base(op_add, GAS_FASTEST_STEP, 2, 1));
    set!(MUL, base(op_mul, GAS_FAST_STEP, 2, 1));
    set!(SUB, base(op_sub, GAS_FASTEST_STEP, 2, 1));
    set!(DIV, base(op_div, GAS_FAST_STEP, 2, 1));
    set!(SDIV, base(op_sdiv, GAS_FAST_STEP, 2, 1));
    set!(MOD, base(op_mod, GAS_FAST_STEP, 2, 1));
    set!(SMOD, base(op_smod, GAS_FAST_STEP, 2, 1));
    set!(ADDMOD, base(op_addmod, GAS_MID_STEP, 3, 1));
    set!(MULMOD, base(op_mulmod, GAS_MID_STEP, 3, 1));
    set!(EXP, base(op_exp, 0, 2, 1).dyn_gas(gas_exp_frontier));
    set!(SIGNEXTEND, base(op_sign_extend, GAS_FAST_STEP, 2, 1));
    set!(LT, base(op_lt, GAS_FASTEST_STEP, 2, 1));
    set!(GT, base(op_gt, GAS_FASTEST_STEP, 2, 1));
    set!(SLT, base(op_slt, GAS_FASTEST_STEP, 2, 1));
    set!(SGT, base(op_sgt, GAS_FASTEST_STEP, 2, 1));
    set!(EQ, base(op_eq, GAS_FASTEST_STEP, 2, 1));
    set!(ISZERO, base(op_iszero, GAS_FASTEST_STEP, 1, 1));
    set!(AND, base(op_and, GAS_FASTEST_STEP, 2, 1));
    set!(XOR, base(op_xor, GAS_FASTEST_STEP, 2, 1));
    set!(OR, base(op_or, GAS_FASTEST_STEP, 2, 1));
    set!(NOT, base(op_not, GAS_FASTEST_STEP, 1, 1));
    set!(BYTE, base(op_byte, GAS_FASTEST_STEP, 2, 1));
    set!(SHA3, base(op_sha3, SHA3_GAS, 2, 1).dyn_gas(gas_sha3).mem(memory_sha3));
    set!(ADDRESS, base(op_address, GAS_QUICK_STEP, 0, 1));
    set!(BALANCE, base(op_balance, BALANCE_GAS_FRONTIER, 1, 1));
    set!(ORIGIN, base(op_origin, GAS_QUICK_STEP, 0, 1));
    set!(CALLER, base(op_caller, GAS_QUICK_STEP, 0, 1));
    set!(CALLVALUE, base(op_call_value, GAS_QUICK_STEP, 0, 1));
    set!(CALLDATALOAD, base(op_call_data_load, GAS_FASTEST_STEP, 1, 1));
    set!(CALLDATASIZE, base(op_call_data_size, GAS_QUICK_STEP, 0, 1));
    set!(CALLDATACOPY, base(op_call_data_copy, GAS_FASTEST_STEP, 3, 0).dyn_gas(gas_call_data_copy).mem(memory_call_data_copy));
    set!(CODESIZE, base(op_code_size, GAS_QUICK_STEP, 0, 1));
    set!(CODECOPY, base(op_code_copy, GAS_FASTEST_STEP, 3, 0).dyn_gas(gas_code_copy).mem(memory_code_copy));
    set!(GASPRICE, base(op_gasprice, GAS_QUICK_STEP, 0, 1));
    set!(EXTCODESIZE, base(op_ext_code_size, EXTCODE_SIZE_GAS_FRONTIER, 1, 1));
    set!(
        EXTCODECOPY,
        base(op_ext_code_copy, EXTCODE_COPY_BASE_FRONTIER, 4, 0).dyn_gas(gas_ext_code_copy).mem(memory_ext_code_copy)
    );
    set!(BLOCKHASH, base(op_blockhash, GAS_EXT_STEP, 1, 1));
    set!(COINBASE, base(op_coinbase, GAS_QUICK_STEP, 0, 1));
    set!(TIMESTAMP, base(op_timestamp, GAS_QUICK_STEP, 0, 1));
    set!(NUMBER, base(op_number, GAS_QUICK_STEP, 0, 1));
    set!(DIFFICULTY, base(op_difficulty, GAS_QUICK_STEP, 0, 1));
    set!(GASLIMIT, base(op_gas_limit, GAS_QUICK_STEP, 0, 1));
    set!(POP, base(op_pop, GAS_QUICK_STEP, 1, 0));
    set!(MLOAD, base(op_mload, GAS_FASTEST_STEP, 1, 1).dyn_gas(gas_mload).mem(memory_mload));
    set!(MSTORE, base(op_mstore, GAS_FASTEST_STEP, 2, 0).dyn_gas(gas_mstore).mem(memory_mstore));
    set!(MSTORE8, base(op_mstore8, GAS_FASTEST_STEP, 2, 0).dyn_gas(gas_mstore8).mem(memory_mstore8));
    set!(SLOAD, base(op_sload, SLOAD_GAS_FRONTIER, 1, 1));
    set!(SSTORE, base(op_sstore, 0, 2, 0).dyn_gas(gas_sstore).writes());
    set!(JUMP, base(op_jump, GAS_MID_STEP, 1, 0).jumps());
    set!(JUMPI, base(op_jumpi, GAS_SLOW_STEP, 2, 0).jumps());
    set!(PC, base(op_pc, GAS_QUICK_STEP, 0, 1));
    set!(MSIZE, base(op_msize, GAS_QUICK_STEP, 0, 1));
    set!(GAS, base(op_gas, GAS_QUICK_STEP, 0, 1));
    set!(JUMPDEST, base(op_jumpdest, JUMPDEST_GAS, 0, 0));

    t[OpCode::PUSH1.0 as usize] = Some(base(op_push1, GAS_FASTEST_STEP, 0, 1));
    let pushes: [ExecutionFunc; 31] =
        push_fns!(2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32);
    for (i, f) in pushes.iter().enumerate() {
        t[0x61 + i] = Some(base(*f, GAS_FASTEST_STEP, 0, 1));
    }
    let dups: [ExecutionFunc; 16] = dup_fns!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
    for (i, f) in dups.iter().enumerate() {
        let n = i + 1;
        t[0x7f + n] = Some(Operation {
            execute: *f,
            constant_gas: GAS_FASTEST_STEP,
            min_stack: min_dup_stack(n),
            max_stack: max_dup_stack(n),
            ..base(*f, 0, 0, 0)
        });
    }
    let swaps: [ExecutionFunc; 16] = swap_fns!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
    for (i, f) in swaps.iter().enumerate() {
        let n = i + 1;
        t[0x8f + n] = Some(Operation {
            execute: *f,
            constant_gas: GAS_FASTEST_STEP,
            min_stack: min_swap_stack(n + 1),
            max_stack: max_swap_stack(n + 1),
            ..base(*f, 0, 0, 0)
        });
    }
    let logs: [(ExecutionFunc, GasFunc); 5] = [
        (op_log::<0>, gas_log::<0>),
        (op_log::<1>, gas_log::<1>),
        (op_log::<2>, gas_log::<2>),
        (op_log::<3>, gas_log::<3>),
        (op_log::<4>, gas_log::<4>),
    ];
    for (i, (f, g)) in logs.iter().enumerate() {
        t[0xa0 + i] = Some(base(*f, 0, i + 2, 0).dyn_gas(*g).mem(memory_log).writes());
    }
    set!(CREATE, base(op_create, CREATE_GAS, 3, 1).dyn_gas(gas_create).mem(memory_create).writes().returns());
    set!(CALL, base(op_call, CALL_GAS_FRONTIER, 7, 1).dyn_gas(gas_call).mem(memory_call).returns());
    set!(CALLCODE, base(op_call_code, CALL_GAS_FRONTIER, 7, 1).dyn_gas(gas_call_code).mem(memory_call).returns());
    set!(RETURN, base(op_return, 0, 2, 0).dyn_gas(gas_return).mem(memory_return).halts());
    set!(SELFDESTRUCT, base(op_suicide, 0, 1, 0).dyn_gas(gas_selfdestruct).halts().writes());
    t
}

/// Computes the derived `plain` flag of every operation. Must be re-run after a table is modified.
pub fn finalize(mut t: JumpTable) -> JumpTable {
    for o in t.iter_mut().flatten() {
        o.plain = o.dynamic_gas.is_none() && o.memory_size.is_none() && !o.writes;
    }
    t
}
