//! Port of `core/vm/interpreter.go`.
//!
//! In Go the interpreter is a separate object holding the `EVM`; here its state
//! (`readOnly`, `returnData`, the jump table) lives in [`Evm`] and the run loop is
//! [`Evm::run_interpreter`].

use crate::contract::Contract;
use crate::errors::VmError;
use crate::evm::Evm;
use crate::jump_table::{instruction_set_for_rules, ExecutionFunc, JumpTable, OpResult, Operation};
use crate::logger::SharedTracer;
use crate::memory::Memory;
use crate::opcodes::OpCode;
use crate::stack::Stack;
use quorum_params::Rules;
use std::sync::Arc;

/// Config are the configuration options for the Interpreter
#[derive(Clone, Default)]
pub struct Config {
    /// Enables debugging
    pub debug: bool,
    /// Opcode logger
    pub tracer: Option<SharedTracer>,
    /// Disables call, callcode, delegate call and create
    pub no_recursion: bool,
    /// Enables recording of SHA3/keccak preimages
    pub enable_preimage_recording: bool,

    /// EVM instruction table, automatically populated if unset
    pub jump_table: Option<Arc<JumpTable>>,

    /// External EWASM interpreter options
    pub ewasm_interpreter: String,
    /// External EVM interpreter options
    pub evm_interpreter: String,

    /// Additional EIPS that are to be enabled
    pub extra_eips: Vec<i32>,

    pub apply_on_party_override: Option<String>,
}

/// ScopeContext contains the things that are per-call, such as stack and memory,
/// but not transients like pc and gas
pub struct ScopeContext<'a> {
    pub memory: Memory,
    pub stack: Stack,
    pub contract: &'a mut Contract,
}

/// Chooses the instruction set for the rules (the `NewEVMInterpreter` prologue).
pub(crate) fn select_jump_table(rules: &Rules, cfg: &mut Config) -> Arc<JumpTable> {
    // We use the STOP instruction whether to see
    // the jump table was initialised. If it was not
    // we'll set the default jump table.
    if let Some(jt) = &cfg.jump_table {
        if jt[OpCode::STOP.0 as usize].is_some() {
            return Arc::clone(jt);
        }
    }
    let base = instruction_set_for_rules(rules);
    if cfg.extra_eips.is_empty() {
        return base;
    }
    let mut jt: JumpTable = *base;
    let mut i = 0;
    while i < cfg.extra_eips.len() {
        let eip = cfg.extra_eips[i];
        if let Err(e) = crate::eips::enable_eip(eip, &mut jt) {
            // Disable it, so caller can check if it's activated or not
            cfg.extra_eips.remove(i);
            eprintln!("EIP activation failed eip={} error={}", eip, e);
        } else {
            i += 1;
        }
    }
    Arc::new(crate::jump_table::finalize(jt))
}

impl Evm {
    /// Run loops and evaluates the contract's code with the given input data and returns
    /// the return byte-slice and an error if one occurred.
    ///
    /// It's important to note that any errors returned by the interpreter should be
    /// considered a revert-and-consume-all-gas operation except for
    /// ErrExecutionReverted which means revert-and-keep-gas-left.
    pub fn run_interpreter(&mut self, contract: &mut Contract, input: &[u8], read_only: bool) -> (Vec<u8>, Option<VmError>) {
        // Increment the call depth which is restricted to 1024
        self.depth += 1;

        // Make sure the readOnly is only set if we aren't in readOnly yet.
        // This also makes sure that the readOnly flag isn't removed for child calls.
        let mut reset_read_only = false;
        if read_only && !self.interp_read_only {
            self.interp_read_only = true;
            reset_read_only = true;
        }

        // Reset the previous call's return data. It's unimportant to preserve the old buffer
        // as every returning call will return new data anyway.
        self.return_data = Vec::new();

        let result = if contract.code.is_empty() {
            // Don't bother with the execution if there's no code.
            (Vec::new(), None)
        } else {
            if self.vm_config.debug {
                self.run_loop::<true>(contract, input)
            } else {
                self.run_loop::<false>(contract, input)
            }
        };

        if reset_read_only {
            self.interp_read_only = false;
        }
        self.depth -= 1;
        result
    }

    fn run_loop<const DEBUG: bool>(&mut self, contract: &mut Contract, input: &[u8]) -> (Vec<u8>, Option<VmError>) {
        // SAFETY: `input` outlives this call and is reset below before the borrow ends
        contract.input = unsafe { crate::contract::Input::borrow(input) };
        let r = self.run_loop_inner::<DEBUG>(contract);
        contract.input = crate::contract::Input::empty();
        r
    }

    fn run_loop_inner<const DEBUG: bool>(&mut self, contract: &mut Contract) -> (Vec<u8>, Option<VmError>) {
        let stack = self.take_stack();
        let mut scope = ScopeContext { memory: Memory::new(), stack, contract };
        let jt_arc = Arc::clone(&self.jump_table);
        let jt: &JumpTable = &jt_arc;
        // The code never changes while the contract runs: hoist the slice out of the loop.
        let code_arc = Arc::clone(&scope.contract.code);
        let code: &[u8] = code_arc.as_slice();
        let debug = DEBUG;

        // For optimisation reason we're using uint64 as the program counter.
        // It's theoretically possible to go above 2^64. The YP defines the PC
        // to be uint256. Practically much less so feasible.
        let mut pc: u64 = 0; // program counter
        let mut op = OpCode::STOP; // current opcode
        // copies used by tracer (`cost`, `pcCopy`, `gasCopy`, `logged` of Go; only maintained when tracing)
        let mut cost: u64 = 0;
        let mut pc_copy: u64 = 0; // needed for the deferred Tracer
        let mut gas_copy: u64 = 0; // for Tracer to log gas remaining before execution
        let mut logged = false; // deferred Tracer should ignore already logged steps
        let read_only_rules = self.chain_rules.is_byzantium;

        // The Interpreter main run loop (contextual). This loop runs until either an
        // explicit STOP, RETURN or SELFDESTRUCT is executed, an error occurred during
        // the execution of one of the operations or until the done flag is set by the
        // parent context.
        // Both flags only change while a child frame runs and are restored before it returns, so
        // they are constant for the lifetime of this loop.
        let fast = !self.custom_jump_table;
        let ro_any = self.quorum_read_only || self.interp_read_only;
        let mut steps: u32 = 0;
        let (ret, err): (Vec<u8>, Option<VmError>) = 'run: loop {
            steps += 1;
            if steps == 1000 {
                steps = 0;
                if self.aborted() {
                    break (Vec::new(), None);
                }
            }
            if debug {
                // Capture pre-execution values for tracing.
                logged = false;
                pc_copy = pc;
                gas_copy = scope.contract.gas;
            }

            // Get the operation from the jump table and validate the stack to ensure there are
            // enough stack items available to perform the operation.
            op = OpCode(if (pc as usize) < code.len() { code[pc as usize] } else { 0 });
            let operation = match &jt[op.0 as usize] {
                Some(o) => o,
                None => break (Vec::new(), Some(VmError::InvalidOpCode(op))),
            };
            // Validate stack
            let s_len = scope.stack.len();
            if s_len < operation.min_stack || s_len > operation.max_stack {
                break (Vec::new(), Some(stack_error(s_len, operation)));
            }

            if !operation.plain || ro_any {
                // Read-only checks, static gas, memory sizing and dynamic gas (everything between
                // stack validation and the trace call in the Go loop).
                if let Err(e) = self.pre_execute_slow(&mut scope, operation, op, read_only_rules, &mut cost) {
                    break (Vec::new(), Some(e));
                }
            } else {
                // Static portion of gas
                if debug {
                    cost = operation.constant_gas; // For tracing
                }
                if !scope.contract.use_gas(operation.constant_gas) {
                    if !debug {
                        cost = operation.constant_gas;
                    }
                    break (Vec::new(), Some(VmError::OutOfGas));
                }
            }

            if debug {
                self.trace_state(pc, op, gas_copy, cost, &scope, None);
                logged = true;
            }

            // execute the operation
            if let Err(e) = dispatch(fast, op, operation.execute, &mut pc, self, &mut scope) {
                break 'run (Vec::new(), Some(e));
            }
            if !(operation.returns || operation.reverts || operation.halts) {
                if !operation.jumps {
                    pc += 1;
                }
                continue;
            }
            // if the operation clears the return data (e.g. it has returning data)
            // set the last return to the result of the operation.
            let res = std::mem::take(&mut self.op_ret);
            let res = if operation.returns && !operation.reverts {
                self.return_data = res;
                Vec::new()
            } else {
                res
            };

            if operation.reverts {
                break (res, Some(VmError::ExecutionReverted));
            } else if operation.halts {
                break (res, None);
            } else if !operation.jumps {
                pc += 1;
            }
        };

        if debug {
            if let Some(err) = &err {
                if !logged {
                    self.trace_state(pc_copy, op, gas_copy, cost, &scope, Some(err));
                } else if let Some(t) = &self.vm_config.tracer {
                    t.lock().unwrap().capture_fault(self, pc_copy, op, gas_copy, cost, &scope, self.depth, err);
                }
            }
        }
        // Don't move this deferred function: the capture needs the stacks before
        // they are returned to the pool.
        let ScopeContext { stack, .. } = scope;
        self.return_stack(stack);
        (ret, err)
    }

    /// The part of the Go loop between the stack validation and the `CaptureState` call for
    /// operations that are not plain: read-only enforcement, the static gas, the memory size
    /// calculation / expansion and the dynamic gas. `cost` is what Go's `cost` variable holds when
    /// the step fails or is traced.
    #[inline(never)]
    fn pre_execute_slow(
        &mut self,
        scope: &mut ScopeContext<'_>,
        operation: &Operation,
        op: OpCode,
        read_only_rules: bool,
        cost: &mut u64,
    ) -> Result<(), VmError> {
        if self.quorum_read_only && operation.writes {
            return Err(VmError::other("VM in read-only mode. Mutating opcode prohibited"));
        }
        // If the operation is valid, enforce write restrictions
        if self.interp_read_only && read_only_rules {
            // If the interpreter is operating in readonly mode, make sure no
            // state-modifying operation is performed. The 3rd stack item
            // for a call operation is the value. Transferring value from one
            // account to the others means the state is modified and should also
            // return with an error.
            if operation.writes || (op == OpCode::CALL && !scope.stack.back(2).is_zero()) {
                return Err(VmError::WriteProtection);
            }
        }
        // Static portion of gas
        *cost = operation.constant_gas; // For tracing
        if !scope.contract.use_gas(operation.constant_gas) {
            return Err(VmError::OutOfGas);
        }

        let mut memory_size: u64 = 0;
        // calculate the new memory size and expand the memory to fit
        // the operation
        // Memory check needs to be done prior to evaluating the dynamic gas portion,
        // to detect calculation overflows
        if let Some(mem_fn) = operation.memory_size {
            let (mem_size, overflow) = mem_fn(&scope.stack);
            if overflow {
                return Err(VmError::GasUintOverflow);
            }
            // memory is expanded in words of 32 bytes. Gas
            // is also calculated in words.
            let (m, overflow) = crate::common::to_word_size(mem_size).overflowing_mul(32);
            if overflow {
                return Err(VmError::GasUintOverflow);
            }
            memory_size = m;
        }
        // Dynamic portion of gas
        // consume the gas and return an error if not enough gas is available.
        // cost is explicitly set so that the capture state defer method can get the proper cost
        if let Some(dyn_fn) = operation.dynamic_gas {
            let dynamic = dyn_fn(self, scope, memory_size);
            let (dynamic_cost, failed) = match dynamic {
                Ok(c) => (c, false),
                Err(_) => (0, true),
            };
            *cost = cost.wrapping_add(dynamic_cost); // total cost, for debug tracing
            if failed || !scope.contract.use_gas(dynamic_cost) {
                return Err(VmError::OutOfGas);
            }
        }
        if memory_size > 0 {
            scope.memory.resize(memory_size);
        }
        Ok(())
    }

    fn trace_state(&self, pc: u64, op: OpCode, gas: u64, cost: u64, scope: &ScopeContext<'_>, err: Option<&VmError>) {
        if let Some(t) = &self.vm_config.tracer {
            t.lock().unwrap().capture_state(self, pc, op, gas, cost, scope, &self.return_data, self.depth, err);
        }
    }
}

#[cold]
#[inline(never)]
fn stack_error(s_len: usize, operation: &Operation) -> VmError {
    if s_len < operation.min_stack {
        VmError::StackUnderflow { stack_len: s_len as u32, required: operation.min_stack as u32 }
    } else {
        VmError::StackOverflow { stack_len: s_len as u32, limit: operation.max_stack as u32 }
    }
}

/// Executes `op`. The hottest state-free opcodes are dispatched with a direct (inlinable) call
/// instead of through the jump table's function pointer. Every one of them is the function the
/// jump table holds for that opcode in every fork (EIP activators only change gas and add
/// opcodes). With a caller-supplied jump table (`fast == false`) the table's own function is used.
#[inline(always)]
fn dispatch(fast: bool, op: OpCode, execute: ExecutionFunc, pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    use crate::instructions::*;
    macro_rules! n_arms {
        ($n:expr, $f:ident, [$($i:literal),*]) => {
            match $n { $($i => $f::<$i>(pc, evm, scope),)* _ => execute(pc, evm, scope) }
        };
    }
    if !fast {
        return execute(pc, evm, scope);
    }
    match op.0 {
        0x01 => op_add(pc, evm, scope),
        0x03 => op_sub(pc, evm, scope),
        0x09 => op_mulmod(pc, evm, scope),
        0x10 => op_lt(pc, evm, scope),
        0x11 => op_gt(pc, evm, scope),
        0x14 => op_eq(pc, evm, scope),
        0x15 => op_iszero(pc, evm, scope),
        0x16 => op_and(pc, evm, scope),
        0x20 => op_sha3(pc, evm, scope),
        0x50 => op_pop(pc, evm, scope),
        0x52 => op_mstore(pc, evm, scope),
        0x55 => op_sstore(pc, evm, scope),
        0x56 => op_jump(pc, evm, scope),
        0x57 => op_jumpi(pc, evm, scope),
        0x5b => op_jumpdest(pc, evm, scope),
        0x60 => op_push1(pc, evm, scope),
        0x7f => op_push::<32>(pc, evm, scope),
        0x80..=0x8f => n_arms!(op.0 - 0x7f, op_dup, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
        0x90..=0x9f => n_arms!(op.0 - 0x8f, op_swap, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
        0xf3 => op_return(pc, evm, scope),
        _ => execute(pc, evm, scope),
    }
}
