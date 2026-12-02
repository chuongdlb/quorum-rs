//! The consensus engine a Go datadir was written with, as `CreateConsensusEngine` would build it
//! for the chain configuration (rule 10: header and seal verification is part of the replay).
//!
//! - `clique`: the Clique engine on the chain database.
//! - `istanbul`, `ibft`, `qbft`: the Istanbul backend with a throw-away node key (a replaying node
//!   is not a validator; the key only matters for sealing).
//! - `raft`: ethash full faker, as Go (raft chains are not sealed; the state transition pays the
//!   block rewards).
//!
//! `pass_through` returns the [`PassThroughEngine`] (no header or seal checks) for the one case
//! where blocks are made by the test itself without a sealing key.

use crate::passthrough::PassThroughEngine;
use quorum_consensus::Engine;
use quorum_ethdb::Database;
use quorum_params::ChainConfig;
use std::sync::Arc;

pub fn real_engine(kind: &str, config: &ChainConfig, db: &Arc<dyn Database>) -> Arc<dyn Engine> {
    match kind {
        "clique" => Arc::new(quorum_clique::Clique::new(config.clique.as_ref().expect("clique section in the chain config"), db.clone())),
        "istanbul" | "ibft" | "qbft" => {
            let ic = quorum_istanbul::config::from_chain_config(config, 0).expect("istanbul section in the chain config");
            quorum_istanbul::istanbul_backend::IstanbulBackend::new(Arc::new(ic), quorum_crypto::generate_key(), db.clone())
        }
        "raft" => quorum_consensus::ethash::Ethash::new_full_faker(),
        e => panic!("unknown engine {e:?}"),
    }
}

pub fn pass_through() -> Arc<dyn Engine> {
    Arc::new(PassThroughEngine::default())
}
