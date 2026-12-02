//! Port of GoQuorum `consensus/istanbul`: the IBFT and QBFT consensus engines.
//!
//! Layout (Go package -> module):
//!
//! * `istanbul` (types.go, config.go, validator.go, utils.go, events.go, errors.go,
//!   backend.go, core.go, engine.go) -> [`types`], [`config`], [`validator`], [`utils`],
//!   [`events`], [`errors`], [`backend`]
//! * `istanbul/common` -> [`common`]

pub mod api;
pub mod backend;
pub mod backend_snapshot;
pub mod istanbul_backend;
pub mod lru;
pub mod common;
pub mod contract;
pub mod config;
pub mod engine_util;
pub mod errors;
pub mod ibft_engine;
pub mod events;
pub mod ibft_core;
pub mod ibft_types;
pub mod prque;
pub mod qbft_core;
pub mod qbft_engine;
pub mod qbft_types;
pub mod types;
pub mod utils;
pub mod validator;

#[cfg(test)]
mod tests;

pub use backend::{Backend, Core, IstanbulEngine, VerifyResult};
pub use config::{Config, ContractCaller};
pub use events::{EventMux, FinalCommittedEvent, MessageEvent, RequestEvent, Subscription};
pub use types::{Preprepare, Proposal, Request, Subject, View};
pub use validator::{
    extract_validators, new_set, sorted_addresses, valid_extra_data, DefaultSet, ProposerPolicy, ProposerPolicyId, SortBy,
    Validator, ValidatorSet, ROUND_ROBIN, STICKY,
};

/// Go reports a struct that runs out of elements as the typed "too few elements for T"; the
/// bare `TooFewElements` of `ListDecoder` means "end of the enclosing list" to `decode_vec`.
/// Decoders of this crate map it to the typed error so that malformed *elements* are errors.
pub(crate) trait Typed<T> {
    fn typed(self, name: &'static str) -> quorum_rlp::Result<T>;
}

impl<T> Typed<T> for quorum_rlp::Result<T> {
    fn typed(self, name: &'static str) -> quorum_rlp::Result<T> {
        match self {
            Err(quorum_rlp::Error::TooFewElements) => Err(quorum_rlp::Error::decode_error("too few elements", name)),
            other => other,
        }
    }
}
