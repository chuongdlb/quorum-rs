//! Port of `core/vm/errors.go`. Error strings are identical to Go: they surface in RPC.

use crate::opcodes::OpCode;
use std::borrow::Cow;
use std::fmt;

/// An EVM execution error. Equality mirrors Go's pointer comparison of the sentinel errors
/// (`err == ErrExecutionReverted`); the dynamic variants compare by value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmError {
    OutOfGas,
    CodeStoreOutOfGas,
    Depth,
    InsufficientBalance,
    ContractAddressCollision,
    ExecutionReverted,
    MaxCodeSizeExceeded,
    InvalidJump,
    WriteProtection,
    ReturnDataOutOfBounds,
    GasUintOverflow,
    ReadOnlyValueTransfer,
    NoCompatibleInterpreter,
    /// `ErrStackUnderflow`.
    StackUnderflow { stack_len: u32, required: u32 },
    /// `ErrStackOverflow`.
    StackOverflow { stack_len: u32, limit: u32 },
    /// `ErrInvalidOpCode`.
    InvalidOpCode(OpCode),
    /// Any other error (Go `errors.New` / `fmt.Errorf`), compared by text.
    Other(Box<Cow<'static, str>>),
}

impl VmError {
    pub fn other(s: impl Into<Cow<'static, str>>) -> VmError {
        VmError::Other(Box::new(s.into()))
    }
}

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VmError::OutOfGas => f.write_str("out of gas"),
            VmError::CodeStoreOutOfGas => f.write_str("contract creation code storage out of gas"),
            VmError::Depth => f.write_str("max call depth exceeded"),
            VmError::InsufficientBalance => f.write_str("insufficient balance for transfer"),
            VmError::ContractAddressCollision => f.write_str("contract address collision"),
            VmError::ExecutionReverted => f.write_str("execution reverted"),
            VmError::MaxCodeSizeExceeded => f.write_str("max code size exceeded"),
            VmError::InvalidJump => f.write_str("invalid jump destination"),
            VmError::WriteProtection => f.write_str("write protection"),
            VmError::ReturnDataOutOfBounds => f.write_str("return data out of bounds"),
            VmError::GasUintOverflow => f.write_str("gas uint64 overflow"),
            VmError::ReadOnlyValueTransfer => f.write_str("VM in read-only mode. Value transfer prohibited."),
            VmError::NoCompatibleInterpreter => f.write_str("no compatible interpreter"),
            VmError::StackUnderflow { stack_len, required } => {
                write!(f, "stack underflow ({} <=> {})", stack_len, required)
            }
            VmError::StackOverflow { stack_len, limit } => {
                write!(f, "stack limit reached {} ({})", stack_len, limit)
            }
            VmError::InvalidOpCode(op) => write!(f, "invalid opcode: {}", op),
            VmError::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for VmError {}
