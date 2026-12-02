//! Port of `consensus/ethash/consensus.go`: header, uncle and seal verification, rewards,
//! Prepare/Finalize/FinalizeAndAssemble and SealHash.

use super::difficulty::*;
use super::*;
use crate::misc::{verify_dao_header_extra_data, verify_fork_hashes};
use crate::{sentinel_error, ChainHeaderReader, ChainReader, Engine, Error, StackTrieHasher};
use quorum_common::math::num_bigint::BigInt;
use quorum_common::math::u256_to_bigint;
use quorum_common::{Address, Hash, U256};
use quorum_params::{ChainConfig, MAXIMUM_EXTRA_DATA_SIZE, ORIGINAL_GAS_LIMIT_BOUND_DIVISOR, ORIGINAL_MIN_GAS_LIMIT};
use quorum_rlp::{encode_list, Encodable};
use quorum_state::StateDb;
use quorum_types::{Block, Header, Receipt, Transaction, EMPTY_UNCLE_HASH};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Ethash proof-of-work protocol constants.
pub const FRONTIER_BLOCK_REWARD: U256 = U256::from_limbs([5_000_000_000_000_000_000, 0, 0, 0]); // Block reward in wei for successfully mining a block
pub const BYZANTIUM_BLOCK_REWARD: U256 = U256::from_limbs([3_000_000_000_000_000_000, 0, 0, 0]); // Block reward in wei for successfully mining a block upward from Byzantium
pub const CONSTANTINOPLE_BLOCK_REWARD: U256 = U256::from_limbs([2_000_000_000_000_000_000, 0, 0, 0]); // Block reward in wei for successfully mining a block upward from Constantinople
const MAX_UNCLES: usize = 2; // Maximum number of uncles allowed in a single block
const ALLOWED_FUTURE_BLOCK_TIME_SECONDS: i64 = 15; // Max seconds from current time allowed for blocks, before they're considered future blocks

// Various error messages to mark blocks invalid. These should be private to prevent engine
// specific errors from being referenced in the remainder of the codebase, inherently
// breaking if the engine is swapped out. Please put common error types into the consensus
// package.
sentinel_error!(pub ERR_OLDER_BLOCK_TIME, "timestamp older than parent");
sentinel_error!(pub ERR_TOO_MANY_UNCLES, "too many uncles");
sentinel_error!(pub ERR_DUPLICATE_UNCLE, "duplicate uncle");
sentinel_error!(pub ERR_UNCLE_IS_ANCESTOR, "uncle is ancestor");
sentinel_error!(pub ERR_DANGLING_UNCLE, "uncle's parent is not ancestor");
sentinel_error!(pub ERR_INVALID_DIFFICULTY, "non-positive difficulty");
sentinel_error!(pub ERR_INVALID_MIX_DIGEST, "invalid mix digest");
sentinel_error!(pub ERR_INVALID_POW, "invalid proof-of-work");

fn low_u64(v: &U256) -> u64 {
    v.as_limbs()[0]
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `two256 / difficulty` as 32 big-endian bytes (the target), for a positive difficulty.
fn target_of(difficulty: &U256) -> BigInt {
    (BigInt::from(1) << 256usize) / u256_to_bigint(*difficulty)
}

impl Ethash {
    /// Author implements consensus.Engine, returning the header's coinbase as the
    /// proof-of-work verified author of the block.
    pub fn author_of(&self, header: &Header) -> Result<Address, Error> {
        Ok(header.coinbase)
    }

    fn verify_header_worker(&self, chain: &dyn ChainHeaderReader, headers: &[Arc<Header>], seals: &[bool], index: usize, unix_now: i64) -> Result<(), Error> {
        let parent: Option<Arc<Header>> = if index == 0 {
            chain.get_header(&headers[0].parent_hash, low_u64(&headers[0].number).wrapping_sub(1))
        } else if headers[index - 1].hash() == headers[index].parent_hash {
            Some(headers[index - 1].clone())
        } else {
            None
        };
        match parent {
            None => Err(Error::UnknownAncestor),
            Some(parent) => self.verify_header_inner(chain, &headers[index], &parent, false, seals[index], unix_now),
        }
    }

    /// verifyHeader checks whether a header conforms to the consensus rules of the stock
    /// Ethereum ethash engine. See YP section 4.3.4. "Block Header Validity"
    pub(crate) fn verify_header_inner(&self, chain: &dyn ChainHeaderReader, header: &Header, parent: &Header, uncle: bool, seal: bool, unix_now: i64) -> Result<(), Error> {
        // Quorum: ethash consensus is only used in raft for Quorum, skip verifyHeader
        if chain.config().is_quorum {
            return Ok(());
        }
        // Ensure that the header's extra-data section is of a reasonable size
        if header.extra.len() as u64 > MAXIMUM_EXTRA_DATA_SIZE {
            return Err(Error::msg(format!("extra-data too long: {} > {}", header.extra.len(), MAXIMUM_EXTRA_DATA_SIZE)));
        }
        // Verify the header's timestamp
        if !uncle && header.time > (unix_now.wrapping_add(ALLOWED_FUTURE_BLOCK_TIME_SECONDS)) as u64 {
            return Err(Error::FutureBlock);
        }
        if header.time <= parent.time {
            return Err(ERR_OLDER_BLOCK_TIME());
        }
        // Verify the block's difficulty based on its timestamp and parent's difficulty
        let expected = self.calc_difficulty_big(chain, header.time, parent);

        if expected != u256_to_bigint(header.difficulty) {
            return Err(Error::msg(format!("invalid difficulty: have {}, want {}", header.difficulty, expected)));
        }
        // Verify that the gas limit is <= 2^63-1
        let cap = 0x7fffffffffffffffu64;
        if header.gas_limit > cap {
            return Err(Error::msg(format!("invalid gasLimit: have {}, max {}", header.gas_limit, cap)));
        }
        // Verify that the gasUsed is <= gasLimit
        if header.gas_used > header.gas_limit {
            return Err(Error::msg(format!("invalid gasUsed: have {}, gasLimit {}", header.gas_used, header.gas_limit)));
        }

        // Verify that the gas limit remains within allowed bounds
        let mut diff = (parent.gas_limit as i64).wrapping_sub(header.gas_limit as i64);
        if diff < 0 {
            diff = diff.wrapping_mul(-1);
        }
        let limit = parent.gas_limit / ORIGINAL_GAS_LIMIT_BOUND_DIVISOR;

        if diff as u64 >= limit || header.gas_limit < ORIGINAL_MIN_GAS_LIMIT {
            return Err(Error::msg(format!("invalid gas limit: have {}, want {} += {}", header.gas_limit, parent.gas_limit, limit)));
        }
        // Verify that the block number is parent's +1
        if u256_to_bigint(header.number) - u256_to_bigint(parent.number) != BigInt::from(1) {
            return Err(Error::InvalidNumber);
        }
        // Verify the engine specific seal securing the block
        if seal {
            self.verify_seal(Some(chain), header, false)?;
        }
        // If all checks passed, validate any special fields for hard forks
        verify_dao_header_extra_data(chain.config(), header)?;
        verify_fork_hashes(chain.config(), header, uncle)?;
        Ok(())
    }

    /// `CalcDifficulty` is the difficulty adjustment algorithm. It returns the difficulty that
    /// a new block should have when created at time given the parent block's time and
    /// difficulty.
    pub fn calc_difficulty_big(&self, chain: &dyn ChainHeaderReader, time: u64, parent: &Header) -> BigInt {
        calc_difficulty_big(chain.config(), time, parent)
    }

    /// verifySeal checks whether a block satisfies the PoW difficulty requirements, either
    /// using the usual ethash cache for it, or alternatively using a full DAG to make remote
    /// mining fast.
    pub(crate) fn verify_seal(&self, chain: Option<&dyn ChainHeaderReader>, header: &Header, mut fulldag: bool) -> Result<(), Error> {
        // Quorum: ethash consensus is only used in raft for Quorum, skip verifySeal
        if let Some(c) = chain {
            if c.config().is_quorum {
                return Ok(());
            }
        }
        // If we're running a fake PoW, accept any seal as valid
        if self.config.pow_mode == Mode::Fake || self.config.pow_mode == Mode::FullFake {
            std::thread::sleep(self.fake_delay);
            if self.fake_fail == low_u64(&header.number) {
                return Err(ERR_INVALID_POW());
            }
            return Ok(());
        }
        // If we're running a shared PoW, delegate verification to it
        if let Some(s) = &self.shared {
            return s.verify_seal(chain, header, fulldag);
        }
        // Ensure that we have a valid difficulty for the block
        if header.difficulty.is_zero() {
            return Err(ERR_INVALID_DIFFICULTY());
        }
        // Recompute the digest and PoW values
        let number = low_u64(&header.number);
        let seal_hash = self.seal_hash_of(header);
        let mut result: Option<([u8; 32], [u8; 32])> = None;

        // If fast-but-heavy PoW verification was requested, use an ethash dataset
        if fulldag {
            let dataset = self.dataset(number, true);
            if dataset.generated() {
                result = Some(hashimoto_full(dataset.words(), &seal_hash.0, low_u64_nonce(header)));
            } else {
                // Dataset not yet generated, don't hang, use a cache instead
                fulldag = false;
            }
        }
        // If slow-but-light PoW verification was requested (or DAG not yet ready), use an ethash cache
        if !fulldag {
            let cache = self.cache(number);

            let mut size = dataset_size(number);
            if self.config.pow_mode == Mode::Test {
                size = 32 * 1024;
            }
            result = Some(hashimoto_light(size, cache.words(), &seal_hash.0, low_u64_nonce(header)));
        }
        let (digest, result) = result.expect("one of the two verification paths ran");
        // Verify the calculated values against the ones provided in the header
        if header.mix_digest.0 != digest {
            return Err(ERR_INVALID_MIX_DIGEST());
        }
        let target = target_of(&header.difficulty);
        if BigInt::from_bytes_be(quorum_common::math::num_bigint::Sign::Plus, &result) > target {
            return Err(ERR_INVALID_POW());
        }
        Ok(())
    }

    /// SealHash returns the hash of a block prior to it being sealed.
    pub fn seal_hash_of(&self, header: &Header) -> Hash {
        let mut buf = Vec::with_capacity(512);
        encode_list(&mut buf, |o| {
            header.parent_hash.rlp_append(o);
            header.uncle_hash.rlp_append(o);
            header.coinbase.rlp_append(o);
            header.root.rlp_append(o);
            header.tx_hash.rlp_append(o);
            header.receipt_hash.rlp_append(o);
            header.bloom.rlp_append(o);
            header.difficulty.rlp_append(o);
            header.number.rlp_append(o);
            header.gas_limit.rlp_append(o);
            header.gas_used.rlp_append(o);
            header.time.rlp_append(o);
            header.extra.rlp_append(o);
        });
        quorum_common::keccak256(&buf)
    }
}

/// `header.Nonce.Uint64()`
fn low_u64_nonce(header: &Header) -> u64 {
    header.nonce.uint64()
}

/// `CalcDifficulty` is the difficulty adjustment algorithm. It returns the difficulty that a
/// new block should have when created at time given the parent block's time and difficulty.
pub fn calc_difficulty_big(config: &ChainConfig, time: u64, parent: &Header) -> BigInt {
    let next = parent.number.wrapping_add(U256::from(1u64));
    if config.is_catalyst(&next) {
        BigInt::from(1)
    } else if config.is_muir_glacier(&next) {
        make_difficulty_calculator(BigInt::from(9_000_000))(time, parent) // EIP 2384
    } else if config.is_constantinople(&next) {
        make_difficulty_calculator(BigInt::from(5_000_000))(time, parent) // EIP-1234
    } else if config.is_byzantium(&next) {
        make_difficulty_calculator(BigInt::from(3_000_000))(time, parent) // EIP-649
    } else if config.is_homestead(&next) {
        calc_difficulty_homestead(time, parent)
    } else {
        calc_difficulty_frontier(time, parent)
    }
}

/// `CalcDifficulty` clamped to 256 bits (the header field type); the 2^(periodCount-2) bomb
/// only exceeds that for block numbers no chain reaches.
pub fn calc_difficulty(config: &ChainConfig, time: u64, parent: &Header) -> U256 {
    quorum_common::math::bigint_to_u256(&calc_difficulty_big(config, time, parent)).unwrap_or(U256::MAX)
}

/// AccumulateRewards credits the coinbase of the given block with the mining reward. The
/// total reward consists of the static block reward and rewards for included uncles. The
/// coinbase of each uncle block is also rewarded.
pub fn accumulate_rewards(config: &ChainConfig, state: &StateDb, header: &Header, uncles: &[Header]) {
    // Skip block reward in catalyst mode
    if config.is_catalyst(&header.number) {
        return;
    }

    // Quorum:
    // Historically, quorum was adding (static) reward to account 0x0.
    // So need to ensure this is still the case if gas price is not enabled, otherwise reward goes to coinbase.
    let mut header_coinbase = header.coinbase;
    if config.is_quorum && !config.is_gas_price_enabled(&header.number) {
        header_coinbase = Address::default();
    }

    // Select the correct block reward based on chain progression
    let mut block_reward = FRONTIER_BLOCK_REWARD;
    if config.is_byzantium(&header.number) {
        block_reward = BYZANTIUM_BLOCK_REWARD;
    }
    if config.is_constantinople(&header.number) {
        block_reward = CONSTANTINOPLE_BLOCK_REWARD;
    }

    // Accumulate the rewards for the miner and any included uncles
    let mut reward = u256_to_bigint(block_reward);
    let br = u256_to_bigint(block_reward);
    for uncle in uncles {
        // r = (uncle.Number + 8 - header.Number) * blockReward / 8 (big.Int Euclidean division)
        let r = (u256_to_bigint(uncle.number) + BigInt::from(8) - u256_to_bigint(header.number)) * &br;
        let r = num_integer::Integer::div_floor(&r, &BigInt::from(8));
        match quorum_common::math::bigint_to_u256(&r) {
            Some(v) => state.add_balance(&uncle.coinbase, &v),
            None => {
                // negative reward (cannot happen for verified uncles): AddBalance of a
                // negative amount subtracts
                if let Some(v) = quorum_common::math::bigint_to_u256(&-r) {
                    state.sub_balance(&uncle.coinbase, &v);
                }
            }
        }
        reward += &br / BigInt::from(32);
    }
    state.add_balance(&header_coinbase, &quorum_common::math::bigint_to_u256(&reward).unwrap_or(U256::MAX));
}

impl Engine for Ethash {
    /// Author implements consensus.Engine, returning the header's coinbase as the
    /// proof-of-work verified author of the block.
    fn author(&self, header: &Header) -> Result<Address, Error> {
        self.author_of(header)
    }

    /// VerifyHeader checks whether a header conforms to the consensus rules of the stock
    /// Ethereum ethash engine.
    fn verify_header(&self, chain: &dyn ChainHeaderReader, header: &Header, seal: bool) -> Result<(), Error> {
        // If we're running a full engine faking, accept any input as valid
        if self.config.pow_mode == Mode::FullFake {
            return Ok(());
        }
        // Short circuit if the header is known, or its parent not
        let number = low_u64(&header.number);
        if chain.get_header(&header.hash(), number).is_some() {
            return Ok(());
        }
        let parent = match chain.get_header(&header.parent_hash, number.wrapping_sub(1)) {
            None => return Err(Error::UnknownAncestor),
            Some(p) => p,
        };
        // Sanity checks passed, do a proper verification
        self.verify_header_inner(chain, header, &parent, false, seal, unix_now())
    }

    /// VerifyHeaders is similar to VerifyHeader, but verifies a batch of headers concurrently.
    /// The method returns a quit signal to abort the operations and a results channel to
    /// retrieve the async verifications.
    fn verify_headers(&self, chain: Arc<dyn ChainHeaderReader>, headers: Vec<Arc<Header>>, seals: Vec<bool>) -> (Signal, Receiver<Result<(), Error>>) {
        let abort = Signal::new();
        let (errors_out, results) = channel();
        // If we're running a full engine faking, accept any input as valid
        if self.config.pow_mode == Mode::FullFake || headers.is_empty() {
            for _ in 0..headers.len() {
                let _ = errors_out.send(Ok(()));
            }
            return (abort, results);
        }
        let me = self.me.upgrade().expect("engine alive");

        // Spawn as many workers as allowed threads
        let mut workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        if headers.len() < workers {
            workers = headers.len();
        }
        let n = headers.len();
        let unix_now = unix_now();
        let headers = Arc::new(headers);
        let seals = Arc::new(seals);
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (done_tx, done_rx) = channel::<Option<(usize, Result<(), Error>)>>();

        for _ in 0..workers {
            let (me, chain, headers, seals, next, done_tx, abort) = (me.clone(), chain.clone(), headers.clone(), seals.clone(), next.clone(), done_tx.clone(), abort.clone());
            std::thread::spawn(move || loop {
                if abort.is_closed() {
                    return;
                }
                let index = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if index >= n {
                    return;
                }
                let r = me.verify_header_worker(&*chain, &headers, &seals, index, unix_now);
                if done_tx.send(Some((index, r))).is_err() {
                    return;
                }
            });
        }
        {
            let tx = done_tx.clone();
            abort.subscribe(move || {
                let _ = tx.send(None);
            });
        }
        drop(done_tx);
        // Collect the results in order
        std::thread::spawn(move || {
            let mut out = 0;
            let mut checked = vec![false; n];
            let mut errors: Vec<Option<Result<(), Error>>> = (0..n).map(|_| None).collect();
            while let Ok(Some((index, r))) = done_rx.recv() {
                errors[index] = Some(r);
                checked[index] = true;
                while checked[out] {
                    let _ = errors_out.send(errors[out].take().expect("result recorded"));
                    out += 1;
                    if out == n {
                        return;
                    }
                }
            }
        });
        (abort, results)
    }

    /// VerifyUncles verifies that the given block's uncles conform to the consensus rules of
    /// the stock Ethereum ethash engine.
    fn verify_uncles(&self, chain: &dyn ChainReader, block: &Block) -> Result<(), Error> {
        // If we're running a full engine faking, accept any input as valid
        if self.config.pow_mode == Mode::FullFake {
            return Ok(());
        }
        // Verify that there are at most 2 uncles included in this block
        if block.uncles().len() > MAX_UNCLES {
            return Err(ERR_TOO_MANY_UNCLES());
        }
        if block.uncles().is_empty() {
            return Ok(());
        }
        // Gather the set of past uncles and ancestors
        let mut uncles: HashSet<Hash> = HashSet::new();
        let mut ancestors: HashMap<Hash, Arc<Header>> = HashMap::new();

        let mut number = block.number_u64().wrapping_sub(1);
        let mut parent = block.parent_hash();
        for _ in 0..7 {
            let ancestor_header = match chain.get_header(&parent, number) {
                None => break,
                Some(h) => h,
            };
            ancestors.insert(parent, ancestor_header.clone());
            // If the ancestor doesn't have any uncles, we don't have to iterate them
            if ancestor_header.uncle_hash != EMPTY_UNCLE_HASH {
                // Need to add those uncles to the blacklist too
                match chain.get_block(&parent, number) {
                    None => break,
                    Some(ancestor) => {
                        for uncle in ancestor.uncles() {
                            uncles.insert(uncle.hash());
                        }
                    }
                }
            }
            parent = ancestor_header.parent_hash;
            number = number.wrapping_sub(1);
        }
        ancestors.insert(block.hash(), Arc::new(block.header()));
        uncles.insert(block.hash());

        // Verify each of the uncles that it's recent, but not an ancestor
        for uncle in block.uncles() {
            // Make sure every uncle is rewarded only once
            let hash = uncle.hash();
            if uncles.contains(&hash) {
                return Err(ERR_DUPLICATE_UNCLE());
            }
            uncles.insert(hash);

            // Make sure the uncle has a valid ancestry
            if ancestors.contains_key(&hash) {
                return Err(ERR_UNCLE_IS_ANCESTOR());
            }
            let uncle_parent = match ancestors.get(&uncle.parent_hash) {
                Some(p) if uncle.parent_hash != block.parent_hash() => p,
                _ => return Err(ERR_DANGLING_UNCLE()),
            };
            self.verify_header_inner(chain, uncle, uncle_parent, true, true, unix_now())?;
        }
        Ok(())
    }

    /// Prepare implements consensus.Engine, initializing the difficulty field of a header to
    /// conform to the ethash protocol. The changes are done inline.
    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header) -> Result<(), Error> {
        let parent = match chain.get_header(&header.parent_hash, low_u64(&header.number).wrapping_sub(1)) {
            None => return Err(Error::UnknownAncestor),
            Some(p) => p,
        };
        header.difficulty = self.calc_difficulty(chain, header.time, &parent);
        Ok(())
    }

    /// Finalize implements consensus.Engine, accumulating the block and uncle rewards,
    /// setting the final state on the header.
    fn finalize(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, _txs: &[Arc<Transaction>], uncles: &[Header]) {
        // Accumulate any block and uncle rewards and commit the final state root
        accumulate_rewards(chain.config(), state, header, uncles);
        header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
    }

    /// FinalizeAndAssemble implements consensus.Engine, accumulating the block and uncle
    /// rewards, setting the final state and assembling the block.
    fn finalize_and_assemble(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, txs: &[Arc<Transaction>], uncles: &[Header], receipts: &[Receipt]) -> Result<Block, Error> {
        // Finalize block
        self.finalize(chain, header, state, txs, uncles);

        // Header seems complete, assemble into a block and return
        Ok(Block::new(header, txs, uncles, receipts, &mut StackTrieHasher::new()))
    }

    fn seal(&self, chain: Arc<dyn ChainHeaderReader>, block: Arc<Block>, results: Sender<Arc<Block>>, stop: Signal) -> Result<(), Error> {
        self.seal_inner(Some(chain), block, Some(results), Some(stop))
    }

    fn seal_hash(&self, header: &Header) -> Hash {
        self.seal_hash_of(header)
    }

    /// CalcDifficulty is the difficulty adjustment algorithm. It returns the difficulty that
    /// a new block should have when created at time given the parent block's time and
    /// difficulty.
    fn calc_difficulty(&self, chain: &dyn ChainHeaderReader, time: u64, parent: &Header) -> U256 {
        calc_difficulty(chain.config(), time, parent)
    }

    /// APIs implements consensus.Engine, returning the user facing RPC APIs.
    fn apis(&self, _chain: Arc<dyn ChainHeaderReader>) -> Vec<quorum_rpc::Api> {
        let me = self.me.upgrade().expect("engine alive");
        // In order to ensure backward compatibility, we exposes ethash RPC APIs to both eth
        // and ethash namespaces.
        vec![
            quorum_rpc::Api { namespace: "eth".into(), version: "1.0".into(), service: api_service(me.clone()), public: true },
            quorum_rpc::Api { namespace: "ethash".into(), version: "1.0".into(), service: api_service(me), public: true },
        ]
    }

    /// Protocol implements consensus.Engine.Protocol
    fn protocol(&self) -> crate::Protocol {
        crate::eth_protocol()
    }

    /// Close closes the exit channel to notify all backend threads exiting.
    fn close(&self) -> Result<(), Error> {
        self.close_engine();
        Ok(())
    }
}

impl crate::PoW for Ethash {
    fn hashrate(&self) -> f64 {
        Ethash::hashrate(self)
    }
}

