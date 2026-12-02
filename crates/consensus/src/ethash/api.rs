//! Port of `consensus/ethash/api.go`: the ethash RPC API.


use super::Ethash;
use crate::{sentinel_error, Error};
use quorum_common::{hexutil, Hash};
use quorum_rpc::Service;
use quorum_types::BlockNonce;
use std::sync::Arc;

sentinel_error!(pub ERR_ETHASH_STOPPED, "ethash stopped");

/// API exposes ethash related methods for the RPC interface.
pub struct Api {
    pub ethash: Arc<Ethash>,
}

/// `types.BlockNonce` as an RPC argument (`UnmarshalJSON` of the 8 byte hex string).
#[derive(Clone, Copy, Debug)]
pub struct NonceArg(pub BlockNonce);

quorum_rpc::rpc_arg_unmarshaler!(NonceArg, "types.BlockNonce", |raw| {
    let s: String = serde_json::from_slice(raw).map_err(|_| "json: cannot unmarshal non-string into Go value of type types.BlockNonce".to_string())?;
    BlockNonce::from_text(&s).map(NonceArg)
});

impl Api {
    /// GetWork returns a work package for external miner.
    ///
    /// The work package consists of 3 strings:
    ///   result[0] - 32 bytes hex encoded current block header pow-hash
    ///   result[1] - 32 bytes hex encoded seed hash used for DAG
    ///   result[2] - 32 bytes hex encoded boundary condition ("target"), 2^256/difficulty
    ///   result[3] - hex encoded block number
    pub fn get_work(&self) -> Result<[String; 4], Error> {
        match &self.ethash.remote {
            None => Err(Error::msg("not supported")),
            Some(r) => r.fetch_work().map_err(|e| e.unwrap_or_else(ERR_ETHASH_STOPPED)),
        }
    }

    /// SubmitWork can be used by external miner to submit their POW solution. It returns an
    /// indication if the work was accepted. Note either an invalid solution, a stale work a
    /// non-existent work will return false.
    pub fn submit_work(&self, nonce: BlockNonce, hash: Hash, digest: Hash) -> bool {
        match &self.ethash.remote {
            None => false,
            Some(r) => r.submit_work(nonce, hash, digest),
        }
    }

    /// SubmitHashrate can be used for remote miners to submit their hash rate. This enables
    /// the node to report the combined hash rate of all miners which submit work through this
    /// node.
    ///
    /// It accepts the miner hash rate and an identifier which must be unique between nodes.
    pub fn submit_hashrate(&self, rate: hexutil::Uint64, id: Hash) -> bool {
        match &self.ethash.remote {
            None => false,
            Some(r) => r.submit_rate(rate.0, id),
        }
    }

    /// GetHashrate returns the current hashrate for local CPU miner and remote miner.
    pub fn get_hashrate(&self) -> u64 {
        self.ethash.hashrate() as u64
    }
}

/// The RPC service of an [`Api`] (`eth_getWork`, `eth_submitWork`, `eth_submitHashrate`,
/// `eth_hashrate`).
pub fn api_service(ethash: Arc<Ethash>) -> Service {
    let api = Arc::new(Api { ethash });
    let (a1, a2, a3, a4) = (api.clone(), api.clone(), api.clone(), api);
    Service::named("*ethash.API")
        .method("GetWork", move || a1.get_work().map_err(|e| quorum_rpc::Error::Other(e.to_string())))
        .method("SubmitWork", move |n: NonceArg, h: Hash, d: Hash| Ok::<_, quorum_rpc::Error>(a2.submit_work(n.0, h, d)))
        .method("SubmitHashrate", move |r: hexutil::Uint64, id: Hash| Ok::<_, quorum_rpc::Error>(a3.submit_hashrate(r, id)))
        .method("GetHashrate", move || Ok::<_, quorum_rpc::Error>(a4.get_hashrate()))
}
