//! Port of GoQuorum `consensus/istanbul`: the IBFT and QBFT consensus engines.
//!
//! Layout (Go package -> module):
//!
//! * `istanbul` (types.go, config.go, validator.go, utils.go, events.go, errors.go,
//!   backend.go, core.go, engine.go) -> [`types`], [`config`], [`validator`], [`utils`],
//!   [`events`], [`errors`], [`backend`]
//! * `istanbul/common` -> [`common`]
//!
//! # Wiring the engine into a node
//!
//! ```ignore
//! // 1. the istanbul config, derived from the chain config exactly like Go's
//! //    `ethconfig.CreateConsensusEngine` (`None`: the chain config has no istanbul/ibft/qbft
//! //    section and no transitions; use another engine)
//! let cfg = quorum_istanbul::config::from_chain_config(&chain_config, allowed_future_block_time_secs)?;
//!
//! // 2. the backend: `quorum_consensus::Engine` + `Istanbul` + `Handler` in one object
//! //    (`key`: the node key, `db`: the chain database; snapshots are stored in it)
//! let backend = quorum_istanbul::istanbul_backend::IstanbulBackend::new(Arc::new(cfg), key, db);
//!
//! // 3. after the blockchain exists (the chain is the `ChainHeaderReader`):
//! backend.start(chain.clone(), Box::new(move || chain.current_block()), has_bad_block)?;
//! //    `stop()` on shutdown. `start` after `stop` is allowed.
//!
//! // 4. the eth protocol manager gives the backend its peer access (`Broadcaster`:
//! //    `enqueue` hands a committed block to the fetcher, `find_peers` returns
//! //    `quorum_consensus::Peer`s whose `send_consensus` / `send_qbft_consensus` do p2p.Send /
//! //    p2p.SendWithNoEncoding on the consensus subprotocol)
//! backend.set_broadcaster(broadcaster);
//!
//! // 5. consensus messages from a peer (codes 0x11 istanbul, QBFT codes, 0x07 NewBlockMsg):
//! //    `Handler::handle_msg(peer_address, msg) -> Result<bool, _>` (`true`: handled; an error
//! //    always comes with handled == true, `ErrStoppedEngine` while the engine is stopped)
//! //    and, whenever the chain head changes, `Handler::new_chain_head()`.
//!
//! // 6. RPC: `Engine::apis(chain)` returns the `istanbul` namespace.
//! ```
//!
//! The miner drives it like Go's worker: `prepare` (header), `finalize_and_assemble`, `seal`
//! with a result channel and a stop `Signal`; the sealed block comes back on the channel once
//! the quorum committed it. `tests/net_diff.rs` is a complete example of all of the above
//! (a miner loop, a broadcaster and the message path) in a mixed Go/Rust network.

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
