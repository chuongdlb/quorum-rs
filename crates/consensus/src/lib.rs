//! Port of GoQuorum `consensus`: the consensus engine interfaces (`consensus.go`), the sentinel
//! errors (`errors.go`), the Quorum protocol descriptors (`protocol.go`) and `consensus/misc`.
//!
//! Go's interfaces map to traits. Pointer results (`*types.Header`, `*types.Block`) are
//! `Arc`s so that engines and the chain can share them without copying; channels map to the
//! standard library's `mpsc` channels and the `stop`/`quit` channels to [`Signal`]. Engines
//! are plain `Send + Sync` objects that run their goroutines as threads only where Go does.

mod errors;
mod protocol;
mod signal;
mod stack_hasher;

pub mod ethash;
pub mod misc;

pub use errors::{Error, ERR_FUTURE_BLOCK, ERR_INVALID_NUMBER, ERR_PRUNED_ANCESTOR, ERR_UNKNOWN_ANCESTOR};
pub use protocol::*;
pub use signal::Signal;
pub use stack_hasher::StackTrieHasher;

use quorum_common::{Address, Hash, U256};
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{Block, Header, Receipt, Transaction};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

/// Go `ChainHeaderReader`: a small collection of methods needed to access the local
/// blockchain during header verification.
pub trait ChainHeaderReader: Send + Sync {
    /// Config retrieves the blockchain's chain configuration.
    fn config(&self) -> &ChainConfig;

    /// CurrentHeader retrieves the current header from the local chain.
    fn current_header(&self) -> Arc<Header>;

    /// GetHeader retrieves a block header from the database by hash and number.
    fn get_header(&self, hash: &Hash, number: u64) -> Option<Arc<Header>>;

    /// GetHeaderByNumber retrieves a block header from the database by number.
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>>;

    /// GetHeaderByHash retrieves a block header from the database by its hash.
    fn get_header_by_hash(&self, hash: &Hash) -> Option<Arc<Header>>;
}

/// Go `ChainReader`: a small collection of methods needed to access the local blockchain
/// during header and/or uncle verification.
pub trait ChainReader: ChainHeaderReader {
    /// GetBlock retrieves a block from the database by hash and number.
    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>>;
}

/// Go `Engine`: an algorithm agnostic consensus engine.
pub trait Engine: Send + Sync {
    /// Author retrieves the Ethereum address of the account that minted the given block, which
    /// may be different from the header's coinbase if a consensus engine is based on
    /// signatures.
    fn author(&self, header: &Header) -> Result<Address, Error>;

    /// VerifyHeader checks whether a header conforms to the consensus rules of a given engine.
    /// Verifying the seal may be done optionally here, or explicitly via the VerifySeal
    /// method.
    fn verify_header(&self, chain: &dyn ChainHeaderReader, header: &Header, seal: bool) -> Result<(), Error>;

    /// VerifyHeaders is similar to VerifyHeader, but verifies a batch of headers concurrently.
    /// The method returns a quit signal to abort the operations and a results channel to
    /// retrieve the async verifications (the order is that of the input slice).
    fn verify_headers(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        headers: Vec<Arc<Header>>,
        seals: Vec<bool>,
    ) -> (Signal, Receiver<Result<(), Error>>);

    /// VerifyUncles verifies that the given block's uncles conform to the consensus rules of a
    /// given engine.
    fn verify_uncles(&self, chain: &dyn ChainReader, block: &Block) -> Result<(), Error>;

    /// Prepare initializes the consensus fields of a block header according to the rules of a
    /// particular engine. The changes are executed inline.
    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header) -> Result<(), Error>;

    /// Finalize runs any post-transaction state modifications (e.g. block rewards) but does not
    /// assemble the block.
    ///
    /// Note: The block header and state database might be updated to reflect any consensus
    /// rules that happen at finalization (e.g. block rewards).
    fn finalize(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
    );

    /// FinalizeAndAssemble runs any post-transaction state modifications (e.g. block rewards)
    /// and assembles the final block.
    ///
    /// Note: The block header and state database might be updated to reflect any consensus
    /// rules that happen at finalization (e.g. block rewards).
    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error>;

    /// Seal generates a new sealing request for the given input block and pushes the result
    /// into the given channel.
    ///
    /// Note, the method returns immediately and will send the result async. More than one
    /// result may also be returned depending on the consensus algorithm.
    fn seal(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        block: Arc<Block>,
        results: Sender<Arc<Block>>,
        stop: Signal,
    ) -> Result<(), Error>;

    /// SealHash returns the hash of a block prior to it being sealed.
    fn seal_hash(&self, header: &Header) -> Hash;

    /// CalcDifficulty is the difficulty adjustment algorithm. It returns the difficulty that a
    /// new block should have.
    fn calc_difficulty(&self, chain: &dyn ChainHeaderReader, time: u64, parent: &Header) -> U256;

    /// APIs returns the RPC APIs this consensus engine provides.
    fn apis(&self, chain: Arc<dyn ChainHeaderReader>) -> Vec<quorum_rpc::Api>;

    /// Protocol returns the protocol for this consensus.
    fn protocol(&self) -> Protocol;

    /// Close terminates any background threads maintained by the consensus engine.
    fn close(&self) -> Result<(), Error>;
}

/// Go `Handler`: should be implemented if the consensus needs to handle and send peer's
/// messages.
pub trait Handler: Send + Sync {
    /// NewChainHead handles a new head block comes.
    fn new_chain_head(&self) -> Result<(), Error>;

    /// HandleMsg handles a message from peer.
    fn handle_msg(&self, address: Address, data: quorum_p2p::message::Msg) -> Result<bool, Error>;

    /// SetBroadcaster sets the broadcaster to send message to peers.
    fn set_broadcaster(&self, b: Arc<dyn Broadcaster>);
}

/// Go `PoW`: a consensus engine based on proof-of-work.
pub trait PoW: Engine {
    /// Hashrate returns the current mining hashrate of a PoW consensus engine.
    fn hashrate(&self) -> f64;
}

/// Go `HasBadBlock` callback argument of [`Istanbul::start`].
pub type HasBadBlockFn = Box<dyn Fn(&dyn quorum_ethdb::Reader, &Hash) -> bool + Send + Sync>;

/// Go `Istanbul`: a consensus engine to avoid byzantine failure.
pub trait Istanbul: Engine {
    /// Start starts the engine.
    fn start(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        current_block: Box<dyn Fn() -> Arc<Block> + Send + Sync>,
        has_bad_block: HasBadBlockFn,
    ) -> Result<(), Error>;

    /// Stop stops the engine.
    fn stop(&self) -> Result<(), Error>;
}
