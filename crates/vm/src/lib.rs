//! Port of GoQuorum `core/vm`: the EVM, its interpreter, instruction sets, precompiled
//! contracts and tracers, including all the Quorum additions (dual public/private state,
//! privacy marker precompile, read-only enforcement, affected contract tracking).

pub mod access_list_tracer;
pub mod analysis;
pub mod common;
pub mod contract;
pub mod contracts;
pub mod contracts_quorum;
pub mod eips;
pub mod errors;
pub mod evm;
pub mod ext;
pub mod gas;
pub mod gas_table;
pub mod instructions;
pub mod interface;
pub mod interpreter;
pub mod jump_table;
pub mod logger;
pub mod memory;
pub mod memstate;
pub mod memory_table;
pub mod merkle;
pub mod opcodes;
pub mod operations_acl;
pub mod precompiles;
pub mod privacy;
pub mod runtime;
pub mod stack;
pub mod uint;

pub use contract::{AccountRef, Contract, ContractRef};
pub use errors::VmError;
pub use evm::{AffectedReason, BlockContext, Evm, TxContext};
pub use interface::{StateDB, StateError};
pub use interpreter::{Config, ScopeContext};
pub use logger::{JsonLogger, LogConfig, StructLog, StructLogger, Tracer};
pub use opcodes::OpCode;
