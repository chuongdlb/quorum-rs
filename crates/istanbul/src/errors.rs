//! Port of `consensus/istanbul/errors.go` and `consensus/istanbul/common/errors.go`.
//!
//! Go compares these with `==`; `sentinel_error!` gives every call the same instance so that
//! `Error`'s identity comparison behaves the same way.

#![allow(non_snake_case)]

use quorum_consensus::sentinel_error;

// istanbul/errors.go
sentinel_error!(
    /// Returned if the sender of a message is not a validator.
    pub ERR_UNAUTHORIZED_ADDRESS, "unauthorized address");
sentinel_error!(
    /// Returned if the engine is stopped.
    pub ERR_STOPPED_ENGINE, "stopped engine");
sentinel_error!(
    /// Returned if the engine is already started.
    pub ERR_STARTED_ENGINE, "started engine");

// `core.ErrBlacklistedHash` (the core crate is not a dependency of this one; the backend
// returns this equal-text instance for blacklisted proposals).
sentinel_error!(pub ERR_BLACKLISTED_HASH, "blacklisted hash");

// istanbul/common/errors.go
sentinel_error!(pub ERR_INVALID_PROPOSAL, "invalid proposal");
sentinel_error!(pub ERR_INVALID_SIGNATURE, "invalid signature");
sentinel_error!(pub ERR_UNKNOWN_BLOCK, "unknown block");
sentinel_error!(pub ERR_UNAUTHORIZED, "unauthorized");
sentinel_error!(pub ERR_INVALID_DIFFICULTY, "invalid difficulty");
sentinel_error!(pub ERR_INVALID_EXTRA_DATA_FORMAT, "invalid extra data format");
sentinel_error!(pub ERR_INVALID_MIX_DIGEST, "invalid Istanbul mix digest");
sentinel_error!(pub ERR_INVALID_NONCE, "invalid nonce");
sentinel_error!(pub ERR_INVALID_UNCLE_HASH, "non empty uncle hash");
sentinel_error!(pub ERR_INVALID_TIMESTAMP, "invalid timestamp");
sentinel_error!(pub ERR_INVALID_VOTING_CHAIN, "invalid voting chain");
sentinel_error!(pub ERR_INVALID_VOTE, "vote nonce not 0x00..0 or 0xff..f");
sentinel_error!(pub ERR_INVALID_COMMITTED_SEALS, "invalid committed seals");
sentinel_error!(pub ERR_EMPTY_COMMITTED_SEALS, "zero committed seals");
sentinel_error!(pub ERR_MISMATCH_TXHASHES, "mismatch transactions hashes");
sentinel_error!(pub ERR_INCONSISTENT_SUBJECT, "inconsistent subjects");
sentinel_error!(pub ERR_NOT_FROM_PROPOSER, "message does not come from proposer");
sentinel_error!(pub ERR_IGNORED, "message is ignored");
sentinel_error!(pub ERR_FUTURE_MESSAGE, "future message");
sentinel_error!(pub ERR_OLD_MESSAGE, "old message");
sentinel_error!(pub ERR_INVALID_MESSAGE, "invalid message");
sentinel_error!(pub ERR_FAILED_DECODE_PREPREPARE, "failed to decode PRE-PREPARE message");
sentinel_error!(pub ERR_FAILED_DECODE_PREPARE, "failed to decode PREPARE message");
sentinel_error!(pub ERR_FAILED_DECODE_COMMIT, "failed to decode COMMIT message");
sentinel_error!(pub ERR_FAILED_DECODE_ROUND_CHANGE, "failed to decode ROUND-CHANGE message");
sentinel_error!(pub ERR_INVALID_SIGNER, "message not signed by the sender");
sentinel_error!(
    pub ERR_INVALID_GENESIS,
    "genesis must only specify single validator mode for block zero");
