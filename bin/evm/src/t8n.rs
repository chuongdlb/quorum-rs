//! `cmd/evm/internal/t8ntool`.
use crate::cli::{flag, FlagDef, Flags, Kind};
use crate::{AppError, Ctx};

pub const FLAGS: &[FlagDef] = &[
    flag("trace", Kind::Bool),
    flag("trace.nomemory", Kind::Bool),
    flag("trace.nostack", Kind::Bool),
    flag("trace.noreturndata", Kind::Bool),
    flag("output.basedir", Kind::Str),
    flag("output.alloc", Kind::Str),
    flag("output.result", Kind::Str),
    flag("output.body", Kind::Str),
    flag("input.alloc", Kind::Str),
    flag("input.env", Kind::Str),
    flag("input.txs", Kind::Str),
    flag("state.fork", Kind::Str),
    flag("state.chainid", Kind::Int64),
    flag("state.reward", Kind::Int64),
    flag("verbosity", Kind::Int),
];

pub fn main(_ctx: &Ctx, _f: &Flags) -> Result<(), AppError> {
    Err(AppError::new("transition: not yet implemented"))
}
