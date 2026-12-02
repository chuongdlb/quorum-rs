//! Port of `core/rawdb`: low level database accessors and schema.
//!
//! Block-typed accessors (`accessors_chain.go`, `accessors_indexes.go`, `chain_iterator.go`,
//! the receipt/bloom parts of `database_quorum.go`, ...) depend on `core/types` and are
//! added once `quorum-types` exists.

mod accessors_chain;
mod accessors_state;
mod database;
mod freezer;
mod freezer_table;
mod quorum;
mod schema;
mod table;
mod tablewriter;

pub use accessors_chain::*;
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
