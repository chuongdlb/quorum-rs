//! Port of GoQuorum `consensus/clique`: the proof-of-authority consensus engine.
//!
//! * `clique.go`   -> [`clique`] ([`Clique`], [`seal_hash`], [`clique_rlp`], [`ecrecover`])
//! * `snapshot.go` -> [`snapshot`] ([`Snapshot`], [`Vote`], [`Tally`]); the `clique-<hash>`
//!   database entries are Go's `encoding/json` output, byte for byte
//! * `api.go`      -> [`api`] (the `clique` RPC namespace)
//!
//! The engine implements `quorum_consensus::Engine`. `ethdb.Database` is only used as a
//! key-value store here, so any `KeyValueReader + KeyValueWriter` (including the chain
//! database trait object) is accepted.

mod api;
mod clique;
mod lru;
mod snapshot;

#[cfg(test)]
mod tests;

pub use api::{Api, Status};
pub use clique::*;
pub use snapshot::{Snapshot, Tally, Vote};

use quorum_common::{Address, Hash};
use quorum_consensus::sentinel_error;
use quorum_types::Header;
use std::sync::Mutex;

/// Number of blocks after which to save the vote snapshot to the database.
pub const CHECKPOINT_INTERVAL: u64 = 1024;
/// Number of recent vote snapshots to keep in memory.
pub const INMEMORY_SNAPSHOTS: usize = 128;
/// Number of recent block signatures to keep in memory.
pub const INMEMORY_SIGNATURES: usize = 4096;
/// Random delay (per signer) to allow concurrent signers.
pub const WIGGLE_TIME_MS: u64 = 500;

/// Default number of blocks after which to checkpoint and reset the pending votes.
pub const EPOCH_LENGTH: u64 = 30000;
/// Fixed number of extra-data prefix bytes reserved for signer vanity.
pub const EXTRA_VANITY: usize = 32;
/// Fixed number of extra-data suffix bytes reserved for signer seal.
pub const EXTRA_SEAL: usize = quorum_crypto::SIGNATURE_LENGTH;

/// Magic nonce number to vote on adding a new signer.
pub const NONCE_AUTH_VOTE: [u8; 8] = [0xff; 8];
/// Magic nonce number to vote on removing a signer.
pub const NONCE_DROP_VOTE: [u8; 8] = [0x00; 8];

/// Block difficulty for in-turn signatures.
pub const DIFF_IN_TURN: u64 = 2;
/// Block difficulty for out-of-turn signatures.
pub const DIFF_NO_TURN: u64 = 1;

/// `accounts.MimetypeClique`.
pub const MIMETYPE_CLIQUE: &str = "application/x-clique-header";

sentinel_error!(
    /// Returned if a block's number doesn't correspond with a known block (also: a snapshot
    /// requested for block zero's seal).
    pub err_unknown_block, "unknown block");
sentinel_error!(
    /// Returned if a checkpoint/epoch transition block has a beneficiary set to non-zeroes.
    pub err_invalid_checkpoint_beneficiary, "beneficiary in checkpoint block non-zero");
sentinel_error!(
    /// Returned if a nonce value is neither 0x00..0 nor 0xff..f.
    pub err_invalid_vote, "vote nonce not 0x00..0 or 0xff..f");
sentinel_error!(
    /// Returned for a checkpoint block whose nonce is not zero.
    pub err_invalid_checkpoint_vote, "vote nonce in checkpoint block non-zero");
sentinel_error!(
    /// Returned if a block's extra-data section is shorter than 32 bytes.
    pub err_missing_vanity, "extra-data 32 byte vanity prefix missing");
sentinel_error!(
    /// Returned if a block's extra-data section doesn't seem to contain a 65 byte secp256k1
    /// signature.
    pub err_missing_signature, "extra-data 65 byte signature suffix missing");
sentinel_error!(
    /// Returned if non-checkpoint block contain signer data in their extra-data fields.
    pub err_extra_signers, "non-checkpoint block contains extra signer list");
sentinel_error!(
    /// Returned if a checkpoint block contains an invalid list of signers (i.e. non divisible
    /// by 20 bytes).
    pub err_invalid_checkpoint_signers, "invalid signer list on checkpoint block");
sentinel_error!(
    /// Returned if a checkpoint block contains a list of signers different than the one the
    /// local node calculated.
    pub err_mismatching_checkpoint_signers, "mismatching signer list on checkpoint block");
sentinel_error!(
    /// Returned if a block's mix digest is non-zero.
    pub err_invalid_mix_digest, "non-zero mix digest");
sentinel_error!(
    /// Returned if a block has a non-empty uncle hash.
    pub err_invalid_uncle_hash, "non empty uncle hash");
sentinel_error!(
    /// Returned if the difficulty of a block is neither 1 or 2.
    pub err_invalid_difficulty, "invalid difficulty");
sentinel_error!(
    /// Returned if the difficulty of a block doesn't match the turn of the signer.
    pub err_wrong_difficulty, "wrong difficulty");
sentinel_error!(
    /// Returned if the timestamp of a block is lower than the previous block's timestamp plus
    /// the minimum block period.
    pub err_invalid_timestamp, "invalid timestamp");
sentinel_error!(
    /// Returned if an authorization list is attempted to be modified via out-of-range or
    /// non-contiguous headers.
    pub err_invalid_voting_chain, "invalid voting chain");
sentinel_error!(
    /// Returned if a header is signed by a non-authorized entity.
    pub err_unauthorized_signer, "unauthorized signer");
sentinel_error!(
    /// Returned if a header is signed by an authorized entity that already signed a header
    /// recently, thus is temporarily not allowed to.
    pub err_recently_signed, "recently signed");

/// `header.Number.Uint64()`: the low 64 bits of the block number.
pub(crate) fn header_number(h: &Header) -> u64 {
    h.number.as_limbs()[0]
}

/// The cache of recent block signatures (Go's `*lru.ARCCache` keyed by header hash), shared
/// between the engine and its snapshots.
pub struct SigCache(Mutex<lru::Lru<Hash, Address>>);

impl SigCache {
    pub fn new(size: usize) -> SigCache {
        SigCache(Mutex::new(lru::Lru::new(size)))
    }

    pub fn get(&self, hash: &Hash) -> Option<Address> {
        self.0.lock().unwrap().get(hash).copied()
    }

    pub fn add(&self, hash: Hash, signer: Address) {
        self.0.lock().unwrap().add(hash, signer)
    }
}
