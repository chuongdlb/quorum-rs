//! Port of `consensus/istanbul/qbft/engine/{engine,apply_extra}.go`: the QBFT engine (header
//! rules, committed seals carrying the round, votes in the extra data, block rewards).

use std::sync::Arc;
use std::time::Duration;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, ChainReader, Error, ERR_FUTURE_BLOCK, ERR_UNKNOWN_ANCESTOR};
use quorum_params::CONTRACT_MODE;
use quorum_state::StateDb;
use quorum_types::{
    calc_uncle_hash, derive_sha, extract_qbft_extra, qbft_filtered_header, Block, Header, QBFTExtra, Receipt, Transaction, ValidatorVote,
    ISTANBUL_DIGEST, ISTANBUL_EXTRA_SEAL, ISTANBUL_EXTRA_VANITY, QBFT_AUTH_VOTE, QBFT_DROP_VOTE,
};

use crate::backend::{IstanbulEngine, VerifyResult};
use crate::common::{default_difficulty, nil_uncle_hash, EMPTY_BLOCK_NONCE};
use crate::config::Config;
use crate::engine_util::{now_unix, rlp_hash_opt, time_until_unix};
use crate::errors::*;
use crate::ibft_engine::SignerFn;
use crate::validator::{sorted_addresses, Validator, ValidatorSet};

/// Go `ApplyQBFTExtra`.
pub type ApplyQbftExtra<'a> = Box<dyn FnOnce(&mut QBFTExtra) -> Result<(), Error> + 'a>;

/// Go `Combine` + `ApplyHeaderQBFTExtra`: reads the QBFT extra of the header (padding a short
/// vanity), applies every function in order and stores the result back.
pub fn apply_header_qbft_extra(header: &mut Header, applies: Vec<ApplyQbftExtra<'_>>) -> Result<(), Error> {
    let mut extra = get_extra(header)?;
    for apply in applies {
        apply(&mut extra)?;
    }
    set_extra(header, &extra)
}

/// Go `getExtra`.
fn get_extra(header: &Header) -> Result<QBFTExtra, Error> {
    if header.extra.len() < ISTANBUL_EXTRA_VANITY {
        let mut vanity = header.extra.clone();
        vanity.resize(ISTANBUL_EXTRA_VANITY, 0);
        return Ok(QBFTExtra { vanity_data: vanity, validators: Vec::new(), committed_seal: Vec::new(), round: 0, vote: None });
    }
    extract_qbft_extra(header).map_err(Error::other)
}

/// Go `setExtra`.
fn set_extra(h: &mut Header, qbft_extra: &QBFTExtra) -> Result<(), Error> {
    h.extra = quorum_rlp::encode(qbft_extra);
    Ok(())
}

/// Go `writeCommittedSeals`.
pub fn write_committed_seals<'a>(committed_seals: &'a [Vec<u8>]) -> ApplyQbftExtra<'a> {
    Box::new(move |qbft_extra| {
        if committed_seals.is_empty() {
            return Err(ERR_INVALID_COMMITTED_SEALS());
        }
        for seal in committed_seals {
            if seal.len() != ISTANBUL_EXTRA_SEAL {
                return Err(ERR_INVALID_COMMITTED_SEALS());
            }
        }
        qbft_extra.committed_seal = committed_seals.to_vec();
        Ok(())
    })
}

/// Go `writeRoundNumber`: `uint32(round.Uint64())`.
pub fn write_round_number(round: &U256) -> ApplyQbftExtra<'static> {
    let r = round.as_limbs()[0] as u32;
    Box::new(move |qbft_extra| {
        qbft_extra.round = r;
        Ok(())
    })
}

/// Go `WriteValidators`.
pub fn write_validators(validators: Vec<Address>) -> ApplyQbftExtra<'static> {
    Box::new(move |qbft_extra| {
        qbft_extra.validators = validators;
        Ok(())
    })
}

/// Go `WriteVote` (the `ApplyQBFTExtra` form).
pub fn write_vote_fn(candidate: Address, authorize: bool) -> ApplyQbftExtra<'static> {
    Box::new(move |qbft_extra| {
        let vote_type = if authorize { QBFT_AUTH_VOTE } else { QBFT_DROP_VOTE };
        qbft_extra.vote = Some(ValidatorVote { recipient_address: candidate, vote_type });
        Ok(())
    })
}

/// Go `qbftengine.Engine`.
pub struct Engine {
    cfg: Arc<Config>,
    /// Ethereum address of the signing key
    signer: Address,
    /// Signer function to authorize hashes with
    #[allow(dead_code)]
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
        if extract_qbft_extra(header).is_err() {
            return Err(ERR_INVALID_EXTRA_DATA_FORMAT());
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
        let parent: Option<Arc<Header>> = match parents.last() {
            Some(p) => Some(p.clone()),
            None => chain.get_header(&header.parent_hash, number.wrapping_sub(1)),
        };
        let parent = match parent {
            Some(p) if p.number.as_limbs()[0] == number.wrapping_sub(1) && p.hash() == header.parent_hash => p,
            _ => return Err(ERR_UNKNOWN_ANCESTOR),
        };
        // Ensure that the block's timestamp isn't too close to it's parent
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
        let extra = extract_qbft_extra(header).map_err(Error::other)?;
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

    /// Go `VerifyHeaders`, synchronous form: verifies a batch of headers in order, once one
    /// fails every later header gets `ErrUnknownAncestor` (the Go channel carries the same
    /// sequence of results).
    pub fn verify_headers(&self, chain: &dyn ChainHeaderReader, headers: &[Arc<Header>], validators: &ValidatorSet) -> Vec<Result<(), Error>> {
        let mut errored = false;
        let mut out = Vec::with_capacity(headers.len());
        for (i, header) in headers.iter().enumerate() {
            let err = if errored { Err(ERR_UNKNOWN_ANCESTOR) } else { self.verify_header_impl(chain, header, &headers[..i], validators) };
            if err.is_err() {
                errored = true;
            }
            out.push(err);
        }
        out
    }

    fn accumulate_rewards(&self, chain: &dyn ChainHeaderReader, state: &StateDb, header: &Header) {
        let block_reward = chain.config().get_block_reward(&header.number);
        // Accumulate the rewards for the validator
        if block_reward > U256::ZERO {
            let mut coinbase = header.coinbase;
            if coinbase == Address::default() {
                coinbase = self.signer;
            }
            let reward_account = chain.config().get_reward_account(&header.number, &coinbase).unwrap_or_default();
            state.add_balance(&reward_account, &block_reward);
        }
    }
}

impl IstanbulEngine for Engine {
    fn address(&self) -> Address {
        self.signer
    }

    /// Go `Author`: QBFT keeps the proposer in the coinbase.
    fn author(&self, header: &Header) -> Result<Address, Error> {
        Ok(header.coinbase)
    }

    fn extract_genesis_validators(&self, header: &Header) -> Result<Vec<Address>, Error> {
        let extra = extract_qbft_extra(header).map_err(Error::other)?;
        Ok(extra.validators)
    }

    /// Go `Signers`: the addresses of the committed seals (signed over the header hash with
    /// the round number).
    fn signers(&self, header: &Header) -> Result<Vec<Address>, Error> {
        let extra = extract_qbft_extra(header).map_err(Error::other)?;
        let proposal_seal = prepare_committed_seal(header, extra.round);
        let mut addrs = Vec::new();
        for seal in &extra.committed_seal {
            match crate::utils::get_signature_address_no_hashing(&proposal_seal, seal) {
                Ok(a) => addrs.push(a),
                Err(_) => return Err(ERR_INVALID_SIGNATURE()),
            }
        }
        Ok(addrs)
    }

    fn commit_header(&self, header: &mut Header, seals: &[Vec<u8>], round: &U256) -> Result<(), Error> {
        apply_header_qbft_extra(header, vec![write_committed_seals(seals), write_round_number(round)])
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
        let err = match self.verify_header_impl(chain, block.header_ref(), &[], validators) {
            // ignore ErrEmptyCommittedSeals error because we don't have the committed seals yet
            Ok(()) => return (Duration::ZERO, Ok(())),
            Err(e) if e == ERR_EMPTY_COMMITTED_SEALS() => return (Duration::ZERO, Ok(())),
            Err(e) if e == ERR_FUTURE_BLOCK => return (time_until_unix(block.header_ref().time), Err(ERR_FUTURE_BLOCK)),
            Err(e) => e,
        };
        // Go derefs the parent header unconditionally here (nil -> panic); report the missing
        // ancestor instead.
        let parent = match chain.get_header_by_hash(&block.header_ref().parent_hash) {
            Some(p) => p,
            None => return (Duration::ZERO, Err(ERR_UNKNOWN_ANCESTOR)),
        };
        let config = self.cfg.get_config(&parent.number);
        if config.empty_block_period > config.block_period && block.transactions().is_empty() {
            if block.header_ref().time < parent.time.wrapping_add(config.empty_block_period) {
                return (Duration::ZERO, Err(Error::msg("empty block verification fail")));
            }
        }
        (Duration::ZERO, Err(err))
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
        let current_block_number = U256::from(number.wrapping_sub(1));
        let validator_contract = self.cfg.get_validator_contract_address(&current_block_number);
        if validator_contract != Address::default() && self.cfg.get_validator_selection_mode(&current_block_number) == CONTRACT_MODE {
            apply_header_qbft_extra(header, vec![write_validators(Vec::new())])
        } else {
            // This can happen after a transition (the validators at that block are replaced)
            for transition in &self.cfg.transitions {
                if transition.block.unwrap_or(U256::ZERO) == current_block_number && transition.validators.as_ref().map_or(false, |v| !v.is_empty()) {
                    let to_remove: Vec<Validator> = validators.list();
                    for v in &to_remove {
                        validators.remove_validator(&v.address());
                    }
                    for a in transition.validators.as_ref().unwrap() {
                        validators.add_validator(a);
                    }
                    break;
                }
            }
            let validators_list = sorted_addresses(&validators.list());
            apply_header_qbft_extra(header, vec![write_validators(validators_list)])
        }
    }

    fn finalize(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, _txs: &[Arc<Transaction>], _uncles: &[Header]) {
        self.accumulate_rewards(chain, state, header);
        header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
        header.uncle_hash = nil_uncle_hash();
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
        // Assemble and return the final block for sealing
        let mut hasher = quorum_trie::StackTrie::new(None);
        Ok(Block::new(header, txs, &[], receipts, &mut hasher))
    }

    fn seal(&self, chain: &dyn ChainHeaderReader, block: &Block, validators: &ValidatorSet) -> Result<Block, Error> {
        // Bail out if we're unauthorized to sign a block
        if validators.get_by_address(&self.signer).1.is_none() {
            return Err(ERR_UNAUTHORIZED());
        }
        let mut header = block.header();
        let parent = chain.get_header(&header.parent_hash, header.number.as_limbs()[0].wrapping_sub(1));
        if parent.is_none() {
            return Err(ERR_UNKNOWN_ANCESTOR);
        }
        header.coinbase = self.signer;
        Ok(block.with_seal(&header))
    }

    /// Go `SealHash` also assigns the signer to the coinbase of the *caller's* header; here
    /// the hash is computed over a copy with that coinbase (the header is borrowed shared).
    fn seal_hash(&self, header: &Header) -> Hash {
        let mut h = header.clone();
        h.coinbase = self.signer;
        sig_hash(&h)
    }

    fn calc_difficulty(&self, _chain: &dyn ChainHeaderReader, _time: u64, _parent: &Header) -> U256 {
        U256::ZERO
    }

    fn write_vote(&self, header: &mut Header, candidate: &Address, authorize: bool) -> Result<(), Error> {
        apply_header_qbft_extra(header, vec![write_vote_fn(*candidate, authorize)])
    }

    fn read_vote(&self, header: &Header) -> Result<(Address, bool), Error> {
        let qbft_extra = get_extra(header)?;
        let vote = qbft_extra.vote.unwrap_or(ValidatorVote { recipient_address: Address::default(), vote_type: QBFT_DROP_VOTE });
        let authorize = match vote.vote_type {
            QBFT_AUTH_VOTE => true,
            QBFT_DROP_VOTE => false,
            _ => return Err(ERR_INVALID_VOTE()),
        };
        Ok((vote.recipient_address, authorize))
    }
}

/// Go `sigHash`: keccak256(rlp(QBFTFilteredHeader(header))); a header whose extra cannot be
/// decoded hashes as the nil pointer (the empty list).
pub fn sig_hash(header: &Header) -> Hash {
    rlp_hash_opt(&qbft_filtered_header(header))
}

/// Go `PrepareCommittedSeal`: the hash (with the round number) committed validators sign.
pub fn prepare_committed_seal(header: &Header, round: u32) -> Vec<u8> {
    header.qbft_hash_with_round_number(round).0.to_vec()
}
