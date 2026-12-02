//! Port of `consensus/istanbul/ibft/engine/engine.go`: the legacy IBFT engine (header rules,
//! seals, committed seals, votes in the nonce).

use std::sync::Arc;
use std::time::Duration;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, ChainReader, Error, ERR_FUTURE_BLOCK, ERR_UNKNOWN_ANCESTOR};
use quorum_params::CONTRACT_MODE;
use quorum_state::StateDb;
use quorum_types::{
    calc_uncle_hash, derive_sha, extract_istanbul_extra, istanbul_filtered_header, Block, Header, IstanbulExtra, Receipt, Transaction,
    ISTANBUL_DIGEST, ISTANBUL_EXTRA_SEAL, ISTANBUL_EXTRA_VANITY,
};

use crate::backend::{IstanbulEngine, VerifyResult};
use crate::common::{default_difficulty, nil_uncle_hash, EMPTY_BLOCK_NONCE, NONCE_AUTH_VOTE, NONCE_DROP_VOTE};
use crate::config::Config;
use crate::engine_util::{now_unix, rlp_hash_opt, time_until_unix};
use crate::errors::*;
use crate::ibft_types::MSG_COMMIT;
use crate::utils::get_signature_address;
use crate::validator::{sorted_addresses, ValidatorSet};

/// Go `SignerFn`: signs the keccak256 of the data with the validator key.
pub type SignerFn = Arc<dyn Fn(&[u8]) -> Result<Vec<u8>, Error> + Send + Sync>;

/// Go `ibftengine.Engine`.
pub struct Engine {
    cfg: Arc<Config>,
    /// Ethereum address of the signing key
    signer: Address,
    /// Signer function to authorize hashes with
    sign: SignerFn,
}

impl Engine {
    /// Go `NewEngine`.
    pub fn new(cfg: Arc<Config>, signer: Address, sign: SignerFn) -> Engine {
        Engine { cfg, signer, sign }
    }

    fn verify_header_impl(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
        validators: &ValidatorSet,
    ) -> Result<(), Error> {
        // Don't waste time checking blocks from the future
        let adjusted_time_now = now_unix().wrapping_add(self.cfg.allowed_future_block_time as i64);
        if header.time > adjusted_time_now as u64 {
            return Err(ERR_FUTURE_BLOCK);
        }
        // Ensure that the extra data format is satisfied
        if extract_istanbul_extra(header).is_err() {
            return Err(ERR_INVALID_EXTRA_DATA_FORMAT());
        }
        // Ensure that the coinbase is valid
        if header.nonce.0 != EMPTY_BLOCK_NONCE.0 && header.nonce.0 != NONCE_AUTH_VOTE && header.nonce.0 != NONCE_DROP_VOTE {
            return Err(ERR_INVALID_NONCE());
        }
        // Ensure that the mix digest is zero as we don't have fork protection currently
        if header.mix_digest != ISTANBUL_DIGEST {
            return Err(ERR_INVALID_MIX_DIGEST());
        }
        // Ensure that the block doesn't contain any uncles which are meaningless in Istanbul
        if header.uncle_hash != nil_uncle_hash() {
            return Err(ERR_INVALID_UNCLE_HASH());
        }
        // Ensure that the block's difficulty is meaningful (may not be correct at this point)
        if header.difficulty != default_difficulty() {
            return Err(ERR_INVALID_DIFFICULTY());
        }
        self.verify_cascading_fields(chain, header, validators, parents)
    }

    fn verify_cascading_fields(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        validators: &ValidatorSet,
        parents: &[Arc<Header>],
    ) -> Result<(), Error> {
        // The genesis block is the always valid dead-end
        let number = header.number.as_limbs()[0];
        if number == 0 {
            return Ok(());
        }
        // Ensure that the block's timestamp isn't too close to it's parent
        let parent: Option<Arc<Header>> = match parents.last() {
            Some(p) => Some(p.clone()),
            None => chain.get_header(&header.parent_hash, number.wrapping_sub(1)),
        };
        let parent = match parent {
            Some(p) if p.number.as_limbs()[0] == number.wrapping_sub(1) && p.hash() == header.parent_hash => p,
            _ => return Err(ERR_UNKNOWN_ANCESTOR),
        };
        if parent.time.wrapping_add(self.cfg.get_config(&header.number).block_period) > header.time {
            return Err(ERR_INVALID_TIMESTAMP());
        }
        // Verify signer
        self.verify_signer(chain, header, parents, validators)?;
        self.verify_committed_seals(chain, header, parents, validators)
    }

    fn verify_signer(
        &self,
        _chain: &dyn ChainHeaderReader,
        header: &Header,
        _parents: &[Arc<Header>],
        validators: &ValidatorSet,
    ) -> Result<(), Error> {
        // Verifying the genesis block is not supported
        if header.number.as_limbs()[0] == 0 {
            return Err(ERR_UNKNOWN_BLOCK());
        }
        // resolve the authorization key and check against signers
        let signer = IstanbulEngine::author(self, header)?;
        // Signer should be in the validator set of previous block's extraData.
        if validators.get_by_address(&signer).1.is_none() {
            return Err(ERR_UNAUTHORIZED());
        }
        Ok(())
    }

    /// verifyCommittedSeals checks whether every committed seal is signed by one of the
    /// parent's validators.
    fn verify_committed_seals(
        &self,
        _chain: &dyn ChainHeaderReader,
        header: &Header,
        _parents: &[Arc<Header>],
        validators: &ValidatorSet,
    ) -> Result<(), Error> {
        let number = header.number.as_limbs()[0];
        // We don't need to verify committed seals in the genesis block
        if number == 0 {
            return Ok(());
        }
        // Retrieve the Istanbul extra data
        let extra = extract_istanbul_extra(header).map_err(Error::other)?;
        let committed_seal = &extra.committed_seal;
        // The length of Committed seals should be larger than 0
        if committed_seal.is_empty() {
            return Err(ERR_EMPTY_COMMITTED_SEALS());
        }
        let validators_cpy = validators.copy();
        // Check whether the committed seals are generated by parent's validators
        let mut valid_seal: i64 = 0;
        let committers = IstanbulEngine::signers(self, header)?;
        for addr in &committers {
            if validators_cpy.remove_validator(addr) {
                valid_seal += 1;
                continue;
            }
            return Err(ERR_INVALID_COMMITTED_SEALS());
        }
        // The length of validSeal should be larger than number of faulty node + 1
        if valid_seal <= validators.f() {
            return Err(ERR_INVALID_COMMITTED_SEALS());
        }
        Ok(())
    }

    fn update_block(&self, _parent: &Header, block: &Block) -> Result<Block, Error> {
        let mut header = block.header();
        // sign the hash
        let seal = (self.sign)(sig_hash(&header).as_ref())?;
        write_seal(&mut header, &seal)?;
        Ok(block.with_seal(&header))
    }
}

impl IstanbulEngine for Engine {
    fn address(&self) -> Address {
        self.signer
    }

    /// Go `Author`: recovered from the proposer seal.
    fn author(&self, header: &Header) -> Result<Address, Error> {
        let extra = extract_istanbul_extra(header).map_err(Error::other)?;
        get_signature_address(sig_hash(header).as_ref(), &extra.seal)
    }

    fn extract_genesis_validators(&self, header: &Header) -> Result<Vec<Address>, Error> {
        let extra = extract_istanbul_extra(header).map_err(Error::other)?;
        Ok(extra.validators)
    }

    /// Go `Signers`: the addresses of the committed seals.
    fn signers(&self, header: &Header) -> Result<Vec<Address>, Error> {
        let extra = extract_istanbul_extra(header).map_err(Error::other)?;
        let proposal_seal = prepare_committed_seal(&header.hash());
        let mut addrs = Vec::new();
        for seal in &extra.committed_seal {
            match crate::common::get_signature_address(&proposal_seal, seal) {
                Ok(a) => addrs.push(a),
                Err(_) => return Err(ERR_INVALID_SIGNATURE()),
            }
        }
        Ok(addrs)
    }

    fn commit_header(&self, header: &mut Header, seals: &[Vec<u8>], _round: &U256) -> Result<(), Error> {
        write_committed_seals(header, seals)
    }

    fn verify_block_proposal(&self, chain: &dyn ChainHeaderReader, block: &Block, validators: &ValidatorSet) -> VerifyResult {
        // check block body
        let mut hasher = quorum_trie::StackTrie::new(None);
        let txn_hash = derive_sha(block.transactions(), &mut hasher);
        if txn_hash != block.header_ref().tx_hash {
            return (Duration::ZERO, Err(ERR_MISMATCH_TXHASHES()));
        }
        let uncle_hash = calc_uncle_hash(block.uncles());
        if uncle_hash != nil_uncle_hash() {
            return (Duration::ZERO, Err(ERR_INVALID_UNCLE_HASH()));
        }
        // verify the header of proposed block
        match self.verify_header_impl(chain, block.header_ref(), &[], validators) {
            // ignore ErrEmptyCommittedSeals error because we don't have the committed seals yet
            Ok(()) => (Duration::ZERO, Ok(())),
            Err(e) if e == ERR_EMPTY_COMMITTED_SEALS() => (Duration::ZERO, Ok(())),
            Err(e) if e == ERR_FUTURE_BLOCK => (time_until_unix(block.header_ref().time), Err(ERR_FUTURE_BLOCK)),
            Err(e) => (Duration::ZERO, Err(e)),
        }
    }

    fn verify_header(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
        validators: &ValidatorSet,
    ) -> Result<(), Error> {
        self.verify_header_impl(chain, header, parents, validators)
    }

    fn verify_uncles(&self, _chain: &dyn ChainReader, block: &Block) -> Result<(), Error> {
        if !block.uncles().is_empty() {
            return Err(ERR_INVALID_UNCLE_HASH());
        }
        Ok(())
    }

    fn verify_seal(&self, chain: &dyn ChainHeaderReader, header: &Header, validators: &ValidatorSet) -> Result<(), Error> {
        // get parent header and ensure the signer is in parent's validator set
        if header.number.as_limbs()[0] == 0 {
            return Err(ERR_UNKNOWN_BLOCK());
        }
        // ensure that the difficulty equals to defaultDifficulty
        if header.difficulty != default_difficulty() {
            return Err(ERR_INVALID_DIFFICULTY());
        }
        self.verify_signer(chain, header, &[], validators)
    }

    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header, validators: &ValidatorSet) -> Result<(), Error> {
        // unused fields, force to set to empty
        header.coinbase = Address::default();
        header.nonce = EMPTY_BLOCK_NONCE;
        // use the same difficulty for all blocks
        header.mix_digest = ISTANBUL_DIGEST;
        // copy the parent extra data as the header extra data
        let number = header.number.as_limbs()[0];
        let parent = chain.get_header(&header.parent_hash, number.wrapping_sub(1)).ok_or(ERR_UNKNOWN_ANCESTOR)?;
        header.difficulty = default_difficulty();
        // set header's timestamp
        header.time = parent.time.wrapping_add(self.cfg.get_config(&header.number).block_period);
        if header.time < now_unix() as u64 {
            header.time = now_unix() as u64;
        }
        // add validators in snapshot to extraData's validators section
        let num = U256::from(number.wrapping_sub(1));
        let validator_contract = self.cfg.get_validator_contract_address(&num);
        let addresses: Vec<Address> = if validator_contract != Address::default()
            && self.cfg.get_validator_selection_mode(&num) == CONTRACT_MODE
        {
            Vec::new()
        } else {
            sorted_addresses(&validators.list())
        };
        let extra = prepare_extra(header, &addresses);
        header.extra = extra;
        Ok(())
    }

    fn finalize(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, _txs: &[Arc<Transaction>], _uncles: &[Header]) {
        // No block rewards in istanbul, so the state remains as is and uncles are dropped
        header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
        header.uncle_hash = nil_uncle_hash();
    }

    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        _uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error> {
        // No block rewards in istanbul, so the state remains as is and uncles are dropped
        header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
        header.uncle_hash = nil_uncle_hash();
        // Assemble and return the final block for sealing
        let mut hasher = quorum_trie::StackTrie::new(None);
        Ok(Block::new(header, txs, &[], receipts, &mut hasher))
    }

    fn seal(&self, chain: &dyn ChainHeaderReader, block: &Block, validators: &ValidatorSet) -> Result<Block, Error> {
        // update the block header timestamp and signature and propose the block to core engine
        let header = block.header_ref();
        let number = header.number.as_limbs()[0];
        // Bail out if we're unauthorized to sign a block
        if validators.get_by_address(&self.signer).1.is_none() {
            return Err(ERR_UNAUTHORIZED());
        }
        let parent = chain.get_header(&header.parent_hash, number.wrapping_sub(1)).ok_or(ERR_UNKNOWN_ANCESTOR)?;
        self.update_block(&parent, block)
    }

    fn seal_hash(&self, header: &Header) -> Hash {
        sig_hash(header)
    }

    fn calc_difficulty(&self, _chain: &dyn ChainHeaderReader, _time: u64, _parent: &Header) -> U256 {
        U256::ZERO
    }

    fn write_vote(&self, header: &mut Header, candidate: &Address, authorize: bool) -> Result<(), Error> {
        header.coinbase = *candidate;
        header.nonce.0 = if authorize { NONCE_AUTH_VOTE } else { NONCE_DROP_VOTE };
        Ok(())
    }

    fn read_vote(&self, header: &Header) -> Result<(Address, bool), Error> {
        let authorize = if header.nonce.0 == NONCE_AUTH_VOTE {
            true
        } else if header.nonce.0 == NONCE_DROP_VOTE {
            false
        } else {
            return Err(ERR_INVALID_VOTE());
        };
        Ok((header.coinbase, authorize))
    }
}

/// Go `sigHash`: returns the hash which is used as input for the Istanbul signing. It is the
/// hash of the entire header apart from the 65 byte signature contained at the end of the
/// extra data (and without the committed seals).
pub fn sig_hash(header: &Header) -> Hash {
    rlp_hash_opt(&istanbul_filtered_header(header, false))
}

/// Go `prepareExtra`: returns a extra-data of the given header and validators.
pub fn prepare_extra(header: &mut Header, vals: &[Address]) -> Vec<u8> {
    if header.extra.len() < ISTANBUL_EXTRA_VANITY {
        header.extra.resize(ISTANBUL_EXTRA_VANITY, 0);
    }
    let mut buf = header.extra[..ISTANBUL_EXTRA_VANITY].to_vec();
    let ist = IstanbulExtra { validators: vals.to_vec(), seal: Vec::new(), committed_seal: Vec::new() };
    buf.extend_from_slice(&quorum_rlp::encode(&ist));
    buf
}

/// Go `writeSeal`: writes the extra-data field of the given header with the given seals.
pub fn write_seal(h: &mut Header, seal: &[u8]) -> Result<(), Error> {
    if seal.len() % ISTANBUL_EXTRA_SEAL != 0 {
        return Err(ERR_INVALID_SIGNATURE());
    }
    let mut istanbul_extra = extract_istanbul_extra(h).map_err(Error::other)?;
    istanbul_extra.seal = seal.to_vec();
    let payload = quorum_rlp::encode(&istanbul_extra);
    h.extra.truncate(ISTANBUL_EXTRA_VANITY);
    h.extra.extend_from_slice(&payload);
    Ok(())
}

/// Go `writeCommittedSeals`: writes the extra-data field of a block header with given committed
/// seals.
pub fn write_committed_seals(h: &mut Header, committed_seals: &[Vec<u8>]) -> Result<(), Error> {
    if committed_seals.is_empty() {
        return Err(ERR_INVALID_COMMITTED_SEALS());
    }
    for seal in committed_seals {
        if seal.len() != ISTANBUL_EXTRA_SEAL {
            return Err(ERR_INVALID_COMMITTED_SEALS());
        }
    }
    let mut istanbul_extra = extract_istanbul_extra(h).map_err(Error::other)?;
    istanbul_extra.committed_seal = committed_seals.to_vec();
    let payload = quorum_rlp::encode(&istanbul_extra);
    h.extra.truncate(ISTANBUL_EXTRA_VANITY);
    h.extra.extend_from_slice(&payload);
    Ok(())
}

/// Go `PrepareCommittedSeal`: returns a committed seal for the given hash (hash + the COMMIT
/// message code).
pub fn prepare_committed_seal(hash: &Hash) -> Vec<u8> {
    let mut buf = hash.0.to_vec();
    buf.push(MSG_COMMIT as u8);
    buf
}
