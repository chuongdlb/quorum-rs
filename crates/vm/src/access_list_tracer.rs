//! Port of `core/vm/access_list_tracer.go`.

use crate::errors::VmError;
use crate::evm::Evm;
use crate::ext::{AccessList, AccessTuple};
use crate::interpreter::ScopeContext;
use crate::logger::Tracer;
use crate::opcodes::OpCode;
use quorum_common::{Address, Hash, U256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

/// accessList is an accumulator for the set of accounts and storage slots an EVM
/// contract execution touches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AccessListAcc(BTreeMap<Address, BTreeSet<Hash>>);

impl AccessListAcc {
    /// addAddress adds an address to the accesslist.
    fn add_address(&mut self, address: Address) {
        // Set address if not previously present
        self.0.entry(address).or_default();
    }

    /// addSlot adds a storage slot to the accesslist.
    fn add_slot(&mut self, address: Address, slot: Hash) {
        // Set address if not previously present and set the slot on the surely existent storage set
        self.0.entry(address).or_default().insert(slot);
    }

    /// accesslist converts the accesslist to a types.AccessList.
    fn access_list(&self) -> AccessList {
        let mut acl = Vec::with_capacity(self.0.len());
        for (addr, slots) in &self.0 {
            acl.push(AccessTuple { address: *addr, storage_keys: slots.iter().copied().collect() });
        }
        AccessList(acl)
    }
}

/// AccessListTracer is a tracer that accumulates touched accounts and storage
/// slots into an internal set.
pub struct AccessListTracer {
    excl: HashSet<Address>, // Set of account to exclude from the list
    list: AccessListAcc,    // Set of accounts and storage slots touched
}

impl AccessListTracer {
    /// NewAccessListTracer creates a new tracer that can generate AccessLists.
    /// An optional AccessList can be specified to occupy slots and addresses in
    /// the resulting accesslist.
    pub fn new(acl: &AccessList, from: Address, to: Address, precompiles: &[Address]) -> AccessListTracer {
        let mut excl = HashSet::new();
        excl.insert(from);
        excl.insert(to);
        for addr in precompiles {
            excl.insert(*addr);
        }
        let mut list = AccessListAcc::default();
        for al in acl.iter() {
            if !excl.contains(&al.address) {
                list.add_address(al.address);
            }
            for slot in &al.storage_keys {
                list.add_slot(al.address, *slot);
            }
        }
        AccessListTracer { excl, list }
    }

    /// AccessList returns the current accesslist maintained by the tracer.
    pub fn access_list(&self) -> AccessList {
        self.list.access_list()
    }

    /// Equal returns if the content of two access list traces are equal.
    pub fn equal(&self, other: &AccessListTracer) -> bool {
        self.list == other.list
    }
}

impl Tracer for AccessListTracer {
    fn capture_start(&mut self, _env: &Evm, _from: &Address, _to: &Address, _create: bool, _input: &[u8], _gas: u64, _value: &U256) {}

    /// CaptureState captures all opcodes that touch storage or addresses and adds them to the accesslist.
    fn capture_state(
        &mut self,
        _env: &Evm,
        _pc: u64,
        op: OpCode,
        _gas: u64,
        _cost: u64,
        scope: &ScopeContext<'_>,
        _r_data: &[u8],
        _depth: i32,
        _err: Option<&VmError>,
    ) {
        let stack = &scope.stack;
        if (op == OpCode::SLOAD || op == OpCode::SSTORE) && stack.len() >= 1 {
            let slot = crate::common::to_hash(stack.back(0));
            self.list.add_slot(scope.contract.address(), slot);
        }
        if (op == OpCode::EXTCODECOPY || op == OpCode::EXTCODEHASH || op == OpCode::EXTCODESIZE || op == OpCode::BALANCE || op == OpCode::SELFDESTRUCT)
            && stack.len() >= 1
        {
            let addr = crate::common::to_address(stack.back(0));
            if !self.excl.contains(&addr) {
                self.list.add_address(addr);
            }
        }
        if (op == OpCode::DELEGATECALL || op == OpCode::CALL || op == OpCode::STATICCALL || op == OpCode::CALLCODE) && stack.len() >= 5 {
            let addr = crate::common::to_address(stack.back(1));
            if !self.excl.contains(&addr) {
                self.list.add_address(addr);
            }
        }
    }

    fn capture_fault(&mut self, _env: &Evm, _pc: u64, _op: OpCode, _gas: u64, _cost: u64, _scope: &ScopeContext<'_>, _depth: i32, _err: &VmError) {}

    fn capture_end(&mut self, _output: &[u8], _gas_used: u64, _t: Duration, _err: Option<&VmError>) {}
}
