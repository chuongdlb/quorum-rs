//! Port of `core/rawdb`: low level database accessors and schema.
//!
//! Block-typed accessors (`accessors_chain.go`, `accessors_indexes.go`, `chain_iterator.go`,
//! the receipt/bloom parts of `database_quorum.go`, ...) depend on `core/types` and are
//! added once `quorum-types` exists.

mod accessors_chain;
mod accessors_chain_blocks;
mod accessors_indexes;
mod accessors_metadata;
mod accessors_snapshot;
mod chain_iterator;
mod database_blocks_quorum;
mod accessors_state;
mod database;
mod freezer;
mod freezer_table;
mod quorum;
mod schema;
mod table;
mod tablewriter;

#[cfg(test)]
mod accessors_chain_blocks_tests;
#[cfg(test)]
mod accessors_indexes_tests;
#[cfg(test)]
mod chain_iterator_tests;
#[cfg(test)]
mod chain_test_util;
#[cfg(test)]
mod interop_tests;

pub use accessors_chain::*;
pub use accessors_chain_blocks::*;
pub use accessors_indexes::*;
pub use accessors_metadata::*;
pub use accessors_snapshot::*;
pub use chain_iterator::*;
pub use database_blocks_quorum::*;
pub use accessors_state::*;
pub use database::*;
pub use freezer::*;
pub use freezer_table::*;
pub use quorum::*;
pub use schema::*;
pub use table::*;

/// Go `log.Crit`: report a fatal database failure and terminate the process.
pub(crate) fn crit(msg: &str, err: &crate::Error) -> ! {
    eprintln!("CRIT  {msg} err={err}");
    std::process::exit(1)
}
