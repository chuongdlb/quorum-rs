//! Port of `consensus/clique/clique.go`: the proof-of-authority consensus engine.

use crate::api::Api;
use crate::lru::Lru;
use crate::snapshot::Snapshot;
use crate::*;
use quorum_common::{keccak256, Address, Hash, U256};
use quorum_consensus::{
    clique_protocol, ChainHeaderReader, ChainReader, Engine, Error, Protocol, Signal, ERR_FUTURE_BLOCK,
    ERR_UNKNOWN_ANCESTOR,
};
use quorum_ethdb::{KeyValueReader, KeyValueWriter};
use quorum_params::CliqueConfig;
use quorum_rlp::{encode_list, Encodable};
use quorum_state::StateDb;
use quorum_types::{calc_uncle_hash, Block, Header, Receipt, Transaction, EMPTY_UNCLE_HASH};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Go `SignerFn`: a signer callback to sign a hash with an account (`accounts.Account` is
/// reduced to the signer's address, the only field Go ever sets there).
pub type SignerFn = Arc<dyn Fn(&Address, &str, &[u8]) -> Result<Vec<u8>, Error> + Send + Sync>;

/// The key-value store the engine keeps its snapshot checkpoints in (Go `ethdb.Database`,
/// of which only `Get`/`Put` are used).
pub trait SnapshotDb: KeyValueReader + KeyValueWriter + Send + Sync {}
impl<T: KeyValueReader + KeyValueWriter + Send + Sync + ?Sized> SnapshotDb for T {}

struct DbHandle<D: ?Sized>(Arc<D>);

impl<D: KeyValueReader + ?Sized> KeyValueReader for DbHandle<D> {
    fn has(&self, key: &[u8]) -> quorum_ethdb::Result<bool> {
        self.0.has(key)
    }
    fn get(&self, key: &[u8]) -> quorum_ethdb::Result<Vec<u8>> {
        self.0.get(key)
    }
}

impl<D: KeyValueWriter + ?Sized> KeyValueWriter for DbHandle<D> {
    fn put(&self, key: &[u8], value: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> quorum_ethdb::Result<()> {
        self.0.delete(key)
    }
}

/// The fields Go protects with `Clique.lock`.
struct Signing {
    /// Current list of proposals we are pushing
    proposals: HashMap<Address, bool>,
    /// Ethereum address of the signing key
    signer: Address,
    /// Signer function to authorize hashes with
    sign_fn: Option<SignerFn>,
}

pub(crate) struct Inner {
    /// Consensus engine configuration parameters
    pub(crate) config: CliqueConfig,
    /// Database to store and retrieve snapshot checkpoints
    db: Arc<dyn SnapshotDb>,
    /// Snapshots for recent block to speed up reorgs
    recents: Mutex<Lru<Hash, Arc<Snapshot>>>,
    /// Signatures of recent blocks to speed up mining
    signatures: Arc<SigCache>,
    lock: RwLock<Signing>,
    /// Skip difficulty verifications
    fake_diff: bool,
}

/// Go `Clique`: the proof-of-authority consensus engine proposed to support the Ethereum
/// testnet following the Ropsten attacks. Cloning shares the engine (it is a handle).
#[derive(Clone)]
pub struct Clique(pub(crate) Arc<Inner>);

/// Go `ecrecover`: extracts the Ethereum account address from a signed header.
pub fn ecrecover(header: &Header, sigcache: &SigCache) -> Result<Address, Error> {
    // If the signature's already cached, return that
    let hash = header.hash();
    if let Some(address) = sigcache.get(&hash) {
        return Ok(address);
    }
    // Retrieve the signature from the header extra-data
    if header.extra.len() < EXTRA_SEAL {
        return Err(err_missing_signature());
    }
    let signature = &header.extra[header.extra.len() - EXTRA_SEAL..];

    // Recover the public key and the Ethereum address
    let pubkey = quorum_crypto::ecrecover(&seal_hash(header).0, signature).map_err(Error::other)?;
    let mut signer = Address::ZERO;
    signer.0.copy_from_slice(&keccak256(&pubkey[1..]).0[12..]);

    sigcache.add(hash, signer);
    Ok(signer)
}

impl Clique {
    /// Go `New`: creates a Clique proof-of-authority consensus engine with the initial signers
    /// set to the ones provided by the user.
    pub fn new<D: KeyValueReader + KeyValueWriter + Send + Sync + 'static + ?Sized>(config: &CliqueConfig, db: Arc<D>) -> Clique {
        Clique::with_options(config, db, false)
    }

    pub(crate) fn with_options<D: KeyValueReader + KeyValueWriter + Send + Sync + 'static + ?Sized>(
        config: &CliqueConfig,
        db: Arc<D>,
        fake_diff: bool,
    ) -> Clique {
        // Set any missing consensus parameters to their defaults
        let mut conf = config.clone();
        if conf.epoch == 0 {
            conf.epoch = EPOCH_LENGTH;
        }
        // Allocate the snapshot caches and create the engine
        Clique(Arc::new(Inner {
            config: conf,
            db: Arc::new(DbHandle(db)),
            recents: Mutex::new(Lru::new(INMEMORY_SNAPSHOTS)),
            signatures: Arc::new(SigCache::new(INMEMORY_SIGNATURES)),
            lock: RwLock::new(Signing { proposals: HashMap::new(), signer: Address::ZERO, sign_fn: None }),
            fake_diff,
        }))
    }

    /// The (defaulted) engine configuration.
    pub fn config(&self) -> &CliqueConfig {
        &self.0.config
    }

    /// Go `Authorize`: injects a private key into the consensus engine to mint new blocks with.
    pub fn authorize(&self, signer: Address, sign_fn: SignerFn) {
        let mut g = self.0.lock.write().unwrap();
        g.signer = signer;
        g.sign_fn = Some(sign_fn);
    }

    /// The `Clique.proposals` map as the API sees it (copy).
    pub(crate) fn proposals(&self) -> HashMap<Address, bool> {
        self.0.lock.read().unwrap().proposals.clone()
    }

    pub(crate) fn propose(&self, address: Address, auth: bool) {
        self.0.lock.write().unwrap().proposals.insert(address, auth);
    }

    pub(crate) fn discard(&self, address: &Address) {
        self.0.lock.write().unwrap().proposals.remove(address);
    }

    /// Go `verifyHeader`: checks whether a header conforms to the consensus rules. The caller
    /// may optionally pass in a batch of parents (ascending order) to avoid looking those up
    /// from the database. This is useful for concurrently verifying a batch of new headers.
    pub(crate) fn verify_header_with_parents(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
    ) -> Result<(), Error> {
        let number = header_number(header);

        // Don't waste time checking blocks from the future
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let adjusted_time_now = now.wrapping_add(self.0.config.allowed_future_block_time as i64);
        if header.time > adjusted_time_now as u64 {
            return Err(ERR_FUTURE_BLOCK);
        }
        // Checkpoint blocks need to enforce zero beneficiary
        let checkpoint = number % self.0.config.epoch == 0;
        if checkpoint && header.coinbase != Address::ZERO {
            return Err(err_invalid_checkpoint_beneficiary());
        }
        // Nonces must be 0x00..0 or 0xff..f, zeroes enforced on checkpoints
        if header.nonce.0 != NONCE_AUTH_VOTE && header.nonce.0 != NONCE_DROP_VOTE {
            return Err(err_invalid_vote());
        }
        if checkpoint && header.nonce.0 != NONCE_DROP_VOTE {
            return Err(err_invalid_checkpoint_vote());
        }
        // Check that the extra-data contains both the vanity and signature
        if header.extra.len() < EXTRA_VANITY {
            return Err(err_missing_vanity());
        }
        if header.extra.len() < EXTRA_VANITY + EXTRA_SEAL {
            return Err(err_missing_signature());
        }
        // Ensure that the extra-data contains a signer list on checkpoint, but none otherwise
        let signers_bytes = header.extra.len() - EXTRA_VANITY - EXTRA_SEAL;
        if !checkpoint && signers_bytes != 0 {
            return Err(err_extra_signers());
        }
        if checkpoint && signers_bytes % Address::LEN != 0 {
            return Err(err_invalid_checkpoint_signers());
        }
        // Ensure that the mix digest is zero as we don't have fork protection currently
        if header.mix_digest != Hash::ZERO {
            return Err(err_invalid_mix_digest());
        }
        // Ensure that the block doesn't contain any uncles which are meaningless in PoA
        if header.uncle_hash != EMPTY_UNCLE_HASH {
            return Err(err_invalid_uncle_hash());
        }
        // Ensure that the block's difficulty is meaningful (may not be correct at this point)
        if number > 0 && header.difficulty != U256::from(DIFF_IN_TURN) && header.difficulty != U256::from(DIFF_NO_TURN) {
            return Err(err_invalid_difficulty());
        }
        // If all checks passed, validate any special fields for hard forks
        quorum_consensus::misc::verify_fork_hashes(chain.config(), header, false)?;
        // All basic checks passed, verify cascading fields
        self.verify_cascading_fields(chain, header, parents)
    }

    /// Go `verifyCascadingFields`: all the header fields that depend on the parent.
    fn verify_cascading_fields(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
    ) -> Result<(), Error> {
        // The genesis block is the always valid dead-end
        let number = header_number(header);
        if number == 0 {
            return Ok(());
        }
        // Ensure that the block's timestamp isn't too close to its parent
        let parent = match parents.last() {
            Some(p) => Some(p.clone()),
            None => chain.get_header(&header.parent_hash, number - 1),
        };
        match &parent {
            Some(p) if header_number(p) == number - 1 && p.hash() == header.parent_hash => {}
            _ => return Err(ERR_UNKNOWN_ANCESTOR),
        }
        let parent = parent.unwrap();
        if parent.time.wrapping_add(self.0.config.period) > header.time {
            return Err(err_invalid_timestamp());
        }
        // Retrieve the snapshot needed to verify this header and cache it
        let snap = self.snapshot(chain, number - 1, header.parent_hash, parents)?;

        // If the block is a checkpoint block, verify the signer list
        if number % self.0.config.epoch == 0 {
            let mut signers = Vec::with_capacity(snap.signers.len() * Address::LEN);
            for signer in snap.signers() {
                signers.extend_from_slice(&signer.0);
            }
            let extra_suffix = header.extra.len() - EXTRA_SEAL;
            if header.extra[EXTRA_VANITY..extra_suffix] != signers[..] {
                return Err(err_mismatching_checkpoint_signers());
            }
        }
        // All basic checks passed, verify the seal and return
        self.verify_seal_with_parents(chain, header, parents)
    }

    /// Go `snapshot`: retrieves the authorization snapshot at a given point in time.
    pub(crate) fn snapshot(
        &self,
        chain: &dyn ChainHeaderReader,
        mut number: u64,
        mut hash: Hash,
        mut parents: &[Arc<Header>],
    ) -> Result<Arc<Snapshot>, Error> {
        // Search for a snapshot in memory or on disk for checkpoints
        let mut headers: Vec<Arc<Header>> = Vec::new();
        let snap: Arc<Snapshot>;
        loop {
            // If an in-memory snapshot was found, use that
            if let Some(s) = self.0.recents.lock().unwrap().get(&hash) {
                snap = s.clone();
                break;
            }
            // If an on-disk checkpoint snapshot can be found, use that
            if number % CHECKPOINT_INTERVAL == 0 {
                if let Ok(s) = Snapshot::load(self.0.config.clone(), self.0.signatures.clone(), &*self.0.db, &hash) {
                    log::trace!("Loaded voting snapshot from disk number={} hash={:?}", number, hash);
                    snap = Arc::new(s);
                    break;
                }
            }
            // If we're at the genesis, snapshot the initial state. Alternatively if we're at
            // a checkpoint block without a parent (light client CHT), or we have piled up
            // more headers than allowed to be reorged (chain reinit from a freezer), consider
            // the checkpoint trusted and snapshot it.
            if number == 0
                || (number % self.0.config.epoch == 0
                    && (headers.len() as u64 > quorum_params::get_immutability_threshold()
                        || chain.get_header_by_number(number - 1).is_none()))
            {
                if let Some(checkpoint) = chain.get_header_by_number(number) {
                    let hash = checkpoint.hash();

                    // (Go's `make` with a negative length would panic on a malformed
                    // checkpoint header; a short extra-data yields no signers here)
                    let count = checkpoint.extra.len().saturating_sub(EXTRA_VANITY + EXTRA_SEAL) / Address::LEN;
                    let mut signers = vec![Address::ZERO; count];
                    for (i, s) in signers.iter_mut().enumerate() {
                        let off = EXTRA_VANITY + i * Address::LEN;
                        s.0.copy_from_slice(&checkpoint.extra[off..off + Address::LEN]);
                    }
                    let s = Snapshot::new(self.0.config.clone(), self.0.signatures.clone(), number, hash, &signers);
                    s.store(&*self.0.db)?;
                    log::info!("Stored checkpoint snapshot to disk number={} hash={:?}", number, hash);
                    snap = Arc::new(s);
                    break;
                }
            }
            // No snapshot for this header, gather the header and move backward
            let header = if let Some(h) = parents.last() {
                // If we have explicit parents, pick from there (enforced)
                if h.hash() != hash || header_number(h) != number {
                    return Err(ERR_UNKNOWN_ANCESTOR);
                }
                let h = h.clone();
                parents = &parents[..parents.len() - 1];
                h
            } else {
                // No explicit parents (or no more left), reach out to the database
                match chain.get_header(&hash, number) {
                    Some(h) => h,
                    None => return Err(ERR_UNKNOWN_ANCESTOR),
                }
            };
            number = number.wrapping_sub(1);
            hash = header.parent_hash;
            headers.push(header);
        }
        // Previous snapshot found, apply any pending headers on top of it
        headers.reverse();

        let snap = snap.apply(&headers)?;
        self.0.recents.lock().unwrap().add(snap.hash, snap.clone());

        // If we've generated a new checkpoint snapshot, save to disk
        if snap.number % CHECKPOINT_INTERVAL == 0 && !headers.is_empty() {
            snap.store(&*self.0.db)?;
            log::trace!("Stored voting snapshot to disk number={} hash={:?}", snap.number, snap.hash);
        }
        Ok(snap)
    }

    /// Go `verifySeal`: checks whether the signature contained in the header satisfies the
    /// consensus protocol requirements. The method accepts an optional list of parent headers
    /// that aren't yet part of the local blockchain to generate the snapshots from.
    pub(crate) fn verify_seal_with_parents(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &Header,
        parents: &[Arc<Header>],
    ) -> Result<(), Error> {
        // Verifying the genesis block is not supported
        let number = header_number(header);
        if number == 0 {
            return Err(err_unknown_block());
        }
        // Retrieve the snapshot needed to verify this header and cache it
        let snap = self.snapshot(chain, number - 1, header.parent_hash, parents)?;

        // Resolve the authorization key and check against signers
        let signer = ecrecover(header, &self.0.signatures)?;
        if !snap.signers.contains(&signer) {
            return Err(err_unauthorized_signer());
        }
        for (seen, recent) in &snap.recents {
            if *recent == signer {
                // Signer is among recents, only fail if the current block doesn't shift it out
                let limit = (snap.signers.len() / 2 + 1) as u64;
                if *seen > number.wrapping_sub(limit) {
                    return Err(err_recently_signed());
                }
            }
        }
        // Ensure that the difficulty corresponds to the turn-ness of the signer
        if !self.0.fake_diff {
            let inturn = snap.inturn(number, &signer);
            if inturn && header.difficulty != U256::from(DIFF_IN_TURN) {
                return Err(err_wrong_difficulty());
            }
            if !inturn && header.difficulty != U256::from(DIFF_NO_TURN) {
                return Err(err_wrong_difficulty());
            }
        }
        Ok(())
    }

    /// Go `calcDifficulty`: the difficulty a block should have given the snapshot and signer.
    fn calc_difficulty_for(snap: &Snapshot, signer: &Address) -> U256 {
        if snap.inturn(snap.number + 1, signer) {
            U256::from(DIFF_IN_TURN)
        } else {
            U256::from(DIFF_NO_TURN)
        }
    }
}

/// Go `SealHash`: returns the hash of a block prior to it being sealed.
pub fn seal_hash(header: &Header) -> Hash {
    let mut buf = Vec::with_capacity(512);
    encode_sig_header(&mut buf, header);
    keccak256(&buf)
}

/// Go `CliqueRLP`: returns the rlp bytes which needs to be signed for the proof-of-authority
/// sealing. The RLP to sign consists of the entire header apart from the 65 byte signature
/// contained at the end of the extra data.
///
/// Note, the method requires the extra data to be at least 65 bytes, otherwise it will panic.
/// This is done to avoid accidentally using both forms (signature present or not), which
/// could be abused to produce different hashes for the same header.
pub fn clique_rlp(header: &Header) -> Vec<u8> {
    let mut buf = Vec::with_capacity(512);
    encode_sig_header(&mut buf, header);
    buf
}

fn encode_sig_header(out: &mut Vec<u8>, header: &Header) {
    let sig_len = header.extra.len().checked_sub(EXTRA_SEAL).expect("slice bounds out of range"); // Yes, this will panic if extra is too short
    encode_list(out, |o| {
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
        header.extra[..sig_len].rlp_append(o);
        header.mix_digest.rlp_append(o);
        header.nonce.rlp_append(o);
    });
}

impl Engine for Clique {
    /// Go `Author`: implements consensus.Engine, returning the Ethereum address recovered from
    /// the signature in the header's extra-data section.
    fn author(&self, header: &Header) -> Result<Address, Error> {
        ecrecover(header, &self.0.signatures)
    }

    /// Go `VerifyHeader`: checks whether a header conforms to the consensus rules.
    fn verify_header(&self, chain: &dyn ChainHeaderReader, header: &Header, _seal: bool) -> Result<(), Error> {
        self.verify_header_with_parents(chain, header, &[])
    }

    /// Go `VerifyHeaders`: similar to VerifyHeader, but verifies a batch of headers. The
    /// method returns a quit channel to abort the operations and a results channel to
    /// retrieve the async verifications (the order is that of the input slice).
    fn verify_headers(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        headers: Vec<Arc<Header>>,
        _seals: Vec<bool>,
    ) -> (Signal, Receiver<Result<(), Error>>) {
        let abort = Signal::new();
        let (tx, rx) = channel();
        let (engine, quit) = (self.clone(), abort.clone());
        std::thread::spawn(move || {
            for (i, header) in headers.iter().enumerate() {
                let err = engine.verify_header_with_parents(&*chain, header, &headers[..i]);
                if quit.is_closed() {
                    return;
                }
                if tx.send(err).is_err() {
                    return;
                }
            }
        });
        (abort, rx)
    }

    /// Go `VerifyUncles`: implements consensus.Engine, always returning an error for any
    /// uncles as this consensus mechanism doesn't permit uncles.
    fn verify_uncles(&self, _chain: &dyn ChainReader, block: &Block) -> Result<(), Error> {
        if !block.uncles().is_empty() {
            return Err(Error::msg("uncles not allowed"));
        }
        Ok(())
    }

    /// Go `Prepare`: implements consensus.Engine, preparing all the consensus fields of the
    /// header for running the transactions on top.
    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header) -> Result<(), Error> {
        // If the block isn't a checkpoint, cast a random vote (good enough for now)
        header.coinbase = Address::ZERO;
        header.nonce = Default::default();

        let number = header_number(header);

        // Assemble the voting snapshot to check which votes make sense
        let snap = self.snapshot(chain, number.wrapping_sub(1), header.parent_hash, &[])?;

        if number % self.0.config.epoch != 0 {
            // Gather all the proposals that make sense voting on
            let g = self.0.lock.read().unwrap();
            let addresses: Vec<Address> =
                g.proposals.iter().filter(|(address, authorize)| snap.valid_vote(address, **authorize)).map(|(a, _)| *a).collect();

            // If there's pending proposals, cast a vote on them
            if !addresses.is_empty() {
                header.coinbase = addresses[rand_below(addresses.len() as u64) as usize];
                if g.proposals[&header.coinbase] {
                    header.nonce.0.copy_from_slice(&NONCE_AUTH_VOTE);
                } else {
                    header.nonce.0.copy_from_slice(&NONCE_DROP_VOTE);
                }
            }
        }
        // Set the correct difficulty
        let signer = self.0.lock.read().unwrap().signer;
        header.difficulty = Clique::calc_difficulty_for(&snap, &signer);

        // Ensure the extra data has all its components
        if header.extra.len() < EXTRA_VANITY {
            header.extra.resize(EXTRA_VANITY, 0x00);
        }
        header.extra.truncate(EXTRA_VANITY);

        if number % self.0.config.epoch == 0 {
            for signer in snap.signers() {
                header.extra.extend_from_slice(&signer.0);
            }
        }
        header.extra.extend_from_slice(&[0u8; EXTRA_SEAL]);

        // Mix digest is reserved for now, set to empty
        header.mix_digest = Hash::ZERO;

        // Ensure the timestamp has the correct delay
        let parent = chain.get_header(&header.parent_hash, number.wrapping_sub(1));
        let Some(parent) = parent else {
            return Err(ERR_UNKNOWN_ANCESTOR);
        };
        header.time = parent.time.wrapping_add(self.0.config.period);
        let now = unix_now();
        if header.time < now {
            header.time = now;
        }
        Ok(())
    }

    /// Go `Finalize`: implements consensus.Engine, ensuring no uncles are set, nor block
    /// rewards given.
    fn finalize(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        _txs: &[Arc<Transaction>],
        _uncles: &[Header],
    ) {
        // No block rewards in PoA, so the state remains as is and uncles are dropped
        header.root = state.intermediate_root(chain.config().is_eip158(&header.number));
        header.uncle_hash = calc_uncle_hash(&[]);
    }

    /// Go `FinalizeAndAssemble`: implements consensus.Engine, ensuring no uncles are set, nor
    /// block rewards given, and returns the final block.
    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error> {
        // Finalize block
        self.finalize(chain, header, state, txs, uncles);

        // Assemble and return the final block for sealing
        Ok(Block::new(header, txs, &[], receipts, &mut quorum_trie::StackTrie::new(None)))
    }

    /// Go `Seal`: implements consensus.Engine, attempting to create a sealed block using the
    /// local signing credentials.
    fn seal(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        block: Arc<Block>,
        results: Sender<Arc<Block>>,
        stop: Signal,
    ) -> Result<(), Error> {
        let mut header = block.header();

        // Sealing the genesis block is not supported
        let number = header_number(&header);
        if number == 0 {
            return Err(err_unknown_block());
        }
        // For 0-period chains, refuse to seal empty blocks (no reward but would spin sealing)
        if self.0.config.period == 0 && block.transactions().is_empty() {
            log::info!("Sealing paused, waiting for transactions");
            return Ok(());
        }
        // Don't hold the signer fields for the entire sealing procedure
        let (signer, sign_fn) = {
            let g = self.0.lock.read().unwrap();
            (g.signer, g.sign_fn.clone())
        };
        // Bail out if we're unauthorized to sign a block
        let snap = self.snapshot(&*chain, number - 1, header.parent_hash, &[])?;
        if !snap.signers.contains(&signer) {
            return Err(err_unauthorized_signer());
        }
        // If we're amongst the recent signers, wait for the next block
        for (seen, recent) in &snap.recents {
            if *recent == signer {
                // Signer is among recents, only wait if the current block doesn't shift it out
                let limit = (snap.signers.len() / 2 + 1) as u64;
                if number < limit || *seen > number - limit {
                    log::info!("Signed recently, must wait for others");
                    return Ok(());
                }
            }
        }
        // Sweet, the protocol permits us to sign the block, wait for our time
        let mut delay_ns: i128 = (header.time as i128 - unix_now() as i128) * 1_000_000_000; // nolint: gosimple
        if header.difficulty == U256::from(DIFF_NO_TURN) {
            // It's not our turn explicitly to sign, delay it a bit
            let wiggle_ns = (snap.signers.len() as u64 / 2 + 1) as i128 * (WIGGLE_TIME_MS as i128 * 1_000_000);
            delay_ns += rand_below(wiggle_ns as u64) as i128;

            log::trace!("Out-of-turn signing requested wiggle={:?}", Duration::from_nanos(wiggle_ns as u64));
        }
        // Sign all the things!
        let Some(sign_fn) = sign_fn else {
            return Err(Error::msg("signer function not set"));
        };
        let sighash = sign_fn(&signer, MIMETYPE_CLIQUE, &clique_rlp(&header))?;
        if header.extra.len() < EXTRA_SEAL {
            return Err(err_missing_signature());
        }
        let off = header.extra.len() - EXTRA_SEAL;
        let n = sighash.len().min(EXTRA_SEAL);
        header.extra[off..off + n].copy_from_slice(&sighash[..n]);

        // Wait until sealing is terminated or delay timeout.
        log::trace!("Waiting for slot to sign and propagate delay={:?}", Duration::from_nanos(delay_ns.max(0) as u64));
        std::thread::spawn(move || {
            if delay_ns > 0 && stop.wait_timeout(Duration::from_nanos(delay_ns.min(u64::MAX as i128) as u64)) {
                return;
            }
            if stop.is_closed() {
                return;
            }
            if results.send(Arc::new(block.with_seal(&header))).is_err() {
                log::warn!("Sealing result is not read by miner sealhash={:?}", seal_hash(&header));
            }
        });

        Ok(())
    }

    /// Go `SealHash`: returns the hash of a block prior to it being sealed.
    fn seal_hash(&self, header: &Header) -> Hash {
        seal_hash(header)
    }

    /// Go `CalcDifficulty`: the difficulty adjustment algorithm. It returns the difficulty
    /// that a new block should have based on the previous blocks in the chain and the current
    /// signer. (Go returns a nil `*big.Int` when the snapshot is unavailable; here that is
    /// zero.)
    fn calc_difficulty(&self, chain: &dyn ChainHeaderReader, _time: u64, parent: &Header) -> U256 {
        let snap = match self.snapshot(chain, header_number(parent), parent.hash(), &[]) {
            Ok(s) => s,
            Err(_) => return U256::ZERO,
        };
        let signer = self.0.lock.read().unwrap().signer;
        Clique::calc_difficulty_for(&snap, &signer)
    }

    /// Go `APIs`: implements consensus.Engine, returning the user facing RPC API to allow
    /// controlling the signer voting.
    fn apis(&self, chain: Arc<dyn ChainHeaderReader>) -> Vec<quorum_rpc::Api> {
        vec![quorum_rpc::Api {
            namespace: "clique".to_string(),
            version: "1.0".to_string(),
            service: Api::new(chain, self.clone()).service(),
            public: false,
        }]
    }

    fn protocol(&self) -> Protocol {
        clique_protocol()
    }

    /// Go `Close`: implements consensus.Engine. It's a noop for clique as there are no
    /// background threads.
    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `rand.Int63n(n)` / `rand.Intn(n)` (uniform in `[0, n)`, `n > 0`).
pub(crate) fn rand_below(n: u64) -> u64 {
    assert!(n > 0, "invalid argument to Intn");
    // rejection sampling to stay uniform
    let zone = u64::MAX - (u64::MAX % n);
    loop {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).expect("system randomness");
        let v = u64::from_le_bytes(b);
        if v < zone {
            return v % n;
        }
    }
}
