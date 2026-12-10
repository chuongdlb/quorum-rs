//! Port of `consensus/istanbul/backend.go`, `core.go` and `engine.go`: the interfaces between
//! the engine, the core state machines and the chain.

use std::sync::Arc;
use std::time::Duration;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, ChainReader, Error};
use quorum_state::StateDb;
use quorum_types::{Block, Header, Receipt, Transaction};

use crate::events::EventMux;
use crate::types::Proposal;
use crate::validator::ValidatorSet;

/// The `(time.Duration, error)` pair `Verify` returns: the duration is only meaningful (to wait
/// before re-verifying) together with `ErrFutureBlock`.
pub type VerifyResult = (Duration, Result<(), Error>);

/// Go `istanbul.Backend`: the interface the core uses to talk to the node.
pub trait Backend: Send + Sync {
    /// Address returns the owner's address.
    fn address(&self) -> Address;

    /// Validators returns the validator set.
    fn validators(&self, proposal: &Proposal) -> ValidatorSet;

    /// EventMux returns the event mux in the backend.
    fn event_mux(&self) -> Arc<EventMux>;

    /// Broadcast sends a message to all validators (include self).
    fn broadcast(&self, val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error>;

    /// Gossip sends a message to all validators (exclude self).
    fn gossip(&self, val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error>;

    /// Commit delivers an approved proposal to the backend. The delivered proposal will be put
    /// into the blockchain.
    fn commit(&self, proposal: &Proposal, seals: &[Vec<u8>], round: &U256) -> Result<(), Error>;

    /// Verify verifies the proposal. If a consensus.ErrFutureBlock error is returned, the time
    /// difference of the proposal and current time is also returned.
    fn verify(&self, proposal: &Proposal) -> VerifyResult;

    /// Sign signs input data with the backend's private key.
    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, Error>;

    /// SignWithoutHashing signs input data (already a digest) with the backend's private key.
    fn sign_without_hashing(&self, data: &[u8]) -> Result<Vec<u8>, Error>;

    /// CheckSignature verifies the signature by checking if it's signed by the given validator.
    fn check_signature(&self, data: &[u8], addr: &Address, sig: &[u8]) -> Result<(), Error>;

    /// LastProposal retrieves the latest committed proposal and the address of the proposer.
    fn last_proposal(&self) -> (Option<Proposal>, Address);

    /// HasPropsal checks if the combination of the given hash and height matches any existing
    /// blocks.
    fn has_propsal(&self, hash: &Hash, number: &U256) -> bool;

    /// GetProposer returns the proposer of the given block height.
    fn get_proposer(&self, number: u64) -> Address;

    /// ParentValidators returns the validator set of the given proposal's parent block.
    fn parent_validators(&self, proposal: &Proposal) -> ValidatorSet;

    /// HasBadProposal returns whether the proposal with the given hash is a bad one.
    fn has_bad_proposal(&self, hash: &Hash) -> bool;

    fn close(&self) -> Result<(), Error>;

    fn is_qbft_consensus_at(&self, block_number: &U256) -> bool;

    fn start_qbft_consensus(&self) -> Result<(), Error>;
}

/// Go `istanbul.Core`.
pub trait Core: Send + Sync {
    fn start(&self) -> Result<(), Error>;
    fn stop(&self) -> Result<(), Error>;
    fn is_proposer(&self) -> bool;
    fn is_current_proposal(&self, block_hash: &Hash) -> bool;
}

/// Go `istanbul.Engine`: the BFT algorithm (legacy IBFT or QBFT) behind the backend, which the
/// backend delegates the header rules to.
pub trait IstanbulEngine: Send + Sync {
    fn address(&self) -> Address;

    /// Author retrieves the Ethereum address of the account that minted the given block.
    fn author(&self, header: &Header) -> Result<Address, Error>;

    /// ExtractGenesisValidators extracts the validators of a genesis header.
    fn extract_genesis_validators(&self, header: &Header) -> Result<Vec<Address>, Error>;

    /// Signers extracts all the addresses who have signed the given header.
    fn signers(&self, header: &Header) -> Result<Vec<Address>, Error>;

    /// CommitHeader writes the seals (and round) of a committed proposal into the header.
    fn commit_header(&self, header: &mut Header, seals: &[Vec<u8>], round: &U256) -> Result<(), Error>;

    /// VerifyBlockProposal verifies a block proposal (header, body and the state transition
    /// being the backend's business); returns the future block delay.
    fn verify_block_proposal(&self, chain: &dyn ChainHeaderReader, block: &Block, validators: &ValidatorSet) -> VerifyResult;

    /// VerifyHeader checks whether a header conforms to the consensus rules.
    fn verify_header(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
        validators: &ValidatorSet,
    ) -> Result<(), Error>;

    /// VerifyUncles verifies that the given block's uncles conform to the consensus rules.
    fn verify_uncles(&self, chain: &dyn ChainReader, block: &Block) -> Result<(), Error>;

    /// VerifySeal checks whether the crypto seal on a header is valid.
    fn verify_seal(&self, chain: &dyn ChainHeaderReader, header: &Header, validators: &ValidatorSet) -> Result<(), Error>;

    /// Prepare initializes the consensus fields of a block header.
    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header, validators: &ValidatorSet) -> Result<(), Error>;

    /// Finalize runs any post-transaction state modifications (e.g. block rewards).
    fn finalize(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
    );

    /// FinalizeAndAssemble runs the state modifications and assembles the final block.
    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error>;

    /// Seal signs the block with the validator's key.
    fn seal(&self, chain: &dyn ChainHeaderReader, block: &Block, validators: &ValidatorSet) -> Result<Block, Error>;

    /// SealHash returns the hash of a block prior to it being sealed.
    fn seal_hash(&self, header: &Header) -> Hash;

    /// CalcDifficulty returns the difficulty of a new block.
    fn calc_difficulty(&self, chain: &dyn ChainHeaderReader, time: u64, parent: &Header) -> U256;

    /// WriteVote writes a validator vote into the header (nonce / extra).
    fn write_vote(&self, header: &mut Header, candidate: &Address, authorize: bool) -> Result<(), Error>;

    /// ReadVote reads the validator vote of the header.
    fn read_vote(&self, header: &Header) -> Result<(Address, bool), Error>;
}
