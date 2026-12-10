//! Port of `core/vm/contract.go`.

use crate::analysis::{code_bitmap, code_segment, BitVec};
use crate::interface::Code;
use crate::opcodes::OpCode;
use quorum_common::{Address, Hash, U256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Aggregated JUMPDEST analysis results, shared by the contracts of one call tree.
pub type JumpDests = Rc<RefCell<HashMap<Hash, Rc<BitVec>>>>;

/// ContractRef is a reference to the contract's backing object.
pub trait ContractRef {
    fn address(&self) -> Address;
    /// The backing `Contract` when the reference is one (Go: `caller.(*Contract)`).
    fn as_contract(&self) -> Option<&Contract> {
        None
    }
}

/// AccountRef implements ContractRef.
///
/// Account references are used during EVM initialisation and
/// it's primary use is to fetch addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountRef(pub Address);

impl ContractRef for AccountRef {
    fn address(&self) -> Address {
        self.0
    }
}

/// Contract represents an ethereum contract in the state database. It contains
/// the contract code, calling arguments. Contract implements ContractRef
pub struct Contract {
    /// CallerAddress is the result of the caller which initialised this
    /// contract. However when the "call method" is delegated this value
    /// needs to be initialised to that of the caller's caller.
    pub caller_address: Address,
    self_addr: Address,

    jumpdests: JumpDests,            // Aggregated result of JUMPDEST analysis.
    analysis: Option<Rc<BitVec>>,    // Locally cached result of JUMPDEST analysis

    pub code: Code,
    pub code_hash: Hash,
    pub code_addr: Option<Address>,
    pub input: Input,

    pub gas: u64,
    value: U256,
}

impl ContractRef for Contract {
    fn address(&self) -> Address {
        self.self_addr
    }
    fn as_contract(&self) -> Option<&Contract> {
        Some(self)
    }
}

impl Contract {
    /// NewContract returns a new contract environment for the execution of EVM.
    /// `jumpdests` is the analysis cache of the call tree.
    pub fn new(caller: &dyn ContractRef, object: Address, value: U256, gas: u64, jumpdests: &JumpDests) -> Contract {
        Contract {
            caller_address: caller.address(),
            self_addr: object,
            jumpdests: Rc::clone(jumpdests),
            analysis: None,
            code: crate::interface::empty_code(),
            code_hash: Hash::ZERO,
            code_addr: None,
            input: Input::empty(),
            gas,
            value,
        }
    }

    #[inline]
    pub fn valid_jumpdest(&mut self, dest: &U256) -> bool {
        let (udest, overflow) = crate::common::u64_overflow(dest);
        // PC cannot go beyond len(code) and certainly can't be bigger than 63bits.
        // Don't bother checking for JUMPDEST in that case.
        if overflow || udest >= self.code.len() as u64 {
            return false;
        }
        // Only JUMPDESTs allowed for destinations
        if OpCode(self.code[udest as usize]) != OpCode::JUMPDEST {
            return false;
        }
        self.is_code(udest)
    }

    /// isCode returns true if the provided PC location is an actual opcode, as
    /// opposed to a data-segment following a PUSHN operation.
    pub fn is_code(&mut self, udest: u64) -> bool {
        // Do we already have an analysis laying around?
        if let Some(a) = &self.analysis {
            return code_segment(a, udest);
        }
        // Do we have a contract hash already?
        // If we do have a hash, that means it's a 'regular' contract. For regular
        // contracts (not temporary initcode), we store the analysis in a map
        if self.code_hash != Hash::ZERO {
            // Does parent context have the analysis?
            let existing = self.jumpdests.borrow().get(&self.code_hash).cloned();
            let analysis = match existing {
                Some(a) => a,
                None => {
                    // Do the analysis and save in parent context
                    let a = Rc::new(code_bitmap(&self.code));
                    self.jumpdests.borrow_mut().insert(self.code_hash, Rc::clone(&a));
                    a
                }
            };
            // Also stash it in current contract for faster access
            let r = code_segment(&analysis, udest);
            self.analysis = Some(analysis);
            return r;
        }
        // We don't have the code hash, most likely a piece of initcode not already
        // in state trie. In that case, we do an analysis, and save it locally, so
        // we don't have to recalculate it for every JUMP instruction in the execution
        // However, we don't save it within the parent context
        let a = Rc::new(code_bitmap(&self.code));
        let r = code_segment(&a, udest);
        self.analysis = Some(a);
        r
    }

    /// AsDelegate sets the contract to be a delegate call and returns the current
    /// contract (for chaining calls). `caller` must be a `Contract` (as in Go).
    pub fn as_delegate(mut self, caller: &dyn ContractRef) -> Contract {
        let parent = caller.as_contract().expect("caller must, at all times be a contract");
        self.caller_address = parent.caller_address;
        self.value = parent.value;
        self
    }

    /// GetOp returns the n'th element in the contract's byte array
    #[inline]
    pub fn get_op(&self, n: u64) -> OpCode {
        OpCode(self.get_byte(n))
    }

    /// GetByte returns the n'th byte in the contract's byte array
    #[inline(always)]
    pub fn get_byte(&self, n: u64) -> u8 {
        if n < self.code.len() as u64 {
            self.code[n as usize]
        } else {
            0
        }
    }

    /// Caller returns the caller of the contract.
    ///
    /// Caller will recursively call caller when the contract is a delegate
    /// call, including that of caller's caller.
    #[inline]
    pub fn caller(&self) -> Address {
        self.caller_address
    }

    /// UseGas attempts the use gas and subtracts it and returns true on success
    #[inline(always)]
    pub fn use_gas(&mut self, gas: u64) -> bool {
        if self.gas < gas {
            return false;
        }
        self.gas -= gas;
        true
    }

    /// Address returns the contracts address
    #[inline]
    pub fn address(&self) -> Address {
        self.self_addr
    }

    /// Value returns the contract's value (sent to it from it's caller)
    #[inline]
    pub fn value(&self) -> &U256 {
        &self.value
    }

    /// SetCallCode sets the code of the contract and address of the backing data object
    pub fn set_call_code(&mut self, addr: Address, hash: Hash, code: Code) {
        self.code = code;
        self.code_hash = hash;
        self.code_addr = Some(addr);
    }

    /// SetCodeOptionalHash can be used to provide code, but it's optional to provide hash.
    /// In case hash is not provided, the jumpdest analysis will not be saved to the parent context
    pub fn set_code_optional_hash(&mut self, addr: Address, code: Code, hash: Hash) {
        self.code = code;
        self.code_hash = hash;
        self.code_addr = Some(addr);
    }
}

/// The call data of a running contract. Go aliases the caller's memory (`args := GetPtr(...)`);
/// copying it (as `Vec<u8>` would) makes deeply nested calls with large arguments cost an extra
/// copy per frame (static_Call1MB1024Calldepth: 1 GiB of copies). The slice is only borrowed for
/// the duration of `Evm::run_interpreter` (see `Input::borrow`), which resets it afterwards.
#[derive(Clone, Copy)]
pub struct Input {
    ptr: *const u8,
    len: usize,
}

impl Input {
    pub fn empty() -> Input {
        Input { ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(), len: 0 }
    }

    /// # Safety
    /// `s` must stay valid and unmodified until the input is replaced by `Input::empty()` (the
    /// interpreter guarantees this: the slice is a parameter of the running `run_interpreter`).
    pub unsafe fn borrow(s: &[u8]) -> Input {
        Input { ptr: s.as_ptr(), len: s.len() }
    }
}

impl std::ops::Deref for Input {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: see `Input::borrow`
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}
