//! Port of `consensus/clique/api.go`: the `clique` RPC namespace.

use crate::clique::Clique;
use crate::snapshot::Snapshot;
use crate::{err_unknown_block, DIFF_IN_TURN};
use quorum_common::{Address, Hash};
use quorum_consensus::{ChainHeaderReader, Error};
use quorum_rpc::types::LATEST_BLOCK_NUMBER;
use quorum_rpc::{BlockNumber, Service};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Go `API`: a user facing RPC API to allow controlling the signer and voting mechanisms of
/// the proof-of-authority scheme.
pub struct Api {
    chain: Arc<dyn ChainHeaderReader>,
    clique: Clique,
}

/// Go `Status`: the status of a clique network.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// `inturnPercent`
    pub inturn_percent: f64,
    /// `sealerActivity`
    pub signing_status: BTreeMap<Address, i64>,
    /// `numBlocks`
    pub num_blocks: u64,
}

impl Serialize for Status {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Activity<'a>(&'a BTreeMap<Address, i64>);
        impl Serialize for Activity<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(self.0.len()))?;
                for (a, n) in self.0 {
                    m.serialize_entry(&a.to_hex(), n)?;
                }
                m.end()
            }
        }
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("inturnPercent", &quorum_rpc::GoFloat64(self.inturn_percent))?;
        m.serialize_entry("sealerActivity", &Activity(&self.signing_status))?;
        m.serialize_entry("numBlocks", &self.num_blocks)?;
        m.end()
    }
}

/// What the RPC layer serializes for `*Snapshot` results.
struct SnapshotResult(Arc<Snapshot>);

impl Serialize for SnapshotResult {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

fn rpc_err(e: Error) -> quorum_rpc::Error {
    quorum_rpc::Error::Other(e.to_string())
}

impl Api {
    pub fn new(chain: Arc<dyn ChainHeaderReader>, clique: Clique) -> Arc<Api> {
        Arc::new(Api { chain, clique })
    }

    /// Go `GetSnapshot`: retrieves the state snapshot at a given block.
    pub fn get_snapshot(&self, number: Option<BlockNumber>) -> Result<Arc<Snapshot>, Error> {
        // Retrieve the requested block number (or current if none requested)
        let header = match number {
            None => Some(self.chain.current_header()),
            Some(n) if n == LATEST_BLOCK_NUMBER => Some(self.chain.current_header()),
            Some(n) => self.chain.get_header_by_number(n.int64() as u64),
        };
        // Ensure we have an actually valid block and return its snapshot
        let Some(header) = header else {
            return Err(err_unknown_block());
        };
        self.clique.snapshot(&*self.chain, crate::header_number(&header), header.hash(), &[])
    }

    /// Go `GetSnapshotAtHash`: retrieves the state snapshot at a given block.
    pub fn get_snapshot_at_hash(&self, hash: Hash) -> Result<Arc<Snapshot>, Error> {
        let Some(header) = self.chain.get_header_by_hash(&hash) else {
            return Err(err_unknown_block());
        };
        self.clique.snapshot(&*self.chain, crate::header_number(&header), header.hash(), &[])
    }

    /// Go `GetSigners`: retrieves the list of authorized signers at the specified block.
    pub fn get_signers(&self, number: Option<BlockNumber>) -> Result<Vec<Address>, Error> {
        // Retrieve the requested block number (or current if none requested)
        let header = match number {
            None => Some(self.chain.current_header()),
            Some(n) if n == LATEST_BLOCK_NUMBER => Some(self.chain.current_header()),
            Some(n) => self.chain.get_header_by_number(n.int64() as u64),
        };
        // Ensure we have an actually valid block and return the signers from its snapshot
        let Some(header) = header else {
            return Err(err_unknown_block());
        };
        let snap = self.clique.snapshot(&*self.chain, crate::header_number(&header), header.hash(), &[])?;
        Ok(snap.signers())
    }

    /// Go `GetSignersAtHash`: retrieves the list of authorized signers at the specified block.
    pub fn get_signers_at_hash(&self, hash: Hash) -> Result<Vec<Address>, Error> {
        let Some(header) = self.chain.get_header_by_hash(&hash) else {
            return Err(err_unknown_block());
        };
        let snap = self.clique.snapshot(&*self.chain, crate::header_number(&header), header.hash(), &[])?;
        Ok(snap.signers())
    }

    /// Go `Proposals`: returns the current proposals the node tries to uphold and vote on.
    pub fn proposals(&self) -> HashMap<Address, bool> {
        self.clique.proposals()
    }

    /// Go `Propose`: injects a new authorization proposal that the signer will attempt to push
    /// through.
    pub fn propose(&self, address: Address, auth: bool) {
        self.clique.propose(address, auth)
    }

    /// Go `Discard`: drops a currently running proposal, stopping the signer from casting
    /// further votes (either for or against).
    pub fn discard(&self, address: Address) {
        self.clique.discard(&address)
    }

    /// Go `Status`: returns the status of the last N blocks, - the number of active signers,
    /// - the number of signers, - the percentage of in-turn blocks.
    pub fn status(&self, start_block_num: Option<BlockNumber>, end_block_num: Option<BlockNumber>) -> Result<Status, Error> {
        let (mut num_blocks, header, mut start, end);
        let mut optimals = 0u64;

        if start_block_num.is_some() && end_block_num.is_none() {
            return Err(Error::msg("pass the end block number"));
        }
        if start_block_num.is_none() && end_block_num.is_some() {
            return Err(Error::msg("pass the start block number"));
        }
        if let (Some(s), Some(e)) = (start_block_num, end_block_num) {
            end = e.int64() as u64;
            start = s.int64() as u64;
            if start > end {
                return Err(Error::msg("start block number should be less than end block number"));
            }
            if end > crate::header_number(&self.chain.current_header()) {
                return Err(Error::msg("end block number should be less than or equal to current block height"));
            }
            num_blocks = end - start;
            // (Go dereferences a nil header here and panics; an error is returned instead)
            header = self.chain.get_header_by_number(end).ok_or_else(err_unknown_block)?;
        } else {
            num_blocks = 64;
            let h = self.chain.current_header();
            end = crate::header_number(&h);
            header = h;
            start = end.wrapping_sub(num_blocks);
        }
        let snap = self.clique.snapshot(&*self.chain, end, header.hash(), &[])?;
        let signers = snap.signers();
        if num_blocks > end {
            start = 1;
            num_blocks = end.wrapping_sub(start);
        }
        let mut sign_status: BTreeMap<Address, i64> = signers.iter().map(|s| (*s, 0)).collect();
        for n in start..end {
            let Some(h) = self.chain.get_header_by_number(n) else {
                return Err(Error::msg(format!("missing block {n}")));
            };
            if h.difficulty == quorum_common::U256::from(DIFF_IN_TURN) {
                optimals += 1;
            }
            let sealer = quorum_consensus::Engine::author(&self.clique, &h)?;
            *sign_status.entry(sealer).or_insert(0) += 1;
        }
        Ok(Status {
            inturn_percent: (100 * optimals) as f64 / num_blocks as f64,
            signing_status: sign_status,
            num_blocks,
        })
    }

    /// The service the RPC server registers under the `clique` namespace.
    pub fn service(self: Arc<Api>) -> Service {
        let (a1, a2, a3, a4, a5, a6, a7, a8) =
            (self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self);
        Service::named("*clique.API")
            .method("getSnapshot", move |n: Option<BlockNumber>| a1.get_snapshot(n).map(SnapshotResult).map_err(rpc_err))
            .method("getSnapshotAtHash", move |h: Hash| a2.get_snapshot_at_hash(h).map(SnapshotResult).map_err(rpc_err))
            .method("getSigners", move |n: Option<BlockNumber>| a3.get_signers(n).map_err(rpc_err))
            .method("getSignersAtHash", move |h: Hash| a4.get_signers_at_hash(h).map_err(rpc_err))
            .method("proposals", move || Ok::<_, quorum_rpc::Error>(a5.proposals().into_iter().collect::<BTreeMap<_, _>>()))
            .method("propose", move |address: Address, auth: bool| {
                a6.propose(address, auth);
                Ok::<_, quorum_rpc::Error>(())
            })
            .method("discard", move |address: Address| {
                a7.discard(address);
                Ok::<_, quorum_rpc::Error>(())
            })
            .method("status", move |s: Option<BlockNumber>, e: Option<BlockNumber>| a8.status(s, e).map_err(rpc_err))
    }
}
