//! Port of `consensus/istanbul/backend/api.go`: the `istanbul` RPC namespace.

use std::collections::BTreeMap;
use std::sync::Arc;

use quorum_common::{Address, Hash};
use quorum_consensus::{ChainHeaderReader, Error};
use quorum_rpc::types::LATEST_BLOCK_NUMBER;
use quorum_rpc::{BlockNumber, Service};
use quorum_types::Header;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use crate::backend_snapshot::Snapshot;
use crate::errors::ERR_UNKNOWN_BLOCK;
use crate::istanbul_backend::IstanbulBackend;

/// Go `API`: a user facing RPC API to dump Istanbul state.
pub struct Api {
    chain: Arc<dyn ChainHeaderReader>,
    backend: Arc<IstanbulBackend>,
}

/// Go `BlockSigners`: represents the signer and validator addresses of a block (no JSON tags,
/// so the field names are the Go ones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockSigners {
    pub number: u64,
    pub hash: Hash,
    pub author: Address,
    pub committers: Vec<Address>,
}

impl Serialize for BlockSigners {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(4))?;
        m.serialize_entry("Number", &self.number)?;
        m.serialize_entry("Hash", &self.hash)?;
        m.serialize_entry("Author", &self.author)?;
        // (a nil `[]common.Address` marshals as null)
        if self.committers.is_empty() {
            m.serialize_entry("Committers", &None::<Vec<Address>>)?;
        } else {
            m.serialize_entry("Committers", &self.committers)?;
        }
        m.end()
    }
}

/// Go `Status`: the status of the validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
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
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("sealerActivity", &Activity(&self.signing_status))?;
        m.serialize_entry("numBlocks", &self.num_blocks)?;
        m.end()
    }
}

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
    pub fn new(chain: Arc<dyn ChainHeaderReader>, backend: Arc<IstanbulBackend>) -> Arc<Api> {
        Arc::new(Api { chain, backend })
    }

    fn header_for(&self, number: Option<BlockNumber>) -> Option<Arc<Header>> {
        match number {
            None => Some(self.chain.current_header()),
            Some(n) if n == LATEST_BLOCK_NUMBER => Some(self.chain.current_header()),
            Some(n) => self.chain.get_header_by_number(n.int64() as u64),
        }
    }

    /// Go `NodeAddress`: retrieves the node address.
    pub fn node_address(&self) -> Address {
        crate::backend::Backend::address(&*self.backend)
    }

    /// Go `GetSignersFromBlock`: retrieves the block signers (the proposer and the committers)
    /// of the given block.
    pub fn get_signers_from_block(&self, number: Option<BlockNumber>) -> Result<BlockSigners, Error> {
        let header = self.header_for(number).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        self.signers(&header)
    }

    /// Go `GetSignersFromBlockByHash`.
    pub fn get_signers_from_block_by_hash(&self, hash: Hash) -> Result<BlockSigners, Error> {
        let header = self.chain.get_header_by_hash(&hash).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        self.signers(&header)
    }

    fn signers(&self, header: &Header) -> Result<BlockSigners, Error> {
        let author = quorum_consensus::Engine::author(&*self.backend, header)?;
        let committers = self.backend.signers(header)?;
        Ok(BlockSigners { number: header.number.as_limbs()[0], hash: header.hash(), author, committers })
    }

    /// Go `GetSnapshot`: retrieves the state snapshot at a given block.
    pub fn get_snapshot(&self, number: Option<BlockNumber>) -> Result<Arc<Snapshot>, Error> {
        let header = self.header_for(number).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        self.backend.snapshot(&*self.chain, header.number.as_limbs()[0], header.hash(), &[])
    }

    /// Go `GetSnapshotAtHash`.
    pub fn get_snapshot_at_hash(&self, hash: Hash) -> Result<Arc<Snapshot>, Error> {
        let header = self.chain.get_header_by_hash(&hash).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        self.backend.snapshot(&*self.chain, header.number.as_limbs()[0], header.hash(), &[])
    }

    /// Go `GetValidators`: retrieves the list of authorized validators at the specified block.
    pub fn get_validators(&self, number: Option<BlockNumber>) -> Result<Vec<Address>, Error> {
        let header = self.header_for(number).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        let snap = self.backend.snapshot(&*self.chain, header.number.as_limbs()[0], header.hash(), &[])?;
        Ok(snap.validators())
    }

    /// Go `GetValidatorsAtHash`.
    pub fn get_validators_at_hash(&self, hash: Hash) -> Result<Vec<Address>, Error> {
        let header = self.chain.get_header_by_hash(&hash).ok_or_else(ERR_UNKNOWN_BLOCK)?;
        let snap = self.backend.snapshot(&*self.chain, header.number.as_limbs()[0], header.hash(), &[])?;
        Ok(snap.validators())
    }

    /// Go `Candidates`: returns the current candidates the node tries to uphold and vote on.
    pub fn candidates(&self) -> BTreeMap<Address, bool> {
        self.backend.candidates().into_iter().collect()
    }

    /// Go `Propose`: injects a new authorization candidate that the validator will attempt to
    /// push through.
    pub fn propose(&self, address: Address, auth: bool) {
        self.backend.propose(address, auth);
    }

    /// Go `Discard`: drops a currently running candidate, stopping the validator from casting
    /// further votes (either for or against).
    pub fn discard(&self, address: Address) {
        self.backend.discard(&address);
    }

    /// Go `Status`: returns the status of the last N blocks, the number of blocks each
    /// validator sealed.
    pub fn status(&self, start_block_num: Option<BlockNumber>, end_block_num: Option<BlockNumber>) -> Result<Status, Error> {
        let mut num_blocks: u64;
        let (mut start, end): (u64, u64);
        let block_number: BlockNumber;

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
            if end > self.chain.current_header().number.as_limbs()[0] {
                return Err(Error::msg("end block number should be less than or equal to current block height"));
            }
            num_blocks = end - start;
            block_number = BlockNumber(end as i64);
        } else {
            num_blocks = 64;
            let header = self.chain.current_header();
            end = header.number.as_limbs()[0];
            start = end.wrapping_sub(num_blocks);
            block_number = BlockNumber(end as i64);
        }

        let signers = self.get_validators(Some(block_number))?;

        if num_blocks >= end {
            start = 1;
            num_blocks = if end > start { end - start } else { 0 };
        }
        let mut sign_status: BTreeMap<Address, i64> = signers.iter().map(|s| (*s, 0)).collect();

        // loop through the blocks to count the number of blocks sealed by each validator
        for n in start..end {
            // (Go dereferences the nil result of an erroring lookup and panics)
            let s = self.get_signers_from_block(Some(BlockNumber(n as i64)))?;
            *sign_status.entry(s.author).or_insert(0) += 1;
        }
        Ok(Status { signing_status: sign_status, num_blocks })
    }

    /// Go `IsValidator`: indicates if this node is a validator at the given block.
    pub fn is_validator(&self, block_num: Option<BlockNumber>) -> Result<bool, Error> {
        let block_number = match block_num {
            Some(b) => b,
            None => BlockNumber(self.chain.current_header().number.as_limbs()[0] as i64),
        };
        // (the error of GetValidators is ignored in Go: the list is empty then)
        let s = self.get_validators(Some(block_number)).unwrap_or_default();
        let me = crate::backend::Backend::address(&*self.backend);
        Ok(s.iter().any(|v| *v == me))
    }

    /// The service the RPC server registers under the `istanbul` namespace.
    pub fn service(self: Arc<Api>) -> Service {
        let a: Vec<Arc<Api>> = (0..12).map(|_| self.clone()).collect();
        let mut a = a.into_iter();
        let mut next = move || a.next().unwrap();
        let (a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11) =
            (next(), next(), next(), next(), next(), next(), next(), next(), next(), next(), next(), next());
        Service::named("*backend.API")
            .method("nodeAddress", move || Ok::<_, quorum_rpc::Error>(a0.node_address()))
            .method("getSignersFromBlock", move |n: Option<BlockNumber>| a1.get_signers_from_block(n).map_err(rpc_err))
            .method("getSignersFromBlockByHash", move |h: Hash| a2.get_signers_from_block_by_hash(h).map_err(rpc_err))
            .method("getSnapshot", move |n: Option<BlockNumber>| a3.get_snapshot(n).map(SnapshotResult).map_err(rpc_err))
            .method("getSnapshotAtHash", move |h: Hash| a4.get_snapshot_at_hash(h).map(SnapshotResult).map_err(rpc_err))
            .method("getValidators", move |n: Option<BlockNumber>| a5.get_validators(n).map_err(rpc_err))
            .method("getValidatorsAtHash", move |h: Hash| a6.get_validators_at_hash(h).map_err(rpc_err))
            .method("candidates", move || Ok::<_, quorum_rpc::Error>(a7.candidates()))
            .method("propose", move |address: Address, auth: bool| {
                a8.propose(address, auth);
                Ok::<_, quorum_rpc::Error>(())
            })
            .method("discard", move |address: Address| {
                a9.discard(address);
                Ok::<_, quorum_rpc::Error>(())
            })
            .method("status", move |s: Option<BlockNumber>, e: Option<BlockNumber>| a10.status(s, e).map_err(rpc_err))
            .method("isValidator", move |n: Option<BlockNumber>| a11.is_validator(n).map_err(rpc_err))
    }
}
