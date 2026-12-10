//! A consensus engine that accepts every header and block, for tests that replay chains of
//! engines the test crate has no implementation of (clique, istanbul, raft): only the state
//! transition, block validation and chain database code under test are exercised, the seal and
//! header rules of the original engine are NOT verified. `author` is the header coinbase.

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, ChainReader, Engine, Error, Protocol, Signal};
use quorum_state::StateDb;
use quorum_types::{Block, Header, Receipt, Transaction};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// With `finalizer` set (raft chains are produced with the ethash engine in Go: block rewards
/// are part of the state transition) Finalize is delegated to that engine, everything else is
/// accepted without checks.
#[derive(Default)]
pub struct PassThroughEngine {
    pub finalizer: Option<Arc<dyn Engine>>,
}

impl PassThroughEngine {
    pub fn with_finalizer(finalizer: Arc<dyn Engine>) -> PassThroughEngine {
        PassThroughEngine { finalizer: Some(finalizer) }
    }
}

impl Engine for PassThroughEngine {
    fn author(&self, header: &Header) -> Result<Address, Error> {
        Ok(header.coinbase)
    }

    fn verify_header(&self, _chain: &dyn ChainHeaderReader, _header: &Header, _seal: bool) -> Result<(), Error> {
        Ok(())
    }

    fn verify_headers(&self, _chain: Arc<dyn ChainHeaderReader>, headers: Vec<Arc<Header>>, _seals: Vec<bool>) -> (Signal, Receiver<Result<(), Error>>) {
        let (tx, rx) = channel();
        for _ in headers {
            let _ = tx.send(Ok(()));
        }
        (Signal::new(), rx)
    }

    fn verify_uncles(&self, _chain: &dyn ChainReader, _block: &Block) -> Result<(), Error> {
        Ok(())
    }

    fn prepare(&self, _chain: &dyn ChainHeaderReader, _header: &mut Header) -> Result<(), Error> {
        Ok(())
    }

    fn finalize(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, txs: &[Arc<Transaction>], uncles: &[Header]) {
        if let Some(f) = &self.finalizer {
            f.finalize(chain, header, state, txs, uncles);
        } else {
            // like the BFT/clique engines: no rewards, the state root of the block
            header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
        }
    }

    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error> {
        self.finalize(chain, header, state, txs, uncles);
        Ok(Block::new(header, txs, uncles, receipts, &mut quorum_trie::StackTrie::new(None)))
    }

    fn seal(&self, _chain: Arc<dyn ChainHeaderReader>, _block: Arc<Block>, _results: Sender<Arc<Block>>, _stop: Signal) -> Result<(), Error> {
        Err(Error::msg("pass-through engine cannot seal"))
    }

    fn seal_hash(&self, header: &Header) -> Hash {
        header.hash()
    }

    fn calc_difficulty(&self, _chain: &dyn ChainHeaderReader, _time: u64, parent: &Header) -> U256 {
        parent.difficulty
    }

    fn apis(&self, _chain: Arc<dyn ChainHeaderReader>) -> Vec<quorum_rpc::Api> {
        Vec::new()
    }

    fn protocol(&self) -> Protocol {
        Protocol { name: "eth".to_string(), versions: vec![64], lengths: HashMap::new() }
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}
