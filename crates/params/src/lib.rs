//! Port of GoQuorum `params`: protocol constants, chain configuration (including every
//! Quorum addition), version strings, bootnodes and the DAO fork data.
//!
//! API notes for consumers:
//! - Go `*big.Int` block numbers are [`U256`]; an absent (`nil`) fork block is `Option<U256>`.
//! - The `IsXxx(num)` predicates take `&U256`.
//! - Go exported variables (`MainnetChainConfig`, ...) are `LazyLock` statics with
//!   SCREAMING_SNAKE_CASE names; deref them to get the `ChainConfig`.

mod bootnodes;
mod config;
mod dao;
mod denomination;
mod errors;
mod gojson;
mod network_params;
mod protocol_params;
mod quorum;
mod version;

pub use bootnodes::*;
pub use config::*;
pub use dao::*;
pub use denomination::*;
pub use errors::*;
pub use network_params::*;
pub use protocol_params::*;
pub use quorum::*;
pub use version::*;
pub use quorum_common::U256;

#[cfg(test)]
mod config_tests;
